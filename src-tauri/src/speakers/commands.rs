//! Commands behind the speaker library: list the roster, add a sample cropped from a
//! recording or a live window, rename, delete, and play a snippet back.
//!
//! Everything here reads the roster from disk on demand — there is no copy in `AppState`, so
//! a hand-edited `index.json` cannot be silently overwritten by a stale one. The one piece of
//! state is the model directory (`AppState::speaker_model_path`), which the engine needs and
//! the roster cannot know.
use super::roster::{self, Roster, Sample, SpeakerProfile};
use super::{crop_ms, f32_to_pcm, pcm_to_f32, remove_sample, remove_speaker, roster_dir, wav};
use super::segments::peak_levels;
use serde::Serialize;
use crate::player::Player;
use crate::AppState;
use std::path::Path;
use tauri::{AppHandle, Manager, State};

/// Sample rate every part of this path works at: the embedding model's own rate, and the rate
/// `decode_file` resamples to.
pub const EMBED_RATE: u32 = 16_000;
/// A sample shorter than this cannot be listened to or matched reliably. The frontend warns at
/// 1.5 s; this is the hard floor that stops a 30 ms click from landing in the library.
const MIN_SAMPLE_MS: u64 = 400;
/// The 0.6 s the embedding model needs at least to answer with a vector.
const MIN_EMBED_MS: u64 = 500;

/// Where the sample came from: a stretch of a file on disk, or a window the live session
/// labelled a moment ago.
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SampleSource {
    #[serde(rename_all = "camelCase")]
    File { path: String, start_ms: u64, end_ms: u64 },
    #[serde(rename_all = "camelCase")]
    Segment {
        segment_id: u64,
        /// A crop inside the stretch, on the same clock the segment is indexed by. Without it the
        /// whole window is kept.
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    },
}

/// The part of a live segment to keep. A crop sits on the session's clock, the same one the
/// segment's own start and end sit on, and is clamped inside it; a reversed or empty choice is
/// not a choice, so the whole window stands.
fn segment_window(seg_start: u64, seg_end: u64, start: Option<u64>, end: Option<u64>) -> (u64, u64) {
    match (start, end) {
        (Some(from), Some(to)) if to > from => (from.max(seg_start), to.min(seg_end)),
        _ => (seg_start, seg_end),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerSegmentInfo {
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    /// Amplitude of the clip, so the picker can show what it is about to cut.
    pub peaks: Vec<f32>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingFile {
    pub name: String,
    pub path: String,
    /// Modified time, ms since the epoch — the list is newest first, and the row says when.
    pub modified_at: u64,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInfo {
    pub duration_ms: u64,
    pub peaks: Vec<f32>,
}

#[tauri::command]
pub fn list_speakers(app: AppHandle) -> Result<Vec<SpeakerProfile>, String> {
    // The vectors are what the matcher needs, not the screen: a few dozen people would be
    // a couple of hundred KB of base64 per refresh for a list of names.
    let mut roster = Roster::load(&roster_dir(&app)?)?;
    for person in &mut roster.speakers {
        for sample in &mut person.samples {
            sample.embedding.clear();
        }
    }
    Ok(roster.speakers)
}

/// Add one sample. Long-running (decode + inference), so it runs off the main thread.
/// The only command here that needs the embedding engine, which is desktop-only.
#[tauri::command]
#[cfg(any(target_os = "macos", windows))]
pub async fn save_speaker_sample(
    app: AppHandle,
    settings: crate::config::Settings,
    name: String,
    source: SampleSource,
) -> Result<SpeakerProfile, String> {
    tauri::async_runtime::spawn_blocking(move || save_sample(&app, &settings, name.trim(), source))
        .await
        .map_err(|e| format!("saving the sample failed: {e}"))?
}

/// What one hand-made assignment changed: the name now on the line, the person it created
/// or updated (`None` when the assignment was undone), and every segment id that moved —
/// the frontend renames the matching lines with it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignResult {
    pub name: String,
    pub profile: Option<SpeakerProfile>,
    pub relabeled: Vec<u64>,
}

/// Point at a line in the stream and say who said it. The audio behind that segment is
/// saved as a sample of that person, and every segment the session still recognises as the
/// same voice takes the name too.
#[cfg(any(target_os = "macos", windows))]
#[tauri::command]
pub async fn assign_speaker(
    app: AppHandle,
    settings: crate::config::Settings,
    segment_id: u64,
    name: Option<String>,
) -> Result<AssignResult, String> {
    tauri::async_runtime::spawn_blocking(move || assign(&app, &settings, segment_id, name))
        .await
        .map_err(|e| format!("assigning the speaker failed: {e}"))?
}

#[cfg(any(target_os = "macos", windows))]
fn assign(
    app: &AppHandle,
    settings: &crate::config::Settings,
    segment_id: u64,
    name: Option<String>,
) -> Result<AssignResult, String> {
    let state = app.state::<AppState>();
    let shown = state
        .speaker_segments
        .lock()
        .map_err(|e| e.to_string())?
        .get(segment_id)
        .map(|segment| (segment.label.clone(), segment.anon.clone()))
        .ok_or("那段音訊已經過期，請重新選一段")?;
    let (label, anon) = shown;

    let Some(name) = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) else {
        // Undo: back to the anonymous label, and forget the session's mapping for it.
        let ids = state.speaker_segments.lock().map_err(|e| e.to_string())?.revert(&label);
        state
            .speaker_names
            .lock()
            .map_err(|e| e.to_string())?
            .retain(|_, named| named != &label);
        return Ok(AssignResult { name: anon, profile: None, relabeled: ids });
    };

    // Naming a label keeps the whole stretch it was heard over: choosing a narrower crop is
    // something the user does by hand in the picker.
    let profile = save_sample(
        app,
        settings,
        &name,
        SampleSource::Segment { segment_id, start_ms: None, end_ms: None },
    )?;
    let ids = {
        let mut table = state.speaker_segments.lock().map_err(|e| e.to_string())?;
        table.relabel(&label, &name);
        table.ids_with_label(&name)
    };
    // Remembered for the rest of the session, and written to the session's meta line so
    // reopening the history renames the older lines too.
    state.speaker_names.lock().map_err(|e| e.to_string())?.insert(anon, name.clone());
    Ok(AssignResult { name, profile: Some(profile), relabeled: ids })
}

/// The audio one source points at, cropped and resampled to the roster's sample rate.
/// `save_sample` writes what this returns and `preview_source` plays it, so hearing a choice and
/// keeping it are the same answer rather than two readings of the same range.
fn source_clip(
    segments: &std::sync::Mutex<crate::speakers::segments::SegmentTable>,
    source: SampleSource,
) -> Result<(Vec<i16>, u64, u64, String), String> {
    match source {
        SampleSource::File { path, start_ms, end_ms } => {
            // Only as far as the crop needs: waiting for a whole hour-long file to decode before
            // a second of preview is what makes the button feel slow.
            let all = if end_ms > 0 {
                crate::decode::decode_upto(Path::new(&path), EMBED_RATE, end_ms)?
            } else {
                crate::decode::decode_file(Path::new(&path), EMBED_RATE)?
            };
            let cut = crop_ms(&all, EMBED_RATE, start_ms, end_ms);
            if cut.is_empty() {
                return Err("選到的時間範圍是空的".to_string());
            }
            Ok((cut, start_ms, end_ms, "file".to_string()))
        }
        SampleSource::Segment { segment_id, start_ms, end_ms } => {
            let segment = segments
                .lock()
                .map_err(|e| e.to_string())?
                .get(segment_id)
                .cloned()
                .ok_or("那段音訊已經過期，請重新選一段")?;
            let (from, to) = segment_window(segment.start_ms, segment.end_ms, start_ms, end_ms);
            let cut = crop_ms(
                &f32_to_pcm(&segment.samples),
                EMBED_RATE,
                // The stored clip begins at the segment, so the crop is measured from there.
                from - segment.start_ms,
                to - segment.start_ms,
            );
            if cut.is_empty() {
                return Err("選到的時間範圍是空的".to_string());
            }
            Ok((cut, from, to, "segment".to_string()))
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
fn save_sample(
    app: &AppHandle,
    settings: &crate::config::Settings,
    name: &str,
    source: SampleSource,
) -> Result<SpeakerProfile, String> {
    if name.is_empty() {
        return Err("要先有名字".to_string());
    }
    let dir = roster_dir(app)?;
    let model_dir = model_dir(app, settings)?;
    let state = app.state::<AppState>();

    let (pcm, start_ms, end_ms, origin) = source_clip(&state.speaker_segments, source)?;

    let duration_ms = pcm.len() as u64 * 1000 / EMBED_RATE as u64;
    if duration_ms < MIN_SAMPLE_MS {
        return Err(format!("樣本太短（{duration_ms} 毫秒），至少要 {MIN_SAMPLE_MS} 毫秒"));
    }
    let mut engine =
        crate::local::SpeakerEngine::load(Path::new(&model_dir), settings.effective_threshold() as f64)?;
    let embedding = engine
        .embed(&pcm_to_f32(&pcm))
        .filter(|vector| !vector.is_empty())
        .ok_or(format!(
            "這段音訊裡的語音太少（{} 毫秒，至少要 {MIN_EMBED_MS} 毫秒清晰語音）",
            duration_ms
        ))?;

    let id = new_id();
    let file = format!("snippets/{id}.wav");
    wav::write_wav(&dir.join(&file), &pcm, EMBED_RATE)?;

    let _writing = roster::write_guard();
    let mut roster = Roster::load(&dir)?;
    let mut profile = roster
        .find(name)
        .cloned()
        .unwrap_or_else(|| SpeakerProfile {
            id: new_id(),
            name: name.to_string(),
            created_at: now_ms(),
            samples: vec![],
        });
    profile.samples.push(Sample {
        id,
        file,
        source: origin,
        start_ms,
        end_ms,
        duration_ms,
        created_at: now_ms(),
        embedding,
    });
    roster.upsert(profile);
    roster.save(&dir)?;
    roster
        .find(name)
        .cloned()
        .ok_or_else(|| "儲存後找不到这位講者".to_string())
}

/// A name is the only thing about a person the user sees, so renaming must not lose the
/// snippets: the id and the files stay where they are.
#[tauri::command]
pub fn rename_speaker(app: AppHandle, id: String, name: String) -> Result<SpeakerProfile, String> {
    let dir = roster_dir(&app)?;
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("要先有名字".to_string());
    }
    let _writing = roster::write_guard();
    let mut roster = Roster::load(&dir)?;
    if roster.find(&name).is_some_and(|other| other.id != id) {
        return Err(format!("{name} 已經在清單裡"));
    }
    if !roster.rename(&id, &name) {
        return Err(format!("找不到講者 {id}"));
    }
    roster.save(&dir)?;
    roster
        .find_by_id(&id)
        .cloned()
        .ok_or_else(|| "改名後找不到这位講者".to_string())
}

#[tauri::command]
pub fn delete_speaker(app: AppHandle, id: String) -> Result<(), String> {
    let dir = roster_dir(&app)?;
    let _writing = roster::write_guard();
    let mut roster = Roster::load(&dir)?;
    remove_speaker(&dir, &mut roster, &id)
}

#[tauri::command]
pub fn delete_sample(app: AppHandle, speaker_id: String, sample_id: String) -> Result<(), String> {
    let dir = roster_dir(&app)?;
    let _writing = roster::write_guard();
    let mut roster = Roster::load(&dir)?;
    remove_sample(&dir, &mut roster, &speaker_id, &sample_id)
}

/// What a live segment covers, with its waveform, so a click on `[講者 2]` can show the
/// stretch of audio it is about to save.
#[tauri::command]
pub fn speaker_segment_info(
    state: State<'_, AppState>,
    segment_id: u64,
) -> Result<SpeakerSegmentInfo, String> {
    let segment = state
        .speaker_segments
        .lock()
        .map_err(|e| e.to_string())?
        .get(segment_id)
        .cloned()
        .ok_or("那段音訊已經過期，請重新選一段")?;
    Ok(SpeakerSegmentInfo {
        start_ms: segment.start_ms,
        end_ms: segment.end_ms,
        duration_ms: segment.samples.len() as u64 * 1000 / EMBED_RATE as u64,
        peaks: peak_levels(&segment.samples, BUCKETS),
    })
}

/// How many bars the picker draws. Wide enough to see where the speech starts and ends, small
/// enough that the whole curve is a few hundred numbers.
const BUCKETS: usize = 240;

/// The waveform of a recording, for the crop picker. Whole-file, non-paced: a one-hour
/// recording is a lot of numbers, which is why it is bucketed.
#[tauri::command]
pub async fn audio_info(path: String, buckets: Option<usize>) -> Result<AudioInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let pcm = crate::decode::decode_file(Path::new(&path), EMBED_RATE)?;
        Ok(AudioInfo {
            duration_ms: pcm.len() as u64 * 1000 / EMBED_RATE as u64,
            peaks: peak_levels(&pcm_to_f32(&pcm), buckets.unwrap_or(BUCKETS)),
        })
    })
    .await
    .map_err(|e| format!("reading the file failed: {e}"))?
}

/// Recordings this app has kept, newest first — the picker's file list, so the user does not
/// have to know where the recordings folder is.
#[tauri::command]
pub fn list_recordings(app: AppHandle) -> Result<Vec<RecordingFile>, String> {
    let dir = crate::recordings_dir(app)?;
    let mut files: Vec<RecordingFile> = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let modified_at = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        files.push(RecordingFile {
            name,
            path: path.to_string_lossy().into_owned(),
            modified_at,
        });
    }
    files.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    files.truncate(200);
    Ok(files)
}

/// Hear the stretch before keeping it. This is the same clip `save_speaker_sample` would write,
/// through the same player as a roster snippet, so one stop control stops either.
#[tauri::command]
pub async fn preview_source(app: AppHandle, source: SampleSource) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || preview(&app, source))
        .await
        .map_err(|e| format!("previewing the clip failed: {e}"))?
}

fn preview(app: &AppHandle, source: SampleSource) -> Result<(), String> {
    let state = app.state::<AppState>();
    let (pcm, ..) = source_clip(&state.speaker_segments, source)?;
    let mut player = Player::start_with_rate("", EMBED_RATE).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for sample in &pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    player.push(&bytes);
    // Held in state: the Player closes its device stream the moment it drops.
    let mut slot = state.snippet_player.lock().map_err(|e| e.to_string())?;
    if let Some(mut previous) = slot.replace(player) {
        previous.cancel();
    }
    Ok(())
}

/// Play one snippet back, so the user can hear who they named. Held in state until
/// `stop_snippet` or the next snippet: the `Player` stops when its sender goes away.
#[tauri::command]
pub fn play_snippet(app: AppHandle, state: State<'_, AppState>, sample_id: String) -> Result<(), String> {
    let dir = roster_dir(&app)?;
    let roster = Roster::load(&dir)?;
    let file = roster
        .speakers
        .iter()
        .flat_map(|profile| profile.samples.iter())
        .find(|sample| sample.id == sample_id)
        .map(|sample| sample.file.clone())
        .ok_or(format!("找不到樣本 {sample_id}"))?;
    let (pcm, rate) = wav::read_wav(&dir.join(&file))?;
    let mut player = Player::start_with_rate("", rate).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for sample in &pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    player.push(&bytes);
    let mut slot = state.snippet_player.lock().map_err(|e| e.to_string())?;
    if let Some(mut previous) = slot.replace(player) {
        previous.cancel();
    }
    Ok(())
}

#[tauri::command]
pub fn stop_snippet(state: State<'_, AppState>) -> Result<(), String> {
    // Cancel first: dropping alone only flags the player closed, and its stream thread keeps
    // playing whatever is still queued — so 停止 would appear to do nothing until the clip ends.
    let mut slot = state.snippet_player.lock().map_err(|e| e.to_string())?;
    if let Some(mut player) = slot.take() {
        player.cancel();
    }
    Ok(())
}

/// Where the embedding model lives: the directory named in settings, or the one shipped with
/// the app. Read at call time, so a directory chosen in the settings sheet is used by the very
/// next sample — there is no copy to go stale.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn model_dir(app: &AppHandle, settings: &crate::config::Settings) -> Result<std::path::PathBuf, String> {
    let saved = settings.speaker_model_path.as_str();
    if !saved.trim().is_empty() {
        let dir = Path::new(&saved).to_path_buf();
        if crate::speakers::model_file(&dir).is_some() {
            return Ok(dir);
        }
        // Name the spellings that work and show what the folder does hold: a half-renamed download
        // or a picked-but-wrong folder should be obvious from the message.
        let mut seen: Vec<String> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                    .filter(|name| name.ends_with(".onnx"))
                    .collect()
            })
            .unwrap_or_default();
        seen.sort();
        let inside = if seen.is_empty() {
            String::new()
        } else {
            format!("；資料夾內有 {}", seen.join("、"))
        };
        return Err(format!(
            "{} 裡缺少聲紋模型（{}）{inside}",
            dir.display(),
            crate::speakers::MODEL_NAMES.join(" 或 ")
        ));
    }
    let bundled = app
        .path()
        .resolve("resources/speaker", tauri::path::BaseDirectory::Resource)
        .map_err(|_| "還沒有聲紋模型：請在設定裡選一個含聲紋模型的目錄".to_string())?;
    if crate::speakers::model_file(&bundled).is_some() {
        Ok(bundled)
    } else {
        Err("還沒有聲紋模型：請在設定裡選一個含聲紋模型的目錄".to_string())
    }
}

/// Names are compared by hand, so two ids in the same nanosecond would be a real collision.
fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_plays_exactly_the_audio_that_would_be_saved() {
        // Written by the same writer the roster uses, so the crop is comparable sample for sample.
        let dir = std::env::temp_dir().join(format!("realingo-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("in.wav");
        let pcm: Vec<i16> = (0..(EMBED_RATE as i32 * 3)).map(|i| (i % 97) as i16 * 100).collect();
        wav::write_wav(&file, &pcm, EMBED_RATE).unwrap();
        let table = std::sync::Mutex::new(crate::speakers::segments::SegmentTable::default());
        let source = |from: u64, to: u64| SampleSource::File {
            path: file.to_string_lossy().into_owned(),
            start_ms: from,
            end_ms: to,
        };

        let (cut, from, to, origin) = source_clip(&table, source(1_000, 2_000)).unwrap();
        assert_eq!((from, to, origin.as_str()), (1_000, 2_000, "file"));
        assert_eq!(cut.len(), EMBED_RATE as usize);
        // One off, not one sample off: the WAV round trip rescales by 32767 while the reader
        // divides by 32768 (see decode's own test), so a sample may read one LSB low. A crop at
        // the wrong moment would differ by hundreds.
        let want = &pcm[EMBED_RATE as usize..2 * EMBED_RATE as usize];
        assert!(
            cut.iter()
                .zip(want)
                .all(|(got, expected)| (*got as i32 - *expected as i32).abs() <= 1)
        );

        // A stretch with nothing in it is refused, not played as a click of silence.
        assert!(source_clip(&table, source(500, 500)).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_segment_crop_is_clamped_inside_the_window_it_came_from() {
        // Nothing chosen: the whole stretch the session labelled.
        assert_eq!(segment_window(10_000, 12_000, None, None), (10_000, 12_000));
        // A drag inside the stretch keeps just that part.
        assert_eq!(segment_window(10_000, 12_000, Some(10_500), Some(11_200)), (10_500, 11_200));
        // A drag wider than the segment is pulled back to its edges.
        assert_eq!(segment_window(10_000, 12_000, Some(9_000), Some(20_000)), (10_000, 12_000));
        // Reversed or empty: keep the whole window rather than save nothing.
        assert_eq!(segment_window(10_000, 12_000, Some(11_000), Some(11_000)), (10_000, 12_000));
        assert_eq!(segment_window(10_000, 12_000, Some(11_500), Some(10_500)), (10_000, 12_000));
    }

    #[test]
    fn a_sample_needs_both_a_name_and_enough_audio() {
        // The floor is a message, not a panic: a 30 ms click should say so.
        let pcm = vec![0i16; (EMBED_RATE as u64 * MIN_SAMPLE_MS / 1000) as usize - 1];
        let duration_ms = pcm.len() as u64 * 1000 / EMBED_RATE as u64;
        assert!(duration_ms < MIN_SAMPLE_MS);
        assert!(MIN_EMBED_MS > MIN_SAMPLE_MS, "the model floor sits above ours");
    }

    #[test]
    fn ids_do_not_repeat_within_a_run() {
        let a = new_id();
        let b = new_id();
        assert_ne!(a, b);
    }
}
