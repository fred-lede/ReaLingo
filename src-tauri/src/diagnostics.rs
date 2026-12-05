//! The app's own breadcrumbs, for the crashes that never reach the panic hook.
//!
//! A native library can die without a Rust panic: ggml aborts on a CUDA error, the audio engine
//! can lose a device, and the Windows event log only says "the process stopped". None of that
//! reaches `panic.log`. This keeps the app's own view of where it was - "the translation model
//! started decoding", "the system audio device disappeared" - in a file next to the settings.
//!
//! One line per note, appended. A note that cannot be written is not the user's problem: the app
//! must not fall over because its log is unwritable.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The file inside the app's data directory that holds the app's own notes.
pub const FILE: &str = "native.log";

/// Where the native libraries' stdout and stderr go. It has to be a different file from
/// `FILE`: the notes file starts over when it grows past its limit, and the redirected stream
/// is exactly the evidence that limit must not be allowed to delete.
pub const NATIVE_FILE: &str = "native-stderr.log";

/// Longer than any honest session produces, short enough to open in a text editor.
const MAX_BYTES: u64 = 512 * 1024;

/// The app's breadcrumbs, written into the app's data directory.
pub struct Log {
    dir: PathBuf,
}

/// The one log the whole app writes to.
static LOG: OnceLock<Log> = OnceLock::new();

/// Point the app's breadcrumbs at the data directory.
///
/// On Windows this also catches the native libraries' stderr: a GUI process has no terminal, so
/// ggml's abort message would otherwise vanish. Any failure here is swallowed - a log that
/// cannot be opened is not a reason for the app not to start.
pub fn install(dir: PathBuf) {
    if installed() {
        return;
    }
    // Redirect first: the note below has to say what the redirect did.
    let redirect = redirect_standard_streams(&dir);
    // A second install is not an error; the first one already chose the place.
    let _ = LOG.set(Log::new(dir.clone()));
    if let Some(log) = LOG.get() {
        note(&format!("diagnostics installed: {}", log.path().display()));
        match redirect {
            Ok(Some(path)) => note(&format!("native stdout and stderr: {}", path.display())),
            Ok(None) => note("native stdout and stderr stay on the console"),
            Err(error) => note(&format!("native stdout and stderr were not redirected: {error}")),
        }
    }
}

/// One breadcrumb for the whole app. Does nothing before `install`.
pub fn note(message: &str) {
    if let Some(log) = LOG.get() {
        log.note(message);
    }
}

/// Whether the log has a place to write to yet.
pub fn installed() -> bool {
    LOG.get().is_some()
}

/// On other platforms the GUI process already writes its stderr to the system log.
#[cfg(not(windows))]
fn redirect_standard_streams(_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}

/// Send stdout and stderr to a file of their own, but only when there is no console to send
/// them to. Returns where they went, or `None` when a console kept them.
#[cfg(windows)]
fn redirect_standard_streams(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS,
    };
    use windows::Win32::System::Console::{GetConsoleMode, GetStdHandle, CONSOLE_MODE, STD_ERROR_HANDLE};

    // A console means the user started us from a terminal. Its stderr is where they look, so
    // leave it alone.
    if let Ok(stderr) = unsafe { GetStdHandle(STD_ERROR_HANDLE) } {
        let mut mode = CONSOLE_MODE(0);
        if unsafe { GetConsoleMode(stderr, &mut mode) }.is_ok() {
            return Ok(None);
        }
    }

    std::fs::create_dir_all(dir)?;
    let path = stderr_path(dir);
    let wide: Vec<u16> = OsStr::new(&path).encode_wide().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_APPEND_DATA.0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|error| std::io::Error::other(error.to_string()))?;

    // The C runtime owns the handle from here on: the descriptor keeps it alive.
    let fd = unsafe { _open_osfhandle(handle.0 as isize, _O_APPEND | _O_BINARY) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Both streams point at the same descriptor. It stays open: closing it would take the app's
    // stderr with it.
    if unsafe { _dup2(fd, 2) } < 0 || unsafe { _dup2(fd, 1) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some(path))
}

/// The file the native libraries' stdout and stderr are sent to. Never the notes file: that
/// one is started over when it grows too long, and the native stream is the evidence the
/// redirect exists to keep.
#[cfg_attr(not(windows), allow(dead_code))]
fn stderr_path(dir: &Path) -> PathBuf {
    dir.join(NATIVE_FILE)
}

#[cfg(windows)]
const _O_APPEND: i32 = 0x0008;
#[cfg(windows)]
const _O_BINARY: i32 = 0x8000;

#[cfg(windows)]
#[link(name = "ucrt")]
// cdecl: `extern "system"` would only happen to work because this target has one ABI.
extern "C" {
    fn _open_osfhandle(osfhandle: isize, flags: i32) -> i32;
    fn _dup2(fd1: i32, fd2: i32) -> i32;
}

impl Log {
    pub fn new(dir: PathBuf) -> Self {
        Log { dir }
    }

    /// Where the log lives.
    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// Append one line. A log that cannot be written must not take the app down.
    pub fn note(&self, message: &str) {
        let _ = append(&self.dir, &line(message));
    }
}

/// One line: `1796392011234 llm.decode.start n_ctx=2048`
fn line(message: &str) -> String {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis())
        .unwrap_or(0);
    format!("{at} {message}")
}

/// Appends one line, starting the file over when it grew past its limit.
///
/// The line goes out in a single write: a native library writing its own log at the same time
/// must not end up with half a line of ours in the middle of one of its lines.
fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(FILE);
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            std::fs::write(&path, "8< --- earlier lines dropped: the log was longer than 512 KB\n")?;
        }
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("realingo-diagnostics-{}-{}", tag, std::process::id()))
    }

    #[test]
    fn a_note_names_the_moment_and_the_message() {
        let line = line("llm.decode.start n_ctx=2048");
        let at = line.split(' ').next().unwrap();
        assert_eq!(at.len(), 13, "{line}");
        assert!(at.parse::<u64>().unwrap() > 1_600_000_000_000, "{line}");
        assert!(line.contains("llm.decode.start n_ctx=2048"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn notes_are_kept_in_order_and_a_missing_directory_is_made() {
        let d = dir("order");
        std::fs::remove_dir_all(&d).ok();
        let log = Log::new(d.clone());
        log.note("first");
        log.note("second");
        let got = std::fs::read_to_string(log.path()).unwrap();
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(lines.len(), 2, "{got}");
        assert!(lines[0].ends_with("first"), "{got}");
        assert!(lines[1].ends_with("second"), "{got}");
        std::fs::remove_dir_all(d).ok();
    }

    /// A note that fires every poll must not turn the log into a disk problem.
    #[test]
    fn an_over_long_log_is_started_again_with_a_note() {
        let d = dir("rotate");
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(FILE), "x".repeat((MAX_BYTES + 10) as usize)).unwrap();
        let log = Log::new(d.clone());
        log.note("fresh");
        let got = std::fs::read_to_string(log.path()).unwrap();
        assert!(got.starts_with("8< --- earlier lines dropped"), "{got}");
        assert!(got.lines().last().unwrap().ends_with("fresh"), "{got}");
        assert!(got.len() < 1024, "{} bytes kept", got.len());
        std::fs::remove_dir_all(d).ok();
    }

    /// The app's data directory can be unwritable; the log must not be the reason it dies.
    #[test]
    fn a_note_into_a_directory_that_cannot_be_written_does_not_panic() {
        let d = dir("blocked");
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        let not_a_dir = d.join("a-file");
        std::fs::write(&not_a_dir, "not a directory").unwrap();
        let log = Log::new(not_a_dir.clone());
        log.note("x");
        assert_eq!(std::fs::read_to_string(&not_a_dir).unwrap(), "not a directory");
        std::fs::remove_dir_all(d).ok();
    }

    /// The native stream and the notes must never share a file: the notes file is started over
    /// when it grows past its limit, and the redirected output is exactly the evidence that
    /// limit must not be able to delete.
    #[test]
    fn the_native_output_and_the_notes_have_their_own_files() {
        let d = dir("two-files");
        assert_eq!(stderr_path(&d).file_name().unwrap(), NATIVE_FILE);
        assert_ne!(Log::new(d.clone()).path(), stderr_path(&d));
    }

    /// The log only helps if the app compiles it in.
    #[test]
    fn the_app_keeps_the_native_log_module() {
        let app = include_str!("lib.rs");
        assert!(app.contains("mod diagnostics;"));
        assert!(app.contains("diagnostics::install(dir.clone())"));
    }

    /// Before the app knows where its data directory is, a note has nowhere to go.
    #[test]
    fn a_note_before_the_log_is_installed_goes_nowhere() {
        // Nothing installs the log in a test run, so the global note must be a no-op.
        assert!(!installed());
        note("before");
    }
}
