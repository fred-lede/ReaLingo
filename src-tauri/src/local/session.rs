use super::{asr::SubtitleSegment, glossary::GlossaryMatcher, AsrEngine, LocalModels, LocalTranslator, speaker::SpeakerEngine};
use crate::speakers::roster::Roster;
use crate::audio::mix::{Side, Sides};
use crate::audio::PathFrame;
use crate::speakers::segments::SegmentTable;
use super::backend_status::BackendStatus;
use crate::{
    config::{Settings, TranslationPace},
    realtime::{self, Event, Span},
};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver as GroupReceiver, RecvTimeoutError, Sender};
use llama_cpp_2::context::LlamaContext;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tauri::{path::BaseDirectory, AppHandle, Emitter, Manager};
use whisper_rs::{WhisperVadContext, WhisperVadContextParams, WhisperVadParams};
use tokio::sync::mpsc::Receiver;

const RATE: usize = 16_000;
const HOP: usize = RATE * 2;
// SenseVoice re-decodes the whole open window every hop, so a long window is
// wasted re-inference; 10 s is enough for a sentence and keeps the overlap
// small enough that the commit cursor advances each hop instead of stalling.
const MAX_PENDING: usize = RATE * 10;
const PREROLL: usize = RATE / 2;
// SenseVoice decides commit on its own text (a clause ending), so the VAD
// only needs to close the window at a natural pause. 60 cs made the window
// stay open across ordinary mid-sentence breaths, which is what let it grow
// to the 16 s cap before anything committed.
const VAD_END_SILENCE_CS: f32 = 100.0;
// Suppress only a long, nearly silent tail after capture stops (about -50 dBFS).
const QUIET_FLUSH_RMS_PCM: f64 = 104.0;
const AUDIBLE_BLOCK_RMS_PCM: f64 = 184.0;
const CATCH_UP_START_CHUNKS: usize = 20;
const CATCH_UP_END_CHUNKS: usize = 5;
// Whisper can move a segment's start backward between overlapping windows.
const TIMESTAMP_JITTER_MS: i64 = 1_000;
const FAST_TRANSLATION_WAIT: Duration = Duration::from_secs(2);
const COMPLETE_TRANSLATION_WAIT: Duration = Duration::from_secs(4);
const MAX_GROUP_PARTS: usize = 3;

/// The language code the ASR engine is forced to hear. The script split only exists on
/// the target side: Whisper and SenseVoice know one Chinese, so a Traditional source
/// (selectable by the swap button) is fed as the single Chinese they accept.
fn asr_language(source_lang: &str) -> Option<&str> {
    match source_lang {
        "auto" => None,
        "zh-TW" => Some("zh"),
        other => Some(other),
    }
}

/// Whether the translation output is Chinese. The Chinese-output guards (fallback retry,
/// context-leak check) must fire for both script variants, since Traditional output is
/// the same CJK range the checks already scan.
fn target_is_chinese(target_lang: &str) -> bool {
    matches!(target_lang, "zh" | "zh-TW")
}

fn backend_event(stage: &str, backend: BackendStatus) -> serde_json::Value {
    serde_json::json!({ "type": "local.backend", "stage": stage, "backend": backend })
}

fn initial_backend_events(asr: BackendStatus, translation: Option<BackendStatus>) -> Vec<serde_json::Value> {
    [("asr", Some(asr)), ("translation", translation)]
        .into_iter()
        .filter_map(|(stage, status)| status.filter(|status| *status != BackendStatus::Detecting).map(|status| backend_event(stage, status)))
        .collect()
}

fn report_asr_backend(app: &AppHandle, asr: &dyn AsrEngine, last_reported: &mut BackendStatus) {
    let current = asr.backend_status();
    if current != BackendStatus::Detecting && current != *last_reported {
        let _ = app.emit(realtime::RAW_EVENT, backend_event("asr", current));
        *last_reported = current;
    }
}

fn hop_for_queue(queue_chunks: usize, live_capture: bool, catching_up: &mut bool) -> usize {
    if !live_capture {
        return HOP;
    }
    if *catching_up {
        if queue_chunks <= CATCH_UP_END_CHUNKS {
            *catching_up = false;
        }
    } else if queue_chunks >= CATCH_UP_START_CHUNKS {
        *catching_up = true;
    }
    if *catching_up { HOP * 2 } else { HOP }
}

fn collapse_repeated_asr_segments(segments: Vec<SubtitleSegment>) -> Vec<SubtitleSegment> {
    // Whisper can turn one window into several copies of the same long phrase.
    let normalized = |text: &str| -> Vec<char> {
        let text = text.trim();
        let text = if text.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("and ")) {
            &text[4..]
        } else {
            text
        };
        text.chars()
            .filter(|character| character.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let mut kept = Vec::with_capacity(segments.len());
    let mut start = 0;
    while start < segments.len() {
        let first = normalized(&segments[start].text);
        let mut end = start + 1;
        while first.len() >= 12
            && end < segments.len()
            && normalized(&segments[end].text) == first
        {
            end += 1;
        }
        let keep_end = if end - start >= 4 { start + 1 } else { end };
        kept.extend_from_slice(&segments[start..keep_end]);
        start = end;
    }
    kept
}

fn committable(segment: &SubtitleSegment, committed_until_ms: i64, stable_before_ms: i64) -> bool {
    segment.end_ms > committed_until_ms
        && segment.end_ms <= stable_before_ms
        && segment.start_ms >= committed_until_ms.saturating_sub(TIMESTAMP_JITTER_MS)
}

fn letters(text: &str) -> Vec<(char, usize)> {
    text.char_indices()
        .filter_map(|(index, character)| {
            character.is_alphanumeric().then(|| {
                (character.to_lowercase().next().unwrap_or(character), index + character.len_utf8())
            })
        })
        .collect()
}

fn trim_repeated_prefix(previous: &str, current: &str) -> String {
    let old = letters(previous);
    let new = letters(current);
    let minimum = if new
        .first()
        .is_some_and(|(character, _)| character.is_ascii_alphanumeric())
    {
        1
    } else {
        4
    };
    for count in (minimum..=old.len().min(new.len())).rev() {
        if old[old.len() - count..].iter().zip(&new[..count]).all(|(a, b)| a.0 == b.0) {
            let remaining = &current[new[count - 1].1..];
            if new[count - 1].0.is_ascii_alphabetic()
                && remaining.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            return remaining.trim_start_matches(|c: char| !c.is_alphanumeric()).to_owned();
        }
    }
    current.to_owned()
}

pub struct TranscriptionWindow {
    pub samples: Vec<f32>,
    pub offset_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
enum VadDecision {
    Silence,
    Speaking,
    SpeechEnded,
}

struct SileroVad {
    context: WhisperVadContext,
    params: WhisperVadParams,
}

impl SileroVad {
    fn load(path: &std::path::Path) -> Result<Self, String> {
        let mut context_params = WhisperVadContextParams::new();
        context_params.set_n_threads(1);
        let context = WhisperVadContext::new(&path.to_string_lossy(), context_params)
            .map_err(|error| format!("Silero VAD model could not be loaded: {error}"))?;
        let mut params = WhisperVadParams::new();
        params.set_threshold(0.4);
        params.set_min_speech_duration(100);
        params.set_min_silence_duration(400);
        Ok(Self { context, params })
    }

    fn classify(&mut self, samples: &[f32]) -> Result<VadDecision, String> {
        let segments = self.context.segments_from_samples(self.params, samples)
            .map_err(|error| format!("Silero VAD failed: {error}"))?;
        let Some(last) = segments.last() else {
            return Ok(VadDecision::Silence);
        };
        let window_cs = samples.len() as f32 * 100.0 / RATE as f32;
        if window_cs - last.end >= VAD_END_SILENCE_CS {
            Ok(VadDecision::SpeechEnded)
        } else {
            Ok(VadDecision::Speaking)
        }
    }
}

fn vad_decision(vad: &mut Option<SileroVad>, app: &AppHandle, samples: &[f32]) -> VadDecision {
    let Some(detector) = vad.as_mut() else { return VadDecision::Speaking };
    match detector.classify(samples) {
        Ok(decision) => decision,
        Err(error) => {
            let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                "type": "local.vad", "status": "disabled", "reason": error,
            }));
            *vad = None;
            VadDecision::Speaking
        }
    }
}

#[derive(Default)]
pub struct SpeechSegmenter {
    pending: Vec<i16>,
    since_window: usize,
    consumed: usize,
}

impl SpeechSegmenter {
    pub fn push(&mut self, samples: &[i16], hop: usize) -> Vec<TranscriptionWindow> {
        let mut windows = Vec::new();
        for sample in samples {
            self.pending.push(*sample);
            self.since_window += 1;
            if self.pending.len() >= MAX_PENDING {
                windows.push(self.window());
                self.advance(hop);
            } else if self.since_window >= hop {
                windows.push(self.window());
                self.since_window = 0;
            }
        }
        windows
    }
    pub fn flush(&mut self) -> Option<TranscriptionWindow> {
        if self.pending.is_empty() {
            return None;
        }
        if self.pending.len() >= RATE * 8 {
            let mean_square = self.pending.iter().map(|sample| (*sample as f64).powi(2)).sum::<f64>()
                / self.pending.len() as f64;
            let audible_block = self.pending.chunks(RATE / 10).any(|block| {
                block.iter().map(|sample| (*sample as f64).powi(2)).sum::<f64>()
                    / block.len() as f64 >= AUDIBLE_BLOCK_RMS_PCM.powi(2)
            });
            if mean_square < QUIET_FLUSH_RMS_PCM.powi(2) && !audible_block {
                self.pending.clear();
                self.since_window = 0;
                return None;
            }
        }
        let window = self.window();
        self.pending.clear();
        self.since_window = 0;
        Some(window)
    }
    fn retain_preroll(&mut self) {
        let drain = self.pending.len().saturating_sub(PREROLL);
        self.pending.drain(..drain);
        self.consumed += drain;
        self.since_window = 0;
    }
    fn window(&self) -> TranscriptionWindow {
        TranscriptionWindow {
            samples: self.pending.iter().map(|s| *s as f32 / 32768.0).collect(),
            offset_ms: (self.consumed * 1000 / RATE) as i64,
        }
    }
    fn advance(&mut self, hop: usize) {
        let drain = hop.min(self.pending.len());
        self.pending.drain(..drain);
        self.consumed += drain;
        self.since_window = 0;
    }
}

fn schedule_vad_window(
    segmenter: &mut SpeechSegmenter,
    window: TranscriptionWindow,
    decision: VadDecision,
) -> Option<(TranscriptionWindow, bool)> {
    match decision {
        VadDecision::Silence => {
            segmenter.retain_preroll();
            None
        }
        VadDecision::SpeechEnded => {
            segmenter.retain_preroll();
            Some((window, true))
        }
        VadDecision::Speaking => Some((window, false)),
    }
}

pub struct LocalSession;

struct TranslationJob {
    id: String,
    text: String,
    hints: Vec<(String, String)>,
    queued_at: Instant,
}

/// A window's label plus the id of the audio that produced it.
#[derive(Clone)]
pub struct SpeakerLabel {
    pub name: String,
    pub segment_id: u64,
}

/// The engine and the named library it reads, kept together so both worker threads reach
/// one copy. The library is read-only on this path: only assigning a segment by hand writes
/// a voice into it, because that is where the user has said who is speaking.
pub struct SpeakerCtx {
    engine: SpeakerEngine,
    roster: Roster,
}

enum GroupMessage {
    WindowStart,
    Segment(SubtitleSegment, Vec<(String, String)>, SegmentTag),
}

/// What a source line knows about who spoke it: a name and the audio behind it when the
/// speaker library is on, and the near/far mark always. The two are separate because a
/// meeting line still says which side it came from when no voice has been registered.
#[derive(Clone, Default)]
struct SegmentTag {
    speaker: Option<String>,
    segment: Option<u64>,
    side: Option<String>,
    /// Set instead of `speaker`/`segment` when the label waits for the line to end: the
    /// audio this part came from, for the group to keep.
    audio: Option<Vec<f32>>,
}

impl SegmentTag {
    fn of(label: Option<SpeakerLabel>, side: Option<Side>) -> Self {
        Self {
            speaker: label.as_ref().map(|label| label.name.clone()),
            segment: label.map(|label| label.segment_id),
            side: side.map(crate::audio::mix::side_key).map(str::to_owned),
            audio: None,
        }
    }

    /// The name from the labelling pass, the side from the capture timeline, and the audio
    /// to measure later when the label has to wait for the line to end.
    fn join(label: Option<SpeakerLabel>, side: Option<String>, audio: Option<Vec<f32>>) -> Self {
        Self {
            speaker: label.as_ref().map(|label| label.name.clone()),
            segment: label.map(|label| label.segment_id),
            side,
            audio,
        }
    }
}

/// Whether the label is decided for the whole line on screen or for every VAD window.
/// Anything but "turn" - including the empty string in a settings file written before the
/// option existed - keeps the window-by-window behaviour.
fn label_per_turn(granularity: &str) -> bool {
    granularity == "turn"
}

/// In turn mode a part carries its audio to the grouping thread so the whole line can be
/// measured at once. With labelling off there is nothing to measure, and in window mode the
/// part was already measured where it stood.
fn carry_audio(per_turn: bool, labelling: bool, voiceprint: &[f32]) -> Option<Vec<f32>> {
    (per_turn && labelling).then(|| voiceprint.to_vec())
}

/// The name for a whole line and the row that keeps its audio. `name` is the engine call,
/// handed over so the bookkeeping - one row, spanning the line, nothing for an unnamed
/// voice - can be checked without a model. The row is what the speaker page crops from.
fn turn_label(
    audio: Option<&[f32]>,
    name: impl FnOnce(&[f32]) -> String,
    table: &mut SegmentTable,
    start_ms: i64,
    end_ms: i64,
) -> Option<(String, u64)> {
    let audio = audio.filter(|samples| !samples.is_empty())?;
    let name = name(audio);
    if name.is_empty() {
        return None;
    }
    let start = start_ms.max(0) as u64;
    let end = end_ms.max(0) as u64;
    let id = table.push(&name, start, end, audio.to_vec(), end);
    Some((name, id))
}

/// The audio to build a voiceprint from, and the side that supplied it.
///
/// `heard` is the path the frame arrived on, which is firmer evidence than any comparison
/// made afterwards: in a meeting the louder path is often the loudspeaker the microphone is
/// hearing, and guessing from loudness then measured the far end's leak as the near voice.
/// With no path on the frame - an audio file, a cloud stream, a mixed meeting - the loudness
/// timeline is the only evidence there is, and with no timeline either the window is used
/// exactly as it arrived.
fn label_source(sides: &Sides, heard: Option<Side>, start_ms: u64, end_ms: u64, window: &[f32]) -> (Vec<f32>, Option<Side>) {
    let Some(side) = heard.or_else(|| sides.side_of(start_ms, end_ms)) else {
        return (window.to_vec(), None);
    };
    let audio = sides
        .slice(side, start_ms, end_ms)
        .map(|pcm| crate::speakers::pcm_to_f32(&pcm))
        .unwrap_or_else(|| window.to_vec());
    (audio, Some(side))
}

struct PendingGroup {
    id: String,
    input: String,
    parts: Vec<SubtitleSegment>,
    hints: Vec<(String, String)>,
    started: Instant,
    /// The audio behind the parts, only when the label waits for the line to end. Measuring
    /// the whole line is what keeps one sentence from arriving with two labels.
    audio: Option<Vec<f32>>,
    /// The first part's start and the last part's end, on the session's audio clock.
    start_ms: i64,
    end_ms: i64,
}

impl PendingGroup {
    fn new(id: String, started: Instant) -> Self {
        let input = format!("{id}-input");
        Self { id, input, parts: Vec::new(), hints: Vec::new(), started, audio: None, start_ms: 0, end_ms: 0 }
    }

    /// A part arrives with the audio that produced it when the line is measured at the end,
    /// and with nothing when the window was already measured where it stood.
    fn absorb(
        &mut self,
        part: SubtitleSegment,
        hints: Vec<(String, String)>,
        audio: Option<Vec<f32>>,
        start_ms: i64,
        end_ms: i64,
    ) {
        if self.parts.is_empty() {
            self.start_ms = start_ms;
        }
        self.end_ms = end_ms;
        if let Some(samples) = audio {
            self.audio.get_or_insert_with(Vec::new).extend_from_slice(&samples);
        }
        self.parts.push(part);
        for hint in hints {
            if self.hints.len() < 8 && !self.hints.contains(&hint) {
                self.hints.push(hint);
            }
        }
    }

    fn display_text(&self) -> String {
        self.parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    fn translation_text(&self) -> String {
        self.parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    fn deadline(&self, pace: TranslationPace) -> Instant {
        self.started + match pace {
            TranslationPace::Fast => FAST_TRANSLATION_WAIT,
            TranslationPace::Complete => COMPLETE_TRANSLATION_WAIT,
        }
    }

    fn expired(&self, now: Instant, pace: TranslationPace) -> bool {
        now >= self.deadline(pace)
    }

    fn flush_on_window(&self, pace: TranslationPace) -> bool {
        pace == TranslationPace::Fast
    }

    fn ready(&self, now: Instant, pace: TranslationPace) -> bool {
        self.parts.len() >= MAX_GROUP_PARTS
            || self.parts.last().is_some_and(|part| {
                part.text.trim_end().ends_with(['.', '?', '!', '。', '？', '！'])
            })
            || self.expired(now, pace)
    }
}

/// One path's window state. A meeting runs two of these so a sentence half-spoken into the
/// microphone cannot be continued by the loudspeaker's audio: each path segments on its own,
/// commits its own text, and asks its own detector whether speech has stopped - the paths are
/// not hearing the same thing, so a shared detector would answer for whichever was last heard.
struct WindowPipes {
    segmenter: SpeechSegmenter,
    vad: Option<SileroVad>,
    committed_until_ms: i64,
    last_source: String,
}

/// The pipelines a session runs. A frame with no path to name - an audio file, a cloud stream,
/// a meeting recognised as one mix - goes to `one`; a dual meeting gets one bundle per path,
/// opened when that path first delivers audio.
struct Paths {
    one: WindowPipes,
    sides: Vec<(Side, WindowPipes)>,
    /// Kept so a path that arrives late still gets its own detector. None when the model was
    /// missing and the session runs without voice activity detection.
    vad_model: Option<std::path::PathBuf>,
}

impl Paths {
    /// `first` is the detector the caller already loaded to report whether the model is
    /// present, so the file is not read twice for the common single-path session. A dual
    /// session has no `one` to fill, and each path loads its own.
    fn new(dual: bool, vad_model: Option<std::path::PathBuf>, first: Option<SileroVad>) -> Self {
        let one = WindowPipes {
            segmenter: SpeechSegmenter::default(),
            vad: if dual { None } else { first },
            committed_until_ms: -1i64,
            last_source: String::new(),
        };
        Self { one, sides: Vec::new(), vad_model }
    }

    fn pipes_for(&mut self, side: Option<Side>) -> &mut WindowPipes {
        let Some(side) = side else { return &mut self.one };
        if let Some(index) = self.sides.iter().position(|(known, _)| *known == side) {
            return &mut self.sides[index].1;
        }
        let pipes = WindowPipes {
            segmenter: SpeechSegmenter::default(),
            vad: self.vad_model.as_ref().and_then(|path| SileroVad::load(path).ok()),
            committed_until_ms: -1i64,
            last_source: String::new(),
        };
        self.sides.push((side, pipes));
        &mut self.sides.last_mut().expect("just opened").1
    }

    /// Every pipeline, so the session's last words are flushed from each of them.
    fn each(&mut self) -> impl Iterator<Item = (Option<Side>, &mut WindowPipes)> {
        self.sides
            .iter_mut()
            .map(|(side, pipes)| (Some(*side), pipes))
            .chain(std::iter::once((None, &mut self.one)))
    }
}

impl LocalSession {
    pub fn run(
        app: &AppHandle,
        settings: &Settings,
        target_language_name: &str,
        live_capture: bool,
        dual: bool,
        mut audio_rx: Receiver<PathFrame>,
        stop: &Arc<AtomicBool>,
        models: &mut LocalModels,
    ) -> Result<(), String> {
        realtime::note(app, "status", "connecting");
        realtime::note(app, "status", "connected");
        let translation_backend = if settings.transcribe_only { None } else { models.translator.as_ref().map(LocalTranslator::backend_status) };
        for event in initial_backend_events((*models.asr).backend_status(), translation_backend) {
            let _ = app.emit(realtime::RAW_EVENT, event);
        }
        let matcher = GlossaryMatcher::new(&settings.glossary, &settings.target_lang)?;
        let (translation_tx, translation_rx) = std::sync::mpsc::channel();
        let (group_tx, group_rx) = std::sync::mpsc::channel();
        let (asr, translator) = (models.asr.as_ref(), &mut models.translator);

        // Load the speaker engine only when the feature is on and a model
        // path was provided. The engine lives inside `LocalSession::run`
        // (not in `LocalModels`) because it is session-scoped: each live
        // session gets its own anonymous-speaker counter and running-mean
        // embeddings.
        let speaker: Option<std::sync::Arc<std::sync::Mutex<SpeakerCtx>>> = if settings.speaker_enabled {
            let model_dir = if settings.speaker_model_path.is_empty() {
                app.path()
                    .resolve("resources/speaker", BaseDirectory::Resource)
                    .map_err(|e| e.to_string())?
            } else {
                std::path::PathBuf::from(&settings.speaker_model_path)
            };
            let engine = super::speaker::SpeakerEngine::load(&model_dir, settings.effective_threshold() as f64)
                .map_err(|e| {
                    let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                        "type": "local.speaker", "status": "error", "reason": &e,
                    }));
                    e
                })?;
            // The named library is read once per session: a person added from the
            // speaker page while a session is running is matched from the next one.
            let roster = match crate::speakers::roster_dir(app) {
                Ok(dir) => Roster::load(&dir).unwrap_or_else(|e| {
                    let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                        "type": "local.speaker", "status": "warning", "reason": &e,
                    }));
                    Roster::empty()
                }),
                Err(e) => {
                    let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                        "type": "local.speaker", "status": "warning", "reason": &e,
                    }));
                    Roster::empty()
                }
            };
            let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                "type": "local.speaker", "status": "ready", "named": roster.speakers.len(),
            }));
            Some(std::sync::Arc::new(std::sync::Mutex::new(SpeakerCtx { engine, roster })))
        } else {
            None
        };

        // The segment table belongs to the app, not this session: the commands that assign
        // a name or crop a sample are called from the webview while this thread is running,
        // and `start_stream` has just cleared it for the new session.
        let app_state = app.state::<crate::AppState>();
        let segments = &app_state.speaker_segments;
        let sides = &app_state.sides;

        std::thread::scope(|scope| {
            let translation_matcher = &matcher;
            let translation = if settings.transcribe_only {
                None
            } else {
                let translator = translator.as_ref().ok_or("Translation model not loaded")?;
                Some(scope.spawn(move || {
                    // One context for the whole session: creating one per sentence churns the
                    // GPU's KV cache and fragments memory. macOS keeps the old behaviour and
                    // passes None, so every sentence still gets its own temporary context.
                    #[cfg(windows)]
                    let mut ctx = match translator.new_context() {
                        Ok(ctx) => Some(ctx),
                        // A context this size can be refused by a GPU that already holds the
                        // models. Losing the whole session over it would be a new way to die
                        // silently, so fall back to one context per sentence instead.
                        Err(error) => {
                            crate::diagnostics::note(&format!("llm session context refused: {error}; using one context per sentence"));
                            None
                        }
                    };
                    #[cfg(not(windows))]
                    let mut ctx: Option<&mut LlamaContext<'_>> = None;
                    Self::translate_loop(app, settings, target_language_name, translator, ctx.as_mut().map(|ctx| &mut *ctx), translation_matcher, translation_rx)
                }))
            };
            let group_translation_tx = translation.as_ref().map(|_| translation_tx.clone());
            // Both threads read the same engine through its Mutex; the library needs no lock.
            let speaker_group = speaker.as_ref();
            let groups = scope.spawn(move || {
                Self::group_loop(
                    app,
                    settings.translation_pace,
                    settings.transcribe_only,
                    &settings.source_lang,
                    group_rx,
                    group_translation_tx.as_ref(),
                    speaker_group,
                    segments,
                )
            });
            let asr_result = {
                Self::run_asr(
                    app,
                    settings,
                    live_capture,
                    dual,
                    &mut audio_rx,
                    stop,
                    asr,
                    &matcher,
                    &group_tx,
                    speaker.as_ref(),
                    segments,
                    sides,
                )
            };
            drop(group_tx);
            let group_result = groups
                .join()
                .map_err(|_| "Translation grouping worker panicked".to_string())?;
            drop(translation_tx);
            if let Some(translation) = translation {
                translation.join()
                    .map_err(|_| "Translation worker panicked".to_string())??;
            }
            group_result?;
            asr_result
        })?;
        realtime::note(app, "status", "closed");
        Ok(())
    }

    fn run_asr(
        app: &AppHandle,
        settings: &Settings,
        live_capture: bool,
        dual: bool,
        audio_rx: &mut Receiver<PathFrame>,
        stop: &Arc<AtomicBool>,
        asr: &dyn AsrEngine,
        matcher: &GlossaryMatcher,
        group_tx: &Sender<GroupMessage>,
        speaker: Option<&std::sync::Arc<std::sync::Mutex<SpeakerCtx>>>,
        segment_table: &std::sync::Mutex<SegmentTable>,
        sides: &std::sync::Mutex<Sides>,
    ) -> Result<(), String> {
        // The detector is loaded once to answer whether the model is there at all, and that
        // instance seeds the single pipeline. A dual session keeps the file path instead, so
        // each capture path can load its own: the detector answers "has this path stopped
        // speaking", and the two paths are not hearing the same thing.
        let loaded = app.path().resolve("resources/ggml-silero-v5.1.2.bin", BaseDirectory::Resource)
            .map_err(|error| error.to_string())
            .and_then(|path| SileroVad::load(&path).map(|vad| (path, vad)));
        let (vad_model, first_vad) = match loaded {
            Ok((path, vad)) => {
                let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                    "type": "local.vad", "status": "enabled", "model": "silero-v5.1.2",
                }));
                (Some(path), Some(vad))
            }
            Err(reason) => {
                let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                    "type": "local.vad", "status": "disabled", "reason": reason,
                }));
                (None, None)
            }
        };
        let mut paths = Paths::new(dual, vad_model, first_vad);
        let mut catching_up = false;
        let mut hop = HOP;
        let mut last_reported = asr.backend_status();
        loop {
            // The side is carried for the labelling below; the segmenter does not care which
            // path a chunk came from, only that the chunks keep their order.
            let chunk = audio_rx.blocking_recv();
            if let Some(PathFrame { samples, side }) = chunk {
                hop = hop_for_queue(audio_rx.len(), live_capture, &mut catching_up);
                let pipes = paths.pipes_for(side);
                for window in pipes.segmenter.push(&samples, hop) {
                    let decision = vad_decision(&mut pipes.vad, app, &window.samples);
                    let Some((window, force)) = schedule_vad_window(&mut pipes.segmenter, window, decision) else { continue };
                    Self::process_window(
                        app,
                        settings,
                        asr,
                        matcher,
                        group_tx,
                        window,
                        side,
                        hop,
                        force,
                        &mut pipes.committed_until_ms,
                        &mut pipes.last_source,
                        audio_rx.len(),
                        speaker,
                        segment_table,
                        sides,
                    )?;
                    report_asr_backend(app, asr, &mut last_reported);
                }
            } else {
                break;
            }
            if stop.load(Ordering::Relaxed) && audio_rx.is_closed() {
                break;
            }
        }
        // Whatever every pipeline still holds has to reach the model before the session ends -
        // the microphone's last sentence and the loudspeaker's are both still owed.
        for (heard, pipes) in paths.each() {
            let Some(window) = pipes.segmenter.flush() else { continue };
            if vad_decision(&mut pipes.vad, app, &window.samples) == VadDecision::Silence {
                continue;
            }
            Self::process_window(
                app,
                settings,
                asr,
                matcher,
                group_tx,
                window,
                heard,
                hop,
                true,
                &mut pipes.committed_until_ms,
                &mut pipes.last_source,
                audio_rx.len(),
                speaker,
                segment_table,
                sides,
            )?;
            report_asr_backend(app, asr, &mut last_reported);
        }
        Ok(())
    }

    fn group_loop(
        app: &AppHandle,
        pace: TranslationPace,
        transcribe_only: bool,
        source_lang: &str,
        messages: GroupReceiver<GroupMessage>,
        translation_tx: Option<&Sender<TranslationJob>>,
        speaker: Option<&std::sync::Arc<std::sync::Mutex<SpeakerCtx>>>,
        segment_table: &std::sync::Mutex<SegmentTable>,
    ) -> Result<(), String> {
        let mut pending_group: Option<PendingGroup> = None;
        let mut turn = 0u64;
        loop {
            if pending_group.as_ref().is_some_and(|group| group.expired(Instant::now(), pace)) {
                Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)?;
            }
            let message = if let Some(group) = &pending_group {
                let remaining = group.deadline(pace).saturating_duration_since(Instant::now());
                messages.recv_timeout(remaining)
            } else {
                messages.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match message {
                Ok(GroupMessage::WindowStart) => {
                    if pending_group.as_ref().is_some_and(|group| group.flush_on_window(pace)) {
                        Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)?;
                    }
                }
                Ok(GroupMessage::Segment(part, hints, tag)) => {
                    if pending_group.as_ref().is_some_and(|group| group.expired(Instant::now(), pace)) {
                        Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)?;
                    }
                    if pending_group.is_none() {
                        turn += 1;
                        let id = format!("local-{turn}");
                        let group = PendingGroup::new(id.clone(), Instant::now());
                        realtime::emit(app, Event {
                            kind: "link", text: group.input.clone(), id, done: true,
                            ..Default::default()
                        });
                        pending_group = Some(group);
                    }
                    let group = pending_group.as_mut().unwrap();
                    let start_ms = part.start_ms;
                    let end_ms = part.end_ms;
                    let (named, segment_id, side, audio) =
                        (tag.speaker.clone(), tag.segment, tag.side.clone(), tag.audio.clone());
                    group.absorb(part, hints, audio, start_ms, end_ms);
                    realtime::emit(app, Event {
                        kind: "source",
                        text: group.display_text(),
                        lang: if source_lang == "auto" { String::new() } else { source_lang.to_owned() },
                        id: group.input.clone(),
                        span: Span { start_ms: Some(start_ms as u64), end_ms: Some(end_ms as u64) },
                        done: false,
                        speaker: named.unwrap_or_default(),
                        speaker_segment: segment_id,
                        side,
                        ..Default::default()
                    });
                    if transcribe_only || group.ready(Instant::now(), pace) {
                        Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)?;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)?
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        Self::flush_group(app, translation_tx, &mut pending_group, speaker, segment_table)
    }

    fn flush_group(
        app: &AppHandle,
        translation_tx: Option<&Sender<TranslationJob>>,
        pending: &mut Option<PendingGroup>,
        speaker: Option<&std::sync::Arc<std::sync::Mutex<SpeakerCtx>>>,
        segment_table: &std::sync::Mutex<SegmentTable>,
    ) -> Result<(), String> {
        let Some(group) = pending.take() else { return Ok(()) };
        // A line measured as a whole is labelled here, when its last part has arrived: one
        // voice per line on screen, and the library keeps the whole line's audio for a crop.
        let turn = speaker.and_then(|shared| {
            let mut ctx = crate::held(shared);
            let SpeakerCtx { engine, roster } = &mut *ctx;
            let mut table = crate::held(segment_table);
            turn_label(
                group.audio.as_deref(),
                |samples| engine.label(samples, roster),
                &mut table,
                group.start_ms,
                group.end_ms,
            )
        });
        let (name, segment_id) = turn.map_or((None, None), |(name, id)| (Some(name), Some(id)));
        realtime::emit(app, Event {
            kind: "source",
            text: group.display_text(),
            id: group.input.clone(),
            done: true,
            speaker: name.unwrap_or_default(),
            speaker_segment: segment_id,
            ..Default::default()
        });
        if let Some(translation_tx) = translation_tx {
            let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                "type": "local.translation_group",
                "id": &group.id,
                "parts": group.parts.len(),
                "startMs": group.parts.first().map(|part| part.start_ms),
                "endMs": group.parts.last().map(|part| part.end_ms),
                "waitMs": group.started.elapsed().as_millis(),
            }));
            let text = group.translation_text();
            translation_tx.send(TranslationJob {
                id: group.id,
                text,
                hints: group.hints,
                queued_at: Instant::now(),
            }).map_err(|_| "Translation worker stopped".to_string())?;
        }
        Ok(())
    }

    fn process_window(
        app: &AppHandle,
        settings: &Settings,
        asr: &dyn AsrEngine,
        matcher: &GlossaryMatcher,
        group_tx: &Sender<GroupMessage>,
        window: TranscriptionWindow,
        heard: Option<Side>,
        hop: usize,
        force: bool,
        committed_until_ms: &mut i64,
        last_source: &mut String,
        audio_queue_len: usize,
        speaker: Option<&std::sync::Arc<std::sync::Mutex<SpeakerCtx>>>,
        segment_table: &std::sync::Mutex<SegmentTable>,
        sides: &std::sync::Mutex<Sides>,
    ) -> Result<(), String> {
        group_tx.send(GroupMessage::WindowStart).map_err(|_| "Translation grouping worker stopped".to_string())?;
        let lang = asr_language(settings.source_lang.as_str());
        let started = Instant::now();
        let clip_after_ms = (*committed_until_ms >= 0).then_some(*committed_until_ms);
        let segments = asr.transcribe_samples(&window.samples, lang, window.offset_ms, clip_after_ms)?;
        let asr_elapsed_ms = started.elapsed().as_millis();
        // Speaker label: computed after ASR so it only applies to windows
        // that actually produced text. The Mutex is held briefly.
        let window_end_ms = window.offset_ms + (window.samples.len() * 1000 / RATE) as i64;
        // Which path carried this window, and that path's own audio: a voiceprint is
        // measured from it rather than from the summed stream, so the threshold keeps the
        // meaning it has for single-source audio and a far-end voice leaking into the
        // microphone cannot become a second person in the room.
        let (voiceprint, side) = label_source(
            &crate::held(sides),
            heard,
            window.offset_ms as u64,
            window_end_ms as u64,
            &window.samples,
        );
        let tag = SegmentTag::of(None, side);
        // Two ways to name a voice. Per window, every part of a sentence is measured where
        // it stood. Per turn, the audio is kept and measured once at the end, so one line
        // carries one label - and the audio behind the whole line is what the speaker page
        // can crop.
        let per_turn = label_per_turn(&settings.speaker_granularity);
        let carry = carry_audio(per_turn, speaker.is_some(), &voiceprint);
        let speaker_label = if per_turn {
            None
        } else {
            speaker.map(|shared| {
                // One guard for both: the engine needs it mutably, the library is read
                // through the same borrow, and the two fields never fight over it.
                let mut ctx = crate::held(shared);
                let SpeakerCtx { engine, roster } = &mut *ctx;
                let name = engine.label(&voiceprint, roster);
                // Keep the window's audio under an id so the name on screen can be
                // assigned or cropped later. `now_ms` is this window's own end: the
                // age rule drops late arrivals, and local windows are never late.
                let segment_id = crate::held(segment_table).push(
                    &name,
                    window.offset_ms as u64,
                    window_end_ms as u64,
                    voiceprint.clone(),
                    window_end_ms as u64,
                );
                SpeakerLabel { name, segment_id }
            })
        };
        let raw_segments = segments.len();
        let tail = &window.samples[window.samples.len().saturating_sub(HOP)..];
        let tail_rms = (tail.iter().map(|sample| sample * sample).sum::<f32>()
            / tail.len().max(1) as f32)
            .sqrt();
        let tail_rms_dbfs = (20.0 * tail_rms.max(1e-6).log10()).round() as i32;
        let window_end_ms = window.offset_ms + (window.samples.len() * 1000 / RATE) as i64;
        // The 2 s margin keeps Whisper's sliding window honest: its last
        // segment can still move between two decodes of the same tail.
        // SenseVoice runs on a VAD window instead — the window only opens
        // on speech and only closes on a pause, so once its one segment
        // comes out there is nothing left to correct. Its timestamps are
        // therefore final, and the margin applies to Whisper only.
        let stable_before_ms = if force || asr.is_stable_window_engine() {
            i64::MAX
        } else {
            window_end_ms - 2_000
        };
        let deferred_unstable = segments.iter()
            .filter(|segment| segment.end_ms > stable_before_ms)
            .count();
        let deferred_overlap = segments.iter()
            .filter(|segment| segment.end_ms > *committed_until_ms
                && segment.start_ms < committed_until_ms.saturating_sub(TIMESTAMP_JITTER_MS))
            .count();
        let eligible: Vec<_> = segments.into_iter()
            .filter(|segment| committable(segment, *committed_until_ms, stable_before_ms))
            .collect();
        let eligible_count = eligible.len();
        let candidates = collapse_repeated_asr_segments(eligible);
        let repeat_suppressed = eligible_count - candidates.len();
        let mut committed_segments = 0;
        for segment in candidates {
            if !committable(&segment, *committed_until_ms, stable_before_ms) {
                continue;
            }
            let raw_text = if segment.start_ms < *committed_until_ms {
                trim_repeated_prefix(last_source, &segment.text)
            } else {
                segment.text.clone()
            };
            if raw_text.trim().is_empty() {
                continue;
            }
            *committed_until_ms = segment.end_ms;
            *last_source = raw_text.clone();
            committed_segments += 1;
            let matched = matcher.apply(raw_text.trim());
            group_tx.send(GroupMessage::Segment(SubtitleSegment {
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                text: matched.text,
            }, matched.hints, SegmentTag::join(speaker_label.clone(), tag.side.clone(), carry.clone()))).map_err(|_| "Translation grouping worker stopped".to_string())?;
        }
        let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
            "type": "local.asr",
            "windowStartMs": window.offset_ms,
            "windowMs": window.samples.len() * 1000 / RATE,
            "tailRmsDbfs": tail_rms_dbfs,
            "targetHopMs": hop * 1000 / RATE,
            "elapsedMs": asr_elapsed_ms,
            "segments": raw_segments,
            "eligibleSegments": eligible_count,
            "committedSegments": committed_segments,
            "committedUntilMs": *committed_until_ms,
            "deferredUnstable": deferred_unstable,
            "deferredOverlap": deferred_overlap,
            "repeatSuppressed": repeat_suppressed,
            "audioQueueChunks": audio_queue_len,
        }));
        Ok(())
    }

    fn translate_loop(
        app: &AppHandle,
        settings: &Settings,
        target: &str,
        translator: &LocalTranslator,
        mut ctx: Option<&mut LlamaContext<'_>>,
        matcher: &GlossaryMatcher,
        jobs: std::sync::mpsc::Receiver<TranslationJob>,
    ) -> Result<(), String> {
        let mut context = VecDeque::with_capacity(2);
        let mut last_reported = translator.backend_status();
        for job in jobs {
            let queue_wait_ms = job.queued_at.elapsed().as_millis();
            let context_text = context.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
            let possible = matcher.possible_terms(&job.text, &context_text).into_iter()
                .filter(|term| !job.hints.contains(term)).collect::<Vec<_>>();
            let started = Instant::now();
            let result = translator.translate(ctx.as_deref_mut(), &job.text, target, &context_text, target_is_chinese(settings.target_lang.as_str()), &job.hints, &possible);
            let backend = translator.backend_status();
            if backend != BackendStatus::Detecting && backend != last_reported {
                let _ = app.emit(realtime::RAW_EVENT, backend_event("translation", backend));
                last_reported = backend;
            }
            let _ = app.emit(realtime::RAW_EVENT, serde_json::json!({
                "type": "local.translation",
                "id": &job.id,
                "queueWaitMs": queue_wait_ms,
                "elapsedMs": started.elapsed().as_millis(),
                "ok": result.is_ok(),
            }));
            realtime::emit(app, Event {
                kind: "target",
                text: result?,
                id: job.id,
                done: true,
                ..Default::default()
            });
            if context.len() == 2 {
                context.pop_front();
            }
            context.push_back(job.text);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{backend_event, initial_backend_events, collapse_repeated_asr_segments, committable, hop_for_queue, trim_repeated_prefix, asr_language, target_is_chinese, label_source, label_per_turn, carry_audio, turn_label, Paths, PendingGroup, SegmentTable, SegmentTag, SpeechSegmenter, SubtitleSegment, HOP, RATE};
    use crate::audio::mix::Side;
    use crate::{config::{GlossaryEntry, TranslationPace}, local::glossary::GlossaryMatcher};
    use crate::local::backend_status::BackendStatus;
    use std::time::{Duration, Instant};

    /// A meeting runs one recognition pipeline per capture path. A sentence half-spoken into
    /// the microphone must not be continued by the loudspeaker's audio, and each path commits
    /// its own text on its own schedule.
    #[test]
    fn each_capture_path_keeps_its_own_window_state() {
        let mut paths = Paths::new(true, None, None);
        paths.pipes_for(Some(Side::Near)).committed_until_ms = 5_000;
        paths.pipes_for(Some(Side::Far)).committed_until_ms = 1_000;
        assert_eq!(paths.pipes_for(Some(Side::Near)).committed_until_ms, 5_000);
        assert_eq!(paths.pipes_for(Some(Side::Far)).committed_until_ms, 1_000);
        paths.pipes_for(Some(Side::Near)).last_source = "zh".to_string();
        assert_eq!(paths.pipes_for(Some(Side::Near)).last_source, "zh", "the same path keeps the same pipeline");
    }

    #[test]
    fn a_window_never_carries_audio_from_the_other_path() {
        let mut paths = Paths::new(true, None, None);
        paths.pipes_for(Some(Side::Near)).segmenter.push(&vec![8_000i16; RATE], HOP);
        paths.pipes_for(Some(Side::Far)).segmenter.push(&vec![-8_000i16; RATE], HOP);
        for (side, positive) in [(Side::Near, true), (Side::Far, false)] {
            let window = paths.pipes_for(Some(side)).segmenter.flush().expect("the path has pending audio");
            let pure = window.samples.iter().all(|sample| if positive { *sample > 0.0 } else { *sample < 0.0 });
            assert!(pure, "a {side:?} window carries the other path's audio");
        }
    }

    /// An audio file, a cloud stream and a mixed meeting all deliver frames with no path to
    /// name: they share one pipeline and must not open per-path state.
    #[test]
    fn a_frame_without_a_path_shares_one_pipeline() {
        let mut paths = Paths::new(true, None, None);
        paths.pipes_for(None).committed_until_ms = 700;
        assert_eq!(paths.pipes_for(None).committed_until_ms, 700);
        assert!(paths.sides.is_empty(), "an unnamed frame must not open per-path pipelines");
    }

    #[test]
    fn every_pipeline_reaches_the_model_before_the_session_ends() {
        let mut paths = Paths::new(true, None, None);
        paths.pipes_for(Some(Side::Near)).segmenter.push(&vec![8_000i16; RATE / 2], HOP);
        paths.pipes_for(Some(Side::Far)).segmenter.push(&vec![-8_000i16; RATE / 2], HOP);
        paths.pipes_for(None).segmenter.push(&vec![1_000i16; RATE / 2], HOP);
        let mut flushed = 0;
        paths.each().for_each(|(_, pipes)| {
            if pipes.segmenter.flush().is_some() {
                flushed += 1;
            }
        });
        assert_eq!(flushed, 3, "the last words of every path still have to be transcribed");
    }

    /// The setting says "turn" or it does not. Anything else - including the empty string a
    /// settings file saved before the option existed holds - keeps one label per VAD window.
    #[test]
    fn only_the_turn_setting_moves_the_label_to_the_whole_line() {
        assert!(label_per_turn("turn"));
        assert!(!label_per_turn("vad"));
        assert!(!label_per_turn(""));
    }

    /// Only a line that will be measured at the end carries its audio: buffering it in the
    /// other two cases would keep samples nobody asks for.
    #[test]
    fn audio_travels_only_for_a_turn_that_will_be_labelled() {
        assert_eq!(carry_audio(true, true, &[1.0, 2.0]).as_deref(), Some([1.0f32, 2.0].as_slice()));
        assert!(carry_audio(false, true, &[1.0]).is_none());
        assert!(carry_audio(true, false, &[1.0]).is_none());
    }

    /// A line measured as a whole leaves exactly one row in the segment table: the speaker
    /// page crops from that row, so one row per window would offer the same voice twice.
    #[test]
    fn a_turn_becomes_one_row_spanning_the_whole_line() {
        let mut table = SegmentTable::default();
        let audio = vec![0.5f32; 400];
        let label = turn_label(Some(&audio), |_| "speaker#1".to_owned(), &mut table, 1_000, 3_500);
        let (name, id) = label.expect("a named voice carries a row");
        assert_eq!(name, "speaker#1");
        let row = table.get(id).expect("the whole line's audio is kept for a crop");
        assert_eq!((row.start_ms, row.end_ms), (1_000, 3_500));
        assert_eq!(row.samples.len(), 400);
        assert_eq!(table.len(), 1);
    }

    /// Nothing was measured when the line carried no audio, and a voice that could not be
    /// named leaves no row behind for the page to offer.
    #[test]
    fn a_line_without_audio_or_name_keeps_no_row() {
        let mut table = SegmentTable::default();
        assert!(turn_label(None, |_| "speaker#1".to_owned(), &mut table, 0, 500).is_none());
        let audio = vec![0.1f32; 100];
        assert!(turn_label(Some(&audio), |_| String::new(), &mut table, 0, 500).is_none());
        assert_eq!(table.len(), 0);
    }

    /// The line on screen is one group, so measuring the group is what stops the label
    /// changing part-way through a sentence. The audio has to be kept until the group ends.
    #[test]
    fn a_turn_group_holds_every_part_s_audio_and_the_span_it_covers() {
        let mut group = PendingGroup::new("local-1".to_owned(), Instant::now());
        group.absorb(
            SubtitleSegment { start_ms: 1_000, end_ms: 2_000, text: "a".to_owned() },
            Vec::new(),
            Some(vec![1.0, 2.0]),
            1_000,
            2_000,
        );
        group.absorb(
            SubtitleSegment { start_ms: 2_000, end_ms: 3_500, text: "b".to_owned() },
            Vec::new(),
            Some(vec![3.0]),
            2_000,
            3_500,
        );
        assert_eq!(group.audio.as_deref(), Some([1.0f32, 2.0, 3.0].as_slice()));
        assert_eq!((group.start_ms, group.end_ms), (1_000, 3_500));
    }

    /// Window mode buffers nothing: the label was already decided when the part arrived.
    #[test]
    fn a_window_group_buffers_no_audio() {
        let mut group = PendingGroup::new("local-1".to_owned(), Instant::now());
        group.absorb(
            SubtitleSegment { start_ms: 0, end_ms: 500, text: "a".to_owned() },
            Vec::new(),
            None,
            0,
            500,
        );
        assert!(group.audio.is_none());
        assert_eq!((group.start_ms, group.end_ms), (0, 500));
    }

    /// A voiceprint has to be measured from the path that carried the voice: the threshold
    /// was calibrated on single-source audio, and a far-end voice that leaks into the local
    /// microphone would otherwise be labelled as a second person in the room.
    #[test]
    fn the_embedding_comes_from_the_side_that_won_the_window() {
        use crate::audio::mix::{Side, Sides};
        let mut sides = Sides::new(10);
        let (loud, quiet) = (vec![4_000i16; 1_600], vec![20i16; 1_600]);
        sides.push(0, &loud, &quiet);
        sides.push(100, &loud, &quiet);
        let window = vec![0.02f32; 3_200];
        let (audio, side) = label_source(&sides, None, 0, 200, &window);
        assert_eq!(side, Some(Side::Near), "the room path carried the voice");
        assert_eq!(audio.len(), 3_200, "the window is filled from that path");
        assert!(
            (audio[0] - 4_000.0 / 32_768.0).abs() < 1e-6,
            "the samples are the microphone's own, not the summed stream"
        );
    }

    /// In a dual meeting the frame knows which path carried it. That beats comparing the two
    /// paths' loudness after the fact, which is what made a quiet voice look like the
    /// loudspeaker's: the microphone's own audio is what a voiceprint should be built from.
    #[test]
    fn the_path_the_audio_came_from_beats_the_loudness_guess() {
        use crate::audio::mix::{Side, Sides};
        let mut sides = Sides::new(10);
        // The loudspeaker is louder, so loudness alone would point at the far side.
        sides.push(0, &[0i16; 1_600], &[8_000i16; 1_600]);
        let window = vec![0.5f32; 1_600];
        let (audio, side) = label_source(&sides, Some(Side::Near), 0, 100, &window);
        assert_eq!(side, Some(Side::Near));
        assert!(audio.iter().all(|sample| *sample == 0.0), "asked for the microphone, handed the loudspeaker");
    }

    /// A file, a cloud stream or a mixed meeting puts no path on the frame, so the loudness
    /// comparison is still the only evidence there is.
    #[test]
    fn without_a_path_on_the_frame_the_loudness_comparison_decides() {
        use crate::audio::mix::{Side, Sides};
        let mut sides = Sides::new(10);
        sides.push(0, &[0i16; 1_600], &[8_000i16; 1_600]);
        let window = vec![0.5f32; 1_600];
        let (audio, side) = label_source(&sides, None, 0, 100, &window);
        assert_eq!(side, Some(Side::Far));
        assert!(audio.iter().all(|sample| (sample * 32_768.0).round() == 8_000.0), "the far path's stored audio was asked for");
    }

    /// Single-source sessions have no side timeline, and must keep behaving exactly as
    /// they did: the window as it arrived, and no side claimed for it.
    #[test]
    fn a_single_source_window_is_labelled_as_it_arrives() {
        use crate::audio::mix::Sides;
        let window = vec![0.25f32; 800];
        let (audio, side) = label_source(&Sides::new(10), None, 0, 100, &window);
        assert_eq!(audio, window);
        assert_eq!(side, None, "one source has no side to point at");
    }

    /// The near/far mark is its own fact: it is shown whether or not the speaker library
    /// has a name for the line.
    #[test]
    fn a_line_gets_a_side_even_when_speaker_labels_are_off() {
        use crate::audio::mix::Side;
        let tag = SegmentTag::of(None, Some(Side::Far));
        assert_eq!(tag.speaker, None, "no name was claimed");
        assert_eq!(tag.side.as_deref(), Some("far"), "the mark still travels with the line");
        assert_eq!(tag.segment, None);
    }

    #[test]
    fn the_asr_engine_is_fed_one_chinese_language() {
        // The script split is a target-side concept: Whisper/SenseVoice know one Chinese.
        // The picker may hand zh-TW over as a source (the swap button does), and the
        // engines must not see a code they reject.
        assert_eq!(asr_language("auto"), None);
        assert_eq!(asr_language("zh-TW"), Some("zh"));
        assert_eq!(asr_language("zh"), Some("zh"));
        assert_eq!(asr_language("en"), Some("en"));
    }

    #[test]
    fn the_chinese_output_guards_cover_both_script_variants() {
        // Whether the translation output is Chinese decides the fallback retry and the
        // context-leak guard; Traditional Chinese output needs both, and its characters
        // are the same CJK range the checks already scan.
        assert!(target_is_chinese("zh"));
        assert!(target_is_chinese("zh-TW"));
        assert!(!target_is_chinese("en"));
    }

    #[test]
    fn silent_window_keeps_preroll_without_compressing_timestamps() {
        let mut segmenter = SpeechSegmenter::default();
        assert_eq!(segmenter.push(&vec![0; RATE * 2], HOP).len(), 1);
        segmenter.retain_preroll();
        let windows = segmenter.push(&vec![1_000; RATE * 2], HOP);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].offset_ms, 1_500);
        assert_eq!(windows[0].samples.len(), RATE * 5 / 2);
    }

    #[test]
    fn bundled_silero_rejects_silence() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources/ggml-silero-v5.1.2.bin");
        let mut vad = super::SileroVad::load(&path).unwrap();
        assert_eq!(vad.classify(&vec![0.0; RATE * 2]).unwrap(), super::VadDecision::Silence);
    }

    #[test]
    fn vad_gate_skips_silence_and_finalizes_the_last_spoken_window() {
        let mut segmenter = SpeechSegmenter::default();
        let silent = segmenter.push(&vec![0; RATE * 2], HOP).remove(0);
        assert!(super::schedule_vad_window(&mut segmenter, silent, super::VadDecision::Silence).is_none());
        let spoken = segmenter.push(&vec![1_000; RATE * 2], HOP).remove(0);
        let (window, force) = super::schedule_vad_window(&mut segmenter, spoken, super::VadDecision::Speaking).unwrap();
        assert_eq!(window.offset_ms, 1_500);
        assert!(!force);
        let ending = segmenter.push(&vec![0; RATE * 2], HOP).remove(0);
        let (window, force) = super::schedule_vad_window(&mut segmenter, ending, super::VadDecision::SpeechEnded).unwrap();
        assert_eq!(window.offset_ms, 1_500);
        assert!(force);
        let next = segmenter.push(&vec![1_000; RATE * 2], HOP).remove(0);
        assert_eq!(next.offset_ms, 5_500);
    }

    #[test]
    fn backend_events_exclude_detecting_and_absent_translation() {
        assert_eq!(backend_event("asr", BackendStatus::Metal), serde_json::json!({
            "type": "local.backend", "stage": "asr", "backend": "metal"
        }));
        assert!(initial_backend_events(BackendStatus::Detecting, None).is_empty());
        assert!(initial_backend_events(BackendStatus::Detecting, Some(BackendStatus::Detecting)).is_empty());
        assert_eq!(initial_backend_events(BackendStatus::Metal, None), vec![backend_event("asr", BackendStatus::Metal)]);
        assert_eq!(initial_backend_events(BackendStatus::Metal, Some(BackendStatus::Cpu)).len(), 2);
    }

    #[test]
    fn translation_group_keeps_source_fragments_and_translates_one_phrase() {
        let now = Instant::now();
        let mut group = PendingGroup::new("local-1".into(), now);
        for (index, text) in ["so that's where I went to school", "for MIT", "for bachelors, masters and PhD"]
            .into_iter().enumerate()
        {
            let hints = if index == 1 {
                vec![("MIT".into(), "麻省理工學院".into())]
            } else {
                Vec::new()
            };
            group.absorb(
                SubtitleSegment {
                    start_ms: index as i64 * 1_000,
                    end_ms: (index as i64 + 1) * 1_000,
                    text: text.into(),
                },
                hints,
                None,
                index as i64 * 1_000,
                (index as i64 + 1) * 1_000,
            );
        }
        assert_eq!(group.display_text(), "so that's where I went to school\nfor MIT\nfor bachelors, masters and PhD");
        assert_eq!(group.translation_text(), "so that's where I went to school for MIT for bachelors, masters and PhD");
        assert_eq!(group.parts[1].start_ms, 1_000);
        assert_eq!(group.hints, vec![("MIT".into(), "麻省理工學院".into())]);
        assert!(group.ready(now, TranslationPace::Fast));
    }

    #[test]
    fn translation_group_flushes_on_sentence_or_two_second_timeout() {
        let now = Instant::now();
        let mut group = PendingGroup::new("local-1".into(), now);
        group.absorb(SubtitleSegment { start_ms: 0, end_ms: 1_000, text: "for MIT".into() }, Vec::new(), None, 0, 1_000);
        assert!(!group.ready(now + Duration::from_millis(1_999), TranslationPace::Fast));
        assert!(group.ready(now + Duration::from_secs(2), TranslationPace::Fast));
        group.absorb(SubtitleSegment { start_ms: 1_000, end_ms: 2_000, text: "for a PhD.".into() }, Vec::new(), None, 1_000, 2_000);
        assert!(group.ready(now, TranslationPace::Fast));
    }

    #[test]
    fn complete_pace_keeps_an_unfinished_group_across_a_window_until_four_seconds() {
        let now = Instant::now();
        let mut group = PendingGroup::new("local-1".into(), now);
        group.absorb(SubtitleSegment { start_ms: 0, end_ms: 1_000, text: "And many of".into() }, Vec::new(), None, 0, 1_000);
        assert!(group.flush_on_window(TranslationPace::Fast));
        assert!(!group.flush_on_window(TranslationPace::Complete));
        assert!(!group.ready(now + Duration::from_secs(3), TranslationPace::Complete));
        assert!(group.ready(now + Duration::from_secs(4), TranslationPace::Complete));
    }

    #[test]
    fn raw_overlap_dedup_precedes_glossary_correction() {
        let matcher = GlossaryMatcher::new(&[GlossaryEntry {
            source: "LoRA".into(), aliases: vec!["Loari".into()],
            target: "低秩适配".into(), target_lang: "zh".into(),
        }], "zh").unwrap();
        let raw = trim_repeated_prefix("about Loari", "about Loari and GGUF");
        assert_eq!(raw, "and GGUF");
        let corrected = matcher.apply("Loari and GGUF");
        assert_eq!(corrected.text, "LoRA and GGUF");
        assert_eq!(corrected.hints.len(), 1);
    }

    #[test]
    fn repeated_prefix_is_trimmed_without_losing_new_words() {
        assert_eq!(trim_repeated_prefix("optimizations.", "optimizations. Tested CUDA presets"), "Tested CUDA presets");
        assert_eq!(trim_repeated_prefix("into GGUF packages.", "GGUF packages."), "");
        assert_eq!(trim_repeated_prefix("前面的人工智能", "人工智能技術正在發展"), "技術正在發展");
        assert_eq!(trim_repeated_prefix("previous sentence", "new sentence"), "new sentence");
    }

    #[test]
    fn overlap_does_not_reemit_short_committed_words() {
        assert_eq!(
            trim_repeated_prefix("for bachelors, masters and PhD", "PhD."),
            ""
        );
        assert_eq!(
            trim_repeated_prefix("what do you want to be when you grow up?", "up."),
            ""
        );
        assert_eq!(trim_repeated_prefix("And", "And we made a big bet"), "we made a big bet");
        assert_eq!(trim_repeated_prefix("人工", "工業"), "工業");
    }

    #[test]
    fn timestamp_jitter_does_not_discard_a_new_sentence() {
        let sentence = SubtitleSegment { start_ms: 16_000, end_ms: 19_000, text: "Performance modes".into() };
        assert!(committable(&sentence, 16_400, 24_000));
        let mostly_repeated = SubtitleSegment { start_ms: 4_000, end_ms: 9_600, text: "old text".into() };
        assert!(!committable(&mostly_repeated, 9_260, 18_000));
        let unfinished = SubtitleSegment { start_ms: 20_000, end_ms: 24_000, text: "unfinished".into() };
        assert!(!committable(&unfinished, 19_000, 22_000));
    }

    #[test]
    fn silent_tail_does_not_create_a_final_asr_window() {
        let mut segmenter = SpeechSegmenter::default();
        segmenter.push(&vec![80; RATE * 10], HOP);
        assert!(segmenter.flush().is_none());
        let mut audible = SpeechSegmenter::default();
        audible.push(&vec![300; RATE * 10], HOP);
        assert!(audible.flush().is_some());
        let mut brief_voice = vec![80; RATE * 10];
        brief_voice[RATE * 4..RATE * 4 + RATE / 5].fill(300);
        let mut quiet_with_voice = SpeechSegmenter::default();
        quiet_with_voice.push(&brief_voice, HOP);
        assert!(quiet_with_voice.flush().is_some());
    }

    #[test]
    fn live_capture_uses_a_longer_step_until_the_queue_drains() {
        let mut catching_up = false;
        assert_eq!(hop_for_queue(0, true, &mut catching_up), HOP);
        assert_eq!(hop_for_queue(20, true, &mut catching_up), HOP * 2);
        assert_eq!(hop_for_queue(8, true, &mut catching_up), HOP * 2);
        assert_eq!(hop_for_queue(5, true, &mut catching_up), HOP);
        assert_eq!(hop_for_queue(200, false, &mut catching_up), HOP);
    }

    #[test]
    fn changing_steps_reduces_repeated_windows_without_gaps() {
        let mut segmenter = SpeechSegmenter::default();
        let mut windows = Vec::new();
        for second in 0..40 {
            let hop = if second < 20 { HOP } else { HOP * 2 };
            windows.extend(segmenter.push(&vec![1_000; RATE], hop));
        }
        windows.push(segmenter.flush().unwrap());
        assert!(windows.len() < 21);
        assert!(windows.windows(2).all(|pair| {
            pair[1].offset_ms <= pair[0].offset_ms + (pair[0].samples.len() * 1000 / RATE) as i64
        }));
        let last = windows.last().unwrap();
        assert_eq!(last.offset_ms + (last.samples.len() * 1000 / RATE) as i64, 40_000);
    }

    #[test]
    fn one_asr_window_does_not_emit_a_long_repetition_loop() {
        let texts = [
            "I was a student in the U.S.",
            "I was a student in the U.S.",
            "and I was a student in the U.S.",
            "and I was a student in the U.S.",
            "So when I was a young student, that is what I studied.",
        ];
        let segments = texts.iter().enumerate().map(|(i, text)| SubtitleSegment {
            start_ms: (i * 2_000) as i64,
            end_ms: ((i + 1) * 2_000) as i64,
            text: (*text).into(),
        }).collect();
        let kept = collapse_repeated_asr_segments(segments);
        assert_eq!(kept.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), vec![texts[0], texts[4]]);
    }

    #[test]
    fn three_repeats_and_short_callouts_remain_visible() {
        let texts = ["I was a student in the U.S.", "I was a student in the U.S.", "I was a student in the U.S.", "AMD", "AMD", "AMD"];
        let segments = texts.iter().enumerate().map(|(i, text)| SubtitleSegment {
            start_ms: (i * 1_000) as i64,
            end_ms: ((i + 1) * 1_000) as i64,
            text: (*text).into(),
        }).collect();
        let kept = collapse_repeated_asr_segments(segments);
        assert_eq!(kept.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), texts);
    }

    #[test]
    fn a_different_leading_word_does_not_turn_a_phrase_into_a_duplicate() {
        let texts = [
            "high performance computing",
            "very high performance computing",
            "high performance computing",
        ];
        let segments = texts.iter().enumerate().map(|(i, text)| SubtitleSegment {
            start_ms: (i * 1_000) as i64,
            end_ms: ((i + 1) * 1_000) as i64,
            text: (*text).into(),
        }).collect();
        let kept = collapse_repeated_asr_segments(segments);
        assert_eq!(kept.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), texts);
    }
}
