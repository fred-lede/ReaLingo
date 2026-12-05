mod atomic;
mod audio;
pub mod config;
pub mod decode;
mod diagnostics;
mod history;
#[cfg(any(target_os = "macos", windows))]
mod local;
mod paniclog;
mod player;
mod recording;
pub mod realtime;
pub mod resample;
pub mod speakers;
pub mod volc;
mod secret;
// Tray icons are a desktop concept. Mobile gets the same command surface backed by
// no-ops, so the frontend can keep calling sync_tray without a platform check.
#[cfg(not(target_os = "android"))]
mod tray;
#[cfg(target_os = "android")]
#[path = "tray_stub.rs"]
mod tray;

use audio::DeviceInfo;
use config::{ExecutionMode, Protocol, Settings};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

#[cfg(any(target_os = "macos", windows))]

#[derive(Default)]
pub struct AppState {
    running: Mutex<Option<Arc<AtomicBool>>>,
    capture: Mutex<Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>>,
    exiting: AtomicBool,
    level: audio::InputLevel,
    /// The microphone path's own level, and the system audio path's, while both run. The
    /// session meter above them reads the mix; these two say which half is not coming through.
    level_mic: audio::InputLevel,
    level_sys: audio::InputLevel,
    task: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    health: Mutex<SessionHealth>,
    #[cfg(any(target_os = "macos", windows))]
    local_models: Arc<Mutex<local::LocalModelCache>>,
    /// Whether a local session thread is running. The models lock is held for the whole
    /// session, so a second start has to be able to tell "the previous session is still
    /// shutting down" from "a model is being loaded right now".
    session_active: Arc<AtomicBool>,
    /// The labelled windows of the running session, newest last. Not platform-gated: the
    /// commands that read it compile everywhere, they just have nothing to read on a
    /// platform that never labels anything.
    speaker_segments: Mutex<speakers::segments::SegmentTable>,
    /// Which of the two capture paths each stretch of the running session came from, so a line
    /// can say whether it was us or the far end. Replaced whole when a session starts.
    sides: Arc<Mutex<audio::mix::Sides>>,
    /// Anonymous label -> the name the user gave it, for the session being run. Written out
    /// to the history meta line so a saved session shows the names, not `講者 2`.
    speaker_names: Mutex<std::collections::BTreeMap<String, String>>,
    /// Voices heard locally in cloud mode, placed on the session's audio clock and matched
    /// to the server's sentences when they arrive.
    cloud_labels: Mutex<Vec<speakers::span_match::SpeakerLabel>>,
    /// Held so a previewed snippet keeps playing until the next one or `stop_snippet` — a
    /// `player::Player` closes its device stream the moment it drops.
    snippet_player: Mutex<Option<player::Player>>,
}

#[derive(Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHealth {
    status: String,
    phase: String,
    audio_ms: u64,
    server_event: String,
    error: String,
}

impl SessionHealth {
    fn event(&mut self, kind: &str, text: &str) {
        match kind {
            "status" if text != "closed" || self.status != "error" => self.status = text.into(),
            "phase" => self.phase = text.into(),
            "audio" => self.audio_ms = text.parse().unwrap_or(self.audio_ms),
            "error" => { self.error = text.into(); self.status = "error".into(); }
            _ => {}
        }
    }
}

#[cfg(test)]
mod session_health_tests {
    use super::*;

    #[test]
    fn polling_retains_errors_after_the_connection_task_closes() {
        let mut health = SessionHealth::default();
        health.event("status", "connecting");
        health.event("phase", "network");
        health.event("error", "TLS connection failed");
        health.event("status", "closed");
        assert_eq!(health.status, "error");
        assert_eq!(health.phase, "network");
        assert_eq!(health.error, "TLS connection failed");
        health.event("audio", "1200");
        health.event("audio", "invalid");
        assert_eq!(health.audio_ms, 1200);
    }

    #[test]
    fn android_tls_configuration_has_a_crypto_provider() {
        // Use the same provider/features selected by the Android target. The old
        // dependency only enabled root certificates and panicked at builder().
        let _ = rustls::crypto::ring::default_provider().install_default();
        let _ = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty()).with_no_client_auth();
    }
}

#[tauri::command]
async fn session_health(state: State<'_, AppState>) -> Result<SessionHealth, String> {
    state.health.lock().map(|health| health.clone()).map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Source {
    Device { id: String, #[serde(default)] record: bool, #[serde(default)] format: RecordingFormat },
    /// The microphone and the machine's own output at the same time — the meeting case.
    Mix { #[serde(rename = "micId")] mic_id: String, #[serde(rename = "sysId")] sys_id: String, #[serde(default)] record: bool, #[serde(default)] format: RecordingFormat },
    File { path: String },
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordingFormat {
    #[default]
    Wav,
    Mp3,
}

impl Source {
    fn recording_extension(&self) -> Option<&'static str> {
        match self {
            Self::Device { id, record: true, format }
                if id.starts_with("mic|") || (cfg!(any(target_os = "macos", windows)) && id.starts_with("sys|")) => Some(match format {
                RecordingFormat::Wav => "wav",
                RecordingFormat::Mp3 => "mp3",
            }),
            // A meeting is captured on two paths, and the system one only works where loopback does.
            Self::Mix { format, record: true, .. } if cfg!(any(target_os = "macos", windows)) => Some(match format {
                RecordingFormat::Wav => "wav",
                RecordingFormat::Mp3 => "mp3",
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod recording_source_tests {
    use super::*;

    #[test]
    fn old_device_requests_default_to_wav_and_mp3_can_be_selected() {
        let old: Source = serde_json::from_value(serde_json::json!({
            "kind": "device", "id": "mic|default", "record": true
        })).unwrap();
        let mp3: Source = serde_json::from_value(serde_json::json!({
            "kind": "device", "id": "mic|default", "record": true, "format": "mp3"
        })).unwrap();
        assert_eq!(old.recording_extension(), Some("wav"));
        assert_eq!(mp3.recording_extension(), Some("mp3"));
    }

    #[test]
    fn a_local_meeting_is_recognised_by_path_a_cloud_one_is_not() {
        let mix = Source::Mix { mic_id: "mic|A".into(), sys_id: "sys|B".into(), record: false, format: RecordingFormat::Wav };
        assert!(local_paths(&mix, ExecutionMode::Local), "two endpoints, local models: each side gets its own words");
        assert!(!local_paths(&mix, ExecutionMode::Remote), "a cloud protocol is fed one stream, whatever the capture looks like");
        // The same device on both paths - a USB conference speakerphone - is one microphone
        // hearing the room: two streams would write the same sentence twice.
        let shared = Source::Mix { mic_id: "mic|A".into(), sys_id: "sys|A".into(), record: false, format: RecordingFormat::Wav };
        assert!(!local_paths(&shared, ExecutionMode::Local), "one endpoint is one path, however it is picked twice");
        let one = Source::Device { id: "mic|A".into(), record: false, format: RecordingFormat::Wav };
        assert!(!local_paths(&one, ExecutionMode::Local), "a single source has nothing to separate");
    }

    #[test]
    fn a_mix_source_names_both_endpoints_and_records_when_asked() {
        let mix: Source = serde_json::from_value(serde_json::json!({
            "kind": "mix", "micId": "mic|A", "sysId": "sys|B", "record": true, "format": "mp3"
        }))
        .expect("the frontend sends both endpoints for a meeting");
        let Source::Mix { mic_id, sys_id, .. } = &mix else {
            panic!("a mix request must carry both ids");
        };
        assert_eq!(mic_id, "mic|A");
        assert_eq!(sys_id, "sys|B");
        assert_eq!(
            mix.recording_extension(),
            cfg!(any(target_os = "macos", windows)).then_some("mp3"),
            "a meeting recording is stereo, and only where loopback works"
        );
        let off: Source = serde_json::from_value(serde_json::json!({
            "kind": "mix", "micId": "mic|A", "sysId": "sys|B", "record": false
        }))
        .unwrap();
        assert_eq!(off.recording_extension(), None);
    }

    #[test]
    fn system_audio_can_be_recorded_only_when_enabled() {
        let system: Source = serde_json::from_value(serde_json::json!({
            "kind": "device", "id": "sys|default", "record": true, "format": "mp3"
        })).unwrap();
        let disabled: Source = serde_json::from_value(serde_json::json!({
            "kind": "device", "id": "sys|default", "record": false, "format": "mp3"
        })).unwrap();
        assert_eq!(system.recording_extension(), cfg!(any(target_os = "macos", windows)).then_some("mp3"));
        assert_eq!(disabled.recording_extension(), None);
    }
}

#[tauri::command]
fn list_devices() -> Vec<DeviceInfo> {
    crate::diagnostics::note("frontend: asked for the devices");
    audio::list_devices()
}

/// What the host platform can and cannot do, so the UI can say why a list is empty.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Platform {
    pub os: &'static str,
    pub arch: &'static str,
    pub loopback: bool,
    /// False on a Linux box with no Secret Service provider: the key then stays in
    /// settings.json, and the settings page says so.
    pub keyring: bool,
}

#[tauri::command]
fn platform() -> Platform {
    crate::diagnostics::note("frontend: asked for the platform");
    Platform {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        loopback: audio::loopback_supported(),
        keyring: secret::available(),
    }
}

#[tauri::command]
fn get_api_key(protocol: Protocol) -> String {
    secret::get(protocol).unwrap_or_default()
}

#[tauri::command]
fn set_api_key(protocol: Protocol, key: String) -> Result<(), String> {
    secret::set(protocol, &key)
}

#[tauri::command]
fn default_device(loopback: bool) -> Option<String> {
    audio::default_device_id(loopback)
}

#[tauri::command]
fn input_level(state: State<AppState>) -> audio::InputLevels {
    // The frontend polls this every 60 ms once it is up; one line says it got that far.
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| crate::diagnostics::note("frontend: the level timer is running"));
    // The side timeline is filled by the mixer and nothing else, so it says whether this
    // session runs two capture paths without the session having to announce it.
    if audio::side_timeline(&state.sides).is_empty() {
        audio::read_levels(&state.level)
    } else {
        audio::read_sides(&state.level, &state.level_mic, &state.level_sys)
    }
}

fn recordings_dir(app: AppHandle) -> Result<String, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("recordings");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

#[tauri::command]
fn open_recordings_dir(app: AppHandle) -> Result<(), String> {
    let dir = recordings_dir(app.clone())?;
    app.opener().open_path(dir, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
async fn probe_audio(state: State<'_, AppState>, id: String) -> Result<usize, String> {
    if state.running.lock().map_err(|e| e.to_string())?.as_ref().is_some_and(|s| !s.load(Ordering::Relaxed)) {
        return Err("stop the current session before testing the microphone".into());
    }
    audio::probe(id).await.map_err(|e| e.to_string())
}

/// Load and probe the local models while the user is still in the settings
/// sheet, so the backends report themselves before the start button can be
/// pressed. The settings sheet watches its own fields and calls this; the
/// result events land in the same diagnostics drawer that drives the
/// button's enable/disable state.
#[tauri::command]
#[cfg(any(target_os = "macos", windows))]
async fn load_local_models(app: AppHandle, state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return Err("Local inference is supported on Apple Silicon macOS and Windows only".into());
    #[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
    if settings.mode == ExecutionMode::Local {
        return Err("Local inference requires Apple Silicon on macOS".into());
    }
    let models = state.local_models.clone();
    let backend = crate::local::AsrBackend::from_settings(&settings);
    let asr_path = PathBuf::from(&settings.asr_model_path());
    let translation_path = (!settings.transcribe_only).then(|| PathBuf::from(&settings.translation_model_path));
    // A session holds the models lock for its whole run. Preloading behind one would wait for
    // the session to end, so the preload is refused instead.
    if let Some(message) = session_busy_error(&state) {
        return Err(message);
    }
    let notifier = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // The frontend swallows a failed preload, so the reason a local session
        // would not start has to be somewhere the user can read after the fact.
        crate::diagnostics::note("local models: waiting for the model cache");
        let mut cache = lock_models_wait(models.as_ref());
        crate::diagnostics::note("local models: loading");
        let result = cache.load_for(backend, &asr_path, translation_path.as_deref());
        match &result {
            Ok(_) => crate::diagnostics::note("local models: ready"),
            Err(error) => crate::diagnostics::note(&format!("local models: failed: {error}")),
        }
        if let Some(notice) = cache.cpu_fallback() {
            crate::diagnostics::note(&format!("local models: {notice}"));
        }
        if result.is_ok() {
            let (asr, translation) = cache.backend_report();
            for event in [
                asr.map(|status| backend_report_event("asr", status)),
                translation.map(|status| backend_report_event("translation", status)),
            ]
            .into_iter()
            .flatten()
            {
                let _ = app.emit(realtime::RAW_EVENT, event);
            }
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
    .map(|notice| {
        if let Some(notice) = notice {
            // The model still translates, just slower, so this is a warning and not an error.
            realtime::note(&notifier, "warn", &notice);
        }
    })
}

#[cfg(any(target_os = "macos", windows))]
fn backend_report_event(stage: &str, status: crate::local::BackendStatus) -> serde_json::Value {
    serde_json::json!({ "type": "local.backend", "stage": stage, "backend": status })
}

/// Shown read-only in Settings so it is obvious which host the app will dial.
#[tauri::command]
fn endpoint_url(settings: Settings) -> String {
    settings.ws_url()
}

/// Tell the frontend, once per second at most, that capture outran the model. Both live
/// capture paths need it: a dropped chunk is missing words either way.
fn watch_dropped(app: AppHandle, stop: Arc<AtomicBool>, dropped: Arc<AtomicU64>) {
    tauri::async_runtime::spawn(async move {
        let mut reported = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let total = dropped.load(Ordering::Relaxed);
            if total > reported {
                let delta = total - reported;
                let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                    "type": "audio.capture_dropped",
                    "chunks": delta,
                    "totalChunks": total,
                }));
                realtime::note(&app, "warn", format!("Audio input dropped {delta} chunks while processing fell behind"));
                reported = total;
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
    });
}

/// Whether a session recognises its two capture paths as separate streams.
///
/// Only a local pipeline can be fed twice without a second vendor bill, and only when the two
/// paths are genuinely different endpoints: a USB conference speakerphone is one microphone
/// hearing the room, so two streams would transcribe the same sentence twice.
fn local_paths(source: &Source, mode: ExecutionMode) -> bool {
    match source {
        Source::Mix { mic_id, sys_id, .. } => mode == ExecutionMode::Local && audio::endpoints_differ(mic_id, sys_id),
        _ => false,
    }
}

/// Takes a lock and tolerates a poisoned one.
///
/// A poisoned lock means some thread panicked while holding it; the data inside is still
/// valid, so reading it is better than turning one panic into "every later call panics".
/// Use this for every lock whose contents are plain data. Only reach for `lock().unwrap()`
/// in a test that is *creating* a poisoned lock.
pub(crate) fn held<T>(cell: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the user is told when the models lock is still held by the session that is shutting
/// down. The wait is bounded, so this is a sentence rather than a freeze.
const SESSION_BUSY: &str = "The previous translation session is still shutting down; please try again in a moment";

/// The models lock, waiting as long as it takes. A model load takes as long as it takes, and
/// it runs on a blocking thread, so waiting here does not freeze the window.
fn lock_models_wait<'a, T>(cell: &'a Mutex<T>) -> std::sync::MutexGuard<'a, T> {
    held(cell)
}

/// The models lock with a deadline. The only thing that holds it for a long time is a session
/// that is still shutting down, and that must not freeze the window.
fn lock_models<'a, T>(
    cell: &'a Mutex<T>,
    timeout: Duration,
) -> Result<std::sync::MutexGuard<'a, T>, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match cell.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(SESSION_BUSY.to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// Whether a session is still running. A start that finds one is refused instead of waiting
/// for the models lock the session is holding.
fn session_busy_error(state: &AppState) -> Option<String> {
    if state.session_active.load(Ordering::SeqCst) {
        Some(SESSION_BUSY.to_string())
    } else {
        None
    }
}

/// Clears the "a session is running" flag when it goes out of scope. A session thread that
/// panics would otherwise leave the flag up forever and every later start would be refused.
#[cfg(any(target_os = "macos", windows))]
struct SessionFlag(Arc<AtomicBool>);

#[cfg(any(target_os = "macos", windows))]
impl Drop for SessionFlag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// A dead microphone ends the session: there is nothing left to transcribe. A dead system path
/// only means the other side of the call went quiet, so the session keeps going with a warning.
fn capture_error_note(side: Option<audio::mix::Side>) -> &'static str {
    match side {
        Some(audio::mix::Side::Near) => "error",
        _ => "warn",
    }
}

#[cfg(test)]
mod capture_error_tests {
    use super::capture_error_note;

    /// A dead microphone ends the session: there is nothing left to transcribe. A dead system
    /// path only means the other side of the call went quiet, so the session keeps going.
    #[test]
    fn a_dead_microphone_is_an_error_and_a_dead_system_path_is_a_warning() {
        assert_eq!(capture_error_note(Some(crate::audio::mix::Side::Near)), "error");
        assert_eq!(capture_error_note(Some(crate::audio::mix::Side::Far)), "warn");
        assert_eq!(capture_error_note(None), "warn");
    }
}

#[cfg(test)]
mod state_lock_tests {
    use super::{
        held, join_bounded, lock_models, lock_models_wait, session_busy_error, should_clear_models, AppState,
        SESSION_BUSY,
    };
    use std::sync::{Arc, Mutex};

    /// The crash shape this exists for: a thread panics holding the lock, the lock is poisoned,
    /// and the next command must still be able to clean up.
    #[test]
    fn a_lock_left_by_a_panicking_thread_can_still_be_replaced() {
        let cell = Mutex::new("first session".to_string());
        let panicked = std::panic::catch_unwind(|| {
            let mut guard = cell.lock().unwrap();
            guard.push_str(" and then the thread died");
            panic!("the session thread is gone");
        });
        assert!(panicked.is_err(), "the test needs a real panic to poison the lock");
        assert!(cell.is_poisoned(), "and the lock really is poisoned");
        assert_eq!(*held(&cell), "first session and then the thread died");
        *held(&cell) = "next session".to_string();
        assert_eq!(*cell.lock().unwrap_or_else(|e| e.into_inner()), "next session");
    }

    /// A poisoned lock still holds valid data, so reading it must not turn one panic into
    /// "every later call panics".
    #[test]
    fn a_lock_left_by_a_panicking_thread_can_still_be_read() {
        let cell = Arc::new(Mutex::new(0i32));
        let worker = cell.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let handle = std::thread::spawn(move || {
                let mut value = worker.lock().unwrap();
                *value = 42;
                panic!("the thread died holding the lock");
            });
            let _ = handle.join();
        }));
        assert!(panicked.is_ok(), "the panic happens in the other thread");
        assert!(cell.is_poisoned(), "and the lock really is poisoned");
        assert_eq!(*held(&cell), 42, "the value written before the panic is still there");
    }

    /// The models lock is held for the whole session, so a start that finds it busy has to say
    /// so instead of waiting forever.
    #[test]
    fn lock_models_times_out_instead_of_blocking_forever() {
        let cell = Arc::new(Mutex::new(0i32));
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let worker_cell = cell.clone();
        let worker_ready = ready.clone();
        let worker = std::thread::spawn(move || {
            let _guard = worker_cell.lock().unwrap();
            worker_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = release_rx.recv();
        });
        while !ready.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let started = std::time::Instant::now();
        let result = lock_models(&cell, std::time::Duration::from_millis(100));
        let waited = started.elapsed();
        drop(release_tx);
        worker.join().unwrap();
        assert!(result.is_err(), "the other thread holds the lock");
        assert!(waited < std::time::Duration::from_secs(2), "the wait was bounded");
    }

    /// A poisoned models lock must not turn every later start into a panic.
    #[test]
    fn lock_models_takes_over_a_poisoned_lock() {
        let cell = Arc::new(Mutex::new(0i32));
        let worker = cell.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let handle = std::thread::spawn(move || {
                let _guard = worker.lock().unwrap();
                panic!("the session thread died holding the lock");
            });
            let _ = handle.join();
        }));
        assert!(panicked.is_ok(), "the panic happens in the other thread");
        assert!(cell.is_poisoned(), "and the lock really is poisoned");
        let guard = lock_models(&cell, std::time::Duration::from_millis(100))
            .expect("a poisoned lock must be taken over, not panic");
        drop(guard);
    }

    /// Loading a model is allowed to take as long as it takes, even on a poisoned lock.
    #[test]
    fn lock_models_wait_gets_the_lock_even_when_it_is_poisoned() {
        let cell = Arc::new(Mutex::new(0i32));
        let worker = cell.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let handle = std::thread::spawn(move || {
                let _guard = worker.lock().unwrap();
                panic!("the session thread died holding the lock");
            });
            let _ = handle.join();
        }));
        assert!(panicked.is_ok(), "the panic happens in the other thread");
        assert!(cell.is_poisoned(), "and the lock really is poisoned");
        drop(lock_models_wait(&cell));
    }

    /// The second start has to be told that the previous session is still shutting down.
    #[test]
    fn a_second_start_is_refused_while_a_session_is_still_running() {
        let state = AppState::default();
        assert!(session_busy_error(&state).is_none(), "nothing is running yet");
        state.session_active.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(session_busy_error(&state), Some(SESSION_BUSY.to_string()));
    }

    /// A device that never comes back must not freeze the window, and killing the thread would
    /// kill the decode it is in the middle of.
    #[test]
    fn join_bounded_gives_up_instead_of_blocking() {
        let handle = std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_secs(30)));
        let started = std::time::Instant::now();
        let joined = join_bounded(handle);
        let waited = started.elapsed();
        assert!(!joined, "the thread is still running");
        assert!(waited < std::time::Duration::from_secs(4), "the wait was bounded");
    }

    /// A thread that is already done is joined straight away.
    #[test]
    fn join_bounded_returns_true_when_the_thread_is_already_done() {
        let handle = std::thread::spawn(|| {});
        assert!(join_bounded(handle), "the thread had already finished");
    }

    /// The models must not be dropped while a session is still using them.
    #[test]
    fn the_models_are_not_cleared_while_a_session_is_still_running() {
        let state = AppState::default();
        assert!(should_clear_models(&state), "nothing is running yet");
        state.session_active.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!should_clear_models(&state), "the session still holds the models");
    }
}

#[tauri::command]
async fn start_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    mut settings: Settings,
    source: Source,
    target_language_name: String,
) -> Result<(), String> {
    halt(&app, &state);
    // The previous session may still be holding the models lock. It is asked to stop above,
    // but a session that is still winding down is a reason to say so, not to wait forever.
    if let Some(message) = session_busy_error(&state) {
        return Err(message);
    }
    *held(&state.health) = SessionHealth::default();
    // A new session, a new set of labelled windows: ids from the previous one must not
    // still resolve, or a stale click would name the wrong stretch of audio.
    *held(&state.speaker_segments) = speakers::segments::SegmentTable::default();
    // The names and the cloud labels belong to the session that made them: left over, a new
    // session's lines would be relabelled by the last one.
    held(&state.speaker_names).clear();
    held(&state.cloud_labels).clear();
    // Same for the side timeline: a line from the last session must not decide which side a
    // window of this one is attributed to.
    *audio::side_timeline(&state.sides) = audio::mix::Sides::default();
    realtime::note(&app, "status", "connecting");
    realtime::note(&app, "phase", "capture");

    #[cfg(target_os = "linux")]
    if settings.mode == ExecutionMode::Local {
        return Err("Local inference is supported on Apple Silicon macOS and Windows only".into());
    }

    #[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
    if settings.mode == ExecutionMode::Local {
        return Err("Local inference requires Apple Silicon on macOS".into());
    }

    #[cfg(any(target_os = "macos", windows))]
    if settings.mode == ExecutionMode::Local {
        let models = state.local_models.clone();
        let backend = crate::local::AsrBackend::from_settings(&settings);
        let asr_path = PathBuf::from(&settings.asr_model_path());
        let translation_path = (!settings.transcribe_only).then(|| PathBuf::from(&settings.translation_model_path));
        // The settings sheet may already have loaded and probed these models;
        // loading is a no-op then and the wait starts here only if the paths
        // changed. Either way the backends are out of "detecting" by the time
        // this returns, so the session's first window is not queued behind a
        // backend that is still settling on the GPU.
        let notice = tauri::async_runtime::spawn_blocking(move || {
            lock_models_wait(models.as_ref()).load_for(backend, &asr_path, translation_path.as_deref())
        })
        .await
        .map_err(|e| e.to_string())??;
        if let Some(notice) = notice {
            // The model still translates, just slower, so this is a warning and not an error.
            realtime::note(&app, "warn", &notice);
        }
    }

    // The credential store wins over whatever the webview sent, so on a machine that has
    // one the key never has to travel through the frontend at all.
    if settings.mode == ExecutionMode::Remote {
        if let Some(key) = secret::get(settings.protocol) {
            *settings.key_mut() = key;
        }
    }

    // Before capture: on macOS the process has to be a Core Audio client already for the
    // capture to be able to exclude it.
    let player = if settings.mode == ExecutionMode::Remote && settings.speak {
        Some(player::Player::start(&settings.output).map_err(|e| e.to_string())?)
    } else {
        None
    };

    let stop = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicU64::new(0));
    // Live local capture needs headroom for GPU stalls; file decoding blocks when its
    // smaller queue fills instead of reading far ahead of ASR.
    let queue_chunks = if settings.mode == ExecutionMode::Local {
        if matches!(&source, Source::File { .. }) { 32 } else { 256 }
    } else { 64 };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<audio::PathFrame>(queue_chunks);
    // Decided before the match takes the source apart: two endpoints with local models means
    // each side gets its own words. Anything else is one stream, and the mix arm says why.
    let dual = local_paths(&source, settings.mode);

    #[cfg(any(target_os = "macos", windows))]
    let live_capture = matches!(&source, Source::Device { .. } | Source::Mix { .. });
    let recording_extension = source.recording_extension();
    match source {
        Source::Device { id, .. } => {
            let recording_path = if let Some(extension) = recording_extension {
                let dir = PathBuf::from(recordings_dir(app.clone())?);
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?.as_nanos();
                let prefix = if id.starts_with("sys|") { "system" } else { "microphone" };
                Some(dir.join(format!("{prefix}-{stamp}.{extension}")))
            } else { None };
            let recording_name = recording_path.as_ref().and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned());
            let app_recording = app.clone();
            let app_error = app.clone();
            let on_error: audio::CaptureErrorHandler = std::sync::Arc::new(move |(side, message): audio::CaptureError| {
                realtime::note(&app_error, capture_error_note(side), message);
            });
            // Only needed when we make sound ourselves; otherwise the plain loopback path.
            let capture = audio::start(&id, settings.sample_rate(), tx, state.level.clone(), dropped.clone(), stop.clone(), settings.speak, recording_path, on_error,
                move |result| {
                    let event = match result {
                        Ok(path) => serde_json::json!({ "status": "saved", "file": path.file_name().unwrap_or_default().to_string_lossy() }),
                        Err(error) => {
                            realtime::note(&app_recording, "warn", format!("Audio recording was not saved: {error}"));
                            serde_json::json!({ "status": "error", "message": error.to_string() })
                        }
                    };
                    let _ = app_recording.emit("audio://recording", event);
                })
                .map_err(|e| e.to_string())?;
            if let Some(capture) = capture {
                *held(&state.capture) = Some((stop.clone(), capture));
            }
            if let Some(file) = recording_name {
                let _ = app.emit("audio://recording", serde_json::json!({ "status": "recording", "file": file }));
            }
            watch_dropped(app.clone(), stop.clone(), dropped.clone());
        }
        Source::Mix { mic_id, sys_id, .. } => {
            // The pair is recorded as two channels, the only way to see afterwards whether the
            // balance and the gate did what they are supposed to.
            let recording_path = if let Some(extension) = recording_extension {
                let dir = PathBuf::from(recordings_dir(app.clone())?);
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?.as_nanos();
                Some(dir.join(format!("mix-{stamp}.{extension}")))
            } else { None };
            let recording_name = recording_path.as_ref().and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned());
            let app_recording = app.clone();
            let same_endpoint = !audio::endpoints_differ(&mic_id, &sys_id);
            let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                "type": "local.paths",
                "mode": if dual { "dual" } else { "mixed" },
                "reason": if dual { None } else if same_endpoint { Some("same-endpoint") } else { None },
            }));
            let sinks = if dual { audio::Sinks { mixed: None, paths: Some(tx) } } else { audio::Sinks { mixed: Some(tx), paths: None } };
            let app_error = app.clone();
            let on_error: audio::CaptureErrorHandler = std::sync::Arc::new(move |(side, message): audio::CaptureError| {
                realtime::note(&app_error, capture_error_note(side), message);
            });
            let capture = audio::start_mix(&mic_id, &sys_id, settings.sample_rate(), sinks, state.level.clone(), state.level_mic.clone(), state.level_sys.clone(), dropped.clone(), stop.clone(), settings.speak, state.sides.clone(), recording_path, on_error,
                move |result| {
                    let event = match result {
                        Ok(path) => serde_json::json!({ "status": "saved", "file": path.file_name().unwrap_or_default().to_string_lossy() }),
                        Err(error) => {
                            realtime::note(&app_recording, "warn", format!("Audio recording was not saved: {error}"));
                            serde_json::json!({ "status": "error", "message": error.to_string() })
                        }
                    };
                    let _ = app_recording.emit("audio://recording", event);
                })
                .map_err(|e| e.to_string())?;
            if let Some(capture) = capture {
                *held(&state.capture) = Some((stop.clone(), capture));
            }
            if let Some(file) = recording_name {
                let _ = app.emit("audio://recording", serde_json::json!({ "status": "recording", "file": file }));
            }
            watch_dropped(app.clone(), stop.clone(), dropped.clone());
        }
        Source::File { path } => {
            let path = PathBuf::from(path);
            if !path.is_file() {
                return Err(format!("file not found: {}", path.display()));
            }
            let (app2, stop2, rate) = (app.clone(), stop.clone(), settings.sample_rate());
            tauri::async_runtime::spawn_blocking(move || {
                let result = decode::stream_file(&path, rate, tx, stop2, |sent, total| {
                    let text = match total {
                        Some(t) => format!("{sent:.1}/{t:.1}"),
                        None => format!("{sent:.1}/?"),
                    };
                    realtime::note(&app2, "progress", text);
                });
                match result {
                    Ok(()) => realtime::note(&app2, "progress", "done"),
                    Err(e) => realtime::note(&app2, "error", e.to_string()),
                }
                // `tx` drops here, which is the end of input: the session finishes and
                // waits for the last sentence on its own.
            });
        }
    }

    *held(&state.running) = Some(stop.clone());
    #[cfg(any(target_os = "macos", windows))]
    if settings.mode == ExecutionMode::Local {
        let models = state.local_models.clone();
        let session_active = state.session_active.clone();
        let app2 = app.clone();
        let stop2 = stop.clone();
        tauri::async_runtime::spawn_blocking(move || {
            // The flag goes up before the lock is taken and comes down after it is released:
            // declared first, so it is dropped last. A session that cannot get the lock
            // within five seconds is not going to get it: say so and end instead of hanging.
            let _flag = SessionFlag(session_active.clone());
            session_active.store(true, Ordering::SeqCst);
            let models_guard = match lock_models(models.as_ref(), Duration::from_secs(5)) {
                Ok(guard) => guard,
                Err(message) => {
                    realtime::note(&app, "error", message);
                    realtime::emit(
                        &app,
                        realtime::Event {
                            kind: "status",
                            text: "closed".into(),
                            done: true,
                            ..Default::default()
                        },
                    );
                    finish_session(&app2, &stop2);
                    return;
                }
            };
            let result = {
                let mut models = models_guard;
                match models.models_mut() {
                    Ok(models) => local::LocalSession::run(
                        &app,
                        &settings,
                        &target_language_name,
                        live_capture,
                        dual,
                        rx,
                        &stop,
                        models,
                    ),
                    Err(error) => Err(error),
                }
            };
            if let Err(error) = result {
                realtime::note(&app, "error", error);
            }
            realtime::emit(
                &app,
                realtime::Event {
                    kind: "status",
                    text: "closed".into(),
                    done: true,
                    ..Default::default()
                },
            );
            finish_session(&app2, &stop2);
        });
    } else {
        // Remote: the capture is ready now. Hand the socket over; the session owns it until
        // its end, and `finish_session` clears the stop flag on completion.
        let app2 = app.clone();
        let stop2 = stop.clone();
        // Speaker labels are made here, from a copy of the same audio, because the server
        // only ever sends words back — never a voice. The copy is only worth taking when the
        // endpoint times its sentences by the audio we sent (see `span_is_audio_clock`).
        let listener = realtime::span_is_audio_clock(settings.protocol)
            .then(|| speakers::cloud::start(&app, &settings, stop.clone()))
            .flatten();
        let audio = match listener {
            None => rx,
            Some(spk_tx) => {
                let (onward_tx, onward_rx) = tokio::sync::mpsc::channel::<audio::PathFrame>(64);
                let rate = settings.sample_rate();
                let watching = stop.clone();
                tauri::async_runtime::spawn(async move {
                    let mut sent: u64 = 0;
                    while let Some(chunk) = rx.recv().await {
                        let start_ms = sent * 1_000 / rate as u64;
                        sent += chunk.samples.len() as u64;
                        // Never hold up the microphone for the sake of a label: a full queue
                        // means the local listener is behind, so this window is skipped.
                        let _ = spk_tx.try_send(speakers::cloud::SpkChunk {
                            start_ms,
                            samples: chunk.samples.clone(),
                        });
                        if onward_tx.send(chunk).await.is_err() || watching.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                    }
                });
                onward_rx
            }
        };
        *held(&state.task) = Some(tauri::async_runtime::spawn(async move {
            realtime::run(app, settings, audio, stop, player).await;
            finish_session(&app2, &stop2);
        }));
    }
    Ok(())
}

/// Writes a transcript export. The path comes from the user's own save dialog, so there is
/// no scope to police here beyond what the OS already enforces.
#[tauri::command]
fn write_text(path: String, contents: String) -> Result<(), String> {
    std::fs::write(path, contents).map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_stream(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    request_stop(&app, &state);
    // Cancellation before readiness needs no server drain and no final transcript.
    // Abort the socket task as well as signalling it, then make the result queryable.
    let status = held(&state.health).status.clone();
    if status == "connecting" {
        if let Some(task) = held(&state.task).take() { task.abort(); }
        realtime::note(&app, "status", "closed");
    } else if status == "connected" {
        realtime::note(&app, "status", "stopping");
    }
    Ok(())
}

fn request_stop(app: &AppHandle, state: &State<AppState>) {
    if let Some(stop) = held(&state.running).as_ref() {
        stop.store(true, Ordering::Relaxed);
        if !join_capture(state, &stop) {
            abandoned_capture(app);
        }
    }
    state.level.reset();
    state.level_mic.reset();
    state.level_sys.reset();
}

fn join_capture(state: &AppState, stop: &Arc<AtomicBool>) -> bool {
    let capture = {
        let mut capture = held(&state.capture);
        if capture.as_ref().is_some_and(|(current, _)| Arc::ptr_eq(current, stop)) {
            capture.take()
        } else { None }
    };
    match capture {
        Some((_, handle)) => join_bounded(handle),
        None => true,
    }
}

/// How long the window waits for a capture thread before letting it go. A device that never
/// comes back must not freeze the window, and killing the thread would kill the decode it is
/// in the middle of.
const CAPTURE_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Waits for a thread to finish, but not forever. Returns false when it was left running.
fn join_bounded(handle: std::thread::JoinHandle<()>) -> bool {
    let deadline = std::time::Instant::now() + CAPTURE_JOIN_TIMEOUT;
    while !handle.is_finished() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = handle.join();
    true
}

/// Whether the models can be dropped. A session that is still running is using them, and
/// dropping a model under a native decode is one of the ways ggml aborts. Windows asks before
/// its shutdown teardown; macOS clears unconditionally (see `configure_metal_backend`).
#[cfg(any(windows, test))]
fn should_clear_models(state: &AppState) -> bool {
    !state.session_active.load(Ordering::SeqCst)
}

/// The capture thread was still running when we stopped waiting for it. That thread is what
/// finishes a recording - it joins the writer and renames the file - so the file the user was
/// told is saved is still a `.partial` here. The window is closing; the note is for the log the
/// user is asked to send when a recording goes missing.
fn abandoned_capture(app: &AppHandle) {
    let place = recordings_dir(app.clone()).unwrap_or_else(|_| "the app's data directory".to_string());
    crate::diagnostics::note(&format!(
        "capture.join timed out after {}s; a recording in {place} may still be a .partial file",
        CAPTURE_JOIN_TIMEOUT.as_secs()
    ));
}

pub(crate) fn request_exit(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.exiting.store(true, Ordering::SeqCst);
    let stop = held(&state.running).clone();
    if let Some(stop) = stop {
        stop.store(true, Ordering::Relaxed);
        if !join_capture(&state, &stop) {
            abandoned_capture(app);
        }
        state.level.reset();
        state.level_mic.reset();
        state.level_sys.reset();
    } else {
        finish_shutdown(app, &state);
    }
}

fn finish_session(app: &AppHandle, stop: &Arc<AtomicBool>) {
    let state = app.state::<AppState>();
    stop.store(true, Ordering::Relaxed);
    if !join_capture(&state, stop) {
        abandoned_capture(app);
    }
    {
        let mut running = held(&state.running);
        if running.as_ref().is_some_and(|current| Arc::ptr_eq(current, stop)) {
            running.take();
        }
        if running.is_some() || !state.exiting.load(Ordering::SeqCst) {
            return;
        }
    }
    finish_shutdown(app, &state);
}

fn finish_shutdown(app: &AppHandle, state: &AppState) {
    if let Some((stop, handle)) = held(&state.capture).take() {
        stop.store(true, Ordering::Relaxed);
        if !join_bounded(handle) {
            abandoned_capture(app);
        }
    }
    #[cfg(windows)]
    if should_clear_models(state) {
        held(&state.local_models).clear();
    }
    #[cfg(target_os = "macos")]
    {
        // macOS keeps the explicit teardown: ggml's Metal finalizer is guarded by
        // GGML_METAL_NO_RESIDENCY (see configure_metal_backend), and the pinned test
        // metal_process_exit_with_live_translation_model_does_not_abort covers this path.
        // Do not change macOS behaviour here.
        held(&state.local_models).clear();
    }
    app.exit(0);
}

#[cfg(target_os = "macos")]
fn configure_metal_backend() {
    // ggml's Metal device finalizer aborts if a residency set survives native app exit.
    // This must be set before either local model initializes its Metal backend.
    std::env::set_var("GGML_METAL_NO_RESIDENCY", "1");
}

fn halt(app: &AppHandle, state: &State<AppState>) {
    request_stop(app, state);
    held(&state.running).take();
    if let Some(task) = held(&state.task).take() { task.abort(); }
}

/* ---------- speaker diarization commands ---------- */

/// Run offline speaker diarization over a full waveform. The caller must
/// have resampled the audio to 16 kHz beforehand. Returns segments sorted
/// by start time; `speaker` is a 0-based cluster index.
#[tauri::command]
#[cfg(any(target_os = "macos", windows))]
fn diarize_offline(
    app: AppHandle,
    samples: Vec<f32>,
) -> Result<Vec<local::OfflineSpeakerSegment>, String> {
    let model_dir = app
        .path()
        .resolve("resources/speaker", tauri::path::BaseDirectory::Resource)
        .map_err(|e| e.to_string())?;
    local::offline_diarize(&model_dir, &samples)
}

/* ---------- phone shell ---------- */
// The permission/status/device-name/picker surface lives in the Kotlin bridge
// (src-tauri/android/MainActivity.kt, window.ReaLingoAndroid), not here: Tauri's
// AppHandle has no stable Activity accessor for the JNI round, and the bridge is how
// LittleLobby ships the same features. src/mobile/perms.ts calls the bridge directly.

/// The exe delay-loads cublas64_13.dll so it can start on machines without the
/// CUDA Toolkit and explain what is missing. A plain LoadLibrary also resolves
/// its dependency on cublasLt64_13.dll, so either missing DLL takes this path.
#[cfg(all(target_os = "windows", target_env = "msvc", feature = "cuda"))]
fn ensure_cuda_runtime() {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    unsafe {
        if LoadLibraryW(w!("cublas64_13.dll")).is_ok() {
            return;
        }
        MessageBoxW(
            None,
            w!("找不到 CUDA 執行庫 cublas64_13.dll。\n\nReaLingo 的 CUDA 模式需要 NVIDIA CUDA Toolkit 13。\n請至 https://developer.nvidia.com/cuda-downloads 安裝後重新啟動。\n\n CUDA runtime library not found. Install CUDA Toolkit 13."),
            w!("ReaLingo - 缺少 CUDA 執行庫"),
            MB_ICONERROR | MB_OK,
        );
    }
    std::process::exit(1);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(all(target_os = "windows", target_env = "msvc", feature = "cuda"))]
    ensure_cuda_runtime();

    #[cfg(target_os = "macos")]
    configure_metal_backend();
    #[cfg(target_os = "android")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // WebKitGTK's DMA-BUF renderer produces nothing on software GL (VMs) and on some
    // proprietary drivers: the window is created and focused but never painted, which with
    // `transparent: true` looks like the app failed to start. Losing the DMA-BUF path costs
    // a buffer copy; losing the whole UI costs the app. Respect an explicit override.
    // This workaround is specific to desktop Linux's WebKitGTK renderer.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .manage(AppState::default())
        .setup(|app| {
            // The overlay is declared in tauri.conf.json but starts hidden; the main window
            // shows it on demand. Z-order belongs to the window manager, so the call is
            // desktop-only (tauri gates it with cfg(desktop)); the mobile overlay (phase 2)
            // would use a system overlay window instead.
            #[cfg(desktop)]
            if let Some(w) = app.get_webview_window("subtitle") {
                let _ = w.set_always_on_top(true);
            }
            // tauri.android.conf.json declares only main. Closing an extra mobile window
            // here is too late: the platform has already created its Activity/WebView.
            // A released app has no console - on Windows a GUI process has none at all - so a
            // panic in a session thread currently leaves nothing behind but a vanished window.
            // Keep the one line that names the bug where the user can hand it over.
            if let Ok(dir) = app.path().app_data_dir() {
                // The native libraries abort without a Rust panic, and their message goes to
                // stderr. Point stderr at the log before anything can print to it.
                diagnostics::install(dir.clone());
                paniclog::install(dir);
            }
            tray::init(app.handle())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window must end the app. The subtitle overlay is a second
            // window with skipTaskbar set, so without this the process lingers with no way
            // to reach it: the app looks closed but the overlay is still on screen.
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    request_exit(&window.app_handle());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            platform,
            get_api_key,
            set_api_key,
            default_device,
            input_level,
            open_recordings_dir,
            session_health,
            probe_audio,
            #[cfg(any(target_os = "macos", windows))]
            load_local_models,
            endpoint_url,
            start_stream,
            stop_stream,
            write_text,
            history::history_open,
            history::history_append,
            history::history_list,
            history::history_read,
            history::history_delete,
            history::history_clear,
            history::history_open_dir,
            history::history_dir,
            tray::sync_tray,
            player::output_devices,
            // Speaker library. Only turning audio into a voiceprint needs the embedding
            // engine; listing, renaming, deleting, cropping and previewing run anywhere.
            speakers::commands::list_speakers,
            speakers::commands::rename_speaker,
            speakers::commands::delete_speaker,
            speakers::commands::delete_sample,
            speakers::commands::speaker_segment_info,
            speakers::commands::audio_info,
            speakers::commands::list_recordings,
            speakers::commands::play_snippet,
            speakers::commands::preview_source,
            speakers::commands::stop_snippet,
            // Naming a speaker from a live segment needs the embedding engine, so it is
            // desktop-only like the session that produced the segment.
            #[cfg(any(target_os = "macos", windows))]
            speakers::commands::assign_speaker,
            history::history_set_recording,
            history::history_set_paths,
            history::history_set_speaker_names,
            #[cfg(any(target_os = "macos", windows))]
            speakers::commands::save_speaker_sample,
            #[cfg(any(target_os = "macos", windows))]
            diarize_offline,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let state = app.state::<AppState>();
            if !state.exiting.load(Ordering::SeqCst) {
                api.prevent_exit();
                request_exit(app);
            }
        }
    });
}
