//! Hearing who is speaking while the transcription happens somewhere else.
//!
//! Cloud mode sends the microphone straight to the server, so the app never decides where a
//! sentence begins. It can still listen on its own: a copy of the same audio goes through the
//! local embedding engine, and the labels that come out are matched to the server's sentences
//! by position (see `span_match`).
//!
//! The copy must never slow the uplink down. The capture side `try_send`s into a small queue;
//! when that queue is full the chunk is dropped and counted. Missing a window costs one
//! unnamed sentence — blocking the microphone stream would cost the whole session.

use super::commands::EMBED_RATE;
use super::roster::Roster;
use super::span_match::SpeakerLabel;
use super::{pcm_to_f32, roster_dir};
use crate::config::{ExecutionMode, Settings};
use crate::local::SpeakerEngine;
use crate::resample::Resampler;
use crate::AppState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// One piece of the microphone, stamped with where it sits on the session's audio clock.
///
/// The sender counts the samples it has already passed on, so a chunk dropped here cannot
/// move the clock for the chunks that survive.
pub struct SpkChunk {
    pub start_ms: u64,
    pub samples: Vec<i16>,
}

/// Labels kept for one session. A conversation produces roughly one per second, and only the
/// last few minutes can still line up with a sentence the server sends.
const MAX_LABELS: usize = 600;

/// How many chunks may wait for the listening thread before one is skipped. Each holds a
/// few tens of milliseconds of audio.
const QUEUE_CHUNKS: usize = 32;

/// How much audio to judge at once. Long enough to carry a voice, short enough that a label
/// lands close to the sentence it came from.
const WINDOW_MS: u64 = 1_000;

/// Start the listening thread and return the queue it reads, or `None` when this session
/// needs no listening — local mode already labels every window it transcribes.
pub fn start(app: &AppHandle, settings: &Settings, stop: Arc<AtomicBool>) -> Option<SyncSender<SpkChunk>> {
    if !settings.speaker_enabled || settings.mode != ExecutionMode::Remote {
        return None;
    }
    // A bounded queue is the point: `try_send` on a full one is how the capture side skips a
    // window instead of waiting for the listener to catch up.
    let (tx, rx) = mpsc::sync_channel::<SpkChunk>(QUEUE_CHUNKS);
    let thread_app = app.clone();
    let thread_settings = settings.clone();
    std::thread::Builder::new()
        .name("speaker-cloud".into())
        .spawn(move || listen(&thread_app, &thread_settings, rx, stop))
        .ok()?;
    Some(tx)
}

fn listen(app: &AppHandle, settings: &Settings, rx: Receiver<SpkChunk>, stop: Arc<AtomicBool>) {
    // Either half failing costs only this feature: the session runs without speaker labels,
    // and the reason is said out loud so the settings page is not left guessing.
    let model_dir = match super::commands::model_dir(app, settings) {
        Ok(dir) => dir,
        Err(error) => return say(app, &error),
    };
    let mut engine = match SpeakerEngine::load(
        std::path::Path::new(&model_dir),
        settings.effective_threshold() as f64,
    ) {
        Ok(engine) => engine,
        Err(error) => return say(app, &error),
    };
    // Read once per session. Editing the library mid-session is rare; the next session picks
    // it up, and the roster is only ever consulted for a name, never written.
    let roster = roster_dir(app)
        .ok()
        .and_then(|dir| Roster::load(&dir).ok())
        .unwrap_or_else(Roster::empty);
    let Some(state) = app.try_state::<AppState>() else { return };
    if let Ok(mut labels) = state.cloud_labels.lock() {
        labels.clear();
    }

    let mut resampler = Resampler::new(settings.sample_rate(), EMBED_RATE);
    let mut resized: Vec<i16> = Vec::new();
    let mut window: Vec<f32> = Vec::new();
    let mut window_start: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        let Ok(chunk) = rx.recv() else { break };
        resized.clear();
        resampler.push(&pcm_to_f32(&chunk.samples), &mut resized);
        let end_ms = chunk.start_ms + ms_of_i16(&resized);
        if window.is_empty() {
            window_start = chunk.start_ms;
        }
        window.extend_from_slice(&pcm_to_f32(&resized));
        if ms_of(&window) < WINDOW_MS {
            continue;
        }

        let heard = std::mem::take(&mut window);
        let label = engine.label(&heard, &roster);
        // With no model loaded there is nothing to say about this window. Recording an empty label
        // would let it win the span lookup and hide a good neighbour's name.
        if label.is_empty() {
            continue;
        }
        // The window goes into the segment table too, so a cloud line can be named by hand
        // exactly like a local one.
        let segment_id = state
            .speaker_segments
            .lock()
            .map(|mut table| table.push(&label, window_start, end_ms, heard.clone(), end_ms))
            .unwrap_or(0);
        if let Ok(mut labels) = state.cloud_labels.lock() {
            labels.push(SpeakerLabel { start_ms: window_start, end_ms, label, segment_id });
            if labels.len() > MAX_LABELS {
                labels.remove(0);
            }
        }
    }
}

/// How long a buffer of 16 kHz samples is, in milliseconds.
fn ms_of(samples: &[f32]) -> u64 {
    samples.len() as u64 * 1_000 / EMBED_RATE as u64
}

fn ms_of_i16(samples: &[i16]) -> u64 {
    samples.len() as u64 * 1_000 / EMBED_RATE as u64
}

fn say(app: &AppHandle, reason: &str) {
    crate::realtime::note(app, "warn", format!("講者辨識未啟動：{reason}"));
}
