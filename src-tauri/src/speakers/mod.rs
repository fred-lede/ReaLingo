//! The people the app can name, and the voice samples that back each name.
//!
//! Plain Rust with no platform gate: the roster is JSON plus WAV files, so the
//! same code has to compile for Android even though the model that turns audio
//! into a comparison vector lives in `local` (see the spec's platform rule).

pub mod roster;
pub mod segments;
pub mod wav;

use std::path::PathBuf;
use tauri::Manager;

/// Length of one embedding vector for the 3D-Speaker model the app ships. The
/// roster stores vectors, so it needs the number even where the model does not.
pub const DIM: usize = 512;

/// Cosine similarity, the same arithmetic the live diarizer uses — one
/// implementation so a threshold means the same thing in both places.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| (*x as f64) * (*y as f64)).sum();
    let norm_a: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let norm_b: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b)) as f32
}

/// `<app_data_dir>/speakers` — created on demand, like the history folder.
pub fn roster_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("app data dir: {err}"))?
        .join("speakers");
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    Ok(dir)
}

/// `<app_data_dir>/speakers/snippets` — one WAV per stored sample.
pub fn snippet_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = roster_dir(app)?.join("snippets");
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    Ok(dir)
}
