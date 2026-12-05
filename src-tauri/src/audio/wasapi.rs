//! System audio minus our own process, on Windows.
//!
//! Plain WASAPI loopback (what cpal does) records the whole endpoint mix, which once we speak
//! the translation includes our own voice — it would be transcribed and translated again.
//! *Process loopback* (Windows 10 2004+) can exclude a process tree instead. It is not tied
//! to an endpoint: it always records the default render device, which is also where
//! [`crate::player`] plays, so `audio::start` only routes here when that is the device the
//! user picked. Any other device never hears us and keeps the plain path.

use anyhow::{anyhow, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{implement, Interface, Ref, HRESULT};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl, BLOB, COINIT_MULTITHREADED};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::audio::{CaptureErrorHandler, Pipe};
use crate::recording;

/// What we ask the engine to convert to (`AUTOCONVERTPCM`); the pipe takes it from there.
pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

/// The endpoint we were recording is gone. This is the only failure worth another attempt.
const AUDCLNT_E_DEVICE_INVALIDATED: i32 = 0x8889_0004u32 as i32;
/// The thread already lives in another COM apartment. Our use does not need one, so we leave
/// it alone instead of uninitializing what we did not initialize.
const RPC_E_CHANGED_MODE: i32 = -2147417850;

/// Is this the error the engine gives when the recorded endpoint disappears?
fn is_device_invalidated(hr: i32) -> bool {
    hr == AUDCLNT_E_DEVICE_INVALIDATED
}

/// COM is uninitialized only by the thread that initialized it, and only when that call
/// succeeded (`S_OK` or `S_FALSE`).
fn should_uninitialize(hr: i32) -> bool {
    hr == 0 || hr == 1
}

/// A Windows error with the HRESULT the capture loop needs, so a vanished device can be told
/// apart from a bad argument.
struct HresultError {
    hr: i32,
    message: String,
}

impl HresultError {
    /// An error that carries no HRESULT: it can never mean "the device is gone".
    fn other(message: impl Into<String>) -> Self {
        Self { hr: 0, message: message.into() }
    }
}

impl From<windows::core::Error> for HresultError {
    fn from(error: windows::core::Error) -> Self {
        Self { hr: error.code().0, message: error.to_string() }
    }
}

impl std::fmt::Display for HresultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::fmt::Debug for HresultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HresultError {{ hr: 0x{:08x}, message: {:?} }}", self.hr, self.message)
    }
}

impl std::error::Error for HresultError {}

/// Pairs `CoInitializeEx` with `CoUninitialize`, so the thread leaves the apartment the way it
/// found it even when an error unwinds out.
struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn enter() -> Result<Self, std::io::Error> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if should_uninitialize(hr.0) {
            Ok(ComGuard { uninit: true })
        } else if hr.0 == RPC_E_CHANGED_MODE {
            Ok(ComGuard { uninit: false })
        } else {
            Err(std::io::Error::other(format!("CoInitializeEx failed with 0x{:08x}", hr.0)))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize(); }
        }
    }
}

/// Closes the event handle when the capture ends, even if an error unwinds out.
struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// One activation of the process loopback: the client, its capture service, and the event the
/// capture loop waits on. Dropping it stops the stream and closes the event.
struct Session {
    client: IAudioClient,
    reader: IAudioCaptureClient,
    event: EventHandle,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Returns once capture is running, plus the worker to join after stopping.
pub fn start(mut pipe: Pipe, stop: Arc<AtomicBool>, recording_path: Option<PathBuf>, on_error: CaptureErrorHandler, on_recording: impl FnOnce(Result<PathBuf>) + Send + 'static) -> Result<std::thread::JoinHandle<()>> {
    let (mut recording, finish) = if let Some(path) = recording_path {
        let (tap, finish) = recording::start(path, RATE, CHANNELS)?;
        (Some(tap), Some(finish))
    } else { (None, None) };
    let (ready_tx, ready_rx) = channel::<Result<(), String>>();
    let stop_on_failure = stop.clone();
    let handle = std::thread::spawn(move || {
        let result = unsafe { capture(&mut pipe, &stop, &ready_tx, recording.as_mut(), &on_error) };
        drop(recording);
        if let Some(finish) = finish {
            match &result {
                Ok(()) => on_recording(finish.complete()),
                Err(error) => {
                    finish.abort();
                    on_recording(Err(anyhow!("system audio capture failed: {error}")));
                }
            }
        }
        if let Err(e) = result {
            let _ = ready_tx.send(Err(e.to_string()));
        }
    });
    let started = ready_rx.recv_timeout(Duration::from_secs(10));
    if !matches!(&started, Ok(Ok(()))) { stop_on_failure.store(true, Ordering::Relaxed); }
    started
        .map_err(|_| anyhow!("audio device did not start within 10s"))?
        .map_err(|e| anyhow!("system audio capture failed: {e}"))?;
    Ok(handle)
}

/// The activation completes on a worker thread; this just says so. It must be agile, or
/// the activation fails with E_ILLEGAL_METHOD_CALL.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Done(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}
impl IAgileObject_Impl for Done_Impl {}

unsafe fn capture(pipe: &mut Pipe, stop: &AtomicBool, ready: &Sender<Result<(), String>>, mut recording: Option<&mut recording::Tap>, on_error: &CaptureErrorHandler) -> Result<()> {
    let _com = ComGuard::enter()?;

    let mut attempt = 0usize;
    loop {
        let session = match activate_and_start() {
            Ok(session) => session,
            // The first activation is the startup handshake: if it fails, the command fails.
            Err(error) if attempt == 0 => return Err(anyhow!(error)),
            // A reconnect can fail to activate for the very reason the stream died. The
            // handshake is long over by then, so the ladder and `on_error` still apply.
            Err(error) => {
                let Some(delay) = super::reconnect_delays().get(attempt).copied() else {
                    on_error((pipe.side, format!("The system audio capture could not be restarted: {error}")));
                    break;
                };
                attempt += 1;
                crate::diagnostics::note(&format!("capture.retry attempt={attempt} after an activation failure: {error}"));
                if super::wait_or_stop(delay, stop) {
                    break;
                }
                continue;
            }
        };
        // The first activation tells the caller that capture is running. A reconnect has no
        // reader left on that channel, which is fine.
        let _ = ready.send(Ok(()));
        if attempt > 0 {
            crate::diagnostics::note(&format!("capture.reconnected attempt={attempt}"));
        }
        // The startup handshake is over: the channel that carries it has no reader left, so an error
        // from here on would vanish. The user has to be told that the capture died.
        match capture_loop(&session.reader, session.event.0, pipe, stop, recording.as_deref_mut()) {
            Ok(()) => break,
            Err(error) => {
                if !is_device_invalidated(error.hr) {
                    on_error((pipe.side, format!("System audio capture failed: {error}")));
                    break;
                }
                let Some(delay) = super::reconnect_delays().get(attempt).copied() else {
                    on_error((pipe.side, format!("The system audio device disappeared and could not be captured again: {error}")));
                    break;
                };
                attempt += 1;
                crate::diagnostics::note(&format!("capture.retry attempt={attempt} after {error}"));
                if super::wait_or_stop(delay, stop) {
                    break;
                }
                // Try again: a fresh activation binds to whatever the default output is now.
                continue;
            }
        }
    }
    Ok(())
}

/// Activates the process loopback, names the format and starts the stream. Every reconnect runs
/// this again, so the engine binds to the default output that exists at that moment.
unsafe fn activate_and_start() -> Result<Session, HresultError> {
    let params = Box::leak(Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    }));
    // The activation keeps a pointer to the parameters until it completes, which can be after our
    // timeout, so they have to outlive this call: a leak of a few dozen bytes per attempt, four
    // attempts at most per session.
    // ManuallyDrop: windows-rs drops a PROPVARIANT with PropVariantClear, which would hand
    // this pointer to CoTaskMemFree — heap corruption the moment capture ends.
    let blob = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of_val(params) as u32,
                        pBlobData: (&mut *params) as *mut _ as *mut u8,
                    },
                },
                ..Default::default()
            }),
        },
    });

    let (done_tx, done_rx) = channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Done(done_tx).into();
    let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*blob), &handler)?;
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| HresultError::other("process loopback activation timed out"))?;
    let mut hr = HRESULT(0);
    let mut unknown = None;
    op.GetActivateResult(&mut hr, &mut unknown)?;
    if hr.is_err() {
        return Err(HresultError { hr: hr.0, message: format!("process loopback activation failed with 0x{:08x}", hr.0) });
    }
    let client: IAudioClient = unknown
        .ok_or_else(|| HresultError::other("no audio client"))?
        .cast()?;

    // Process loopback has no mix format to ask for (GetMixFormat is not implemented), so
    // name one and let the engine convert.
    let block = CHANNELS * 2;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        2_000_000, // 200 ms, in 100 ns units
        0,
        &format,
        None,
    )?;
    let event = EventHandle(CreateEventW(None, false, false, None)?);
    client.SetEventHandle(event.0)?;
    let reader: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    Ok(Session { client, reader, event })
}

/// Reads packets until the stop flag is set. Every error ends the capture, so the caller can
/// report it instead of letting the path go quiet.
unsafe fn capture_loop(
    reader: &IAudioCaptureClient,
    event: HANDLE,
    pipe: &mut Pipe,
    stop: &AtomicBool,
    mut recording: Option<&mut recording::Tap>,
) -> Result<(), HresultError> {
    let mut frames_f32 = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        // A timeout, not INFINITE: nothing playing means no packets, and stop must still land.
        WaitForSingleObject(event, 100);
        while reader.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize * CHANNELS as usize;
            frames_f32.clear();
            // An empty packet can come back with a null pointer, which from_raw_parts rejects
            // even at length 0.
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                frames_f32.resize(n, 0.0);
            } else {
                let samples = std::slice::from_raw_parts(data as *const i16, n);
                frames_f32.extend(samples.iter().map(|&s| s as f32 / 32768.0));
            }
            reader.ReleaseBuffer(frames)?;
            if let Some(tap) = recording.as_deref_mut() { tap.feed(&frames_f32); }
            pipe.feed(&frames_f32);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_device_invalidated, should_uninitialize};
    use crate::audio;
    use crate::player::Player;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// The engine says the endpoint we were recording is gone. That is the one error worth
    /// another attempt.
    #[test]
    fn a_device_invalidated_error_is_recognised() {
        assert!(is_device_invalidated(0x8889_0004u32 as i32));
        assert!(!is_device_invalidated(0));
    }

    /// The waiting schedule a lost device gets: three tries, growing pauses. The ladder itself
    /// needs a real device to exercise, so this pins only the table it reads.
    #[test]
    fn the_reconnect_waits_three_times_with_a_growing_pause() {
        let delays = super::super::reconnect_delays();
        assert_eq!(delays.len(), 3);
        assert_eq!(delays[0], Duration::from_millis(300));
        assert_eq!(delays[1], Duration::from_secs(1));
        assert_eq!(delays[2], Duration::from_secs(2));
    }

    /// COM is only uninitialized by the thread that initialized it, and only when that
    /// initialization worked.
    #[test]
    fn com_is_uninitialised_only_when_this_thread_initialised_it() {
        assert!(should_uninitialize(0));
        assert!(should_uninitialize(1));
        assert!(!should_uninitialize(-2147417850));
    }

    /// Peak of one second of system audio, captured with or without excluding ourselves.
    fn peak(exclude_self: bool) -> i16 {
        let id = audio::default_device_id(true).expect("no default output");
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        audio::start(
            &id,
            16_000,
            tx,
            audio::InputLevel::new(),
            Arc::new(AtomicU64::new(0)),
            stop.clone(),
            exclude_self,
            None,
            Arc::new(|_| {}),
            |_| {},
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        stop.store(true, Ordering::Relaxed);
        // Let the capture thread wind down: teardown is where a bad free would surface.
        std::thread::sleep(Duration::from_millis(500));
        let mut peak = 0;
        while let Ok(chunk) = rx.try_recv() {
            peak = chunk.samples.iter().fold(peak, |m: i16, s| m.max(s.saturating_abs()));
        }
        peak
    }

    /// Needs real speakers and an otherwise quiet machine:
    /// `cargo test own_playback -- --ignored`
    #[test]
    #[ignore]
    fn own_playback_is_heard_by_plain_loopback_but_not_by_process_loopback() {
        let mut player = Player::start("").unwrap();
        let tone: Vec<u8> = (0..24_000 * 4)
            .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 8000.0) as i16)
            .flat_map(i16::to_le_bytes)
            .collect();
        player.push(&tone);
        std::thread::sleep(Duration::from_millis(300));

        let plain = peak(false);
        let excluded = peak(true);
        assert!(plain > 2000, "plain loopback should hear the tone, peak {plain}");
        assert!(excluded < 500, "process loopback should not, peak {excluded}");
    }
}
