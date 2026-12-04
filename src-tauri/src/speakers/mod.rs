//! The people the app can name, and the voice samples that back each name.
//!
//! Plain Rust with no platform gate: the roster is JSON plus WAV files, so the
//! same code has to compile for Android even though the model that turns audio
//! into a comparison vector lives in `local` (see the spec's platform rule).

pub mod roster;
pub mod commands;
pub mod cloud;
pub mod segments;
pub mod span_match;
pub mod wav;

use std::path::PathBuf;
use tauri::Manager;

/// Length of one embedding vector for the 3D-Speaker model the app ships. The
/// roster stores vectors, so it needs the number even where the model does not.
pub const DIM: usize = 512;

/// Every spelling of the embedding model's file name that circulates. The 3D-Speaker download
/// keeps `..._3dspeaker_16k.onnx`, the sherpa-onnx recipe renames it to `..._16k.onnx`, and both
/// tutorials get followed — so the app tries all of them rather than making users rename files.
pub const MODEL_NAMES: &[&str] = &[
    "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
    "3dspeaker_speech_eres2net_base_sv_zh-cn_16k.onnx",
    "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.int8.onnx",
    "3dspeaker_speech_eres2net_base_sv_zh-cn_16k.int8.onnx",
];

/// The embedding model inside `dir`, whichever known name it happens to use.
pub fn model_file(dir: &std::path::Path) -> Option<PathBuf> {
    MODEL_NAMES.iter().map(|name| dir.join(name)).find(|path| path.exists())
}

/// Cosine similarity, the same arithmetic the live diarizer uses — one
/// implementation so a threshold means the same thing in both places.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| (*x as f64) * (*y as f64)).sum();
    let norm_a: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let norm_b: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b)) as f32
}

/// `<app_data_dir>/speakers` — created on demand, like the history folder.
pub fn roster_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("app data dir: {err}"))?
        .join("speakers");
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    Ok(dir)
}

/// `<app_data_dir>/speakers/snippets` — one WAV per stored sample.
pub fn snippet_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = roster_dir(app)?.join("snippets");
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    Ok(dir)
}

/// PCM 16 → the -1..1 floats the embedding model wants.
pub fn pcm_to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|s| *s as f32 / 32_768.0).collect()
}

/// And back, for writing a snippet WAV. Scaled by 32767 so full scale stays inside i16.
pub fn f32_to_pcm(samples: &[f32]) -> Vec<i16> {
    samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16).collect()
}

/// Take one sample out of the roster and delete the WAV behind it. The roster methods only
/// edit the index; a snippet with no row in it would be an orphan nobody can list or remove.
pub fn remove_sample(dir: &std::path::Path, roster: &mut roster::Roster, speaker_id: &str, sample_id: &str) -> Result<(), String> {
    let file = roster
        .find_by_id(speaker_id)
        .and_then(|profile| profile.samples.iter().find(|sample| sample.id == sample_id).map(|sample| sample.file.clone()))
        .ok_or_else(|| format!("找不到樣本 {sample_id}"))?;
    if !roster.remove_sample(speaker_id, sample_id) {
        return Err(format!("找不到樣本 {sample_id}"));
    }
    std::fs::remove_file(dir.join(&file)).ok();
    roster.save(dir)
}

/// Take a person out entirely: the row, and every snippet they own.
pub fn remove_speaker(dir: &std::path::Path, roster: &mut roster::Roster, speaker_id: &str) -> Result<(), String> {
    let profile = roster.remove(speaker_id).ok_or_else(|| format!("找不到講者 {speaker_id}"))?;
    for sample in &profile.samples {
        std::fs::remove_file(dir.join(&sample.file)).ok();
    }
    roster.save(dir)
}

/// A range of a decoded file, in samples, clamped to what is actually there. Cropping comes
/// from a drag on a waveform, so the ends can be inverted or land past the end of the file:
/// the answer is always a usable slice, never a panic and never a negative length.
pub fn crop_ms(samples: &[i16], rate: u32, start_ms: u64, end_ms: u64) -> Vec<i16> {
    let rate = rate.max(1) as u64;
    let start = (start_ms * rate / 1000).min(samples.len() as u64) as usize;
    let end = (end_ms * rate / 1000).min(samples.len() as u64).max(start as u64) as usize;
    samples[start..end].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::roster::Roster;

    #[test]
    fn the_embedding_model_is_found_whichever_name_the_download_used() {
        // The 3dspeaker download and the sherpa-onnx recipe spell the same model differently, and
        // both circulate. A user should not have to rename a download to get the feature working.
        let dir = std::env::temp_dir().join(format!("realingo-spkmodel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clear = |dir: &std::path::Path| {
            for entry in std::fs::read_dir(dir).unwrap() {
                let _ = std::fs::remove_file(entry.unwrap().path());
            }
        };
        for name in [
            "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
            "3dspeaker_speech_eres2net_base_sv_zh-cn_16k.onnx",
            "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.int8.onnx",
        ] {
            clear(&dir);
            std::fs::write(dir.join(name), b"x").unwrap();
            let found = model_file(&dir).and_then(|p| p.file_name().map(|n| n.to_owned()));
            assert_eq!(found.as_deref(), Some(std::ffi::OsStr::new(name)), "{name}");
        }
        // The segmentation model is not the embedding model: a folder with only that is not a hit.
        clear(&dir);
        std::fs::write(dir.join("pyannote-segmentation-3-0.onnx"), b"x").unwrap();
        assert!(model_file(&dir).is_none(), "a folder without the embedding model is not a match");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The model that ships inside the app has to be the one this module looks for, and it has to
    /// load: a renamed or truncated resource is otherwise only noticed on someone else's machine,
    /// where the error just says there is no speaker model.
    #[test]
    fn the_bundled_speaker_model_is_found_and_loads() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/speaker");
        let found = model_file(&dir).expect("a speaker embedding model under resources/speaker");
        let mut engine = crate::local::SpeakerEngine::load(&dir, 0.45).expect("the bundled speaker model loads");
        // Two seconds of a 220 Hz tone: the window length the live path cuts.
        let tone: Vec<f32> = (0..16_000 * 2)
            .map(|i| (i as f32 * 220.0 * std::f32::consts::TAU / 16_000.0).sin() * 0.3)
            .collect();
        let vector = engine.embed(&tone).expect("the bundled model embeds speech-length audio");
        assert_eq!(vector.len(), DIM, "{}", found.display());
    }

    #[test]
    fn the_two_pcm_scales_stay_inside_their_types() {
        assert_eq!(pcm_to_f32(&[0, i16::MAX, i16::MIN])[0], 0.0);
        assert!((pcm_to_f32(&[i16::MAX])[0] - 0.99997).abs() < 1e-4);
        assert_eq!(f32_to_pcm(&[0.0, 1.0, -1.0]), vec![0, 32_767, -32_767]);
    }

    #[test]
    fn a_crop_is_clamped_to_the_file_never_negative_and_never_empty_by_accident() {
        let pcm: Vec<i16> = (0..32_000).collect(); // 2 s at 16 kHz
        assert_eq!(crop_ms(&pcm, 16_000, 500, 1500).len(), 16_000);
        // The plan had this expectation as 16_000; a 2 s file cropped from 1.9 s to the end is
        // 0.1 s of audio, so the clamped length really is 1_600.
        assert_eq!(crop_ms(&pcm, 16_000, 1_900, 40_000).len(), 1_600); // end past the file
        assert!(crop_ms(&pcm, 16_000, 1_500, 500).is_empty()); // start after end
        assert!(crop_ms(&pcm, 16_000, 40_000, 41_000).is_empty()); // wholly outside
        assert_eq!(crop_ms(&pcm, 16_000, 0, 1_000).first(), Some(&0));
    }

    #[test]
    fn deleting_a_person_or_a_sample_takes_its_wav_with_it() {
        let dir = std::env::temp_dir().join(format!("realingo-speaker-{}-remove-files", std::process::id()));
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        let mut roster = Roster::empty();
        let mut profile = roster::SpeakerProfile { id: "p1".into(), name: "王總".into(), created_at: 0, samples: vec![] };
        for id in ["s1", "s2"] {
            std::fs::write(dir.join("snippets").join(format!("{id}.wav")), b"RIFFstub".to_vec()).unwrap();
            profile.samples.push(roster::Sample {
                id: id.into(),
                file: format!("snippets/{id}.wav"),
                source: "file".into(),
                start_ms: 0,
                end_ms: 1000,
                duration_ms: 1000,
                created_at: 0,
                embedding: vec![1.0],
            });
        }
        roster.upsert(profile);

        // One sample goes: its file with it, the other untouched.
        remove_sample(&dir, &mut roster, "p1", "s1").unwrap();
        assert!(!dir.join("snippets/s1.wav").exists());
        assert!(dir.join("snippets/s2.wav").exists());
        assert_eq!(roster.find_by_id("p1").unwrap().samples.len(), 1);

        // The person goes: every remaining file with them.
        remove_speaker(&dir, &mut roster, "p1").unwrap();
        assert!(!dir.join("snippets/s2.wav").exists());
        assert!(roster.speakers.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}
