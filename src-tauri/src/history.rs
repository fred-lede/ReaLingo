//! Translation history: one JSONL file per session under `app-data/history`.
//!
//! Append-only text rather than a database. The write path here is "one more sentence, right
//! now", which is exactly what an append is; a crash costs the last line instead of the file;
//! exporting is handing over the file; deleting is deleting. sqlite would buy cross-session
//! search and statistics, and neither exists yet.
//!
//! One line is not append-only: the first, the session's own record, is rewritten in place by
//! [`set_first_line`] when its recording or speaker names are learned later. Everything below it
//! is left exactly as it was, and the two writes hold one lock so neither can lose the other.
//!
//! Nothing is written unless the user turns history on — the setting defaults to off, and
//! the frontend simply never calls [`history_open`] while it is.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

/// The file's first line: what the session was translating, and with what.
#[derive(Serialize, Deserialize)]
pub struct Meta {
    /// File format version, so a later reader can tell old lines from new ones.
    v: u32,
    at: i64,
    source: String,
    target: String,
    model: String,
    /// Where the audio came from: `device` or `file`.
    kind: String,
    /// Name of the recording this session kept, in the recordings folder. Written a moment
    /// after the session opens — the file name is only known once capture starts — which is
    /// why the speaker picker can go from a sentence back to the audio behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recording: Option<String>,
    /// Anonymous label -> the name the user gave it, for this session only. Sentences keep
    /// whatever label they were written with; this is what the panel resolves when it shows
    /// them, so a name assigned halfway through renames the whole session without rewriting it.
    #[serde(rename = "speakerNames", default, skip_serializing_if = "Option::is_none")]
    speaker_names: Option<std::collections::BTreeMap<String, String>>,
    /// How a two-source session was recognised: `dual` (the microphone and the system audio each
    /// on their own), or `mixed` (one summed stream) with `same-endpoint` saying the pair was one
    /// device, which is why mixing was the only honest choice. Written when capture starts, like
    /// the recording name, because the answer depends on the endpoints actually chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paths: Option<String>,
}

/// One finished sentence: its transcript and its translation.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePart {
    start_ms: i64,
    end_ms: i64,
    text: String,
}

#[derive(Serialize, Deserialize)]
pub struct Entry {
    at: i64,
    source: String,
    target: String,
    /// Place in the input audio, ms. Absent on lines written before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<i64>,
    /// The source fragments this sentence was assembled from, when the local ASR grouped
    /// several segments into one. Absent on lines written before parts were recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parts: Vec<SourcePart>,
    /// Who spoke this line — a name or an anonymous label, as known when the line was
    /// written. Absent when diarization was off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
    /// Which capture path spoke this line - "near" for the microphone, "far" for the
    /// machine's own output. Absent unless the session was recording both paths. Written
    /// after `speaker` so a line saved before it existed re-serialises byte for byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    side: Option<String>,
}

/// What the history panel lists: the session's own meta line plus what it costs.
#[derive(Serialize)]
pub struct Session {
    /// File stem, and the handle every other command takes.
    id: String,
    /// `None` when the first line is missing or unreadable. The session is still listed —
    /// the panel just falls back to showing the id.
    meta: Option<Meta>,
    /// Sentences, i.e. lines after the meta one.
    count: usize,
    bytes: u64,
}

fn dir(app: &AppHandle) -> Result<PathBuf, String> {
    let d = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("history");
    fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    Ok(d)
}

/// Ids come from the frontend and become a file name, so a bad one is refused outright
/// rather than scrubbed — there is no `..` left to sneak past a `join` this way.
fn slug_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn path(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    if !slug_ok(id) {
        return Err(format!("bad history id: {id}"));
    }
    Ok(dir(app)?.join(format!("{id}.jsonl")))
}

/// Appends one record as one line. Serialising here rather than taking JSON text is what
/// keeps a record a record: `serde_json` escapes newlines, so a line cannot split in two.
fn append(app: &AppHandle, id: &str, record: &impl Serialize) -> Result<(), String> {
    let _writing = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let line = serde_json::to_string(record).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path(app, id)?)
        .map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())
}

/// Capture appends while a command rewrites the meta line, from different threads. One lock per
/// file operation: a rewrite that read the file just before an append landed would otherwise
/// write the old text back and lose the sentence.
static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Rewrite only the meta line of a session. Everything after it is append-only evidence of
/// what was said, and must not be touched by a metadata update.
fn set_first_line(dir: &std::path::Path, id: &str, update: impl FnOnce(&mut Meta)) -> Result<(), String> {
    if !slug_ok(id) {
        return Err(format!("bad history id: {id}"));
    }
    let _writing = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = dir.join(format!("{id}.jsonl"));
    let text = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut lines = text.lines();
    let first = lines.next().ok_or_else(|| format!("{} has no meta line", file.display()))?;
    let mut meta: Meta = serde_json::from_str(first).map_err(|e| format!("{}: {e}", file.display()))?;
    update(&mut meta);
    let mut out = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
    for rest in lines {
        out.push('\n');
        out.push_str(rest);
    }
    out.push('\n');
    // Same rewrite as the roster index: a crash halfway through must not leave a session unreadable.
    let tmp = dir.join(format!("{id}.jsonl.tmp"));
    fs::write(&tmp, out).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))
}

fn set_recording(dir: &std::path::Path, id: &str, file: &str) -> Result<(), String> {
    set_first_line(dir, id, |meta| meta.recording = Some(file.to_string()))
}

fn set_speaker_names(
    dir: &std::path::Path,
    id: &str,
    names: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    set_first_line(dir, id, |meta| meta.speaker_names = Some(names))
}

fn set_paths(dir: &std::path::Path, id: &str, mode: &str) -> Result<(), String> {
    set_first_line(dir, id, |meta| meta.paths = Some(mode.to_string()))
}

/// Remember which recording a session produced, once capture has named it.
#[tauri::command]
pub fn history_set_recording(app: AppHandle, id: String, file: String) -> Result<(), String> {
    set_recording(&dir(&app)?, &id, &file)
}

/// Save the anonymous-label mapping the session ended with, so reopening the history shows
/// the names the user chose.
#[tauri::command]
pub fn history_set_speaker_names(
    app: AppHandle,
    id: String,
    names: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    set_speaker_names(&dir(&app)?, &id, names)
}

/// Remember how a two-source session was recognised, so a reopened one explains its own rows.
#[tauri::command]
pub fn history_set_paths(app: AppHandle, id: String, mode: String) -> Result<(), String> {
    set_paths(&dir(&app)?, &id, &mode)
}

/// Opens the file with its meta line. Called once, when a run starts.
#[tauri::command]
pub fn history_open(app: AppHandle, id: String, meta: Meta) -> Result<(), String> {
    append(&app, &id, &meta)
}

#[tauri::command]
pub fn history_append(app: AppHandle, id: String, entry: Entry) -> Result<(), String> {
    append(&app, &id, &entry)
}

/// Newest first. Reads every file to count its sentences — fine for the few hundred small
/// files this produces; give it an index if that ever stops being true.
#[tauri::command]
pub fn history_list(app: AppHandle) -> Result<Vec<Session>, String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir(&app)?).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // A file that cannot be read is skipped, not fatal: one damaged session must not
        // take the whole panel down with it.
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let Some(first) = lines.next() else { continue };
        out.push(Session {
            id: id.to_string(),
            meta: serde_json::from_str(first).ok(),
            count: lines.count(),
            bytes: entry.metadata().map(|m| m.len()).unwrap_or(0),
        });
    }
    // The id is an ISO timestamp, so lexical order is chronological order.
    out.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(out)
}

/// The session's sentences; the meta line is dropped. So is a half-written last line, which
/// is what a kill mid-session leaves behind — the point of one line per sentence is that the
/// damage stays local.
#[tauri::command]
pub fn history_read(app: AppHandle, id: String) -> Result<Vec<Entry>, String> {
    let text = fs::read_to_string(path(&app, &id)?).map_err(|e| e.to_string())?;
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .skip(1)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

#[tauri::command]
pub fn history_delete(app: AppHandle, id: String) -> Result<(), String> {
    fs::remove_file(path(&app, &id)?).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn history_clear(app: AppHandle) -> Result<(), String> {
    let d = dir(&app)?;
    fs::remove_dir_all(&d).map_err(|e| e.to_string())?;
    fs::create_dir_all(&d).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn history_open_dir(app: AppHandle) -> Result<(), String> {
    let path = dir(&app)?;
    app.opener().open_path(path.to_string_lossy().into_owned(), None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn history_dir(app: AppHandle) -> Result<String, String> {
    Ok(dir(&app)?.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_that_could_escape_the_history_folder_are_refused() {
        assert!(slug_ok("2026-09-16T14-03-22-123Z"));
        assert!(!slug_ok(""));
        assert!(!slug_ok(".."));
        assert!(!slug_ok("../../settings"));
        assert!(!slug_ok("a/b"));
        assert!(!slug_ok("a\\b"));
        assert!(!slug_ok("a.jsonl"));
        assert!(!slug_ok(&"x".repeat(65)));
    }

    /// Files written before these payloads were typed must keep opening, and new lines must
    /// keep looking like the old ones — same keys, same order, one format either way.
    #[test]
    fn lines_survive_the_round_trip_in_the_shape_already_on_disk() {
        let meta = r#"{"v":1,"at":1758153802123,"source":"auto","target":"en","model":"qwen3-livetranslate-flash-realtime","kind":"device"}"#;
        let m: Meta = serde_json::from_str(meta).unwrap();
        assert_eq!(m.target, "en");
        assert_eq!(serde_json::to_string(&m).unwrap(), meta);

        let entry = r#"{"at":1758153806000,"source":"你好","target":"Hello"}"#;
        let e: Entry = serde_json::from_str(entry).unwrap();
        assert_eq!(e.source, "你好");
        assert_eq!(serde_json::to_string(&e).unwrap(), entry);

        let timed = r#"{"at":1758153806000,"source":"你好","target":"Hello","start":1200,"end":3400}"#;
        let e: Entry = serde_json::from_str(timed).unwrap();
        assert_eq!((e.start, e.end), (Some(1200), Some(3400)));
        assert_eq!(serde_json::to_string(&e).unwrap(), timed);
    }

    /// The recording name arrives after the session file is already open, so rewriting the
    /// meta line must not disturb a single sentence.
    #[test]
    fn a_session_meta_can_gain_a_recording_name_without_touching_the_sentences() {
        let dir = temp_history("gain-recording");
        let meta = r#"{"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device"}"#;
        let lines = [
            meta,
            r#"{"at":2,"source":"你好","target":"Hello"}"#,
            r#"{"at":3,"source":"谢谢","target":"Thanks"}"#,
        ];
        fs::write(dir.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();

        set_recording(&dir, "s1", "microphone-123.wav").unwrap();

        let after = fs::read_to_string(dir.join("s1.jsonl")).unwrap();
        let mut got = after.lines();
        let first = got.next().unwrap();
        assert!(first.contains(r#""recording":"microphone-123.wav""#), "{first}");
        // Everything the session already knew is untouched, byte for byte.
        assert_eq!(got.next().unwrap(), lines[1]);
        assert_eq!(got.next().unwrap(), lines[2]);
        fs::remove_dir_all(dir).ok();
    }

    /// The mode is decided once, at the start, and must not disturb what was already written.
    #[test]
    fn a_session_meta_can_gain_the_recognition_mode_without_touching_the_sentences() {
        let dir = temp_history("gain-paths");
        let meta = r#"{"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device"}"#;
        let lines = [
            meta,
            r#"{"at":2,"source":"你好","target":"Hello"}"#,
            r#"{"at":3,"source":"謝謝","target":"Thanks"}"#,
        ];
        fs::write(dir.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();

        set_paths(&dir, "s1", "dual").unwrap();

        let after = fs::read_to_string(dir.join("s1.jsonl")).unwrap();
        let mut got = after.lines();
        let first = got.next().unwrap();
        assert!(first.contains(r#""paths":"dual""#), "{first}");
        assert_eq!(got.next().unwrap(), lines[1]);
        assert_eq!(got.next().unwrap(), lines[2]);
        fs::remove_dir_all(dir).ok();
    }

    /// A session file from before this field existed still opens, and stays written the way it
    /// was: an answer the app never recorded is not invented on the way out.
    #[test]
    fn an_older_session_keeps_its_shape_without_a_recognition_mode() {
        let meta = r#"{"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device","recording":"mix-1.mp3","speakerNames":{"speaker#2":"王總"}}"#;
        let back: Meta = serde_json::from_str(meta).unwrap();
        assert_eq!(back.paths, None);
        assert_eq!(serde_json::to_string(&back).unwrap(), meta);
    }

    #[test]
    fn speaker_names_are_stored_as_the_anonymous_label_mapping() {
        let dir = temp_history("names");
        fs::write(
            dir.join("s1.jsonl"),
            r#"{"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device"}
{"at":2,"source":"你好","target":"Hello"}
"#,
        )
        .unwrap();

        let mut names = std::collections::BTreeMap::new();
        names.insert("講者 2".to_string(), "王總".to_string());
        set_speaker_names(&dir, "s1", names).unwrap();

        let first = fs::read_to_string(dir.join("s1.jsonl")).unwrap().lines().next().unwrap().to_string();
        assert!(first.contains(r#""speakerNames":{"講者 2":"王總"}"#), "{first}");
        let back: Meta = serde_json::from_str(&first).unwrap();
        assert_eq!(back.speaker_names.unwrap().get("講者 2").unwrap(), "王總");
        fs::remove_dir_all(dir).ok();
    }

    /// A line written before these fields existed must re-serialise exactly as it came in —
    /// an absent field stays absent, so old sessions keep their shape.
    #[test]
    fn an_old_meta_line_gains_nothing_it_was_not_given() {
        let meta = r#"{"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device"}"#;
        let m: Meta = serde_json::from_str(meta).unwrap();
        assert_eq!(serde_json::to_string(&m).unwrap(), meta);
    }

    fn temp_history(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("realingo-history-{}-{case}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn grouped_history_keeps_each_source_time_without_changing_old_lines() {
        let json = r#"{"at":1758153806000,"source":"for MIT\nfor a PhD","target":"在麻省理工學院攻讀博士","parts":[{"startMs":1000,"endMs":2000,"text":"for MIT"},{"startMs":2000,"endMs":3000,"text":"for a PhD"}]}"#;
        let entry: Entry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.parts.len(), 2);
        assert_eq!(entry.parts[0].start_ms, 1_000);
        assert_eq!(serde_json::to_string(&entry).unwrap(), json);
    }

    #[test]
    fn a_saved_line_remembers_which_side_spoke_and_old_lines_gain_nothing() {
        let old = r#"{"at":1758153806000,"source":"hello","target":"你好","speaker":"speaker#1"}"#;
        let parsed: Entry = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.side, None, "a line written before the mark existed has none");
        assert_eq!(serde_json::to_string(&parsed).unwrap(), old, "and it is written back unchanged");
        let new = r#"{"at":1758153806000,"source":"hello","target":"你好","side":"far"}"#;
        assert_eq!(serde_json::from_str::<Entry>(new).unwrap().side.as_deref(), Some("far"));
    }
}
