mod asr;
mod backend_status;
mod glossary;
pub mod sensevoice;
mod session;
mod speaker;
#[cfg(test)]
mod sensevoice_smoke;
#[cfg(test)]
mod sv_probe;
mod translation;

pub use asr::{AsrEngine, WhisperEngine};
pub use backend_status::BackendStatus;
pub use sensevoice::SenseVoiceEngine;
pub use session::LocalSession;
pub use speaker::{offline_diarize, OfflineSpeakerSegment, SpeakerEngine};
use std::path::{Path, PathBuf};
use translation::LocalTranslator;

/// Which local ASR engine the session uses. Whisper keeps its GPU path;
/// SenseVoice is a fast CPU alternative for the same VAD window loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum AsrBackend {
    #[default]
    Whisper,
    SenseVoice,
}

pub struct LocalModels {
    pub asr: Box<dyn AsrEngine>,
    pub translator: Option<LocalTranslator>,
}

#[derive(Default)]
pub struct LocalModelCache {
    paths: Option<(AsrBackend, PathBuf, Option<PathBuf>)>,
    models: Option<LocalModels>,
    cpu_fallback: Option<String>,
}

impl LocalModelCache {
    /// Load and probe the models. The probe is what turns the backends out
    /// of "detecting", so the caller is expected to surface the resulting
    /// statuses (`backend_report`) in the UI while the user is choosing
    /// settings — not while a sentence is in flight.
    ///
    /// The returned notice is the one this load produced: a translation model that had
    /// to leave the GPU behind. Nothing is returned when the models were already loaded.
    pub fn load_for(
        &mut self,
        backend: AsrBackend,
        asr_path: &Path,
        translation_path: Option<&Path>,
    ) -> Result<Option<String>, String> {
        let paths = (backend, asr_path.to_path_buf(), translation_path.map(Path::to_path_buf));
        if self.paths.as_ref() == Some(&paths) {
            return Ok(None);
        }
        crate::diagnostics::note(&format!("asr: loading the {backend:?} model from {}", asr_path.display()));
        let mut asr = match backend {
            AsrBackend::Whisper => Box::new(WhisperEngine::load(asr_path)?) as Box<dyn AsrEngine>,
            AsrBackend::SenseVoice => Box::new(SenseVoiceEngine::load(asr_path)?) as Box<dyn AsrEngine>,
        };
        let mut fallback = None;
        let mut translator = match translation_path {
            Some(path) => {
                crate::diagnostics::note(&format!("translation: loading the model from {}", path.display()));
                let loaded = LocalTranslator::load(path)?;
                fallback = loaded.cpu_fallback.clone();
                Some(loaded.translator)
            }
            None => None,
        };
        crate::diagnostics::note("asr: probing the model");
        asr.ready()?;
        if let Some(t) = translator.as_mut() {
            crate::diagnostics::note("translation: probing the model");
            t.ready()?;
        }
        self.models = Some(LocalModels { asr, translator });
        self.paths = Some(paths);
        self.cpu_fallback = fallback.clone();
        Ok(fallback)
    }

    /// The notice from the last load, if the translation model had to leave the GPU behind.
    pub fn cpu_fallback(&self) -> Option<&str> {
        self.cpu_fallback.as_deref()
    }

    /// The backends as the last load left them. `None` entries are the
    /// stages that have no model (a transcription-only run has no
    /// translator), which the UI reports as "not applicable" rather than
    /// "detecting forever".
    pub fn backend_report(&self) -> (Option<BackendStatus>, Option<BackendStatus>) {
        let models = match self.models.as_ref() {
            Some(models) => models,
            None => return (None, None),
        };
        (Some(models.asr.backend_status()), models.translator.as_ref().map(|t| t.backend_status()))
    }

    /// The loaded models. An error instead of a panic: a panic here would
    /// poison the model mutex, so every later attempt to start a session
    /// would panic as well and no session could ever run again.
    pub fn models_mut(&mut self) -> Result<&mut LocalModels, String> {
        self.models.as_mut().ok_or_else(|| "models are not loaded".to_string())
    }

    pub fn clear(&mut self) {
        self.models = None;
        self.paths = None;
        self.cpu_fallback = None;
    }
}

impl AsrBackend {
    /// The engine the settings point at: the explicit `asr_engine` choice,
    /// falling back to whichever model path is filled in.
    pub fn from_settings(settings: &crate::config::Settings) -> Self {
        settings.asr_backend()
    }
}

#[cfg(test)]
mod model_cache_tests {
    use super::LocalModelCache;

    #[test]
    fn asking_for_the_models_before_they_are_loaded_is_an_error_not_a_panic() {
        let mut cache = LocalModelCache::default();
        assert_eq!(cache.models_mut().err(), Some("models are not loaded".to_string()));
    }

    #[test]
    fn the_cache_keeps_the_last_cpu_fallback_notice() {
        let mut cache = LocalModelCache::default();
        assert!(cache.cpu_fallback().is_none(), "nothing was loaded yet");
        cache.cpu_fallback = Some("Translation model fell back to CPU.".to_string());
        assert_eq!(cache.cpu_fallback(), Some("Translation model fell back to CPU."));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{AsrBackend, LocalModelCache, LocalTranslator};
    use std::path::Path;
    use std::process::Command;

    #[test]
    #[ignore = "requires a local Whisper model"]
    fn transcription_only_loads_whisper_without_a_translation_file() {
        crate::configure_metal_backend();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let whisper = repo.join("models/whisper/ggml-small.en-q8_0.bin");
        let mut cache = LocalModelCache::default();
        cache.load_for(AsrBackend::Whisper, &whisper, None).unwrap();
        assert!(cache.models_mut().unwrap().translator.is_none());
        let missing = repo.join("models/translation/missing.gguf");
        cache.load_for(AsrBackend::Whisper, &whisper, Some(&missing)).unwrap_err();
        let qwen = repo.join("models/translation/Qwen3-4B-Q4_K_M.gguf");
        cache.load_for(AsrBackend::Whisper, &whisper, Some(&qwen)).unwrap();
        assert!(cache.models_mut().unwrap().translator.is_some());
    }

    #[test]
    #[ignore = "requires the local Qwen GGUF model"]
    fn metal_process_exit_with_live_translation_model_does_not_abort() {
        const CHILD: &str = "REALINGO_METAL_EXIT_PROBE";
        if std::env::var_os(CHILD).is_some() {
            crate::configure_metal_backend();
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let qwen = repo.join("models/translation/Qwen3-4B-Q4_K_M.gguf");
            let mut translator = LocalTranslator::load(&qwen).unwrap().translator;
            // macOS keeps the old behaviour: one temporary context per sentence, so the
            // translation is called without a session context.
            translator.translate(None, "Hello, world.", "Traditional Chinese", "", true, &[], &[]).unwrap();
            // A native quit can reach C++ finalizers while a Metal model is still live.
            // Exit directly so this child checks that finalization path, not Rust Drop.
            let _translator = translator;
            std::process::exit(0);
        }

        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "local::tests::metal_process_exit_with_live_translation_model_does_not_abort", "--ignored"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "Metal model teardown aborted: {status}");
    }
}
