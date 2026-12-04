//! Replacing a file in place where the operating system will not overwrite it.
//!
//! Two writers here save by writing a temporary name and renaming it onto the real one, so a
//! crash cannot leave half a JSON document behind. On macOS and Linux the rename replaces the
//! old file silently; Windows answers `ERROR_ALREADY_EXISTS` and the save fails. Since both
//! files - the speaker roster and a session's first line - are rewritten every time they
//! change, that refusal would break the feature on Windows rather than slow it down.

use std::io;
use std::path::Path;

/// Rename `temp` onto `dest`, replacing `dest` whatever the platform makes of that.
pub(crate) fn replace(temp: &Path, dest: &Path) -> Result<(), String> {
    replace_with(|from, to| std::fs::rename(from, to), temp, dest)
}

/// The same, with the rename itself supplied: Windows refuses an overwrite that no other
/// platform can produce, so the tests hand in that refusal to exercise this path anywhere.
fn replace_with(
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
    temp: &Path,
    dest: &Path,
) -> Result<(), String> {
    let mut failure = match rename(temp, dest) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    loop {
        if failure.kind() != io::ErrorKind::AlreadyExists {
            return Err(format!("{}: {failure}", dest.display()));
        }
        // Unlink the old copy and try again. The gap between the two is microseconds, and a
        // reader that arrives in it sees the file missing rather than a half-written one -
        // which both callers already survive, having handled a session with no meta line.
        if let Err(error) = std::fs::remove_file(dest) {
            return Err(format!("{}: {error}", dest.display()));
        }
        match rename(temp, dest) {
            Ok(()) => return Ok(()),
            Err(error) => failure = error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows answers `ERROR_ALREADY_EXISTS` (raw 183); the portable way to hold that
    /// answer on any platform is the kind it maps to.
    fn already_exists() -> io::Error {
        io::Error::new(io::ErrorKind::AlreadyExists, "cannot replace a file that exists")
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "realingo-atomic-{}-{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_save_succeeds_where_windows_refuses_to_overwrite() {
        let dir = temp_dir("windows-refusal");
        let dest = dir.join("index.json");
        let temp = dir.join("index.json.tmp");
        std::fs::write(&dest, "the first save").unwrap();
        std::fs::write(&temp, "the second save").unwrap();

        let mut calls = 0;
        let result = replace_with(
            |from, to| {
                calls += 1;
                // Only the real rename onto a file that still exists is refused.
                if to.exists() {
                    return Err(already_exists());
                }
                std::fs::rename(from, to)
            },
            &temp,
            &dest,
        );

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "the second save");
        assert!(!temp.exists(), "the temporary name must not be left behind");
        assert_eq!(calls, 2, "refused once, retried after the unlink");
    }

    #[test]
    fn a_refusal_that_never_lifts_names_the_file_and_stops_trying() {
        let dir = temp_dir("stubborn");
        let dest = dir.join("index.json");
        let temp = dir.join("index.json.tmp");
        std::fs::write(&dest, "old").unwrap();
        std::fs::write(&temp, "new").unwrap();

        let mut calls = 0;
        let result = replace_with(
            |_, _| {
                calls += 1;
                Err(already_exists())
            },
            &temp,
            &dest,
        );

        let message = result.unwrap_err();
        assert!(message.contains("index.json"), "{message}");
        assert!(calls <= 3, "gave up after {calls} renames");
    }

    #[test]
    fn a_different_failure_is_reported_without_touching_the_old_file() {
        let dir = temp_dir("other-failure");
        let dest = dir.join("index.json");
        let temp = dir.join("index.json.tmp");
        std::fs::write(&dest, "keep me").unwrap();

        let mut calls = 0;
        let result = replace_with(
            |_, _| {
                calls += 1;
                Err(io::Error::from_raw_os_error(5)) // ERROR_ACCESS_DENIED
            },
            &temp,
            &dest,
        );

        assert!(result.unwrap_err().contains("index.json"));
        assert_eq!(calls, 1, "an access refusal is not retried by unlinking");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "keep me");
    }

    #[test]
    fn the_real_rename_replaces_a_file_that_is_already_there() {
        let dir = temp_dir("real");
        let dest = dir.join("index.json");
        let temp = dir.join("index.json.tmp");
        std::fs::write(&dest, "first").unwrap();
        std::fs::write(&temp, "second").unwrap();

        replace(&temp, &dest).unwrap();

        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "second");
        assert!(!temp.exists());
    }
}

#[cfg(test)]
mod wiring_tests {
    /// The two atomic saves in this app are the ones that rewrite a file that is already
    /// there, so neither may go back to renaming straight onto it.
    #[test]
    fn both_writers_come_through_this_helper() {
        let roster = include_str!("speakers/roster.rs");
        let history = include_str!("history.rs");
        assert!(
            roster.contains("atomic::replace(&temp, &path)"),
            "the roster index is saved by renaming onto an existing index.json"
        );
        assert!(
            history.contains("atomic::replace(&tmp, &file)"),
            "a session's first line is rewritten onto an existing .jsonl"
        );
    }
}
