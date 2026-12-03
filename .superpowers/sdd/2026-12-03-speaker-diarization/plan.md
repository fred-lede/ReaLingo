# Speaker Diarization — Implementation Plan

Plan file: docs/superpowers/specs/2026-12-03-speaker-diarization-design.md
Base commit: 2c8e49e

## Task 1: Settings fields + i18n keys
- Add to `src/core/store.ts` Settings interface:
  ```ts
  speakerEnabled: boolean;           // default false
  speakerEnvironment: "on-site" | "online"; // default "on-site"
  speakerGranularity: "vad" | "turn"; // default "vad"
  speakerThreshold: number;          // default 0.80
  speakerModelPath: string;         // default ""
  ```
- Add defaults to the reactive `settings` object.
- Add i18n keys to all 3 dicts (zh, en, zh-TW) after the `asrCustomPh` line:
  - `speaker` — 辨識講者 / Speaker / 辨識講者
  - `speakerHint` — short hint
  - `speakerEnv` — 環境 / Environment / 環境
  - `speakerEnvOnSite` — 現場會議 / On-site / 現場會議
  - `speakerEnvOnline` — 線上會議 / Online / 線上會議
  - `speakerGranularity` — 嵌入粒度 / Granularity / 嵌入粒度
  - `speakerGranularityVad` — 每 VAD 窗口 / Per VAD window / 每 VAD 窗口
  - `speakerGranularityTurn` — 每 turn / Per turn / 每 turn
  - `speakerThreshold` — 比對閾值 / Threshold / 比對閾值
  - `speakerModel` — 模型目錄 / Model dir / 模型目錄
  - `speakerAudioWarn` — ⚠ 音訊品質偏低…
  - `speakerUnregistered` — 講者 / Speaker / 講者

Tests: `tests/speaker.test.mjs` — assert each key occurs exactly 3 times in i18n.ts.

## Task 2: Rust Settings + Event speaker field
- `src-tauri/src/config.rs`: add `pub speaker_enabled: bool`, `pub speaker_environment: String`, `pub speaker_granularity: String`, `pub speaker_threshold: f64`, `pub speaker_model_path: String` to Settings (all with `#[serde(default)]`).
- `src-tauri/src/realtime.rs`: add `#[serde(skip_serializing_if = "String::is_empty", default)] pub speaker: String` to Event.
- Update the `qwen()` test helper Settings literal with the new fields.

## Task 3: Rust local/speaker.rs — SpeakerEngine
- New file `src-tauri/src/local/speaker.rs`:
  - `pub struct SpeakerEngine { extractor: SpeakerEmbeddingExtractor, session_speakers: Vec<(String, Vec<f32>)>, next_id: i32 }`
  - `impl SpeakerEngine { pub fn load(model_dir: &Path, threshold: f64) -> Result<Self, String>` — creates the extractor from the model dir.
  - `pub fn label(&mut self, pcm: &[f32]) -> String` — extract embedding, compare against session_speakers (cosine ≥ threshold → return name; else allocate "講者 N" and store the embedding).
- Add `mod speaker;` to `src-tauri/src/local/mod.rs`.

## Task 4: Rust group_loop integration
- In `src-tauri/src/local/session.rs`:
  - Pass `Option<&mut SpeakerEngine>` to `group_loop` (loaded in `LocalSession::run` when `settings.speaker_enabled`).
  - On `Segment` in group_loop: before emitting the Event, call `speaker.label(&window.samples)` if enabled, set `event.speaker = label`.
  - Granularity "turn": only extract when `group.ready()`.

## Task 5: Rust Tauri commands
- `diarize_offline(file_path, model_dir)` → `Vec<(u64,u64,String)>` using OfflineSpeakerDiarization.
- `list_speakers()` → `Vec<String>` from SpeakerEmbeddingManager.
- `register_speaker(name, embedding: Vec<f32>)` → add to manager.
- `delete_speaker(name)` → remove from manager.
- Register all in lib.rs `invoke_handler`.

## Task 6: Frontend — stream.ts speaker field
- Add `speaker?: string` to `Line` interface.
- Add `speaker: ""` to `current` reactive.
- In `publish()`: read `e.speaker` from the event, write to `row.speaker` / `current.speaker`.
- In `shownLines()`: when `line.speaker` is non-empty, prepend `speaker：` to the source line.
- In `exportTxt`/`exportSrt`: same prefix logic (only source lines).

## Task 7: Frontend — App.vue / Subtitle.vue / mobile display
- App.vue: in the live row and history row templates, show `[{{ l.speaker }}]` before the source text when `l.speaker` is non-empty.
- Subtitle.vue: prepend `{{ current.speaker }}：` before `src` when non-empty.
- Mobile StreamList/LiveCard: same prefix.
- Audio quality warning: listen for `rt://audio_quality` event, show a muted warning strip.

## Task 8: Frontend — Settings.vue speaker section
- Add a speaker section in the local template block, gated on `settings.speakerEnabled`.
- Switch, environment picker, granularity picker, threshold input, model dir picker.
- i18n keys from Task 1.

## Task 9: Frontend — offline diarization call
- In stream.ts `close()` (or a post-transcription hook for file mode):
  - If `settings.mode === "local" && settings.speakerEnabled` and a file was used:
  - `invoke("diarize_offline", { filePath, modelDir })` → align segments to sessionLines by span overlap → overwrite `row.speaker`.

## Task 10: Tests + verify
- `tests/speaker.test.mjs`: i18n key counts, Line.speaker in stream.ts, App.vue template wiring.
- Rust: cargo test (SDKROOT=$(xcrun --show-sdk-path)).
- `npm test`, `npx vue-tsc --noEmit`, `npm run build`.

## Task 11: Commit + macOS rebuild
- Commit with a clear message.
- `npm run build:macos`.

## Global Constraints
- Rust tests need `SDKROOT=$(xcrun --show-sdk-path)`.
- i18n: every key in zh must also be in en and zh-TW (vue-tsc TS2739).
- No new dependencies beyond what sherpa-onnx 1.13 already provides.
- The feature is opt-in (default off); when off, no behavior changes at all.
- Do not break the existing `transcribeOnly` or `filed()` logic.
