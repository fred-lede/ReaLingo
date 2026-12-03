# 講者資料庫（Speaker Library）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the app's per-session `講者 N` labels into a persistent, editable local speaker roster with playable voice samples, matched automatically in both local and cloud mode, and assignable by hand from the stream.

**Architecture:** A plain-Rust roster on disk (`index.json` + one WAV per sample) that never depends on sherpa, plus the existing sherpa embedding engine which now compares against that roster. The session keeps a bounded table of the audio it labelled, so "the segment behind this label" can be turned into a new sample for a named person. The webview only asks for things by id; every crop, embedding, WAV write and label match happens in Rust.

**Tech Stack:** Rust (Tauri 2, sherpa-onnx 1.13, symphonia 0.6.1, base64 0.23.1, serde, cpal), Vue 3 + TypeScript, `node --test`.

**Spec:** `docs/superpowers/specs/2026-12-03-speaker-library-design.md` — read it together with this plan; the spec argues the decisions, this plan names the files and tests.

## Global Constraints

- No new npm dependency. No new Rust crate: `base64 = "0.23.1"`, `symphonia`, `sherpa-onnx = "1.13"`, `cpal` are already in `src-tauri/Cargo.toml`; the spec forbids adding `hound` (WAV headers are written by hand, mirroring `src-tauri/src/recording.rs:192`).
- Every Rust test run needs the SDK root: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml` — without it bindgen dies with `fatal error: 'stdio.h' file not found`.
- Frontend tests: `npm test` (= `node --test tests/*.test.mjs`); a single file: `node --test tests/speakers.test.mjs`.
- Type check: `npx vue-tsc --noEmit`. Adding a key to `src/core/i18n.ts`'s `zh` or `en` dict without adding it to `zhTW` fails `vue-tsc` with **TS2739** (`const zhTW: typeof zh`); `npm test` does not catch it.
- Desktop only (spec §3, §10): sherpa-dependent commands keep the existing `#[cfg(any(target_os = "macos", windows))]` gate. The roster module itself is plain Rust with no `cfg`. Android gets nothing new.
- Snippet audio format is fixed everywhere: **16 kHz, mono, PCM16 WAV**.
- Display formats are already shipped and must not change (spec §9): stream `[王總]  text`, overlay/TXT `王總：text`, SRT prefix on the source line only.
- Chinese UI strings are written literally and kept short — do not let a generated hint drift into English mid-sentence.
- Commit after every task with the message given in its last step.

## File Structure

New:

| File | Responsibility |
|---|---|
| `src-tauri/src/speakers/mod.rs` | Module root: the roster/snippet directory paths, re-exports. |
| `src-tauri/src/speakers/roster.rs` | The roster data model, `index.json` load/save (atomic), base64 f32 embeddings, best-match. |
| `src-tauri/src/speakers/wav.rs` | Write and read our own 16 kHz mono PCM16 snippet files. |
| `src-tauri/src/speakers/segments.rs` | The bounded segment table: segment id → label + samples + span. |
| `src-tauri/src/speakers/match.rs` | The pure span-overlap matcher shared by local and cloud labelling. |
| `src/core/speakers.ts` | Typed wrappers for every roster command (the `src/core/relay-asr.ts` pattern). |
| `src/core/speaker-picker.ts` | Pure selection math: clamp / drag / line-range / format / validity. |
| `src/desktop/components/Speakers.vue` | The 講者 sheet: roster list, rename, delete, play, add sample. |
| `src/desktop/components/SpeakerPicker.vue` | The crop window: waveform on top, transcript lines below, linked. |
| `src/desktop/components/SpeakerPopover.vue` | The inline menu on `[講者 N]`. |
| `tests/speakers.test.mjs` | The pure math, the command wrappers, and the component wiring greps. |

Modified:

| File | What changes |
|---|---|
| `src-tauri/src/decode.rs` | Add the non-paced `decode_file`. |
| `src-tauri/src/local/speaker.rs` | `SpeakerEngine::embed` + roster-aware `label`; delete the now-dead in-memory `SpeakerManager`. |
| `src-tauri/src/local/session.rs` | Feed the roster and the settings threshold into the engine; push each labelled window into the segment table. |
| `src-tauri/src/realtime.rs` | `Event.speaker_segment`; the cloud-mode label lookup. |
| `src-tauri/src/lib.rs` | `mod speakers;`, the new commands, the capture tee, the new `AppState` fields. |
| `src-tauri/src/history.rs` | `Meta.recording`, `Meta.speaker_names`, `Entry.speaker`; two meta-rewriting commands. |
| `src-tauri/src/player.rs` | A player that can be opened at an arbitrary input rate. |
| `src/core/stream.ts` | `Line.speakerSegment`, `current.speakerSegment`, `RtEvent.speakerSegment`; export the running session id. |
| `src/core/i18n.ts` | The new keys in all three dicts. |
| `src/desktop/App.vue` | The two entry points, the popover, the retroactive rename of live lines, the recording-name hook. |
| `src/shared/History.vue` | Resolve `meta.speakerNames` when rendering an entry's speaker. |

## Review Focus

None of the task tests below exercise these inputs; each line gets its test pinned in the task that owns the code.

1. **A snippet WAV whose file was deleted by hand** — the roster must still load, the sample must vanish, and the person must stay listed with the rest of their samples (not an empty shell, not an error).
2. **A corrupt `index.json`** — the app must refuse to start the roster, rename the broken file aside rather than overwrite it, and never lose the user's data silently.
3. **A crop that lands outside the file** (start or end past the duration, or start > end after a drag flick) — clamp to the file, never produce a negative duration or a 0-byte WAV.
4. **A server transcript line whose span is on a clock that is not the audio clock** (OpenAI Continuous `elapsed_ms`, Volc `start_time`) — it must stay unnamed; a wrong name is worse than no name.
5. **The same person labelled twice in one session, then assigned by hand** — the rename must reach every line of that speaker, in the live view and after the session is saved, without rewriting the JSONL entries.

---

## Task 1: The roster on disk

**Files:**
- Create: `src-tauri/src/speakers/mod.rs`, `src-tauri/src/speakers/roster.rs`, `src-tauri/src/speakers/wav.rs`
- Modify: `src-tauri/src/lib.rs` (add `pub mod speakers;` next to the other `mod` lines)
- Test: unit tests inside `roster.rs` and `wav.rs`

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `speakers::roster::SpeakerProfile { id: String, name: String, created_at: u64, samples: Vec<Sample> }` — serde `rename_all = "camelCase"`.
  - `speakers::roster::Sample { id: String, file: String, source: String, start_ms: u64, end_ms: u64, duration_ms: u64, created_at: u64, embedding: Vec<f32> }` — `file` is relative to the roster dir (`"snippets/u-….wav"`); the on-disk form of `embedding` is base64.
  - `speakers::roster::Roster { version: u32, dim: usize, speakers: Vec<SpeakerProfile> }` with `empty()`, `load(dir: &Path) -> Result<Roster, String>`, `save(&self, dir: &Path) -> Result<(), String>`, `find(&self, name: &str)`, `find_by_id(&self, id: &str)`, `upsert(SpeakerProfile)`, `rename(&mut self, id: &str, name: &str) -> bool`, `remove(&mut self, id: &str) -> Option<SpeakerProfile>`, `remove_sample(&mut self, speaker_id: &str, sample_id: &str) -> bool`, `best_match(&self, embedding: &[f32], threshold: f32) -> Option<(String, f32)>`.
  - `speakers::wav::write_wav(path: &Path, samples: &[i16], rate: u32) -> Result<(), String>` and `speakers::wav::read_wav(path: &Path) -> Result<(Vec<i16>, u32), String>`.
  - `speakers::roster_dir(app: &AppHandle) -> Result<PathBuf, String>` → `app_data_dir()/speakers`, `speakers::snippet_dir(app: &AppHandle) -> Result<PathBuf, String>` → `…/speakers/snippets`; both `create_dir_all` first.
  - `pub fn speakers::cosine(a: &[f32], b: &[f32]) -> f32` — one shared implementation (it already exists privately in `local/speaker.rs`; move it here so the roster and the engine use the same arithmetic, and keep `local/speaker.rs` calling this one).
  - `pub const speakers::DIM: usize = 512;`

- [x] **Step 1: Write the failing round-trip test** in `roster.rs`'s `mod tests`:

```rust
#[test]
fn a_roster_survives_the_round_trip_through_disk() {
    let dir = tempdir();                       // the repo's existing temp-dir helper pattern
    let mut r = Roster::empty();
    r.upsert(profile("王總", vec![sample_with_embedding(&[0.25, -0.5, 1.0])]));
    r.save(&dir).unwrap();
    let back = Roster::load(&dir).unwrap();
    assert_eq!(back.speakers[0].name, "王總");
    assert_eq!(back.speakers[0].samples[0].embedding.map(|v| v.to_bits()),
               vec![0.25f32, -0.5, 1.0].map(|v| v.to_bits()));   // base64 must be bit-exact
}
```

- [x] **Step 2: Run it and watch it fail** — `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml speakers:: 2>&1 | tail -20`, expected: `cannot find type Roster` / module missing.
- [x] **Step 3: Implement `roster.rs`.** The embedding field uses a serde helper module so the JSON stays compact:

```rust
mod embedding_b64 {
    // f32 little-endian ↔ base64, via base64::engine::general_purpose::STANDARD
    pub fn serialize<S: serde::Serializer>(v: &Vec<f32>, s: S) -> Result<S::Ok, S::Error>;
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<f32>, D::Error>;
}
```

`Roster::load` returns `Roster::empty()` when `index.json` does not exist yet, filters out any sample whose `file` is missing under `dir`, and on unparseable JSON renames `index.json` → `index.json.bak` and returns `Err` naming that backup path. `Roster::save` writes `index.json.tmp` then `rename`s over the target. `best_match` scores every sample of every speaker with the crate's cosine and returns the single best `(name, score)` whose score ≥ threshold.

- [x] **Step 4: Write the failing WAV test** in `wav.rs`:

```rust
#[test]
fn a_snippet_wav_reads_back_as_the_samples_written() {
    let path = tempdir().join("s.wav");
    write_wav(&path, &[0, 1000, -1000, i16::MIN, i16::MAX], 16_000).unwrap();
    assert_eq!(read_wav(&path).unwrap(), (vec![0, 1000, -1000, i16::MIN, i16::MAX], 16_000));
}
```

- [x] **Step 5: Implement `wav.rs`** — a 44-byte RIFF/WAVE header (PCM format 1, mono, the given rate) then the little-endian samples, mirroring `recording.rs:192`; `read_wav` parses only what we write (fixed 44-byte header) and errors with the path when the file is shorter than the header claims.

- [x] **Step 6: Write the failing data-loss tests** in `roster.rs`:

```rust
#[test]
fn a_sample_whose_wav_was_deleted_disappears_but_its_person_stays() { /* one of two samples kept */ }

#[test]
fn a_corrupt_index_is_moved_aside_instead_of_overwritten() { /* index.json.bak exists; load() errs */ }
```

- [x] **Step 7: Run the module tests** — same command as Step 2; expected: all pass.
- [x] **Step 8: Commit**

```bash
git add src-tauri/src/speakers src-tauri/src/lib.rs
git commit -m "feat(speakers): a roster of named voices on disk, with playable snippets"
```

---

## Task 2: A decoder that does not pace itself

**Files:**
- Modify: `src-tauri/src/decode.rs` (`stream_file` at `decode.rs:25`)
- Test: unit tests in `decode.rs`

**Interfaces:**
- Consumes: nothing from Task 1 except `speakers::wav::write_wav` for the fixture.
- Produces: `decode::decode_file(path: &Path, rate: u32) -> Result<Vec<i16>, String>` — the whole file, resampled to `rate`, mono. `stream_file` keeps its current signature and behaviour.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn a_whole_file_decodes_to_the_samples_that_were_written() {
    let path = tempdir().join("in.wav");
    let pcm: Vec<i16> = (0..1600).map(|i| (i as i16) * 3).collect();
    speakers::wav::write_wav(&path, &pcm, 16_000).unwrap();
    assert_eq!(decode_file(&path, 16_000).unwrap(), pcm);
}

#[test]
fn a_missing_file_says_which_file_is_missing() {
    assert!(decode_file(Path::new("/nope/missing.wav"), 16_000).unwrap_err().contains("missing.wav"));
}
```

- [x] **Step 2: Run it, expect `cannot find function decode_file`.** Command: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml decode:: 2>&1 | tail -20`.
- [x] **Step 3: Implement.** Lift the symphonia body of `stream_file` into a private `fn decode_to_f32(path: &Path, rate: u32) -> Result<Vec<f32>, String>`; `stream_file` calls it and paces the chunks out over the channel exactly as today; `decode_file` calls it and converts to `Vec<i16>`. The reason this exists at all goes in the doc comment: `stream_file` is real-time-paced and must never be used to crop or measure a file.
- [x] **Step 4: Run `decode::` and `recording::` tests** — expected: pass (the streaming path's own tests prove the refactor did not change pacing).
- [x] **Step 5: Commit** `git commit -m "feat(decode): a non-paced whole-file decode for cropping and waveforms"`

---

## Task 3: The engine matches the roster, and the slider wins

**Files:**
- Modify: `src-tauri/src/local/speaker.rs` (`SpeakerEngine` at `:35`, `label` at `:78`, `SpeakerManager` at `:125`), `src-tauri/src/local/session.rs` (the `SpeakerEngine::load` call and the environment-based threshold), `src-tauri/src/config.rs`
- Test: unit tests in `local/speaker.rs`

**Interfaces:**
- Consumes: `speakers::roster::Roster::best_match(&self, embedding: &[f32], threshold: f32) -> Option<(String, f32)>` from Task 1.
- Produces:
  - `SpeakerEngine::embed(&mut self, samples: &[f32]) -> Option<Vec<f32>>` — feeds `samples` to a **fresh** stream (`create_stream()` per call, then `accept_waveform(16_000, samples)`, `input_finished()`, `compute()`), returns the 512-dim vector or `None` when the chunk is too short for the model to be ready.
  - `SpeakerEngine::label(&mut self, samples: &[f32], roster: &Roster) -> String` — the roster's best match when it clears the threshold, otherwise the session-local `講者 N`.
  - `config::Settings::effective_threshold(&self) -> f32` — returns `self.speaker_threshold`.
  - `local::speaker::cosine(a: &[f32], b: &[f32]) -> f32` — replaced by `speakers::cosine` from Task 1; delete the private copy in `local/speaker.rs` and call the shared one.

- [x] **Step 1: Write the failing matcher tests** (these need no model file, they exercise the roster side of the decision):

```rust
#[test]
fn a_vector_matches_the_roster_person_it_came_from() {
    let r = roster_with_sample("王總", &[1.0, 0.0, 0.0]);
    assert_eq!(r.best_match(&[1.0, 0.0, 0.0], 0.5).map(|(n, _)| n), Some("王總".to_string()));
}

#[test]
fn a_vector_below_the_threshold_names_nobody() {
    let r = roster_with_sample("王總", &[1.0, 0.0, 0.0]);
    assert!(r.best_match(&[0.0, 1.0, 0.0], 0.5).is_none());
}
```

- [x] **Step 2: Write the failing threshold test** in `config.rs`:

```rust
#[test]
fn the_threshold_is_the_users_slider_not_a_per_environment_default() {
    let mut s = settings_with(speaker_environment: "online", speaker_threshold: 0.62);
    assert_eq!(s.effective_threshold(), 0.62);
    s.speaker_environment = "on-site".into();
    assert_eq!(s.effective_threshold(), 0.62);
}
```

- [x] **Step 3: Run both; expect failure** (`best_match` on a `SpeakerEngine` call site that does not take a roster yet; `effective_threshold` missing).
- [x] **Step 4: Implement.** Add `embed`; change `label`'s signature to take `&Roster` and consult it before the session-local map; delete the hard-coded `0.70` / `0.80` environment branch in `local/session.rs` and pass `settings.effective_threshold()` to `SpeakerEngine::load`. Keep `label` taking the roster immutably (`&Roster`, not `&mut`) — that is what makes the spec's "the automatic path never grows the roster" a fact rather than a convention; only `save_speaker_sample` / `assign_speaker` write.
- [x] **Step 5: Delete the dead in-memory manager.** `SpeakerManager` (`local/speaker.rs:125`) and `AppState.speaker_manager` are reachable only from `list_speakers` / `register_speaker` / `delete_speaker`, which no webview code calls (verified by grep over `src/`) and which Task 5 replaces. Remove the struct, its `AppState` field, and its unit tests; the roster is the only store from here on.
- [x] **Step 6: Run the full Rust suite** — `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml 2>&1 | tail -20`; expected: pass, and the speaker test count drops by exactly the `SpeakerManager` tests deleted.
- [x] **Step 7: Commit** `git commit -m "feat(speakers): live labelling compares against the saved roster"`

---

## Task 4: Segment ids and the bounded segment table

**Files:**
- Create: `src-tauri/src/speakers/segments.rs`
- Modify: `src-tauri/src/realtime.rs` (`Event`, `:42`), `src-tauri/src/local/session.rs` (`process_window` / `group_loop`), `src-tauri/src/lib.rs` (`AppState`), `src/core/stream.ts` (`Line`, `current`, `RtEvent`, `publish`)
- Test: unit tests in `segments.rs`

**Interfaces:**
- Consumes: nothing from Tasks 1–3.
- Produces:
  - `speakers::segments::SpeakerSegment { id: u64, label: String, start_ms: u64, end_ms: u64, samples: Vec<f32> }`.
  - `speakers::segments::SegmentTable::new(max_segments: usize, max_age_ms: u64)` with `push(&mut self, label: &str, start_ms: u64, end_ms: u64, samples: Vec<f32>, now_ms: u64) -> u64`, `get(&self, id: u64) -> Option<&SpeakerSegment>`, `label_of(&self, id: u64) -> Option<String>`, `ids_with_label(&self, label: &str) -> Vec<u64>`, `relabel(&mut self, from: &str, to: &str) -> usize`, `len(&self) -> usize`. Production values: `new(50, 120_000)`.
  - `Event.speaker_segment: Option<u64>` — serialised as `speakerSegment` and skipped when `None` (`#[serde(default, skip_serializing_if = "Option::is_none")]`).
  - `AppState.speaker_segments: Mutex<SegmentTable>`, reset at the start of every `start_stream`.
  - `Line.speakerSegment?: number`, `current.speakerSegment: number | 0`, `RtEvent.speakerSegment?: number` in `src/core/stream.ts`.

- [ ] **Step 1: Write the failing table tests**

```rust
#[test]
fn the_table_keeps_only_the_newest_segments() {
    let mut t = SegmentTable::new(3, 120_000);
    for i in 0..5 { t.push("講者 1", i * 1000, i * 1000 + 900, vec![0.1; 8], i * 1000); }
    assert_eq!(t.len(), 3);
    assert!(t.get(1).is_none() && t.get(5).is_some());   // ids are 1-based and monotonic
}

#[test]
fn a_segment_older_than_the_window_is_dropped_when_it_arrives() {
    let mut t = SegmentTable::new(50, 1_000);
    t.push("講者 1", 0, 400, vec![0.1; 8], 9_000);       // 8.6 s stale at push time
    assert_eq!(t.len(), 0);
}

#[test]
fn relabel_renames_every_segment_of_that_speaker() {
    let mut t = SegmentTable::new(50, 120_000);
    t.push("講者 2", 0, 900, vec![0.1; 8], 900);
    t.push("講者 1", 1000, 1900, vec![0.2; 8], 1900);
    t.push("講者 2", 2000, 2900, vec![0.3; 8], 2900);
    assert_eq!(t.relabel("講者 2", "王總"), 2);
    assert_eq!(t.label_of(t.ids_with_label("王總")[0]).as_deref(), Some("王總"));
}
```

- [ ] **Step 2: Run `speakers::segments::`, expect the module missing.**
- [ ] **Step 3: Implement `segments.rs`** — a `VecDeque` trimmed by count then by age; `push` returns the id it assigned.
- [ ] **Step 4: Wire the session.** In `local/session.rs`, after the engine labels a window in `process_window`, push `(label, window.offset_ms, window.offset_ms + window.samples.len() as u64 * 1000 / 16_000, window.samples.clone(), now_ms)` into the table and carry the returned id to the `Event` as `speaker_segment`. Only push when `settings.speaker_enabled`.
- [ ] **Step 5: Carry it through the frontend.** `src/core/stream.ts`: add the three optional fields; in `publish()` set `if (t.speakerSegment) row.speakerSegment = t.speakerSegment` on both the new-row and the patch path, and mirror it in the `Turn` used by `syncCurrent`.
- [ ] **Step 6: Write the frontend assertion test** in `tests/speakers.test.mjs`: read `src/core/stream.ts` and assert `/speakerSegment\?: number/` appears twice (Line and RtEvent) and `/row\.speakerSegment = t\.speakerSegment/` once.
- [ ] **Step 7: Run** `node --test tests/speakers.test.mjs` and the Rust suite; expected: pass.
- [ ] **Step 8: Commit** `git commit -m "feat(speakers): every labelled window keeps an id and its audio"`

---

## Task 5: The roster commands

**Files:**
- Modify: `src-tauri/src/lib.rs` (the command block near `list_speakers:580`, `AppState`, `load_local_models:235`, `start_stream:279`)
- Test: unit tests in `lib.rs`'s `mod tests` for the crop helper; `tests/speakers.test.mjs` for the wrapper layer in Task 8

**Interfaces:**
- Consumes: Task 1 (roster, wav), Task 2 (`decode_file`), Task 3 (`SpeakerEngine::embed`), Task 4 (`SegmentTable::get`).
- Produces (all `#[tauri::command]`; the sherpa-using ones carry the existing macOS/Windows `cfg`):
  - `list_speakers(app: AppHandle) -> Result<Vec<SpeakerProfile>, String>` — **replaces** the current `-> Vec<String>`.
  - `save_speaker_sample(app: AppHandle, state: State<'_, AppState>, name: String, source: SampleSource) -> Result<SpeakerProfile, String>`.
  - `rename_speaker(app: AppHandle, id: String, name: String) -> Result<SpeakerProfile, String>`.
  - `delete_speaker(app: AppHandle, id: String) -> Result<(), String>` — **replaces** the old `delete_speaker(name: String) -> bool`.
  - `delete_sample(app: AppHandle, speaker_id: String, sample_id: String) -> Result<(), String>`.
  - `speaker_segment_info(app: AppHandle, state: State<'_, AppState>, segment_id: u64) -> Result<SpeakerSegmentInfo, String>` where `SpeakerSegmentInfo { start_ms: u64, end_ms: u64, duration_ms: u64, peaks: Vec<f32> }` (camelCase serde).
  - `audio_peaks(path: String, buckets: usize) -> Result<Vec<f32>, String>` and `audio_duration(path: String) -> Result<u64, String>`.
  - `list_recordings(app: AppHandle) -> Result<Vec<RecordingFile>, String>` with `RecordingFile { name: String, path: String, modified_at: u64 }` (`rename_all = "camelCase"`, so the webview sees `modifiedAt`), sorted newest first, reusing `recordings_dir(app)` at `lib.rs:208`.
  - `play_snippet(app: AppHandle, state: State<'_, AppState>, sample_id: String) -> Result<(), String>` and `stop_snippet(state: State<'_, AppState>) -> Result<(), String>`.
  - `enum SampleSource { File { path: String, start_ms: u64, end_ms: u64 }, Segment { segment_id: u64 } }` with `#[serde(tag = "kind", rename_all = "camelCase")]` on the enum **and** `#[serde(rename_all = "camelCase")]` on the `File` variant, so the webview sends `{ kind: "file", path, startMs, endMs }` exactly as Task 8's TypeScript types it.
  - `fn crop_ms(samples: &[i16], rate: u32, start_ms: u64, end_ms: u64) -> Vec<i16>` — a free function in `lib.rs` (unit-testable): clamps both ends into the file and returns empty when the range is empty.
  - `AppState` gains `speaker_model_dir: Mutex<Option<String>>` (set from `settings.speaker_model_path` inside `load_local_models` and `start_stream`) and `snippet_player: Mutex<Option<player::Player>>`.
  - Removed: the old `register_speaker` command and the three old speaker commands' bodies.

- [ ] **Step 1: Write the failing crop test** — this is where the "crop outside the file" review-focus line gets pinned:

```rust
#[test]
fn a_crop_is_clamped_to_the_file_never_negative_and_never_empty_by_accident() {
    let pcm: Vec<i16> = (0..32_000).collect();                 // 2 s at 16 kHz
    assert_eq!(crop_ms(&pcm, 16_000, 500, 1500).len(), 16_000);
    assert_eq!(crop_ms(&pcm, 16_000, 1900, 40_000).len(), 16_000);   // end past the file
    assert!(crop_ms(&pcm, 16_000, 1500, 500).is_empty());            // start > end
    assert!(crop_ms(&pcm, 16_000, 40_000, 41_000).is_empty());      // wholly outside
}
```

- [ ] **Step 2: Run it, expect `cannot find function crop_ms`.**
- [ ] **Step 3: Implement `crop_ms`** — `start = start_ms * rate / 1000` clamped to `len`, `end` likewise, `end.max(start)`.
- [ ] **Step 4: Give the player a rate.** Add `player::Player::start_with_rate(output: &str, in_rate: u32) -> Result<Self>`; `Player::start(output)` becomes `start_with_rate(output, IN_RATE)` so the TTS path is untouched. `play_snippet` reads the snippet WAV, opens `start_with_rate("", 16_000)` (default output), pushes the samples as little-endian bytes, and stores the player in `AppState.snippet_player`; `stop_snippet` drops it.
- [ ] **Step 5: Implement the commands.** `save_speaker_sample` runs on a blocking thread (`tauri::async_runtime::spawn_blocking` or `tokio::task::spawn_blocking`) because decode + inference block: resolve the samples (segment table, or `decode_file(path, 16_000)` + `crop_ms`), embed with `SpeakerEngine::embed` (Task 3) on an engine built from `AppState.speaker_model_dir` and the file `3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx`, refuse with a message naming the directory when it is unset or the model file is absent, write `snippets/<uuid>.wav`, upsert the roster, save. Register every new command in `generate_handler!` with the same `cfg` gate the existing speaker commands use.
- [ ] **Step 6: Write the failing delete test** (pins that no snippet file is orphaned):

```rust
#[test]
fn deleting_a_person_or_a_sample_takes_its_wav_with_it() {
    // save two samples under one name → delete_sample(one) → that file is gone, the other stays;
    // delete_speaker(id) → both files are gone and the roster no longer lists the person.
}
```

- [ ] **Step 7: Run the Rust suite and `npx vue-tsc --noEmit`** — expected: pass. The webview has no call sites for these commands yet (grep confirms), so no frontend change is needed in this task.
- [ ] **Step 7: Commit** `git commit -m "feat(speakers): commands to build, list, rename, delete and play roster samples"`

---

## Task 6: Assigning a speaker by hand, and remembering it

**Files:**
- Modify: `src-tauri/src/lib.rs`, `src-tauri/src/history.rs`, `src-tauri/src/speakers/segments.rs` (if a helper is missing)
- Test: unit tests in `history.rs`

**Interfaces:**
- Consumes: Task 4 (`SegmentTable::{get, ids_with_label, relabel, label_of}`), Task 5 (sample saving).
- Produces:
  - `assign_speaker(app: AppHandle, state: State<'_, AppState>, segment_id: u64, name: Option<String>) -> Result<AssignResult, String>` where `AssignResult { name: String, profile: Option<SpeakerProfile>, relabeled: Vec<u64> }` (camelCase serde). `name: None` reverts the segment's speaker to its anonymous label.
  - `AppState.speaker_names: Mutex<BTreeMap<String, String>>` — anonymous label → real name for the running session, cleared by `start_stream`.
  - `history::Meta` gains `recording: Option<String>` and `#[serde(rename = "speakerNames", default, skip_serializing_if = "Option::is_none")] speaker_names: Option<BTreeMap<String, String>>`; `history::Entry` gains `#[serde(default, skip_serializing_if = "Option::is_none")] speaker: Option<String>`.
  - `history_set_recording(app: AppHandle, id: String, file: String) -> Result<(), String>` and `history_set_speaker_names(app: AppHandle, id: String, names: BTreeMap<String, String>) -> Result<(), String>` — each rewrites **only the first line** of the session file.

- [ ] **Step 1: Write the failing history tests** (pins review-focus lines 1 and 5):

```rust
#[test]
fn a_session_meta_can_gain_a_recording_name_without_touching_the_sentences() {
    // history_open(meta) → two history_append lines → history_set_recording("microphone-1.wav")
    // assert: line 1 carries "recording":"microphone-1.wav"; lines 2..3 are byte-identical.
}

#[test]
fn a_meta_written_before_these_fields_existed_still_writes_back_unchanged() {
    // the exact JSON of an old meta line, deserialised and re-serialised, must be byte-identical:
    // {"v":1,"at":1,"source":"auto","target":"en","model":"m","kind":"device"}
}

#[test]
fn speaker_names_are_stored_as_the_anonymous_label_mapping() {
    // history_set_speaker_names({"講者 2": "王總"}) → the first line has "speakerNames":{"講者 2":"王總"}
}
```

- [ ] **Step 2: Run `history::`, expect the new fields/commands missing.**
- [ ] **Step 3: Implement** `set_first_line(app, id, |meta| …)` in `history.rs` (read the file, parse line 1 as `Meta`, mutate, rewrite the whole file) and expose the two commands.
- [ ] **Step 4: Implement `assign_speaker`** — read the segment; when `name` is `Some`: save a sample for that person (creating the person when the roster has no such name), then `relabel(anon, name)` in the table, record the mapping in `AppState.speaker_names`, and return every affected segment id plus the updated profile. When `name` is `None`: relabel back to the anon label and remove the mapping (the sample already saved is left alone — the user can delete it from the 講者 page).
- [ ] **Step 5: Run the Rust suite** — expected: pass.
- [ ] **Step 6: Commit** `git commit -m "feat(speakers): assigning a name stores the voice and renames that speaker across the session"`

---

## Task 7: Cloud mode — label locally, attach to the server's line

**Files:**
- Create: `src-tauri/src/speakers/match.rs`
- Modify: `src-tauri/src/lib.rs` (`start_stream`'s capture/file arms), `src-tauri/src/realtime.rs` (the label lookup on transcript events)
- Test: unit tests in `match.rs`

**Interfaces:**
- Consumes: Task 3 (`SpeakerEngine::embed`), Task 4 (`SegmentTable`), Task 6 (`AppState.speaker_names`).
- Produces:
  - `speakers::match_::SpeakerLabel { start_ms: u64, end_ms: u64, label: String }` (the module is named `span_match` in Rust to avoid the keyword; paths below use `speakers::span_match`).
  - `speakers::span_match::label_for(labels: &[SpeakerLabel], start_ms: u64, end_ms: u64, tolerance_ms: u64) -> Option<&str>` — the label with the largest overlap; when nothing overlaps, the nearest label whose edge is within `tolerance_ms`; production tolerance `800`.
  - `realtime::span_is_audio_clock(protocol: Protocol) -> bool` — `true` only for endpoints whose transcript span is the input-audio clock; the per-protocol answer goes in the doc comment with the field it reads (`input_audio_buffer.speech_started` `audio_start_ms` for the OpenAI realtime family; OpenAI Continuous `elapsed_ms` and Volc `start_time`/`end_time` are **not** that clock and must return `false`; Qwen / Gemini / Baidu are decided by reading what `realtime.rs` actually receives and writing the evidence next to the arm).
  - `SpkChunk { start_ms: u64, samples: Vec<i16> }` — the tee's item. The sender computes `start_ms` from the samples it has already sent, so dropped tee copies cannot drift the clock.
  - `AppState.cloud_labels: Mutex<Vec<SpeakerLabel>>`, cleared by `start_stream`.

- [ ] **Step 1: Write the failing matcher tests** (pins review-focus line 4's near-miss case):

```rust
#[test]
fn a_line_takes_the_label_with_the_most_overlap() { /* two candidates, the wider overlap wins */ }

#[test]
fn a_line_800ms_away_still_gets_a_name_but_900ms_does_not() {
    let l = [SpeakerLabel { start_ms: 0, end_ms: 1000, label: "王總".into() }];
    assert_eq!(label_for(&l, 1600, 2600, 800), Some("王總"));
    assert_eq!(label_for(&l, 1900, 2900, 800), None);
}

#[test]
fn an_unmatched_line_stays_unnamed() { /* far away → None */ }
```

- [ ] **Step 2: Run `speakers::span_match::`, expect the module missing.**
- [ ] **Step 3: Implement `span_match.rs`** (overlap = `min(end_a,end_b) - max(start_a,start_b)`).
- [ ] **Step 4: Add the tee.** In `start_stream`, when `settings.speaker_enabled && settings.mode == ExecutionMode::Remote`, build a second `std::sync::mpsc::channel::<SpkChunk>`; wrap the existing sender so each chunk also goes to `spk_tx.try_send(...)` — a full queue is counted and dropped, never blocking the uplink. Spawn one thread that feeds the chunks to a `SpeakerEngine` (fresh stream per window, `embed` when `is_ready`), pushes `SpeakerLabel`s into `AppState.cloud_labels`, and also pushes them into `AppState.speaker_segments` so a cloud segment can be assigned by hand like a local one.
- [ ] **Step 5: Attach the label in `realtime.rs`.** Where a transcript event becomes an `Event`, when `span_is_audio_clock(protocol)` and the event carries a span, look the label up in `AppState.cloud_labels` (through `speaker_names` so a hand-assigned name wins) and set `event.speaker` / `event.speaker_segment`. When `span_is_audio_clock` is false, leave both unset.
- [ ] **Step 6: Write the protocol test** in `realtime.rs`: `assert!(!span_is_audio_clock(Protocol::Volc))` and the OpenAI-realtime arm true; expected: pass.
- [ ] **Step 7: Run the Rust suite plus `cargo build --manifest-path src-tauri/Cargo.toml`** — expected: pass.
- [ ] **Step 8: Commit** `git commit -m "feat(speakers): cloud mode labels speakers locally and matches them to the server's timing"`

---

## Task 8: The frontend core modules

**Files:**
- Create: `src/core/speakers.ts`, `src/core/speaker-picker.ts`
- Create: `tests/speakers.test.mjs`
- Modify: `src/core/stream.ts` (export the session id)

**Interfaces:**
- Consumes: the command names and serde shapes from Tasks 5–6.
- Produces:
  - `src/core/speakers.ts`:

```ts
export interface SpeakerSample { id: string; file: string; source: string; startMs: number; endMs: number; durationMs: number; createdAt: number }
export interface SpeakerProfile { id: string; name: string; createdAt: number; samples: SpeakerSample[] }
export type SampleSource = { kind: "file"; path: string; startMs: number; endMs: number } | { kind: "segment"; segmentId: number };
export interface SpeakerSegmentInfo { startMs: number; endMs: number; durationMs: number; peaks: number[] }
export interface RecordingFile { name: string; path: string; modifiedAt: number }
export interface AssignResult { name: string; profile: SpeakerProfile | null; relabeled: number[] }
export async function listSpeakers(): Promise<SpeakerProfile[]>
export async function saveSpeakerSample(name: string, source: SampleSource): Promise<SpeakerProfile>
export async function assignSpeaker(segmentId: number, name: string | null): Promise<AssignResult>
export async function renameSpeaker(id: string, name: string): Promise<SpeakerProfile>
export async function deleteSpeaker(id: string): Promise<void>
export async function deleteSample(speakerId: string, sampleId: string): Promise<void>
export async function speakerSegmentInfo(segmentId: number): Promise<SpeakerSegmentInfo>
export async function audioPeaks(path: string, buckets: number): Promise<number[]>
export async function audioDuration(path: string): Promise<number>
export async function listRecordings(): Promise<RecordingFile[]>
export async function playSnippet(sampleId: string): Promise<void>
export async function stopSnippet(): Promise<void>
```

  - `src/core/speaker-picker.ts` (pure, no imports):

```ts
export interface TimeRange { startMs: number; endMs: number }
export function clampRange(startMs: number, endMs: number, durationMs: number): TimeRange
export function rangeFromDrag(anchorMs: number, pointerMs: number, durationMs: number): TimeRange
export function rangeFromLines(lines: { startMs: number; endMs: number }[], first: number, last: number): TimeRange | null
export function formatTime(ms: number): string                    // "0:07", "1:02:03"
export function sampleWarning(durationMs: number): "" | "tooShort" | "short"   // <1500, <3000
```

  - `src/core/stream.ts`: `export const currentSessionId = ref("")` — set at the same place the private `sessionId` is set (`stream.ts:437`) and cleared with it.

- [ ] **Step 1: Write the failing pure-math tests** in `tests/speakers.test.mjs`:

```js
test("a drag outside the file is clamped and never inverted", () => {
  assert.deepEqual(clampRange(-500, 99_000, 60_000), { startMs: 0, endMs: 60_000 });
  assert.deepEqual(clampRange(30_000, 10_000, 60_000), { startMs: 10_000, endMs: 30_000 });
});
test("a crop under 1.5s is refused, 1.5-3s is only warned about", () => {
  assert.equal(sampleWarning(1_400), "tooShort");
  assert.equal(sampleWarning(2_000), "short");
  assert.equal(sampleWarning(5_000), "");
});
test("the lines of a selection span first start to last end", () => {
  const lines = [{ startMs: 1000, endMs: 2000 }, { startMs: 3000, endMs: 4500 }];
  assert.deepEqual(rangeFromLines(lines, 0, 1), { startMs: 1000, endMs: 4500 });
  assert.equal(rangeFromLines([], 0, 0), null);
});
```

- [ ] **Step 2: Run `node --test tests/speakers.test.mjs`, expect the import to fail.**
- [ ] **Step 3: Implement both modules.** `speakers.ts` follows `src/core/relay-asr.ts`: one `invoke` per command, typed results, no cleverness.
- [ ] **Step 4: Write the failing wrapper test** — stub `@tauri-apps/api/core` through the repo's existing `registerHooks` helper and assert the call names and arguments:

```js
test("saveSpeakerSample sends the file source in camelCase", async () => {
  await saveSpeakerSample("王總", { kind: "file", path: "/r/m.wav", startMs: 1000, endMs: 4000 });
  assert.deepEqual(calls[0], { cmd: "save_speaker_sample",
    args: { name: "王總", source: { kind: "file", path: "/r/m.wav", startMs: 1000, endMs: 4000 } } });
});
```

- [ ] **Step 5: Export the session id** from `stream.ts` and assert it in the same test file (`/export const currentSessionId/`).
- [ ] **Step 6: Run** `node --test tests/speakers.test.mjs` and `npm test`; expected: pass.
- [ ] **Step 7: Commit** `git commit -m "feat(speakers): typed command wrappers and the crop math as a pure module"`

---

## Task 9: i18n

**Files:**
- Modify: `src/core/i18n.ts` (after `asrCustomPh` in each dict: `zh` ~`:395`, `en` ~`:828`, `zhTW` ~`:1261`)

**Interfaces:**
- Produces: keys `speakers`, `speakerAdd`, `speakerSamples`, `speakerPlay`, `speakerStop`, `speakerRename`, `speakerDelete`, `speakerDeleteSample`, `speakerEmpty`, `speakerSource`, `speakerCrop`, `speakerFromRecording`, `speakerFromFile`, `speakerNoCaptions`, `speakerTooShort`, `speakerShort`, `speakerAssign`, `speakerNew`, `speakerSegmentGone`, `speakerModelFirst`, `speakerGlobalHint`, `speakerCreated` — all three dicts.

- [ ] **Step 1: Add every key to all three dicts.** Values are short Traditional/Simplified Chinese for `zhTW`/`zh` and English for `en`; e.g. `speakerTooShort`: 「至少要 1.5 秒」 / 「至少要 1.5 秒」 / "At least 1.5 seconds". `zh` stays Simplified, `zhTW` Traditional.
- [ ] **Step 2: Run `npx vue-tsc --noEmit`** — expected: clean. A missing key in `zhTW` is TS2739; fix it here rather than later.
- [ ] **Step 3: Add the key-count assertion** to `tests/speakers.test.mjs`: read `src/core/i18n.ts`, assert each key occurs exactly 3 times.
- [ ] **Step 4: Run `node --test tests/speakers.test.mjs`**, then commit `git commit -m "feat(i18n): speaker library strings in all three dictionaries"`

---

## Task 10: The 講者 sheet and its two entry points

**Files:**
- Create: `src/desktop/components/Speakers.vue`
- Modify: `src/desktop/App.vue` (the icon row near `:531` and the chip row at `:854`, the `<History v-if>` block at `:899`, plus a `showSpeakers` ref next to `showHistory:50`)
- Test: `tests/speakers.test.mjs` (source-pattern assertions, matching how other component wiring is pinned in this repo)

**Interfaces:**
- Consumes: everything from Task 8.
- Produces: a component with `emits: { close: [] }`, no props; `src/desktop/App.vue` gains `const showSpeakers = ref(false)`, `<Speakers v-if="showSpeakers" @close="showSpeakers = false" />`, a `<button class="btn-icon" :aria-label="t('speakers')" @click="showSpeakers = true">` before the settings button, and a `<button class="chip" @click="showSpeakers = true">{{ t("speakers") }}</button>` between the 歷史 chip (`App.vue:854`) and the 清除 chip.

- [ ] **Step 1: Write the failing wiring test** in `tests/speakers.test.mjs`:

```js
test("the 講者 sheet opens from the icon row and the stream card", () => {
  const s = readFileSync("src/desktop/App.vue", "utf8");
  assert.match(s, /const showSpeakers = ref\(false\)/);
  assert.match(s, /<Speakers v-if="showSpeakers" @close="showSpeakers = false" \/>/);
  assert.equal((s.match(/showSpeakers = true/g) ?? []).length, 2);
});
```

- [ ] **Step 2: Run it, expect failure.**
- [ ] **Step 3: Build `Speakers.vue`** in the shape of `src/desktop/components/Settings.vue` (a full-screen sheet with a close button and a scrolling body). List rows sorted by name: name, `t("speakerSamples")` count, created date; expandable to show each sample with `formatTime(sample.startMs)–formatTime(sample.endMs)`, `sample.source`, and 試聽 / 刪除 buttons. Row actions: 改名 (inline `input`), 加一段樣本 (opens the picker from Task 11 with the speaker's name fixed), 刪除 (a second click on the same button confirms, matching the repo's existing destructive-chip pattern). Top: `＋ speakerAdd`. Empty state: `t("speakerEmpty")`. Calls `listSpeakers()` on mount and after every mutation; `playSnippet` / `stopSnippet` drive one `playing` ref.
- [ ] **Step 4: Add the two entry points and the render block in `App.vue`.**
- [ ] **Step 5: Run** `node --test tests/speakers.test.mjs`, `npm test`, `npx vue-tsc --noEmit`; expected: pass.
- [ ] **Step 6: Commit** `git commit -m "feat(speakers): a sheet to browse, rename, audition and delete the roster"`

---

## Task 11: The crop window

**Files:**
- Create: `src/desktop/components/SpeakerPicker.vue`
- Modify: `src/desktop/App.vue` (mount it when the sheet or the popover asks for a crop)
- Test: `tests/speakers.test.mjs`

**Interfaces:**
- Consumes: `speaker-picker.ts` (Task 8), `audioPeaks` / `audioDuration` / `listRecordings` / `speakerSegmentInfo` / `saveSpeakerSample` (Task 8), `currentSessionId` (Task 8).
- Produces: props `{ name?: string; segmentId?: number; recordingPath?: string; lines?: { startMs: number; endMs: number; text: string }[] }`, emits `created: [SpeakerProfile]` and `close: []`. Internal state: `range: TimeRange`, `durationMs`, `peaks`, `selectedLines`.

- [ ] **Step 1: Write the failing test** pinning that the component uses the pure module rather than its own arithmetic:

```js
test("the crop window drives every selection through the pure module", () => {
  const s = readFileSync("src/desktop/components/SpeakerPicker.vue", "utf8");
  assert.match(s, /from "\.\.\/\.\.\/core\/speaker-picker"/);
  assert.match(s, /clampRange\(/);
  assert.match(s, /sampleWarning\(/);
  assert.match(s, /saveSpeakerSample\(/);
});
```

- [ ] **Step 2: Run it, expect failure.**
- [ ] **Step 3: Implement.** Layout per the spec §8.2: waveform strip on top (peaks as bars; drag at either edge resizes, drag in the middle pans — all through `rangeFromDrag` + `clampRange`), caption lines below for a recording with a session (a `history_read` of the session whose `Meta.recording` matches `recordingPath`), each line prefixed by `formatTime`. Clicking a line sets `range` from `rangeFromLines`; dragging the waveform highlights the lines inside the range. Footer: the source picker (recordings list from `listRecordings`, or 選擇檔案… via `@tauri-apps/plugin-dialog`), a 試聽選取段 button, and 以此段建立樣本 — disabled while `sampleWarning(range.endMs - range.startMs) === "tooShort"`, showing `t("speakerTooShort")`; a 偏短 warning when it is `"short"`. For a `segmentId` source there is no file: draw the mini waveform from `speakerSegmentInfo` and preselect the whole segment; for a file with no matching session show `t("speakerNoCaptions")`.
- [ ] **Step 4: Run** `node --test tests/speakers.test.mjs`, `npm test`, `npx vue-tsc --noEmit`; expected: pass.
- [ ] **Step 5: Commit** `git commit -m "feat(speakers): a crop window linking the waveform to the captions"`

---

## Task 12: The popover on a label, and the rename reaching every line

**Files:**
- Create: `src/desktop/components/SpeakerPopover.vue`
- Modify: `src/desktop/App.vue` (the source line rendering around `:857`, the live row at `:861`), `src/shared/History.vue` (the source paragraph at `:158` and the row template), `src/core/stream.ts` (a rename helper)
- Test: `tests/speakers.test.mjs`

**Interfaces:**
- Consumes: `assignSpeaker` / `listSpeakers` (Task 8), `line.speakerSegment` (Task 4), `meta.speakerNames` (Task 6).
- Produces:
  - `SpeakerPopover.vue`: props `{ segmentId: number; label: string }`, emits `assigned: [AssignResult]`, `create: [number]`, `close: []`. Lists `listSpeakers()` with each person's sample count, then `＋ speakerNew`. Keyboard: `ArrowUp`/`ArrowDown` move, `Enter` selects, `Escape` closes.
  - `src/core/stream.ts`: `export function renameSpeakerLines(from: string, to: string): void` — walks `lines` and `sessionLines`, sets `speaker = to` on every row whose `speaker === from`, and updates `current.speaker` when it matches.
  - `src/desktop/App.vue`: the `[王總]` prefix becomes a `<button class="spk">` that opens the popover when `l.speakerSegment` exists; when the segment has aged out of the table the button shows `t("speakerSegmentGone")` in its title and does nothing.
  - `src/shared/History.vue`: an entry's prefix resolves through `meta.speakerNames` — `const name = meta.speakerNames?.[entry.speaker] ?? entry.speaker` — so a session saved before the rename still reads the new name.

- [ ] **Step 1: Write the failing tests**:

```js
test("a hand assignment renames that speaker across every line of the session", async () => {
  // seed lines with two "講者 2" rows and one "講者 1", call renameSpeakerLines("講者 2", "王總"),
  // assert both rows changed and the other did not.
});
test("the history view resolves the stored anonymous label through meta.speakerNames", () => {
  const s = readFileSync("src/shared/History.vue", "utf8");
  assert.match(s, /speakerNames\?\.\[/);
});
```

- [ ] **Step 2: Run them, expect failure.**
- [ ] **Step 3: Implement `renameSpeakerLines`** in `stream.ts` and the popover; wire the button into the stream rows and the live row.
- [ ] **Step 4: On `assigned`**, `App.vue` calls `renameSpeakerLines(previousLabel, result.name)` and, when the user chose `＋ 建立新講者`, opens `SpeakerPicker` with that `segmentId`.
- [ ] **Step 5: Wire the two history meta hooks in `stream.ts`**: when the `audio://recording` event reports a file name (`App.vue:182` already listens), call `history_set_recording` with `currentSessionId`; when a session closes and `speaker_names` is non-empty, call `history_set_speaker_names`. Both are fire-and-forget like the existing `record()` helper.
- [ ] **Step 6: Run** `node --test tests/speakers.test.mjs`, `npm test`, `npx vue-tsc --noEmit`; expected: pass.
- [ ] **Step 7: Commit** `git commit -m "feat(speakers): assign a name from the stream and rename that speaker everywhere"`

---

## Task 13: Whole-feature verification and the build

**Files:** none new.

- [ ] **Step 1: Full suites**

```bash
npm test && npx vue-tsc --noEmit
SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml
```

Expected: all green; record the counts.

- [ ] **Step 2: Manual pass on the built app** (this is the only way to see the audio path): `npm run tauri dev`, set 講者 on with the model directory `/Users/fred/ai/asr_tts_models/spk-models`, speak twice with a different voice or pitch, click `[講者 2]` → ＋ 建立新講者 → name it → confirm the sample appears in the 講者 sheet, plays, and that the live lines and the saved history both read the name. Then a cloud run against the AetherMesh relay and confirm whether the labels appear (they must **not** appear for a protocol whose clock is not the audio clock — check the Volc and OpenAI-Continuous behaviour against `span_is_audio_clock`).
- [ ] **Step 3: Rebuild the macOS app** — `npm run build:macos`, then confirm the embedded frontend is current: `strings src-tauri/target/release/bundle/macos/ReaLingo.app/Contents/MacOS/realingo | grep -oE "main-[A-Za-z0-9_-]{8}\.js" | sort -u` must match the hash printed by the build.
- [ ] **Step 4: Commit any last fixes** and push: `git push origin main`.
