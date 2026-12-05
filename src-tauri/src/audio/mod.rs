//! Live capture: microphones, and system audio where the platform allows it.
//!
//! "Record what the speakers play" is the same cpal call everywhere — `build_input_stream`
//! on an *output* device — but the backends get there differently:
//!
//! - **Windows / WASAPI**: cpal adds `AUDCLNT_STREAMFLAGS_LOOPBACK` when the endpoint is a
//!   render device. Works on any supported Windows version.
//! - **macOS / CoreAudio**: for a device with no input, cpal creates a Core Audio *process
//!   tap* plus a private aggregate device. Needs macOS 14.4+, and the app bundle must carry
//!   `NSAudioCaptureUsageDescription` (see `Info.plist`) — without it TCC denies access
//!   *silently*, handing back perfectly valid buffers full of zeros. cpal 0.17's own tap
//!   never starts (also silence), so we build the tap ourselves: [`tap`].
//! - **Linux / ALSA**: there is no loopback flag, and the monitor sources that would serve
//!   the purpose belong to PulseAudio/PipeWire, which ALSA does not enumerate. cpal
//!   therefore cannot reach them at all, so system audio here does not go through cpal: see
//!   [`pulse`], which asks the sound server directly. Only when no sound server
//!   answers does the old story hold — no system-audio entries, route it in pavucontrol.
//!
//! When we speak the translation ourselves, system audio must leave our own voice out or it
//! gets translated again. `exclude_self` asks for that: Windows switches to process loopback
//! ([`wasapi`]), macOS to a tap that lists our process as excluded ([`tap`]).
//! Linux has no such filter, so the frontend does not offer speaking with system audio there.

// AAudio is the only thing this module speaks and its one call site is android-only, but it is
// compiled on desktop too so the tests in it keep running where CI can see them.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
// The mixer needs no device, so it is compiled everywhere the app can capture audio.
pub(crate) mod mix;
// PulseAudio monitoring forks pactl/parec on desktop Linux; Android uses AAudio.
#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod pulse;
#[cfg(target_os = "macos")]
mod tap;
#[cfg(windows)]
mod wasapi;

use anyhow::{anyhow, Result};
use serde::Serialize;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use std::path::PathBuf;
use tokio::sync::mpsc::Sender;

use crate::resample::{chunk_samples, downmix, Resampler};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub loopback: bool,
}

const MIC: &str = "mic";
const SYS: &str = "sys";

/// A capture that died: which side it was (`None` when that is not known) and what happened.
pub type CaptureError = (Option<mix::Side>, String);

/// The handler a capture calls when it dies. It is an `Arc` because the cpal error callback and
/// the capture loop each keep one, and both have to reach the same place.
pub type CaptureErrorHandler = std::sync::Arc<dyn Fn(CaptureError) + Send + Sync + 'static>;

/// Whether this machine can capture what the speakers are playing. See the module docs.
///
/// A function, not a constant, because on Linux the answer is a runtime one: it depends on
/// a sound server being up, which can change while the app is open. Elsewhere it folds to a
/// compile-time fact.
pub fn loopback_supported() -> bool {
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        pulse::available()
    }
    #[cfg(target_os = "android")]
    { true } // The native bridge further gates AudioPlaybackCapture on Android 10+.
    #[cfg(all(not(target_os = "android"), not(target_os = "linux")))]
    {
        cfg!(any(target_os = "windows", target_os = "macos"))
    }
}
/// `DeviceId`'s own Display already contains ':', so separate our prefix with something else.
const SEP: char = '|';

/// cpal's `DeviceId` is stable across reboots and reconnects; the display name is not
/// (two identical headsets report the same name), so match on the id and show the name.
fn describe(d: &cpal::Device, kind: &str) -> Option<DeviceInfo> {
    let id = d.id().ok()?.to_string();
    let name = d.description().ok()?.name().to_string();
    Some(DeviceInfo { id: format!("{kind}{SEP}{id}"), name, loopback: kind == SYS })
}

pub fn list_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let mut out = Vec::new();

    if let Ok(devices) = host.input_devices() {
        out.extend(devices.filter_map(|d| describe(&d, MIC)));
    }
    if let Some(default) = host.default_input_device().and_then(|d| describe(&d, MIC)) {
        if !out.iter().any(|d| d.id == default.id) { out.insert(0, default); }
    }
    #[cfg(target_os = "android")]
    out.push(DeviceInfo { id: "sys|android".into(), name: "Android playback audio".into(), loopback: true });
    // Listing output devices where loopback is impossible would only offer the user streams
    // that fail to build.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    out.extend(pulse::monitors().into_iter().map(|m| DeviceInfo {
        id: format!("{SYS}{SEP}{}", m.name),
        name: m.label,
        loopback: true,
    }));
    #[cfg(all(not(target_os = "android"), not(target_os = "linux")))]
    if loopback_supported() {
        if let Ok(devices) = host.output_devices() {
            out.extend(devices.filter_map(|d| describe(&d, SYS)));
        }
    }
    out
}

/// How long to wait before each reconnect attempt, after a capture device disappears. Both
/// capture paths share this table so a device that vanishes is retried the same way on either.
pub(crate) fn reconnect_delays() -> [Duration; 3] {
    [Duration::from_millis(300), Duration::from_secs(1), Duration::from_secs(2)]
}

/// Best guess for the initial UI selection: default mic, else default output (loopback).
pub fn default_device_id(loopback: bool) -> Option<String> {
    #[cfg(target_os = "android")]
    if loopback { return Some("sys|android".into()); }
    let host = cpal::default_host();
    if !loopback {
        return host.default_input_device().and_then(|d| describe(&d, MIC)).map(|d| d.id);
    }

    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        // Fall back to the first monitor: `pactl get-default-sink` can name a sink whose
        // monitor is not actually offered (a just-removed device), and an id that matches
        // nothing leaves the picker looking empty.
        let all = pulse::monitors();
        let preferred = pulse::default_monitor()
            .filter(|n| all.iter().any(|m| &m.name == n))
            .or_else(|| all.first().map(|m| m.name.clone()))?;
        Some(format!("{SYS}{SEP}{preferred}"))
    }
    #[cfg(any(target_os = "android", not(target_os = "linux")))]
    {
        if !loopback_supported() {
            return None;
        }
        host.default_output_device().and_then(|d| describe(&d, SYS)).map(|d| d.id)
    }
}

fn find(id: &str) -> Result<(cpal::Device, cpal::SupportedStreamConfig)> {
    let host = cpal::default_host();
    let (prefix, target) = id
        .split_once(SEP)
        .ok_or_else(|| anyhow!("bad device id: {id}"))?;
    let loopback = prefix == SYS;

    let mut devices: Box<dyn Iterator<Item = cpal::Device>> = if loopback {
        Box::new(host.output_devices()?)
    } else {
        Box::new(host.input_devices()?)
    };
    // AAudio's default is a routing sentinel (id -1), not one of AudioManager's
    // enumerated hardware ids. It is valid to open even when absent from the list.
    let default = if loopback { host.default_output_device() } else { host.default_input_device() };
    let device = default.into_iter().chain(devices.by_ref())
        .find(|d| d.id().map(|i| i.to_string() == target).unwrap_or(false))
        .ok_or_else(|| anyhow!("audio device is no longer available"))?;

    // A render endpoint has no *input* config; its mix format is the output config, and that
    // is exactly what the loopback stream delivers.
    let config = if loopback { device.default_output_config()? } else { device.default_input_config()? };
    Ok((device, config))
}

/// Which capture a device id stands for. The prefix is the only mark an id carries, and it is
/// written by [`describe`] in this module, so this is the matching read of it.
pub fn side_of_id(id: &str) -> Option<mix::Side> {
    let (kind, _) = id.split_once(SEP)?;
    match kind {
        _ if kind == MIC => Some(mix::Side::Near),
        _ if kind == SYS => Some(mix::Side::Far),
        _ => None,
    }
}

/// Whether the two chosen endpoints are genuinely two devices. One USB conference speakerphone
/// is a single Core Audio device heard in both directions, so its `mic|` and `sys|` ids differ
/// only by the prefix - and recognising it twice would write the same sentence twice.
pub fn endpoints_differ(mic_id: &str, sys_id: &str) -> bool {
    fn endpoint(id: &str) -> &str {
        id.split_once(SEP).map_or(id, |(_, rest)| rest)
    }
    !mic_id.is_empty() && !sys_id.is_empty() && endpoint(mic_id) != endpoint(sys_id)
}

/// Starts capture on its own thread (cpal streams are `!Send` on Windows) and returns once
/// the stream is actually running, so the caller learns about device errors immediately.
pub fn start(
    id: &str,
    rate: u32,
    tx: Sender<PathFrame>,
    level: InputLevel,
    dropped: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    exclude_self: bool,
    recording_path: Option<PathBuf>,
    on_error: CaptureErrorHandler,
    on_recording: impl FnOnce(Result<PathBuf>) + Send + 'static,
) -> Result<Option<std::thread::JoinHandle<()>>> {
    // The label comes from the endpoint the frontend picked, taken before any rewriting below:
    // on macOS a system capture becomes one of our tap's input devices, and that id would
    // report the far end as this side.
    let side = side_of_id(id);

    #[cfg(target_os = "android")]
    {
        let _ = (dropped, recording_path, on_error, on_recording);
        return android::start(rate, side, tx, level, stop).map(|_| None);
    }
    // Linux system audio never reaches cpal — it is a `parec` pipe, which owns its own
    // thread and reports failure synchronously already.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    if let Some(source) = id.strip_prefix(SYS).and_then(|r| r.strip_prefix(SEP)) {
        let _ = dropped;
        let _ = (recording_path, on_error, on_recording);
        pulse::start(source, rate, side, tx, level, stop)?;
        return Ok(None);
    }

    #[cfg(windows)]
    if exclude_self && is_default_output(id) {
        let pipe = Pipe::new(wasapi::RATE, wasapi::CHANNELS as usize, rate, side, tx, level, dropped);
        return wasapi::start(pipe, stop, recording_path, on_error, on_recording).map(Some);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = exclude_self;

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let id = id.to_string();

    let handle = std::thread::spawn(move || {
        // macOS: system audio always goes through our own tap — cpal 0.17's loopback leaves
        // tap auto-start off and records silence. The tap has to outlive the stream.
        #[cfg(target_os = "macos")]
        let (_tap, id) = match id
            .strip_prefix(SYS)
            .and_then(|r| r.strip_prefix(SEP))
            .map(|output| tap::Tap::new(output, exclude_self))
        {
            None => (None, id),
            Some(Ok(tap)) => {
                let id = format!("{MIC}{SEP}{}", tap.device_id);
                (Some(tap), id)
            }
            Some(Err(e)) => {
                let _ = ready_tx.send(Err(e.to_string()));
                return;
            }
        };

        let failure = StreamFailure::new();
        let mut capture = Capture::new(rate, side, tx, level, dropped, recording_path);
        let mut current_id = id.clone();
        let mut stream = match capture.open(&current_id, &failure).and_then(play) {
            Ok(stream) => stream,
            Err(error) => {
                let _ = ready_tx.send(Err(error.to_string()));
                return;
            }
        };
        let _ = ready_tx.send(Ok(()));

        let mut attempt = 0usize;
        let mut on_recording = Some(on_recording);
        loop {
            while !stop.load(Ordering::Relaxed) && !failure.died() {
                std::thread::sleep(Duration::from_millis(60));
            }
            if stop.load(Ordering::Relaxed) { break; }
            // The stream died. Windows can put the system path back on an output device - the
            // default may have moved, or the same endpoint may come back on its own. A
            // microphone that was unplugged is simply gone.
            let message = failure.take().unwrap_or_else(|| "The audio device stopped".to_string());
            if retry_target(&current_id, default_output_id().as_deref()).is_none() {
                on_error((side, message));
                break;
            }
            // The recording was written with the first device's format, and another device can
            // have another one, so the recording ends here. The user is told: a recording that
            // stops in the middle of a meeting is otherwise invisible.
            if let Some(result) = capture.close_recording() {
                crate::diagnostics::note("capture.recording closed because the device changed");
                on_error((None, "The recording ended when the audio device changed".to_string()));
                if let Some(report) = on_recording.take() { report(result); }
            }
            let mut rebuilt: Option<(cpal::Stream, String)> = None;
            let mut reopen_error = String::new();
            while attempt < reconnect_delays().len() {
                let delay = reconnect_delays()[attempt];
                attempt += 1;
                if wait_or_stop(delay, &stop) { break; }
                failure.reset();
                // The machine may have chosen another default while we were waiting.
                let target = retry_target(&current_id, default_output_id().as_deref())
                    .unwrap_or_else(|| current_id.clone());
                match capture.open(&target, &failure).and_then(play) {
                    Ok(new_stream) => { rebuilt = Some((new_stream, target)); break; }
                    Err(error) => { reopen_error = error.to_string(); failure.report(reopen_error.clone()); }
                }
            }
            let Some((new_stream, target)) = rebuilt else {
                // The user pressing Stop in the middle of the waiting is not a device failure.
                if stop.load(Ordering::Relaxed) { break; }
                let detail = if reopen_error.is_empty() {
                    message
                } else {
                    format!("{message}; opening it again said: {reopen_error}")
                };
                on_error((side, detail));
                break;
            };
            stream = new_stream;
            current_id = target;
            crate::diagnostics::note(&format!("capture.reconnected attempt={attempt} device={current_id}"));
        }
        drop(stream);
        if let Some(finish) = capture.finish.take() {
            if let Some(report) = on_recording.take() { report(finish.complete()); }
        }
    });

    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| anyhow!("audio device did not start within 10s"))?
        .map_err(|e| anyhow!(e))?;
    Ok(Some(handle))
}

/// Starts a stream that is already built.
fn play(stream: cpal::Stream) -> Result<cpal::Stream> {
    stream.play()?;
    Ok(stream)
}

/// How the capture thread hears that its stream died. The callback cannot report the error
/// itself: the stream may be rebuilt, and a device that came back is not an error the user
/// has to see.
#[derive(Clone)]
struct StreamFailure {
    died: Arc<AtomicBool>,
    message: Arc<std::sync::Mutex<Option<String>>>,
}

impl StreamFailure {
    fn new() -> Self {
        Self {
            died: Arc::new(AtomicBool::new(false)),
            message: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    fn report(&self, message: String) {
        if let Ok(mut guard) = self.message.lock() { *guard = Some(message); }
        self.died.store(true, Ordering::Relaxed);
    }

    fn died(&self) -> bool {
        self.died.load(Ordering::Relaxed)
    }

    fn reset(&self) {
        self.died.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.message.lock() { *guard = None; }
    }

    fn take(&self) -> Option<String> {
        self.message.lock().ok().and_then(|mut guard| guard.take())
    }
}

/// What a capture keeps while its stream may be rebuilt: the sender has to outlive a rebuild
/// (when the old pipe goes, the session reads that as "the path ended"), and the recording
/// belongs to the device that started it.
struct Capture {
    /// Kept alive for the whole capture: the pipe that carries the audio is rebuilt with the
    /// stream, and its sender going away would end the path in the session.
    _tx: Sender<PathFrame>,
    rate: u32,
    side: Option<mix::Side>,
    level: InputLevel,
    dropped: Arc<AtomicU64>,
    recording_path: Option<PathBuf>,
    /// The recording writer, until the capture ends or the device changes.
    finish: Option<crate::recording::Finish>,
    /// The tap the audio callback writes into. It is taken out when the recording is closed.
    tap: Arc<std::sync::Mutex<Option<crate::recording::Tap>>>,
    /// Set once the recording is closed, so a rebuilt stream does not start a second one.
    recording_done: bool,
}

impl Capture {
    fn new(
        rate: u32,
        side: Option<mix::Side>,
        tx: Sender<PathFrame>,
        level: InputLevel,
        dropped: Arc<AtomicU64>,
        recording_path: Option<PathBuf>,
    ) -> Self {
        Self {
            _tx: tx,
            rate,
            side,
            level,
            dropped,
            recording_path,
            finish: None,
            tap: Arc::new(std::sync::Mutex::new(None)),
            recording_done: false,
        }
    }

    /// Opens a stream on the device. The pipe is built for this device's format, so a device
    /// with another format gets its own pipe; the sender stays the same, so the session keeps
    /// hearing this path.
    fn open(&mut self, id: &str, failure: &StreamFailure) -> Result<cpal::Stream> {
        let (device, supported) = find(id)?;
        let sample_format = supported.sample_format();
        let channels = supported.channels() as usize;
        let in_rate = supported.sample_rate();
        let config: cpal::StreamConfig = supported.into();

        let mut pipe = Pipe::new(
            in_rate,
            channels,
            self.rate,
            self.side,
            self._tx.clone(),
            self.level.clone(),
            self.dropped.clone(),
        );
        if self.finish.is_none() && !self.recording_done {
            if let Some(path) = self.recording_path.clone() {
                let (tap, finish) = crate::recording::start(path, in_rate, channels as u16)?;
                if let Ok(mut guard) = self.tap.lock() { *guard = Some(tap); }
                self.finish = Some(finish);
            }
        }
        let tap = self.tap.clone();
        // The tap is behind a Mutex so a reconnect can take it out and finish the file while
        // this callback is still running. Inside the callback the lock is only ever held for
        // the length of one frame, and only this thread and an open/close take it, so the
        // audio thread never waits on it in practice.
        let sink = move |frames: &[f32]| {
            if let Ok(mut guard) = tap.lock() {
                if let Some(tap) = guard.as_mut() { tap.feed(frames); }
            }
            pipe.feed(frames);
        };

        let stream = match sample_format {
            SampleFormat::F32 => typed::<f32>(&device, &config, sink, failure.clone()),
            SampleFormat::I16 => typed::<i16>(&device, &config, sink, failure.clone()),
            SampleFormat::U16 => typed::<u16>(&device, &config, sink, failure.clone()),
            SampleFormat::I32 => typed::<i32>(&device, &config, sink, failure.clone()),
            SampleFormat::I8 => typed::<i8>(&device, &config, sink, failure.clone()),
            other => Err(anyhow!("unsupported sample format: {other}")),
        };
        match stream {
            Ok(stream) => Ok(stream),
            Err(error) => {
                // The recording was started for a stream that never opened.
                if let Some(finish) = self.finish.take() { finish.abort(); }
                if let Ok(mut guard) = self.tap.lock() { *guard = None; }
                Err(error)
            }
        }
    }

    /// Ends the recording: its format belongs to the device that started it, so a new device
    /// cannot keep writing into the same file.
    fn close_recording(&mut self) -> Option<Result<PathBuf>> {
        self.recording_done = true;
        let finish = self.finish.take()?;
        let tap = self.tap.lock().ok().and_then(|mut guard| guard.take());
        Some(match tap {
            Some(tap) => crate::recording::close(tap, finish),
            None => {
                finish.abort();
                Err(anyhow!("the recording was already closed"))
            }
        })
    }
}

/// The device to open after the captured one died. Only the system path is reopened: a
/// microphone that was unplugged is gone. Reopening follows the default output when the
/// machine has moved on, and otherwise tries the same endpoint again - cpal reports both an
/// invalidated endpoint and one momentarily taken by an exclusive-mode app as a lost device,
/// and both of those clear by themselves.
fn retry_target(current: &str, default: Option<&str>) -> Option<String> {
    // Following the default output is Windows behaviour; other platforms end the path where
    // cpal says the device died.
    if !cfg!(windows) {
        return None;
    }
    let (kind, _) = current.split_once(SEP)?;
    if kind != SYS {
        return None;
    }
    Some(default.unwrap_or(current).to_string())
}

/// The default output, in the id form the picker uses (`sys|<endpoint>`).
fn default_output_id() -> Option<String> {
    default_device_id(true)
}

/// Waits for the delay, but a stop request cuts it short. Returns true when the wait was cut
/// short.
pub(crate) fn wait_or_stop(delay: Duration, stop: &AtomicBool) -> bool {
    let deadline = std::time::Instant::now() + delay;
    loop {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether `id` is the system-audio entry for the default output — the device we play on.
#[cfg(windows)]
fn is_default_output(id: &str) -> bool {
    let Some(target) = id.strip_prefix(SYS).and_then(|r| r.strip_prefix(SEP)) else {
        return false;
    };
    cpal::default_host()
        .default_output_device()
        .and_then(|d| d.id().ok())
        .is_some_and(|d| d.to_string() == target)
}

fn typed<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut sink: impl FnMut(&[f32]) + Send + 'static,
    failure: StreamFailure,
) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let mut scratch: Vec<f32> = Vec::new();
    let stream = device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _| {
            scratch.clear();
            scratch.extend(data.iter().map(|&s| f32::from_sample(s)));
            sink(&scratch);
        },
        // A dead input stream used to be printed to stderr, which a windowed app never shows:
        // the capture was simply gone and the session said nothing about it. The capture thread
        // hears about it now and decides whether the device can be replaced.
        move |e| failure.report(format!("Audio stream error: {e}")),
        None,
    )?;
    Ok(stream)
}

/// One chunk from either path, or the news that one of them has ended. The pairing rules are
/// data instead of device callbacks so they can be tested without a microphone on the machine.
#[derive(Debug)]
pub enum PathEvent {
    Mic(Vec<i16>),
    Sys(Vec<i16>),
    MicEnded,
    SysEnded,
}

/// One path's audio, marked with the path it came from, as it reaches the recogniser.
///
/// `side: None` means the session cannot say: an audio file has one track, and a cloud session
/// is fed the mix. With two capture paths running, each frame is the balanced audio of exactly
/// one of them, which is what lets a line be attributed without comparing energies afterwards.
pub struct PathFrame {
    pub side: Option<mix::Side>,
    pub samples: Vec<i16>,
}

/// Where the capture layer's audio goes. A meeting can be recognised as one mixed stream (the
/// cloud protocol, and every session that predates per-path recognition) or as the two paths
/// separately; the meter and the stereo file see the mix either way. Both sinks take the same
/// frame so the session has one queue type whatever the source is - a mixed frame simply has
/// no side to name.
#[derive(Default)]
pub struct Sinks {
    pub mixed: Option<Sender<PathFrame>>,
    pub paths: Option<Sender<PathFrame>>,
}

/// Pair the two paths into the chunks the model hears and keep both sides on the session's
/// side timeline, in order.
///
/// A path that has ended is answered with silence from then on, so the surviving side pairs
/// immediately instead of waiting for the mixer's tolerance window: unplugging one source
/// neither stops the other nor loses what the microphone had already said.
pub fn run_paths(
    events: impl IntoIterator<Item = PathEvent>,
    mixer: &mut mix::Mixer,
    sides: &mut mix::Sides,
) -> Vec<mix::MixedChunk> {
    let mut out = Vec::new();
    let (mut mic_gone, mut sys_gone) = (false, false);
    for event in events {
        let mut keep = |chunk: mix::MixedChunk| {
            sides.push(chunk.start_ms, &chunk.mic_balanced, &chunk.sys_balanced);
            out.push(chunk);
        };
        match event {
            PathEvent::Mic(chunk) => {
                if let Some(emitted) = mixer.push_mic(&chunk) {
                    keep(emitted);
                }
                if sys_gone {
                    if let Some(emitted) = mixer.push_sys(&vec![0i16; chunk.len()]) {
                        keep(emitted);
                    }
                }
            }
            PathEvent::Sys(chunk) => {
                if let Some(emitted) = mixer.push_sys(&chunk) {
                    keep(emitted);
                }
                if mic_gone {
                    if let Some(emitted) = mixer.push_mic(&vec![0i16; chunk.len()]) {
                        keep(emitted);
                    }
                }
            }
            PathEvent::MicEnded => {
                mic_gone = true;
                for emitted in mixer.drain() {
                    keep(emitted);
                }
            }
            PathEvent::SysEnded => {
                sys_gone = true;
                for emitted in mixer.drain() {
                    keep(emitted);
                }
            }
        }
    }
    out
}

/// Take the side timeline. A poisoned timeline only says a mixer thread died earlier; the
/// level meter asks for it sixty times a second on the interface thread and must keep
/// answering rather than take the app down with the thread that failed.
pub(crate) fn side_timeline(
    sides: &Arc<std::sync::Mutex<mix::Sides>>,
) -> std::sync::MutexGuard<'_, mix::Sides> {
    sides.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Wait on both queues, pair what arrives, and hand the model one stream until both paths have
/// closed. A path that ends is answered with silence inside `run_paths`, so the surviving one
/// keeps going.
pub(crate) async fn pump_paths(
    mic_rx: &mut tokio::sync::mpsc::Receiver<PathFrame>,
    sys_rx: &mut tokio::sync::mpsc::Receiver<PathFrame>,
    mixer: &mut mix::Mixer,
    sides: &Arc<std::sync::Mutex<mix::Sides>>,
    level: &InputLevel,
    sinks: &Sinks,
    dropped: &Arc<AtomicU64>,
    on_chunk: &mut dyn FnMut(&mix::MixedChunk),
) {
    let (mut mic_open, mut sys_open) = (true, true);
    while mic_open || sys_open {
        let event = if mic_open && sys_open {
            tokio::select! {
                chunk = mic_rx.recv() => match chunk {
                    Some(frame) => PathEvent::Mic(frame.samples),
                    None => { mic_open = false; PathEvent::MicEnded }
                },
                chunk = sys_rx.recv() => match chunk {
                    Some(frame) => PathEvent::Sys(frame.samples),
                    None => { sys_open = false; PathEvent::SysEnded }
                },
            }
        } else if mic_open {
            match mic_rx.recv().await {
                Some(frame) => PathEvent::Mic(frame.samples),
                None => { mic_open = false; PathEvent::MicEnded }
            }
        } else {
            match sys_rx.recv().await {
                Some(frame) => PathEvent::Sys(frame.samples),
                None => { sys_open = false; PathEvent::SysEnded }
            }
        };
        let ended = matches!(event, PathEvent::MicEnded | PathEvent::SysEnded);
        // One arrival per call: the mixer is what keeps a closed path in step, padding a side
        // that has fallen behind, so the surviving source stays in rhythm instead of waiting
        // for a pair that will never come.
        let events = [event];
        // The timeline is borrowed only while the pair is made; nothing that can fail runs
        // while it is held.
        let paired = {
            let mut timeline = side_timeline(sides);
            run_paths(events, mixer, &mut timeline)
        };
        for chunk in paired {
            on_chunk(&chunk);
            level.store_peak(mix::peak(&chunk.mixed));
            level.store_rms(mix::rms(&chunk.mixed));
            send_pair(chunk, sinks, dropped).await;
        }
        if ended {
            eprintln!("[audio] one of the two audio sources ended; continuing with the other");
        }
    }
}

/// Hand one paired chunk to whichever sink the session asked for.
///
/// Awaited, never `blocking_send`: the pairing loop already runs inside the runtime, and tokio
/// kills a thread that tries to borrow it again - which is how a meeting session took the whole
/// app down. The two paths are sent in their own rhythm and never summed, so the microphone's
/// words survive a loud far end; the mix is what still feeds a cloud session.
async fn send_pair(chunk: mix::MixedChunk, sinks: &Sinks, dropped: &Arc<AtomicU64>) {
    if let Some(tx) = &sinks.mixed {
        if tx.send(PathFrame { side: None, samples: chunk.mixed }).await.is_err() {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    if let Some(paths) = &sinks.paths {
        let (near, far) = (chunk.mic_balanced, chunk.sys_balanced);
        for frame in [
            PathFrame { side: Some(mix::Side::Near), samples: near },
            PathFrame { side: Some(mix::Side::Far), samples: far },
        ] {
            if paths.send(frame).await.is_err() {
                dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Bring up both capture paths and hand the model one mixed stream.
///
/// The microphone path never excludes our own voice - it is our voice - while the system path
/// honours `exclude_self` so a spoken translation is not heard back. The side timeline is
/// filled as pairs pass, which is how a line later says which side it came from. The optional
/// stereo file carries the two RAW paths (left = system, right = microphone) and is
/// deliberately NOT what the model heard: the file exists to show where the levels and the
/// bleeding are, while the model gets the balanced, gated mix.
///
/// Each path writes into its own queue and only this thread writes the session queue, so the
/// level meter reads the mix rather than whichever path spoke last.
pub fn start_mix(
    mic_id: &str,
    sys_id: &str,
    rate: u32,
    sinks: Sinks,
    level: InputLevel,
    mic_level: InputLevel,
    sys_level: InputLevel,
    dropped: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    exclude_self: bool,
    sides: Arc<std::sync::Mutex<mix::Sides>>,
    recording_path: Option<PathBuf>,
    on_error: CaptureErrorHandler,
    on_recording: impl FnOnce(Result<PathBuf>) + Send + 'static,
) -> Result<Option<std::thread::JoinHandle<()>>> {
    let (mic_tx, mut mic_rx) = tokio::sync::mpsc::channel::<PathFrame>(32);
    let (sys_tx, mut sys_rx) = tokio::sync::mpsc::channel::<PathFrame>(32);
    let mic_path = match start(
        mic_id,
        rate,
        mic_tx,
        mic_level,
        dropped.clone(),
        stop.clone(),
        false,
        None,
        on_error.clone(),
        |_| {},
    ) {
        Ok(path) => path,
        Err(error) => {
            stop.store(true, Ordering::Relaxed);
            return Err(error);
        }
    };
    let sys_path = match start(
        sys_id,
        rate,
        sys_tx,
        sys_level,
        dropped.clone(),
        stop.clone(),
        exclude_self,
        None,
        on_error.clone(),
        |_| {},
    ) {
        Ok(path) => path,
        Err(error) => {
            stop.store(true, Ordering::Relaxed);
            if let Some(path) = mic_path {
                let _ = path.join();
            }
            return Err(error);
        }
    };

    Ok(Some(std::thread::spawn(move || {
        // Both queues are heard at once so neither backs up while the other is read; a plain
        // thread is right here because this loop is meant to block for the whole session.
        tauri::async_runtime::block_on(async move {
            let mut file = match recording_path {
                Some(path) => match crate::recording::start(path, rate, 2) {
                    Ok((tap, finish)) => Some((tap, finish)),
                    Err(error) => {
                        eprintln!("[audio] the meeting recording will not be written: {error}");
                        None
                    }
                },
                None => None,
            };
            let mut mixer = mix::Mixer::new(rate);
            pump_paths(
                &mut mic_rx,
                &mut sys_rx,
                &mut mixer,
                &sides,
                &level,
                &sinks,
                &dropped,
                &mut |chunk| {
                    if let Some((tap, _)) = file.as_mut() {
                        let mut frames = Vec::with_capacity(chunk.sys.len() * 2);
                        for (system, microphone) in chunk.sys.iter().zip(chunk.mic.iter()) {
                            frames.push(*system as f32 / 32768.0);
                            frames.push(*microphone as f32 / 32768.0);
                        }
                        tap.feed(&frames);
                    }
                },
            )
            .await;
            // One hand has to let go before the other waits: the writer ends when the last
            // sender is gone, and this thread is holding it.
            if let Some((tap, finish)) = file.take() {
                on_recording(crate::recording::close(tap, finish));
            }
            // The two capture threads are stopped by the shared flag like any other session;
            // joining here would only delay the news that the session is over.
            drop(sys_path);
            drop(mic_path);
        })
    })))
}

/// Interleaved device frames -> mono -> model rate -> 100 ms chunks on the channel.
/// The input level in two forms: the peak, which the meter shows, and a smoothed RMS,
/// which says whether the input is loud enough to be heard at all.
///
/// The peak says how loud the loudest moment was; the RMS says how loud the input
/// actually is. A microphone at a low gain has a peak all over the place and an RMS
/// far below what a remote service needs — that is the one worth warning about.
#[derive(Clone, Default)]
pub struct InputLevel {
    peak: Arc<AtomicU32>,
    rms: Arc<AtomicU32>,
}

impl InputLevel {
    pub fn new() -> Self {
        Self::default()
    }

    /// The peak of the latest chunk, in 0..1.
    pub fn store_peak(&self, peak: f32) {
        self.peak.store(peak.to_bits(), Ordering::Relaxed);
    }

    /// The level of the input, smoothed so the meter and the warning do not flicker.
    /// The smoothing is over a couple of seconds, so the silence between words does not
    /// read as a muted microphone.
    pub fn store_rms(&self, rms: f32) {
        let smoothed = self.rms() * 0.95 + rms * 0.05;
        self.rms.store(smoothed.to_bits(), Ordering::Relaxed);
    }

    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }

    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms.load(Ordering::Relaxed))
    }

    pub fn reset(&self) {
        self.store_peak(0.0);
        self.store_rms(0.0);
    }
}

pub(crate) struct Pipe {
    resampler: Resampler,
    mono: Vec<f32>,
    pcm: Vec<i16>,
    chunk: usize,
    channels: usize,
    tx: Sender<PathFrame>,
    side: Option<mix::Side>,
    level: InputLevel,
    dropped: Arc<AtomicU64>,
}

impl Pipe {
    pub(crate) fn new(in_rate: u32, channels: usize, out_rate: u32, side: Option<mix::Side>, tx: Sender<PathFrame>, level: InputLevel, dropped: Arc<AtomicU64>) -> Self {
        Self {
            resampler: Resampler::new(in_rate, out_rate),
            mono: Vec::new(),
            pcm: Vec::new(),
            chunk: chunk_samples(out_rate),
            channels,
            tx,
            side,
            level,
            dropped,
        }
    }

    pub(crate) fn feed(&mut self, frames: &[f32]) {
        self.mono.clear();
        downmix(frames, self.channels, &mut self.mono);

        let peak = self.mono.iter().fold(0f32, |m, s| m.max(s.abs()));
        self.level.store_peak(peak);

        self.resampler.push(&self.mono, &mut self.pcm);
        while self.pcm.len() >= self.chunk {
            let chunk: Vec<i16> = self.pcm.drain(..self.chunk).collect();
            // The level of what is actually sent, not of the loudest instant in it: this
            // is the audio the service will hear.
            let mean = chunk.iter().map(|&s| (s as f32 / 32768.0).powi(2)).sum::<f32>()
                / chunk.len().max(1) as f32;
            self.level.store_rms(mean.sqrt());
            // Never block the audio thread: if the uplink is backed up, drop the chunk.
            if let Err(error) = self.tx.try_send(PathFrame { side: self.side, samples: chunk }) {
                if matches!(error, tokio::sync::mpsc::error::TrySendError::Full(_)) {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                break;
            }
        }
    }
}

/// The peak and the smoothed RMS of the input, for the meter and the low-level warning.
/// The two side readings are filled only when a meeting is running on both capture paths:
/// each is that path's own peak, taken before the mixer balanced it, which is what makes a
/// microphone too far away a different problem from a far end too loud.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputLevels {
    pub peak: f32,
    pub rms: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub near: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub far: Option<f32>,
}

pub fn read_levels(level: &InputLevel) -> InputLevels {
    InputLevels { peak: level.peak(), rms: level.rms(), near: None, far: None }
}

/// The same totals plus the two capture paths, for a session that is hearing both.
pub fn read_sides(level: &InputLevel, mic: &InputLevel, speaker: &InputLevel) -> InputLevels {
    InputLevels {
        peak: level.peak(),
        rms: level.rms(),
        near: Some(mic.peak()),
        far: Some(speaker.peak()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The system path reopens an output device when it dies: if the machine picked another
    /// default, that is the one to follow.
    #[cfg(windows)]
    #[test]
    fn a_lost_output_device_is_replaced_by_the_new_default() {
        assert_eq!(retry_target("sys|old", Some("sys|new")), Some("sys|new".to_string()));
    }

    /// A device that is still the default is worth opening again: an exclusive-mode grab or a
    /// momentary endpoint glitch is reported as a lost device and usually clears by itself.
    #[cfg(windows)]
    #[test]
    fn a_dead_output_that_is_still_the_default_is_reopened() {
        assert_eq!(retry_target("sys|old", Some("sys|old")), Some("sys|old".to_string()));
        assert_eq!(retry_target("sys|old", None), Some("sys|old".to_string()));
    }

    /// A microphone that was unplugged is simply gone: nothing can take its place.
    #[cfg(windows)]
    #[test]
    fn a_microphone_is_never_replaced() {
        assert_eq!(retry_target("mic|headset", Some("sys|new")), None);
    }

    /// Recognition per path needs to know which path a chunk came from, and the only mark the
    /// id carries is the prefix the picker minted. A USB conference speakerphone is one device
    /// heard in both directions, so the bare endpoint id - not the prefixed string - is what
    /// says whether the two paths are really two devices.
    #[test]
    fn each_capture_path_says_which_side_it_is() {
        assert_eq!(side_of_id("mic|A"), Some(mix::Side::Near));
        assert_eq!(side_of_id("sys|B"), Some(mix::Side::Far));
        assert_eq!(side_of_id("A"), None, "a bare id says nothing");
        assert!(!endpoints_differ("mic|A", "sys|A"), "one device, both directions");
        assert!(endpoints_differ("mic|A", "sys|B"));
        assert!(!endpoints_differ("", ""), "nothing chosen is not two sources");
    }

    /// The mixer loop waits on both queues, so it runs inside the runtime and has to hand the
    /// model its chunks the same way. A blocking hand-off there stops the thread where it
    /// stands - and it is holding the side timeline at that moment, which is the thing the
    /// level meter reads sixty times a second.
    #[test]
    fn both_paths_keep_reaching_the_model_from_inside_the_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (mic_tx, mut mic_rx) = tokio::sync::mpsc::channel::<PathFrame>(8);
            let (sys_tx, mut sys_rx) = tokio::sync::mpsc::channel::<PathFrame>(8);
            let (tx, mut model_rx) = tokio::sync::mpsc::channel::<PathFrame>(64);
            let sinks = Sinks { mixed: Some(tx), paths: None };
            let sides = Arc::new(std::sync::Mutex::new(mix::Sides::new(10)));
            let rate = 16_000u32;
            let spoken = vec![1_000i16; (rate / 10) as usize];
            let fed = tokio::spawn(async move {
                for _ in 0..3 {
                    mic_tx.send(PathFrame { side: Some(mix::Side::Near), samples: spoken.clone() }).await.unwrap();
                }
                for _ in 0..3 {
                    sys_tx.send(PathFrame { side: Some(mix::Side::Far), samples: spoken.clone() }).await.unwrap();
                }
            });
            let mut mixer = mix::Mixer::new(rate);
            let mut pairs = 0;
            pump_paths(
                &mut mic_rx,
                &mut sys_rx,
                &mut mixer,
                &sides,
                &InputLevel::new(),
                &sinks,
                &Arc::new(AtomicU64::new(0)),
                &mut |_| pairs += 1,
            )
            .await;
            drop(mic_rx);
            drop(sys_rx);
            fed.await.unwrap();
            assert!(pairs > 0, "the two paths never reached the model");
            drop(sinks); // the reader below stops only once every sender is gone
            let mut heard = 0;
            while model_rx.recv().await.is_some() {
                heard += 1;
            }
            assert_eq!(heard, pairs, "every paired chunk reaches the model");
            assert!(!sides.is_poisoned(), "the timeline outlives the session intact");
        });
    }

    /// The scenario the user reports: one source is unplugged while the meeting runs. The
    /// mixer pairs by queue, so a closed path has to be answered with silence from then on or
    /// the surviving source stops reaching the model - and a test that feeds every event in
    /// one call cannot see that, because the pairing loop is called once per arrival.
    #[test]
    fn a_source_unplugged_mid_meeting_keps_feeding_the_model() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (mic_tx, mut mic_rx) = tokio::sync::mpsc::channel::<PathFrame>(8);
            let (sys_tx, mut sys_rx) = tokio::sync::mpsc::channel::<PathFrame>(8);
            let (tx, mut model_rx) = tokio::sync::mpsc::channel::<PathFrame>(64);
            let sinks = Sinks { mixed: None, paths: Some(tx) };
            let sides = Arc::new(std::sync::Mutex::new(mix::Sides::new(10)));
            let rate = 16_000u32;
            let spoken = vec![1_000i16; (rate / 10) as usize];
            let fed = tokio::spawn(async move {
                for _ in 0..2 {
                    mic_tx.send(PathFrame { side: Some(mix::Side::Near), samples: spoken.clone() }).await.unwrap();
                }
                drop(mic_tx); // the microphone is unplugged here
                for _ in 0..4 {
                    sys_tx.send(PathFrame { side: Some(mix::Side::Far), samples: spoken.clone() }).await.unwrap();
                }
            });
            let mut mixer = mix::Mixer::new(rate);
            let mut pairs = 0;
            pump_paths(
                &mut mic_rx,
                &mut sys_rx,
                &mut mixer,
                &sides,
                &InputLevel::new(),
                &sinks,
                &Arc::new(AtomicU64::new(0)),
                &mut |_| pairs += 1,
            )
            .await;
            fed.await.unwrap();
            // Two real pairs while both were live, then the far end on its own: what must not
            // happen is the queue behind the unplugged microphone going silent.
            assert!(pairs >= 4, "the far end stopped after the microphone left: {pairs} chunks");
            drop(sinks);
            let (mut far_voice, mut near_silence) = (0, 0);
            while let Some(frame) = model_rx.recv().await {
                let loud = frame.samples.iter().any(|sample| *sample != 0);
                match (frame.side, loud) {
                    (Some(mix::Side::Far), true) => far_voice += 1,
                    (Some(mix::Side::Near), false) => near_silence += 1,
                    _ => {}
                }
            }
            assert!(far_voice >= 4, "the far end lost its words when the microphone left: {far_voice} frames");
            assert!(near_silence > 0, "the closed path should stay in the rhythm as silence, not vanish from it");
            assert_eq!(sides.lock().unwrap().side_of(300, 400), Some(mix::Side::Far), "the surviving path still owns its windows");
        });
    }

    /// One bar is enough while one path runs. A meeting needs to show which side is
    /// silent, so a mixed session also reports the microphone and the machine's own output
    /// separately - each read before the two are balanced and summed, which is what makes
    /// a quiet microphone and a loud teammate visible as different problems.
    #[test]
    fn a_meeting_reports_both_paths_and_a_single_source_does_not() {
        let mixed = InputLevel::new();
        let mic = InputLevel::new();
        let speaker = InputLevel::new();
        mixed.store_peak(0.9);
        mixed.store_rms(0.2);
        mic.store_peak(0.3);
        speaker.store_peak(0.8);

        let one = read_levels(&mixed);
        assert_eq!(one.peak, 0.9);
        assert_eq!((one.near, one.far), (None, None), "one path has nothing to split");

        let two = read_sides(&mixed, &mic, &speaker);
        assert_eq!((two.peak, two.rms), (one.peak, one.rms), "the total stays the total");
        assert_eq!((two.near, two.far), (Some(0.3), Some(0.8)));
    }

    /// One chunk per paired 100 ms, both paths kept: the session hears the sum while the
    /// side timeline and the recording still get the two originals.
    #[test]
    fn mixed_pairs_reach_the_session_in_order_and_both_sides_are_kept() {
        let chunk = || vec![4_000i16; 1_600];
        let (mic, sys) = (chunk(), vec![200i16; 1_600]);
        let mut mixer = mix::Mixer::new(16_000);
        let mut sides = mix::Sides::new(10);
        let out = run_paths([PathEvent::Mic(mic.clone()), PathEvent::Sys(sys.clone())], &mut mixer, &mut sides);
        assert_eq!(out.len(), 1, "one chunk per paired 100 ms");
        assert_eq!(out[0].mic, mic, "the microphone original is kept");
        assert_eq!(out[0].sys, sys, "the system original is kept");
        assert_eq!(out[0].mixed.len(), 1_600);
        assert_eq!(sides.side_of(0, 100), Some(mix::Side::Near), "the louder path owns the window");
    }

    /// Unplugging one source must not stop the other or lose what it had already said: a
    /// closed path reads as silence from then on, and the live path's chunks keep coming.
    #[test]
    fn a_path_that_ends_does_not_stop_the_other_one() {
        let chunk = || vec![4_000i16; 1_600];
        let mut mixer = mix::Mixer::new(16_000);
        let mut sides = mix::Sides::new(10);
        let out = run_paths(
            [PathEvent::Mic(chunk()), PathEvent::Mic(chunk()), PathEvent::SysEnded, PathEvent::Mic(chunk())],
            &mut mixer,
            &mut sides,
        );
        assert_eq!(out.iter().map(|c| c.start_ms).collect::<Vec<_>>(), vec![0, 100, 200], "no window is lost");
        assert!(out.iter().all(|c| c.mic.len() == 1_600));
        assert_eq!(out[2].sys, vec![0i16; 1_600], "the closed path is silence, not a missing chunk");
        assert_eq!(sides.side_of(0, 300), Some(mix::Side::Near), "the surviving side is still known");
    }

    #[test]
    fn full_audio_channel_counts_dropped_chunks() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut pipe = Pipe::new(16_000, 1, 16_000, None, tx, InputLevel::new(), dropped.clone());
        pipe.feed(&vec![0.25; 3_200]);
        assert_eq!(rx.try_recv().unwrap().samples.len(), 1_600);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_smoothed_rms_holds_through_a_pause() {
        // A half second of silence between words is ordinary speech, not a mute: the
        // reading has to survive it, or the warning flickers between every sentence.
        let level = InputLevel::new();
        for _ in 0..100 {
            level.store_rms(0.01);
        }
        for _ in 0..5 {
            level.store_rms(0.0);
        }
        assert!(level.rms() > 0.005, "a pause must not empty the reading: {}", level.rms());
    }

    #[test]
    fn the_rms_is_measured_on_the_audio_that_is_sent() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let level = InputLevel::new();
        let mut pipe = Pipe::new(16_000, 1, 16_000, None, tx, level.clone(), Arc::new(AtomicU64::new(0)));
        // A quarter of full scale, for long enough for the smoothed reading to settle.
        let amplitude = 0.25_f32;
        for _ in 0..200 {
            pipe.feed(&vec![amplitude; 1_600]);
        }
        let sent = rx.try_recv().expect("a chunk should have been sent").samples;
        let sent_rms = (sent.iter().map(|&s| (s as f32 / 32768.0).powi(2)).sum::<f32>() / sent.len() as f32).sqrt();
        assert!((level.rms() - sent_rms).abs() < 0.01, "level {} vs sent {}", level.rms(), sent_rms);
    }

    #[test]
    fn the_smoothed_rms_settles_on_the_input_level() {
        let level = InputLevel::new();
        assert_eq!(level.rms(), 0.0);
        level.store_rms(0.1);
        assert!(level.rms() > 0.0 && level.rms() < 0.1, "the first reading is smoothed, not taken raw");
        for _ in 0..100 {
            level.store_rms(0.1);
        }
        assert!((level.rms() - 0.1).abs() < 0.01, "the smoothed rms settles on the input level");
    }

    #[test]
    fn the_peak_is_reported_as_it_is() {
        let level = InputLevel::new();
        level.store_peak(0.42);
        assert!((level.peak() - 0.42).abs() < 0.0001);
    }

    #[test]
    fn a_quiet_input_reports_a_quiet_rms() {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let level = InputLevel::new();
        let mut pipe = Pipe::new(16_000, 1, 16_000, None, tx, level.clone(), Arc::new(AtomicU64::new(0)));
        // A microphone at a low gain: about 0.0067 rms, well under what a remote
        // service needs to hear it.
        let amplitude = 0.0067_f32;
        for _ in 0..20 {
            pipe.feed(&vec![amplitude; 1_600]);
        }
        assert!(level.rms() > 0.004 && level.rms() < 0.01, "rms was {}", level.rms());
    }
}

/// Read real capture frames without opening a network session or needing an API key.
pub async fn probe(id: String) -> Result<usize> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let worker_stop = stop.clone();
    let started = tauri::async_runtime::spawn_blocking(move ||
        start(&id, 16_000, tx, InputLevel::new(), Arc::new(AtomicU64::new(0)), worker_stop, false, None, Arc::new(|_| {}), |_| {})
    ).await;
    let _handle = match started {
        Ok(Ok(handle)) => handle,
        Ok(Err(e)) => return Err(e),
        Err(e) => return Err(anyhow!(e)),
    };
    let result = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await
        .map_err(|_| anyhow!("audio source did not deliver frames within 3s"))
        .and_then(|frame| frame.map(|f| f.samples.len()).ok_or_else(|| anyhow!("audio capture stopped")));
    stop.store(true, Ordering::Relaxed);
    if let Some(handle) = _handle { let _ = handle.join(); }
    result
}
