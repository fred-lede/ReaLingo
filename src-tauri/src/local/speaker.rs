//! Speaker diarization via sherpa-onnx speaker embedding extraction.
//!
//! Two modes are supported:
//! - **live**: each VAD window is fed to the extractor; when the extractor
//!   reports it is ready, an embedding is computed and compared against the
//!   session-local speaker set. A match above the threshold reuses the name;
//!   otherwise a new anonymous speaker ("講者 N") is allocated.
//! - **offline**: the whole file is run through `OfflineSpeakerDiarization`
//!   and the resulting segments are aligned to the transcript lines.
//!
//! The feature is opt-in: when `settings.speaker_enabled` is false the engine
//! is never created and no behaviour changes at all.

use std::path::Path;

use crate::speakers::cosine;
use crate::speakers::roster::Roster;

use sherpa_onnx::{
    OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig,
    FastClusteringConfig,
    SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig,
};

/// One named speaker seen this session, with the embedding that created it.
struct SessionSpeaker {
    name: String,
    embedding: Vec<f32>,
}

/// A live speaker-label engine.
///
/// The extractor is created once from the model directory; `label()` is
/// called once per VAD window (or per turn when the user chose the coarser
/// granularity) and returns the display label for that stretch of speech.
pub struct SpeakerEngine {
    extractor: SpeakerEmbeddingExtractor,
    session_speakers: Vec<SessionSpeaker>,
    next_id: i32,
    threshold: f64,
}

impl SpeakerEngine {
    /// Create the engine from the model directory.
    ///
    /// The directory must contain `3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx`
    /// (or the int8 variant). The extractor reports the embedding dimension,
    /// which is what `SpeakerEmbeddingManager` expects for any later search.
    pub fn load(model_dir: &Path, threshold: f64) -> Result<Self, String> {
        let model = model_dir.join("3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx");
        let config = SpeakerEmbeddingExtractorConfig {
            model: Some(model.to_string_lossy().into_owned()),
            num_threads: 1,
            debug: false,
            provider: Some("cpu".to_owned()),
        };
        let extractor = SpeakerEmbeddingExtractor::create(&config)
            .ok_or_else(|| format!("speaker model could not be loaded from {}", model.display()))?;
        Ok(Self {
            extractor,
            session_speakers: Vec::new(),
            next_id: 1,
            threshold,
        })
    }

    /// Turn one stretch of speech (f32, 16 kHz) into an embedding vector.
    ///
    /// A fresh stream per call: every caller hands over a complete window, and
    /// reusing one stream across windows would let a silent or mis-segmented
    /// window blur the next speaker's vector.
    pub fn embed(&mut self, samples: &[f32]) -> Option<Vec<f32>> {
        let stream = self.extractor.create_stream()?;
        stream.accept_waveform(16_000, samples);
        stream.input_finished();
        if !self.extractor.is_ready(&stream) {
            return None;
        }
        self.extractor.compute(&stream)
    }

    /// Label one VAD window: the roster's person when their saved voice is
    /// close enough, else the closest voice seen earlier in this session, else
    /// a fresh anonymous "講者 N".
    ///
    /// `roster` is taken immutably on purpose — the automatic path reads the
    /// named library and must never grow it. Only assigning a segment by hand
    /// writes a voice into the library, because that is where the user has said
    /// who is speaking.
    pub fn label(&mut self, samples: &[f32], roster: &Roster) -> String {
        let Some(embedding) = self.embed(samples) else {
            return self
                .session_speakers
                .last()
                .map(|s| s.name.clone())
                .unwrap_or_default();
        };
        // The named library first: a person the user recorded beats a guess.
        if let Some((name, _)) = roster.best_match(&embedding, self.threshold as f32) {
            return name;
        }
        // Compare against every session speaker; take the best match.
        let mut best: Option<(f64, usize)> = None;
        for (i, speaker) in self.session_speakers.iter().enumerate() {
            let score = cosine(&embedding, &speaker.embedding) as f64;
            if score >= self.threshold {
                if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                    best = Some((score, i));
                }
            }
        }
        if let Some((_, idx)) = best {
            // Refresh the stored embedding with a running mean.
            self.session_speakers[idx].embedding =
                running_mean(&self.session_speakers[idx].embedding, &embedding);
            self.session_speakers[idx].name.clone()
        } else {
            let name = format!("講者 {}", self.next_id);
            self.next_id += 1;
            self.session_speakers.push(SessionSpeaker {
                name: name.clone(),
                embedding,
            });
            name
        }
    }

}

/// One segment returned by the offline diarizer, ready to align to
/// transcript lines.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineSpeakerSegment {
    /// Start of the segment in seconds.
    pub start: f32,
    /// End of the segment in seconds.
    pub end: f32,
    /// Speaker index assigned by the clustering algorithm (0-based).
    pub speaker: i32,
    /// Confidence in [0.0, 1.0] when `compute_confidence` is true.
    pub confidence: f32,
}

/// Run offline speaker diarization over a whole waveform.
///
/// The caller is responsible for resampling the audio to the model's native
/// rate (typically 16 kHz) before handing it in. Returns segments sorted
/// by start time; `speaker` is a 0-based cluster index, not a name.
pub fn offline_diarize(
    model_dir: &Path,
    samples: &[f32],
) -> Result<Vec<OfflineSpeakerSegment>, String> {
    let model = model_dir.join("3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx");
    let segmentation = model_dir.join("pyannote-segmentation-3-0.onnx");
    let config = OfflineSpeakerDiarizationConfig {
        segmentation: OfflineSpeakerSegmentationModelConfig {
            pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                model: Some(segmentation.to_string_lossy().into_owned()),
                window_shift_ratio: 0.1,
            },
            num_threads: 1,
            debug: false,
            provider: Some("cpu".to_owned()),
        },
        embedding: SpeakerEmbeddingExtractorConfig {
            model: Some(model.to_string_lossy().into_owned()),
            num_threads: 1,
            debug: false,
            provider: Some("cpu".to_owned()),
        },
        clustering: FastClusteringConfig {
            num_clusters: -1,
            threshold: 0.5,
            compute_confidence: true,
        },
        min_duration_on: 0.3,
        min_duration_off: 0.5,
    };
    let diarizer = OfflineSpeakerDiarization::create(&config)
        .ok_or_else(|| "offline diarization model could not be loaded".to_owned())?;
    let result = diarizer
        .process(samples)
        .ok_or("offline diarization processing failed")?;
    Ok(result
        .sort_by_start_time()
        .into_iter()
        .map(|seg| OfflineSpeakerSegment {
            start: seg.start,
            end: seg.end,
            speaker: seg.speaker,
            confidence: seg.confidence,
        })
        .collect())
}

/// Element-wise running mean with alpha = 0.5 (a simple exponential moving
/// average that keeps the embedding fresh without losing the original).
fn running_mean(old: &[f32], new: &[f32]) -> Vec<f32> {
    old.iter()
        .zip(new.iter())
        .map(|(o, n)| ((*o as f64) * 0.5 + (*n as f64) * 0.5) as f32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speakers::roster::{Roster, Sample, SpeakerProfile};

    /// A roster with one person whose single sample has this embedding. No disk:
    /// `best_match` works on the loaded structure, and `load` would filter the
    /// sample for its missing WAV.
    fn roster_with_sample(name: &str, embedding: &[f32]) -> Roster {
        let mut r = Roster::empty();
        r.upsert(SpeakerProfile {
            id: "p1".into(),
            name: name.into(),
            created_at: 0,
            samples: vec![Sample {
                id: "s1".into(),
                file: "snippets/s1.wav".into(),
                source: "segment".into(),
                start_ms: 0,
                end_ms: 1000,
                duration_ms: 1000,
                created_at: 0,
                embedding: embedding.to_vec(),
            }],
        });
        r
    }

    #[test]
    fn a_vector_matches_the_roster_person_it_came_from() {
        let r = roster_with_sample("王總", &[1.0, 0.0, 0.0]);
        assert_eq!(
            r.best_match(&[1.0, 0.0, 0.0], 0.5).map(|(n, _)| n),
            Some("王總".to_string())
        );
    }

    #[test]
    fn a_vector_below_the_threshold_names_nobody() {
        let r = roster_with_sample("王總", &[1.0, 0.0, 0.0]);
        assert!(r.best_match(&[0.0, 1.0, 0.0], 0.5).is_none());
    }

    #[test]
    fn running_mean_blends_two_vectors() {
        let a = vec![0.0f32; 4];
        let b = vec![1.0f32; 4];
        let m = running_mean(&a, &b);
        assert!(m.iter().all(|v| (*v - 0.5).abs() < 1e-5));
    }

    #[test]
    fn running_mean_handles_mismatched_lengths_gracefully() {
        let a = vec![1.0f32; 4];
        let b = vec![2.0f32; 4];
        let m = running_mean(&a, &b);
        assert_eq!(m.len(), 4);
        assert!(m.iter().all(|v| (*v - 1.5).abs() < 1e-5));
    }
}
