//! Decode a local audio file into the same mono PCM stream the microphone produces,
//! then feed it to the socket at roughly real time (the endpoint is a live translator, not a
//! batch API — firing a whole file at it in one go just overruns its buffer).

use anyhow::{anyhow, Result};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use tokio::sync::mpsc::Sender;

use crate::resample::{chunk_samples, downmix, Resampler};

/// Slightly faster than real time: enough headroom to finish a file sooner without
/// outrunning the server's input buffer.
const CHUNK_PACE: Duration = Duration::from_millis(80);

/// Blocking — call from `spawn_blocking`. `progress` gets (seconds_sent, total_seconds_or_none).
pub fn stream_file(
    path: &Path,
    rate: u32,
    tx: Sender<crate::audio::PathFrame>,
    stop: Arc<AtomicBool>,
    mut progress: impl FnMut(f64, Option<f64>),
) -> Result<()> {
    let mut sent: u64 = 0;
    decode_chunks(path, rate, &mut |chunk, total| {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let len = chunk.len();
        // One track, so no path to name: the session reads it as whatever the file says.
        if tx.blocking_send(crate::audio::PathFrame { side: None, samples: chunk }).is_err() {
            return false; // socket closed
        }
        sent += len as u64;
        progress(sent as f64 / rate as f64, total);
        std::thread::sleep(CHUNK_PACE);
        true
    })
}

/// The whole file at `rate`, mono. Not paced, and that is the point: cropping a
/// snippet or drawing a waveform has to know the end of the file at once, which
/// `stream_file`'s 80 ms-per-chunk pacing makes impossible.
pub fn decode_file(path: &Path, rate: u32) -> Result<Vec<i16>, String> {
    let mut all: Vec<i16> = Vec::new();
    decode_chunks(path, rate, &mut |chunk, _| {
        all.extend_from_slice(&chunk);
        true
    })
    .map(|_| all)
    .map_err(|e| e.to_string())
}

/// The file up to `end_ms`, mono at `rate` — enough to crop or play a stretch without
/// decoding the rest. A minute-long recording should not make a one-second preview wait.
pub fn decode_upto(path: &Path, rate: u32, end_ms: u64) -> Result<Vec<i16>, String> {
    let mut all: Vec<i16> = Vec::new();
    let want = end_ms.max(1) as usize * rate as usize / 1000;
    decode_chunks(path, rate, &mut |chunk, _| {
        all.extend_from_slice(&chunk);
        all.len() < want
    })
    .map(|_| all)
    .map_err(|e| e.to_string())
}

/// Shared body: decode `path` to mono PCM at `rate` and hand `on_chunk` one
/// `chunk_samples(rate)`-sized piece at a time, plus the file's length in
/// seconds when the container reports one. Returning false stops early.
fn decode_chunks(path: &Path, rate: u32, on_chunk: &mut dyn FnMut(Vec<i16>, Option<f64>) -> bool) -> Result<()> {
    let file = std::fs::File::open(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| anyhow!("unsupported or corrupt audio file: {e}"))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("no audio track in this file"))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| anyhow!("missing codec parameters"))?
        .clone();
    let total_secs = track
        .num_frames
        .zip(params.sample_rate)
        .map(|(n, r)| n as f64 / r as f64);

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| anyhow!("unsupported codec: {e}"))?;

    let mut resampler: Option<Resampler> = None;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut pcm: Vec<i16> = Vec::new();
    let chunk_len = chunk_samples(rate);

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(_)) => break,
            Err(e) => return Err(anyhow!("read error: {e}")),
        };
        if packet.track_id != track_id {
            continue;
        }

        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            // Individual bad packets are survivable; keep going.
            Err(SymError::IoError(_)) | Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(anyhow!("decode error: {e}")),
        };

        let spec = buf.spec();
        let channels = spec.channels().count().max(1);
        let resampler = resampler.get_or_insert_with(|| Resampler::new(spec.rate(), rate));

        interleaved.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut interleaved[..]);

        mono.clear();
        downmix(&interleaved, channels, &mut mono);
        resampler.push(&mono, &mut pcm);

        while pcm.len() >= chunk_len {
            let chunk: Vec<i16> = pcm.drain(..chunk_len).collect();
            if !on_chunk(chunk, total_secs) {
                return Ok(());
            }
        }
    }

    // Flush the tail so the last partial chunk isn't silently dropped.
    if !pcm.is_empty() {
        on_chunk(std::mem::take(&mut pcm), total_secs);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{decode_file, decode_upto};
    use crate::speakers::wav::write_wav;
    use std::path::{Path, PathBuf};

    fn tempdir(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("realingo-decode-{}-{}", std::process::id(), case));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_whole_file_decodes_to_the_samples_that_were_written() {
        let path = tempdir("whole-file").join("in.wav");
        let pcm: Vec<i16> = (0..1600).map(|i| (i as i16) * 3).collect();
        write_wav(&path, &pcm, 16_000).unwrap();
        let got = decode_file(&path, 16_000).unwrap();
        assert_eq!(got.len(), pcm.len(), "the sample count must survive");
        // A reader scales i16 by 1/32768 and `Resampler::to_i16` rescales by 32767
        // and truncates, so each sample can land one LSB low. Cropping and drawing a
        // waveform both tolerate that; an exact match here would pin the scale factor.
        for (want, got) in pcm.iter().zip(&got) {
            assert!((*want as i32 - *got as i32).abs() <= 1, "{want} became {got}");
        }
    }

    #[test]
    fn a_bounded_decode_stops_once_the_end_it_was_asked_for_is_in_hand() {
        let path = tempdir("bounded").join("long.wav");
        // A minute of audio: decoding all of it to hear a second and a half is exactly the
        // wait the preview button should not pay.
        let pcm: Vec<i16> = (0..16_000 * 60).map(|i| (i % 3_000) as i16).collect();
        write_wav(&path, &pcm, 16_000).unwrap();
        let got = decode_upto(&path, 16_000, 1_500).unwrap();
        assert!(
            got.len() >= 1_500 * 16 && got.len() <= 1_500 * 16 + 4_096,
            "must stop near the requested end, got {} of {} samples",
            got.len(),
            pcm.len()
        );
    }

    #[test]
    fn a_missing_file_says_which_file_is_missing() {
        let err = decode_file(Path::new("/nope/missing.wav"), 16_000).unwrap_err();
        assert!(err.contains("missing.wav"), "the error must name the file: {err}");
    }
}
