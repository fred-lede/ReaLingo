//! Where a panic goes when nobody is watching a console.
//!
//! A released desktop app has no stderr: on Windows a GUI process has no console at all, and on
//! macOS a Finder-launched app writes nowhere. That made the last crash impossible to read from
//! the report - the `.ips` file said `abort() called` but not what panicked. This keeps the one
//! line that matters in the app's own data directory, next to the settings and the history, so
//! the next report can start from the message instead of from a stack address.
//!
//! One line per panic, appended. A thread that panics repeatedly (a poisoned lock, a device that
//! disappears) would otherwise grow the file without limit, so an over-long log is started again
//! with a note saying it was cut.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The file inside the app's data directory.
pub const FILE: &str = "panic.log";

/// Longer than any honest session produces, short enough to open in a text editor.
const MAX_BYTES: u64 = 512 * 1024;

pub fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Print every later panic to stderr and to `dir/panic.log`.
///
/// Called from setup, once the app knows where its data directory is: a panic before that has no
/// place to go, which is why nothing here tries to guess the path.
pub fn install(dir: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let place = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let line = report(&thread_name(), &place, &payload(info.payload()));
        eprintln!("{line}");
        let _ = append(&dir, &line);
    }));
}

/// The message a panic carries: `&str` for a literal, `String` for a formatted one.
fn payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        return (*s).to_owned();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    "a panic with no message".to_owned()
}

fn thread_name() -> String {
    let thread = std::thread::current();
    thread.name().unwrap_or("<unnamed>").to_owned()
}

/// One line, oldest first when appended: `1796392011234 panic [audio-mixer] src/audio/mod.rs:512: msg`
fn report(thread: &str, location: &str, message: &str) -> String {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let where_ = if location.is_empty() { String::new() } else { format!(" {location}") };
    format!("{at} panic [{thread}]{where_}: {message}")
}

fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = file(dir);
    let cut = std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false);
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    if cut {
        // Appending cannot truncate, so say what happened instead of pretending the file is whole.
        drop(log);
        std::fs::write(&path, "8< --- earlier panics dropped: the log was longer than 512 KB\n")?;
        log = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    }
    writeln!(log, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("realingo-paniclog-{}-{}", tag, std::process::id()))
    }

    #[test]
    fn one_line_names_the_thread_the_place_and_the_message() {
        let line = report("audio-mixer", "src/audio/mod.rs:512", "cannot block inside a runtime");
        assert!(line.contains("[audio-mixer]"), "{line}");
        assert!(line.contains("src/audio/mod.rs:512"), "{line}");
        assert!(line.ends_with(": cannot block inside a runtime"), "{line}");
        assert_eq!(line.matches(" panic ").count(), 1, "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn a_message_from_a_formatted_panic_survives_intact() {
        let line = report("<unnamed>", "", &format!("{} passed {} tests", "realingo", 236));
        assert!(line.contains("realingo passed 236 tests"), "{line}");
        assert!(line.contains("panic [<unnamed>]: "), "{line}");
    }

    #[test]
    fn panics_are_kept_in_order_and_a_missing_directory_is_made() {
        let d = dir("append");
        std::fs::remove_dir_all(&d).ok();
        append(&d, "first").unwrap();
        append(&d, "second").unwrap();
        let got = std::fs::read_to_string(file(&d)).unwrap();
        assert_eq!(got.lines().collect::<Vec<_>>(), vec!["first", "second"], "{got}");
        std::fs::remove_dir_all(d).ok();
    }

    /// A panic that fires every poll must not turn the log into a disk problem.
    #[test]
    fn an_over_long_log_is_started_again_with_a_note() {
        let d = dir("rotate");
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(file(&d), "x".repeat((MAX_BYTES + 10) as usize)).unwrap();
        append(&d, "fresh").unwrap();
        let got = std::fs::read_to_string(file(&d)).unwrap();
        assert!(got.starts_with("8< --- earlier panics dropped"), "{got}");
        assert_eq!(got.lines().last().unwrap(), "fresh", "{got}");
        assert!(got.len() < 1024, "{} bytes kept", got.len());
        std::fs::remove_dir_all(d).ok();
    }

    /// The hook is worthless if it is never installed; the wiring is pinned here because nothing
    /// else in the crate can see `run()`.
    #[test]
    fn the_app_installs_the_hook_when_it_knows_its_data_directory() {
        let app = include_str!("lib.rs");
        assert!(app.contains("paniclog::install("), "run() must install the hook");
        assert!(app.contains("mod paniclog;"), "the module must be compiled in");
    }
}
