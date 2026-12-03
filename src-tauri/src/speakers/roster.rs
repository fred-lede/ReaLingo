//! Who the app is allowed to name, and the recordings that prove each name.
//!
//! One JSON file under `<app_data_dir>/speakers/index.json` plus one WAV per
//! sample in `snippets/`. The file is the authority — the app holds no roster in
//! memory between sessions — so every mutation writes the whole thing back with
//! `save`. A sample's embedding is stored base64-encoded little-endian f32 so a
//! roster of a few dozen people stays a few hundred KB, and `load` never has to
//! re-embed anything.
//!
//! `load` is also the safety net: a sample whose WAV has gone is dropped from
//! the returned roster, and an unparseable index is moved aside rather than
//! silently replaced, because that file is the user's work.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// One recording of one person: where it came from, and the vector that describes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    pub id: String,
    /// Relative to the roster directory — `"snippets/u-….wav"` — so the folder
    /// can be copied to another machine and still read.
    pub file: String,
    /// `"file"` when it was cut from a recording, `"segment"` when it was a live
    /// stretch the user pointed at.
    pub source: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    pub created_at: u64,
    #[serde(with = "embedding_b64")]
    pub embedding: Vec<f32>,
}

/// A person, and every sample that stands for their voice.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerProfile {
    pub id: String,
    pub name: String,
    pub created_at: u64,
    pub samples: Vec<Sample>,
}

/// The whole roster, as it lives on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Roster {
    pub version: u32,
    pub dim: usize,
    pub speakers: Vec<SpeakerProfile>,
}

impl Default for Roster {
    fn default() -> Self {
        Self::empty()
    }
}

/// Only `snippets/<file>` is a legal sample path. The roster folder is the whole world a
/// sample knows about, so an index that points elsewhere is damage or a hand edit — not an
/// instruction to follow. Checked once here, because every reader goes through `load`.
pub fn inside_snippets(file: &str) -> bool {
    let parts: Vec<_> = std::path::Path::new(file).components().collect();
    parts.len() == 2 && parts[0].as_os_str() == "snippets" && matches!(parts[1], std::path::Component::Normal(_))
}

/// The index is read, changed and written back as one step. Two windows can be naming people at the
/// same moment — the sheet and a stream label, say — and without this the later write lands on top
/// of the earlier one and a person disappears.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held across every load-mutate-save of the roster.
pub fn write_guard() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

impl Roster {
    pub fn empty() -> Self {
        Roster { version: 1, dim: crate::speakers::DIM, speakers: Vec::new() }
    }

    /// `Ok(empty)` when there is no index yet — first run is not an error.
    /// A sample whose WAV is gone is left out (the person stays, listed without
    /// it), and an unparseable index is kept as `index.json.bak` so the user can
    /// see what was lost instead of having it overwritten.
    pub fn load(dir: &Path) -> Result<Roster, String> {
        let path = dir.join("index.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Roster::empty()),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        let roster: Roster = match serde_json::from_str(&text) {
            Ok(roster) => roster,
            Err(err) => {
                // The backup is the last recoverable roster, so a second corrupt write must not
                // overwrite the first one.
                let mut backup = dir.join("index.json.bak");
                if backup.exists() {
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or_default();
                    backup = dir.join(format!("index.json.bak-{stamp}"));
                }
                std::fs::rename(&path, &backup)
                    .map_err(|move_err| format!("{}: {move_err}", backup.display()))?;
                return Err(format!("speaker index unreadable ({err}), kept at {}", backup.display()));
            }
        };
        let speakers = roster
            .speakers
            .into_iter()
            .map(|mut speaker| {
                speaker.samples.retain(|sample| inside_snippets(&sample.file) && dir.join(&sample.file).exists());
                speaker
            })
            .collect();
        Ok(Roster { speakers, ..roster })
    }

    /// Written through a temporary name: a crash mid-write leaves the previous
    /// index readable rather than half a JSON document.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        let path = dir.join("index.json");
        let temp = dir.join("index.json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        std::fs::write(&temp, text).map_err(|err| format!("{}: {err}", temp.display()))?;
        std::fs::rename(&temp, &path).map_err(|err| format!("{}: {err}", path.display()))
    }

    pub fn find(&self, name: &str) -> Option<&SpeakerProfile> {
        self.speakers.iter().find(|speaker| speaker.name == name)
    }

    pub fn find_by_id(&self, id: &str) -> Option<&SpeakerProfile> {
        self.speakers.iter().find(|speaker| speaker.id == id)
    }

    /// Adds a person, or replaces the one with the same id.
    pub fn upsert(&mut self, speaker: SpeakerProfile) {
        match self.speakers.iter_mut().find(|existing| existing.id == speaker.id) {
            Some(existing) => *existing = speaker,
            None => self.speakers.push(speaker),
        }
    }

    pub fn rename(&mut self, id: &str, name: &str) -> bool {
        match self.speakers.iter_mut().find(|speaker| speaker.id == id) {
            Some(speaker) => {
                speaker.name = name.to_owned();
                true
            }
            None => false,
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<SpeakerProfile> {
        let at = self.speakers.iter().position(|speaker| speaker.id == id)?;
        Some(self.speakers.remove(at))
    }

    pub fn remove_sample(&mut self, speaker_id: &str, sample_id: &str) -> bool {
        let Some(speaker) = self.speakers.iter_mut().find(|speaker| speaker.id == speaker_id) else {
            return false;
        };
        match speaker.samples.iter().position(|sample| sample.id == sample_id) {
            Some(at) => {
                speaker.samples.remove(at);
                true
            }
            None => false,
        }
    }

    /// The closest sample anywhere in the roster, if it is close enough. Every
    /// sample is scored — a person with several recordings gets as many chances
    /// as they have samples, which is the point of keeping them.
    pub fn best_match(&self, embedding: &[f32], threshold: f32) -> Option<(String, f32)> {
        let mut best: Option<(String, f32)> = None;
        for speaker in &self.speakers {
            for sample in &speaker.samples {
                let score = crate::speakers::cosine(embedding, &sample.embedding);
                if score >= threshold && best.as_ref().is_none_or(|(_, held)| score > *held) {
                    best = Some((speaker.name.clone(), score));
                }
            }
        }
        best
    }
}

/// f32 little-endian ↔ base64, so the index stays readable as text.
mod embedding_b64 {
    use base64::prelude::{Engine, BASE64_STANDARD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(values: &Vec<f32>, serializer: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(values.len() * 4);
        for value in values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        serializer.serialize_str(&BASE64_STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<f32>, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = BASE64_STANDARD
            .decode(text)
            .map_err(|err| serde::de::Error::custom(format!("bad embedding base64: {err}")))?;
        if bytes.len() % 4 != 0 {
            return Err(serde::de::Error::custom("embedding length is not a whole f32"));
        }
        Ok(bytes.chunks_exact(4).map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Scratch directory for one test case, following the pattern the recording
    /// tests already use — no temp-dir crate in this project.
    fn tempdir(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "realingo-speaker-{}-{}",
            std::process::id(),
            case
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_with_embedding(embedding: &[f32]) -> Sample {
        Sample {
            id: "s1".into(),
            file: "snippets/s1.wav".into(),
            source: "segment".into(),
            start_ms: 1_000,
            end_ms: 4_000,
            duration_ms: 3_000,
            created_at: 1,
            embedding: embedding.to_vec(),
        }
    }

    fn profile(name: &str, samples: Vec<Sample>) -> SpeakerProfile {
        SpeakerProfile { id: format!("p-{name}"), name: name.into(), created_at: 1, samples }
    }

    #[test]
    fn a_roster_survives_the_round_trip_through_disk() {
        let dir = tempdir("round-trip");
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        // The sample's WAV has to be there — `load` drops a sample whose audio
        // is gone, which is what the next test pins down.
        std::fs::write(dir.join("snippets/s1.wav"), b"RIFFstub").unwrap();
        let mut r = Roster::empty();
        r.upsert(profile("王總", vec![sample_with_embedding(&[0.25, -0.5, 1.0])]));
        r.save(&dir).unwrap();
        let back = Roster::load(&dir).unwrap();
        assert_eq!(back.speakers[0].name, "王總");
        assert_eq!(
            back.speakers[0].samples[0].embedding.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            vec![0.25f32, -0.5, 1.0].iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        ); // base64 must be bit-exact
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_sample_whose_wav_was_deleted_disappears_but_its_person_stays() {
        let dir = tempdir("lost-wav");
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        std::fs::write(dir.join("snippets/s1.wav"), b"RIFFstub").unwrap();
        std::fs::write(dir.join("snippets/s2.wav"), b"RIFFstub").unwrap();
        let mut r = Roster::empty();
        let kept = sample_with_embedding(&[1.0]);
        let mut lost = sample_with_embedding(&[0.5]);
        lost.id = "s2".into();
        lost.file = "snippets/s2.wav".into();
        r.upsert(profile("阿明", vec![kept, lost]));
        r.save(&dir).unwrap();
        std::fs::remove_file(dir.join("snippets/s2.wav")).unwrap();
        let back = Roster::load(&dir).unwrap();
        assert_eq!(back.speakers.len(), 1, "the person is not the broken part");
        assert_eq!(back.speakers[0].samples.len(), 1);
        assert_eq!(back.speakers[0].samples[0].id, "s1");
    }

    #[test]
    fn a_sample_that_points_outside_the_snippets_folder_is_refused() {
        // The index is plain JSON a person can edit. It must not be able to turn the roster
        // into a reader, player, or deleter of some WAV elsewhere on the disk.
        let dir = tempdir("escape");
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        // The file really is there, one level up: the point is that the index can reach it.
        let outside = dir.parent().unwrap().join(format!("realingo-escape-{}.wav", std::process::id()));
        std::fs::write(&outside, b"RIFFstub").unwrap();
        let mut p = profile("外人", vec![sample_with_embedding(&[1.0, 0.0])]);
        p.samples[0].file = format!("../{}", outside.file_name().unwrap().to_string_lossy());
        let mut roster = Roster::empty();
        roster.upsert(p);
        std::fs::write(dir.join("index.json"), serde_json::to_string(&roster).unwrap()).unwrap();
        let back = Roster::load(&dir).unwrap();
        assert_eq!(back.speakers[0].samples.len(), 0, "the sample escapes the roster folder");
    }

    #[test]
    fn a_corrupt_index_is_moved_aside_instead_of_overwritten() {
        let dir = tempdir("corrupt-index");
        std::fs::write(dir.join("index.json"), b"{ this is not json").unwrap();
        let err = Roster::load(&dir).unwrap_err();
        assert!(dir.join("index.json.bak").exists(), "backup missing: {err}");
        assert!(err.contains("index.json.bak"), "the error must name the backup: {err}");
        assert!(!dir.join("index.json").exists(), "the broken file must not stay in place");
    }

    #[test]
    fn a_match_needs_to_clear_the_threshold_and_takes_the_closest_sample() {
        let dir = tempdir("best-match");
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        let mut near = sample_with_embedding(&[1.0, 0.0]);
        near.id = "near".into();
        near.file = "snippets/near.wav".into();
        std::fs::write(dir.join("snippets/near.wav"), b"RIFFstub").unwrap();
        std::fs::write(dir.join("snippets/far.wav"), b"RIFFstub").unwrap();
        let mut far = sample_with_embedding(&[0.0, 1.0]);
        far.id = "far".into();
        far.file = "snippets/far.wav".into();
        let mut r = Roster::empty();
        r.upsert(profile("近的人", vec![near]));
        r.upsert(profile("遠的人", vec![far]));
        let probe = [0.99f32, 0.01];
        let (name, score) = r.best_match(&probe, 0.9).expect("the close sample matches");
        assert_eq!(name, "近的人");
        assert!(score > 0.99, "{score}");
        assert!(r.best_match(&probe, 0.999_999).is_none(), "an unreachable threshold matches nothing");
    }
}
