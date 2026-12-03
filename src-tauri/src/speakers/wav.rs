//! The one WAV file format the roster uses: 16 kHz mono PCM16, written with the
//! same 44-byte header `recording.rs` writes, so a stored snippet opens in any
//! player and the two writers agree.
//!
//! Only what we write is read back — a file with another channel count or bit
//! depth is refused by name rather than mis-scaled.

use std::path::Path;

/// Writes the snippet, header first, in one `write`: a partial file would be unreadable anyway,
/// and the roster only lists the row once this has succeeded.
pub fn write_wav(path: &Path, samples: &[i16], rate: u32) -> Result<(), String> {
    let data_bytes = samples.len() as u64 * 2;
    if data_bytes > u32::MAX as u64 - 36 {
        return Err(format!("{}: snippet too long for a WAV header", path.display()));
    }
    let size = data_bytes as u32;
    let mut bytes: Vec<u8> = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(size + 36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk length
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|err| format!("{}: {err}", path.display()))
}

/// The samples and the rate, or an error naming the file.
pub fn read_wav(path: &Path) -> Result<(Vec<i16>, u32), String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let too_short = || format!("{}: shorter than a WAV header", path.display());
    if bytes.len() < 44 {
        return Err(too_short());
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("{}: not a RIFF/WAVE file", path.display()));
    }
    if &bytes[36..40] != b"data" {
        return Err(format!("{}: no data chunk where one was written", path.display()));
    }
    if u16::from_le_bytes([bytes[22], bytes[23]]) != 1 || u16::from_le_bytes([bytes[34], bytes[35]]) != 16 {
        return Err(format!("{}: not 16-bit mono", path.display()));
    }
    let rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    let size = u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]) as usize;
    if bytes.len() < 44 + size {
        return Err(format!(
            "{}: header claims {} bytes of audio, file has {}",
            path.display(),
            size,
            bytes.len() - 44
        ));
    }
    let samples = bytes[44..44 + size].chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect();
    Ok((samples, rate))
}

#[cfg(test)]
mod tests {
    use super::{read_wav, write_wav};
    use std::path::PathBuf;

    fn tempdir(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "realingo-speaker-{}-{}",
            std::process::id(),
            case
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_snippet_wav_reads_back_as_the_samples_written() {
        let path = tempdir("wav-round-trip").join("s.wav");
        write_wav(&path, &[0, 1000, -1000, i16::MIN, i16::MAX], 16_000).unwrap();
        assert_eq!(read_wav(&path).unwrap(), (vec![0, 1000, -1000, i16::MIN, i16::MAX], 16_000));
    }

    #[test]
    fn a_truncated_snippet_is_refused_with_its_path() {
        let path = tempdir("wav-truncated").join("cut.wav");
        write_wav(&path, &[7; 100], 16_000).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(60); // header says 200 bytes of audio, only 16 are there
        std::fs::write(&path, bytes).unwrap();
        let err = read_wav(&path).unwrap_err();
        assert!(err.contains("cut.wav"), "the error must name the file: {err}");
        assert!(err.contains("200"), "and say what was promised: {err}");
    }
}
