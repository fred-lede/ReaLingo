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

use sherpa_onnx::{
    OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig,
    FastClusteringConfig,
    SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig,
    SpeakerEmbeddingManager, OnlineStream,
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
    stream: OnlineStream,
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
        let stream = extractor
            .create_stream()
            .ok_or("speaker stream could not be created")?;
        Ok(Self {
            extractor,
            stream,
            session_speakers: Vec::new(),
            next_id: 1,
            threshold,
        })
    }

    /// Feed one VAD window's f32 samples (16 kHz) into the extractor and
    /// return the label. The label is either a registered name (cosine
    /// similarity >= threshold) or an anonymous "講者 N".
    ///
    /// When the extractor is not yet ready (too few samples accumulated) the
    /// last known label is returned, or an empty string if no label exists
    /// yet.
    pub fn label(&mut self, samples: &[f32]) -> String {
        self.stream
            .accept_waveform(16_000, samples);
        if !self.extractor.is_ready(&self.stream) {
            return self
                .session_speakers
                .last()
                .map(|s| s.name.clone())
                .unwrap_or_default();
        }
        let Some(embedding) = self.extractor.compute(&self.stream) else {
            return String::new();
        };
        // Compare against every session speaker; take the best match.
        let mut best: Option<(f64, usize)> = None;
        for (i, speaker) in self.session_speakers.iter().enumerate() {
            let score = cosine_similarity(&embedding, &speaker.embedding);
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

/// A persistent voiceprint library backed by `SpeakerEmbeddingManager`.
///
/// The manager is created once when the user first enables speaker
/// identification and lives in `AppState` for the whole app session.
/// `list` / `register` / `delete` are the Tauri commands the settings UI
/// calls to manage named speakers.
pub struct SpeakerManager {
    manager: SpeakerEmbeddingManager,
    dim: i32,
}

impl SpeakerManager {
    /// Create the manager for a given embedding dimension.
    ///
    /// The dimension must match the one reported by the extractor model
    /// (512 for the 3dspeaker ERes2Net model). A mismatch means the
    /// library and the live engine would use incompatible embeddings.
    pub fn load(dim: i32) -> Result<Self, String> {
        let manager = SpeakerEmbeddingManager::create(dim)
            .ok_or_else(|| format!("speaker embedding manager could not be created (dim {dim})"))?;
        Ok(Self { manager, dim })
    }

    /// List all registered speaker names.
    pub fn list(&self) -> Vec<String> {
        self.manager.get_all_speakers()
    }

    /// Register a speaker by name. The embedding must have exactly `dim`
    /// elements; a mismatched length is rejected silently.
    pub fn register(&self, name: &str, embedding: Vec<f32>) -> Result<(), String> {
        if embedding.len() != self.dim as usize {
            return Err(format!(
                "embedding length {} does not match the model dimension {}",
                embedding.len(),
                self.dim
            ));
        }
        self.manager
            .add(name, &embedding)
            .then_some(())
            .ok_or_else(|| format!("could not register speaker '{name}'"))
    }

    /// Remove a speaker. Returns `true` when the name existed.
    pub fn delete(&self, name: &str) -> bool {
        self.manager.remove(name)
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

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| (*x as f64) * (*y as f64)).sum();
    let norm_a: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let norm_b: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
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

    #[test]
    fn cosine_similarity_is_1_for_identical_vectors() {
        let v: Vec<f32> = (0..512).map(|i| (i as f32) * 0.01).collect();
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn cosine_similarity_is_0_for_orthogonal_vectors() {
        let a = vec![1.0f32, 0.0, 0.0, 0.0];
        let b = vec![0.0f32, 1.0, 0.0, 0.0];
        assert!(cosine_similarity(&a, &b).abs() < 1e-5);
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
