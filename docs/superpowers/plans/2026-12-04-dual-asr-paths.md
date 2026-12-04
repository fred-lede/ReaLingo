# 本地雙路辨識（每條擷取路各自辨識）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 麥克風與系統聲音同時開時，本地模式各別辨識兩條擷取路，兩边的字都要完整，`這側／遠端` 與聲紋改用每一路自己的音訊。

**Architecture:** 擷取層不再只送「混好的一路」，改成送**帶路別標記的音訊框**（`PathFrame { side, samples }`）到同一條佇列；辨識執行緒照舊單執行緒，但每條路有自己的分句／VAD／游標。辨識仍由同一個 `&dyn AsrEngine` 依序消化（whisper-rs 共用 context，不新增辨識執行緒）。雲端與退回模式仍吃混音。

**Tech Stack:** Rust（Tauri、cpal、sherpa-onnx、whisper-rs）、Vue 3 + TypeScript、node:test。

**Spec:** `docs/superpowers/specs/2026-12-04-dual-asr-paths-design.md`（本計畫實作其交付順序第 1 步；雲端第二條連線＝第 2 步，不在本計畫）

## Global Constraints

- 不新增依賴。
- 本地辨識仍用**同一個** `asr: &dyn AsrEngine`（`src-tauri/src/local/session.rs:637`），不加第二條辨識執行緒。
- 單來源（只麥克風／只系統／音訊檔案）行為完全不變；雲端模式完全不變。
- 所有 UI 文案進 `src/core/i18n.ts` 三個字典（zh / en / zh-TW），缺一個 `vue-tsc` 會 TS2739。
- Rust 測試要用 `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml`（bindgen 需要 SDKROOT）。
- 既有音訊時鐘不變：`start_ms` 是取樣時鐘（已送出的樣本數），不是牆鐘。
- LEAK gate（`src-tauri/src/audio/mix.rs:315`）只准作用在 `mixed`，不得影響送給辨識的單路音訊。

## Review Focus

- **兩路同時安靜很久**：時鐘仍要往前走（mixer 的 `PAIR_AHEAD` 補 silence），兩路的分句游標不能互相拖住 → Task 3 的 `Paths` 測試。
- **中途拔掉一路**：另一路要繼續出字、session 不能停，也不能挂死在 join → Task 1 擴充現有 `a_source_unplugged_mid_meeting_keps_feeding_the_model`。
- **同一個物理裝置兩邊都選**（USB 會議揚聲器）：不能雙路辨識（麥克風會收到喇叭的遠端聲音，同一句話寫兩次）→ 退回混音＋顯示原因 → Task 2。
- **音訊檔案模式**：只有一條路、沒有路別，仍靠能量推 `這側／遠端`，不得出現兩行重複 → Task 4 的檔案模式測試。
- **兩条路都出字時的呈現**：各自一行、依開始時間排，字幕浮窗／TXT／SRT／歷史都不准把兩行合成一行 → Task 5。

---

### Task 1: 擷取層送出帶路別的音訊框

**Files:**
- Modify: `src-tauri/src/audio/mix.rs`（`Side` 已在 :31 附近）
- Modify: `src-tauri/src/audio/mod.rs`（`start` :171、`run_paths` :340、`pump_paths` :425、`start_mix` :475）
- Test: `src-tauri/src/audio/mod.rs` 的 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `mix::MixedChunk { start_ms, mixed, mic, sys, mic_balanced, sys_balanced }`（mix.rs:99）、既有 `run_paths(events, &mut Mixer, &mut Sides) -> Vec<MixedChunk>`
- Produces:
  - `pub struct PathFrame { pub side: Option<mix::Side>, pub samples: Vec<i16> }`（`src-tauri/src/audio/mod.rs`；`side: None` = 只有一條路、說不出是哪一侧）
  - `pub struct Sinks { pub mixed: Option<tokio::sync::mpsc::Sender<Vec<i16>>>, pub paths: Option<tokio::sync::mpsc::Sender<PathFrame>> }`
  - `pub fn side_of_id(id: &str) -> Option<mix::Side>`（`mic|` → `Near`、`sys|` → `Far`、其他 → `None`；`find()` 已用同一個 `SEP`，audio/mod.rs:147）
  - `pub fn endpoints_differ(mic_id: &str, sys_id: &str) -> bool`（去掉前綴後比較 cpal id；同一裝置 → `false`）
  - `audio::start(..., sinks: Sinks, ...)` 與 `audio::start_mix(..., sinks: Sinks, ...)`：原本的 `tx: Sender<Vec<i16>>` 參數由 `sinks` 取代（`start` 只填 `mixed` 或 `paths`，`start_mix` 兩個都可能填）
  - `pump_paths(..., sinks: &Sinks, ...)`：`sinks.mixed` 收 `chunk.mixed`；`sinks.paths` 依序收 `PathFrame { side: Some(Near), samples: chunk.mic_balanced }` 與 `PathFrame { side: Some(Far), samples: chunk.sys_balanced }`

- [ ] **Step 1: 寫失敗測試（路別標記與純函數）**

```rust
#[test]
fn each_capture_path_says_which_side_it_is() {
    assert_eq!(side_of_id("mic|A"), Some(mix::Side::Near));
    assert_eq!(side_of_id("sys|B"), Some(mix::Side::Far));
    assert_eq!(side_of_id("webrtc|A"), None);
    assert!(!endpoints_differ("mic|A", "sys|A"));   // USB 會議揚聲器：同一裝置兩個方向
    assert!(endpoints_differ("mic|A", "sys|B"));
}
```

- [ ] **Step 2: 跑測試確認失敗**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml audio::`
Expected: `error[E0425]: cannot find function \`side_of_id\` in this scope`（以及 `endpoints_differ`）

- [ ] **Step 3: 實作 `PathFrame`、`Sinks`、`side_of_id`、`endpoints_differ`，把 `start`/`start_mix`/`pump_paths` 的 `tx` 參數換成 `sinks`**

`side_of_id` 用既有常數 `MIC`/`SYS`/`SEP`；`endpoints_differ` 比較 `split_once(SEP)` 左邊是前綴、右邊是真正的 device id。`pump_paths` 對同一個 `MixedChunk` 先送 `mixed`（如果有人要），再送兩路 `mic_balanced`/`sys_balanced`（不做 LEAK gate）。任一 sender 關閉 → `dropped.fetch_add(1)`（沿用既有行為）。

- [ ] **Step 4: 擴充拔路測試到雙路佇列**

在 `a_source_unplugged_mid_meeting_keps_feeding_the_model` 之旁新增（或改造它）一個用 `sinks.paths` 的版本：麥克風兩段後 sender drop、系統四段，断言 `far` 的框至少有 4 個、`heard == 框數`，而且 `near` 的框在麥克風結束後不再出現。

- [ ] **Step 5: 跑audio 測試確認通過**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml audio::`
Expected: 通過；`lib.rs`/`local/session.rs` 的呼叫端會先編譯失敗（Task 2/3 接手）→ 此步驟只需 audio 模組的測試綠，其餘允許尚未接線（在同一 commit 內把呼叫點改成 `Sinks { mixed: Some(tx), paths: None }` 以保持可編譯）

- [ ] **Step 6: Commit**

```bash
git add src-tauri/src/audio
git commit -m "feat(audio): the capture layer says which path each chunk came from"
```

---

### Task 2: 依模式接線，同一裝置時退回混音

**Files:**
- Modify: `src-tauri/src/lib.rs`（`start_stream` 的 `Source::Mix` arm :470-495、`Source::Device` arm :440-460、檔案解码 arm :507）
- Test: `src-tauri/src/lib.rs`（既有 `mod recording_source_tests` 旁）

**Interfaces:**
- Consumes: Task 1 的 `audio::Sinks`、`audio::PathFrame`、`audio::endpoints_differ`
- Produces:
  - `fn local_paths(mix: &Source, mode: ExecutionMode) -> bool`（`mode == Local && Mix && endpoints_differ(...)`）
  - `start_stream` 對本地：`Sinks { mixed: None, paths: Some(tx) }`；對雲端：`Sinks { mixed: Some(tx), paths: None }`
  - 事件 `{"type":"local.paths","mode":"dual"|"mixed","reason":?}`（走 `realtime::RAW_EVENT`，與既有 `local.vad` 事件同樣的發送方式，session.rs:650）；退回時 `reason: "same-endpoint"`

- [ ] **Step 1: 寫失敗測試**

```rust
#[test]
fn a_local_meeting_is_recognised_by_path_a_cloud_one_is_not() {
    let mix = Source::Mix { mic_id: "mic|A".into(), sys_id: "sys|B".into(), record: false, format: RecordingFormat::Wav };
    assert!(local_paths(&mix, ExecutionMode::Local));
    assert!(!local_paths(&mix, ExecutionMode::Remote));
    // 同一台裝置（USB 會議揚聲器）兩边都選：雙路會把同一句話寫兩次。
    let shared = Source::Mix { mic_id: "mic|A".into(), sys_id: "sys|A".into(), record: false, format: RecordingFormat::Wav };
    assert!(!local_paths(&shared, ExecutionMode::Local));
}
```

- [ ] **Step 2: 跑測試確認失敗**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml recording_source_tests::`
Expected: `error[E0425]: cannot find function \`local_paths\` in this scope`

- [ ] **Step 3: 實作 `local_paths` 並在 `start_stream` 依它選擇 sink；同一裝置退回混音時發送 `local.paths` 事件（`reason: "same-endpoint"`）**

`Source::Device` 一律 `paths`（本地）／`mixed`（雲端），`side` 由 `side_of_id` 決定；檔案解码走 `paths` 且 `side: None`。

- [ ] **Step 4: 跑測試確認通過**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml`
Expected: 全部通過（本地雙路的框此時會被 Task 3 之前的舊 `run_asr` 當成單路吃掉 — 由 Task 3 接上；此步驟只需編譯與現有測試綠）

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/lib.rs
git commit -m "feat(audio): local sessions hear each capture path as its own stream"
```

---

### Task 3: 每條路有自己的分句、VAD 与提交游標

**Files:**
- Modify: `src-tauri/src/local/session.rs`（`run_asr` :630-700 的迴圈）
- Test: `src-tauri/src/local/session.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 1 `PathFrame`、Task 2 的接收佇列 `Receiver<PathFrame>`
- Produces:
  - `struct WindowPipes { segmenter: SpeechSegmenter, vad: Option<SileroVad>, committed_until_ms: i64, last_source: String }`（把 :660-663 的四個區域變數收進來）
  - `struct Paths { single: WindowPipes, near: WindowPipes, far: WindowPipes }` 與 `fn pipe_of(&mut self, side: Option<Side>) -> &mut WindowPipes`
  - `run_asr(app, settings, live_capture, audio_rx: &mut Receiver<PathFrame>, stop, asr, matcher, group_tx, speaker, segment_table, sides)`（參數順序同現行，只有佇列型別改變）
  - `Paths::new(vad: Option<SileroVad>)`：VAD 只能給一條路用時（模型載入失敗 → 全部 `None`；成功 → 三各自一份，`SileroVad::load` 呼叫三次）

- [ ] **Step 1: 寫失敗測試**

```rust
#[test]
fn each_path_keeps_its_own_sentence_memory() {
    let mut paths = Paths::new(None);
    paths.pipe_of(Some(Side::Near)).committed_until_ms = 900;
    paths.pipe_of(Some(Side::Near)).last_source = "近端".into();
    assert_eq!(paths.pipe_of(Some(Side::Far)).committed_until_ms, -1);
    assert_eq!(paths.pipe_of(None).committed_until_ms, -1);
    assert!(paths.pipe_of(Some(Side::Far)).last_source.is_empty());
}
```

- [ ] **Step 2: 跑測試確認失敗**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml local::session::tests::each_path_keeps_its_own_sentence_memory`
Expected: `error[E0422]: cannot find struct, variant or union type \`Paths\`` 或 `cannot find` 級錯誤

- [ ] **Step 3: 把 :660-663 的 `segmenter`/`vad`/`committed_until_ms`/`last_source` 收進 `WindowPipes`，用 `Paths` 依 `frame.side` 分派；迴圈仍 `audio_rx.blocking_recv()` 單一佇列**

`hop_for_queue(audio_rx.len(), live_capture, &mut catching_up)` 保持用整體佇列長度（落後pressure 是兩路合計）；`process_window` 多帶一個 `side: Option<Side>` 參數（Task 4 使用），`stop.load(...) && audio_rx.is_closed()` 的結束條件不變。

- [ ] **Step 4: 跑測試確認通過**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml local::`
Expected: 通過（含既有 22 條 local 測試）

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/local/session.rs
git commit -m "feat(local): each capture path is segmented on its own"
```

---

### Task 4: 路別與聲紋改用「被聽見的那一路」

**Files:**
- Modify: `src-tauri/src/local/session.rs`（`label_source` :410-423、`process_window` :848-883）
- Test: `src-tauri/src/local/session.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 3 傳下來的 `side: Option<Side>`
- Produces: `fn label_source(sides: &Sides, heard: Option<Side>, start_ms: u64, end_ms: u64, window: &[f32]) -> (Vec<f32>, Option<Side>)`

- [ ] **Step 1: 寫失敗測試**

```rust
#[test]
fn the_path_that_was_heard_wins_over_the_energy_guess() {
    // 時間軸說遠端比較大声，但這個視窗是麥克風那路送來的。
    let mut sides = Sides::new(60);
    sides.push(0, &loud_sys(), &quiet_mic());
    let (audio, side) = label_source(&sides, Some(Side::Near), 0, 1000, &window());
    assert_eq!(side, Some(Side::Near));
    assert_eq!(audio, window());        // 聲紋直接吃這一路，不再從 Sides 切片
}

#[test]
fn a_file_window_still_guesses_from_energy() {
    let (audio, side) = label_source(&Sides::new(60), None, 0, 1000, &window());
    assert_eq!(side, None);
    assert_eq!(audio, window());
}
```
（`loud_sys`/`quiet_mic`/`window` 用既有測試裡的 pcm helper 或就地產生 `vec![0i16; 16_000]` 變體）

- [ ] **Step 2: 跑測試確認失敗**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml local::session::tests::the_path_that_that` →（用完整測試名）
Expected: `error[E0061]: this function takes 4 arguments but 5 arguments were supplied`

- [ ] **Step 3: 實作新的 `label_source` 簽名**

規則一行講完：`heard` 有值 → `(window.to_vec(), heard)`；`None` → 沿用現行的 `sides.side_of` + `sides.slice` 能量推断路徑。`process_window` 把 Task 3 的 `side` 傳進來，`SegmentTag::of(None, side)` 保持不變。

- [ ] **Step 4: 跑測試確認通過（含 mutation 檢查）**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml local::`
Expected: 通過。再把 `if let Some(side) = heard` 改成 `if false` → 應該有測試紅，改回（在 commit message 寫紅綠數字）

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/local/session.rs
git commit -m "feat(local): the heard path names the side and the voiceprint"
```

---

### Task 5: 兩行並存、顯示走了哪種模式

**Files:**
- Modify: `src-tauri/src/history.rs`（`Meta` 加 `paths`，放在 `speakerNames` 之後以維持舊 JSONL 逐字相同）
- Modify: `src-tauri/src/lib.rs`（session 開始時寫入 `paths`；沿用 `history_set_recording` 的做法新增 `history_set_paths`）
- Modify: `src/desktop/App.vue`（收 `local.paths` 事件、在串流上方顯示一行說明）
- Modify: `src/core/i18n.ts`（`pathsDual`／`pathsMixedSame` 三個字典）
- Test: `tests/source-mix.test.mjs`（或新建 `tests/dual-paths.test.mjs`）

**Interfaces:**
- Consumes: Task 2 的 `local.paths` 事件
- Produces: `Meta.paths: Option<String>`（`"dual"`/`"mixed"`，serde `#[serde(rename = "paths")]`）、`history_set_paths(dir, id, mode)` 命令、前端 `pathsMode` state

- [ ] **Step 1: 寫失敗測試**

```js
test("the meeting mode is stated once, and both rows survive", async () => {
  const app = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.match(app, /local\.paths/);                       // 收到事件
  assert.match(app, /pathsMode/);                          // 存起來並顯示
  const history = readFileSync(new URL("../src/shared/History.vue", import.meta.url), "utf8");
  assert.match(history, /meta\.paths|paths/);              // 舊 session 讀得到當時的模式
  const i18n = readFileSync(new URL("../src/core/i18n.ts", import.meta.url), "utf8");
  for (const key of ["pathsDual", "pathsMixedSame"]) {
    assert.equal(i18n.match(new RegExp(`\\b${key}:`, "g")).length, 3, `${key} ×3`);
  }
});
```

- [ ] **Step 2: 跑測試確認失敗**

Run: `node --test tests/dual-paths.test.mjs`
Expected: `AssertionError` 指向 `local\.paths`

- [ ] **Step 3: 實作 Rust `Meta.paths` + `history_set_paths`，App.vue 收事件顯示（`pathsMixedSame` 只在 `reason === "same-endpoint"` 時顯示），History 讀 `meta.paths`**

文案（zh）：`pathsDual: "麥克風與系統聲音各自辨識，重疊時會有兩行。"`／`pathsMixedSame: "兩個來源是同一台裝置，已改用混音辨識，避免同一句話出現兩次。"`；en／zh-TW 對應。

- [ ] **Step 4: 跑測試確認通過**

Run: `node --test tests/dual-paths.test.mjs && npm test && npx vue-tsc --noEmit`
Expected: 通過、無 TS 錯誤

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/history.rs src-tauri/src/lib.rs src/desktop/App.vue src/shared/History.vue src/core/i18n.ts tests/dual-paths.test.mjs
git commit -m "feat(sources): the stream says whether the meeting ran dual or mixed"
```

---

### Task 6: 文件、全套驗證、實機驗證清單

**Files:**
- Modify: `README.md`、`README.en.md`（本地模式的雙來源說明）
- Modify: `docs/superpowers/specs/2026-12-04-dual-audio-capture-design.md`（补一句：辨識已改为每路各自，混音只剩雲端／退回用）

- [ ] **Step 1: 更新兩份 README 的來源段落**（本地雙路＝两行都完整；同一装置會退回混音；雲端仍是混音，第二條連線在下一階段）

- [ ] **Step 2: 全套驗證**

Run: `npm test && npx vue-tsc --noEmit && SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml && npm run build`
Expected: 全綠；记录 cargo 基線數字（本計畫開始時 226 passed / 5 ignored）

- [ ] **Step 3: 重建 macOS 版並核對**（`npm run build:macos`，比對 dmg mtime 與 `strings` 內嵌的 `main-*.js` hash 是否等於 `dist/assets`）

- [ ] **Step 4: 把實機驗證清單交給使用者**（不能由我執行）：
  1. 耳機播放影片＋用麥克風說話，兩边同時講 → 串流出兩行、都有字，一行 `這側` 一行 `遠端`
  2. 兩個來源選同一台 USB 會議揚聲器 → 只有一行、出現「已改用混音」說明
  3. 辨識中途拔掉耳機 → 另一路繼續，session 不挂
  4. 只開麥克風 → 與今天完全相同（含 `這側` 標籤仍正確）
  5. 開講者辨識：兩路的聲紋來自各自音訊，同一人不应分裂成兩個標籤

- [ ] **Step 5: Commit + push**

```bash
git add README.md README.en.md docs/superpowers/specs
git commit -m "docs(sources): local dual-path recognition, and where the mix is still used"
git push
```
