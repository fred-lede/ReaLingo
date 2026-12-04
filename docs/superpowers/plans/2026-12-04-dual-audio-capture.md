# 同時擷取麥克風與系統聲音 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 讓一次會議能把「麥克風」與「系統聲音」同時收進來轉錄，並標出每句話是這一邊還是遠端講的。

**Architecture:** 兩條既有的擷取路（麥克風、系統 tap）各自照原樣跑，匯進一個純運算的 `Mixer`（自動增益、洩漏閘、飽和相加），輸出仍然是一條 100 ms chunk 流給 ASR。Mixer 同時保留兩路各自的音訊與能量成一条時間軸（`Sides`），講者比對與側別標記都從這條時間軸取「贏的那一路」。前端把來源改成可多選並持久化。

**Tech Stack:** Rust（Tauri 2、cpal 0.17、tokio mpsc）、Vue 3 + TypeScript、node:test。

**Spec:** `docs/superpowers/specs/2026-12-04-dual-audio-capture-design.md`（先讀它，再讀本計畫）

## Global Constraints

- 不做聲學回音消除（AEC）；只做能量閘與「贏的那一路」標記。
- 不做命名 preset；只記住最後用的組合。
- 這一版只做桌面（macOS / Windows / Linux）；`src-tauri/src/audio/android.rs` 與 `src/mobile/**` 的單來源行為不動。
- **單來源路徑的行為必須與現在完全相同**（只勾麥克風或只勾系統聲音時，包含存檔與電平表）。
- 只跑一份 ASR：對 ASR、翻譯、歷史來說雙來源只是一條更長的音訊流。
- `src-tauri/src/audio/mix.rs` 內不出現 cpal／Tauri 型別（純運算才能單元測試）。
- 任何加進 `src/core/i18n.ts` zh/en 字典的鍵必須同時加進 zh-TW 字典（`const zhTW: typeof zh`，否則 vue-tsc TS2739；`npm test` 不會抓到）。
- Rust 測試一律用 `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml`（缺 SDKROOT 時 bindgen 報 `fatal error: 'stdio.h' file not found`）。臨時檔用 `std::env::temp_dir().join(format!("realingo-…-{}", std::process::id()))`，本專案沒有 `tempfile` dev-dependency。
- 提交訊息與程式註解照 repo 現有風格（英文、說明原因）。

## Review Focus

這些是 spec  imply 但單一 task 的測試不一定會碰到的輸入，每一行都要在它所屬 task 裡有對應測試：

1. **其中一路中途消失**（拔耳機、拔 USB 會議系統）：另一路要繼續轉錄，並出現一行警告；整個 session 不能靜默停止或卡住。→ Task 2
2. **兩路都安靜**：自動增益不能把底噪放大成可聽的 hiss（ silence 時 gain 保持 1.0）。→ Task 1
3. **USB 會議喇叭（麥克風也收到對端）**：對端不能因為兩路都被收到而从一個人變成兩個講者標籤。→ Task 1（閘）＋ Task 3（贏的那一路做聲紋）
4. **儲存的組合裡裝置已經不存在**：啟動時用該方向的預設裝置頂替並提示，不能讓「開始」按下去沒反應。→ Task 5
5. **檔案模式與擷取開關同時存在**：選檔案時不得開啟任何擷取裝置（兩個開關都開著也一樣）。→ Task 5

---

## Task 1: 混合的純運算層

**Files:**
- Create: `src-tauri/src/audio/mix.rs`
- Modify: `src-tauri/src/audio/mod.rs`（`mod mix;` + `pub use mix::{MixedChunk, Sides, Side};`）
- Test: 同檔 `#[cfg(test)] mod tests`（本專案 Rust 單元測試都放在被測模組內）

**Interfaces:**
- Consumes: 無（不依賴其他 task）
- Produces:
  - `pub enum Side { Near, Far }`（`Near` = 麥克風，`Far` = 系統聲音；`#[derive(Clone, Copy, PartialEq, Eq, Debug)]`）+ `pub fn side_key(side: Side) -> &'static str`（`"near"` / `"far"`，送進事件與前端的唯一字串來源）
  - `pub struct Mixer` + `Mixer::new() -> Self`、`push_mic(&mut self, samples: &[i16]) -> Option<MixedChunk>`、`push_sys(&mut self, samples: &[i16]) -> Option<MixedChunk>`、`drain(&mut self) -> Vec<MixedChunk>`
  - `pub struct MixedChunk { pub start_ms: u64, pub mixed: Vec<i16>, pub mic: Vec<i16>, pub sys: Vec<i16>, pub mic_balanced: Vec<i16>, pub sys_balanced: Vec<i16> }` — `mic`/`sys` 是**未經處理**的兩路（給立體聲存檔：spec 決定 9 要能診斷洩漏與增益痕跡），`mic_balanced`/`sys_balanced` 是過完自動增益、**未過能量閘**的兩路（給 `Sides`，聲紋在這裡面挑）
  - `pub struct Sides` + `Sides::new(cap_seconds: u64) -> Self`、`push(&mut self, start_ms: u64, mic_balanced: &[i16], sys_balanced: &[i16])`、`side_of(&self, start_ms: u64, end_ms: u64) -> Option<Side>`、`slice(&self, side: Side, start_ms: u64, end_ms: u64) -> Option<Vec<i16>>`、`is_empty(&self) -> bool`
  - 常數（`pub`，Task 3/4 會引用）：`CHUNK_MS: u64 = 100`、`TARGET_RMS: f32 = 0.08`、`GAIN_MIN: f32 = 0.5`、`GAIN_MAX: f32 = 12.0`、`SILENCE_RMS: f32 = 0.002`、`LEAK_MARGIN: f32 = 3.0`、`PAIR_AHEAD: usize = 5`

- [ ] **Step 1: 寫失敗測試（自動增益）**

在 `mix.rs` 的 tests 裡：
- `each_path_is_balanced_to_the_same_loudness`：喂 20 個 100 ms 的正弦 chunk 給 `push_mic`（振幅 0.02，很輕）與 `push_sys`（振幅 0.4，很響），断言兩邊輸出的 RMS 都落在 `TARGET_RMS` 的 ±35%，且 `Mixer` 記下的兩路增益一個 > 1、一個 < 1。
- `silence_is_not_amplified`：喂全 0 chunk，断言兩路增益都是 1.0（RMS < `SILENCE_RMS` 時不增不減），輸出仍全 0。
- `gain_saturates_at_the_limits`：振幅 0.001 → 增益不超過 `GAIN_MAX`；振幅 0.6 → 增益不低於 `GAIN_MIN`。

- [ ] **Step 2: 跑測試確認失敗**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml audio::mix:: 2>&1 | tail -20`
Expected: 編譯錯誤 `could not find mix in audio` 或 `cannot find function`（模組尚未存在）

- [ ] **Step 3: 實作 `Balance`（內部 private）與 `Mixer` 的增益部分**

`struct Balance { rms: f32, gain: f32 }`，`fn feed(&mut self, samples: &[i16]) -> Vec<i16>`：先算 chunk RMS，RMS < `SILENCE_RMS` 時目標增益保持 1.0，否則 `TARGET_RMS / rms` 後 clamp 在 `GAIN_MIN..=GAIN_MAX`，再以 `self.gain += (target - self.gain) * 0.2` 平滑（這個係數是攻擊/釋放的決定點，寫在註解裡），最後逐樣本相乘並 clamp 到 i16 範圍。

- [ ] **Step 4: 跑增益測試確認通過**

Run: 同 Step 2
Expected: 3 pass

- [ ] **Step 5: 寫失敗測試（洩漏閘、飽和相加、配對與漂移）**

- `the_microphone_path_is_gated_when_the_speaker_is_bleeding_back`：連續喂 `push_sys` 響（RMS≈0.3）、`push_mic` 輕（RMS≈0.05，小於 sys RMS / `LEAK_MARGIN`）→ 輸出的 `mixed` 與 `sys` 差異 < 2 LSB（麥克風幾乎沒加入）；把 mic 換成明顯更響（RMS≈0.35）→ `mixed` 明顯不等於 `sys`。
- `headphones_change_nothing`：兩路 RMS 相近（都 ~0.1）→ 兩路都加入（`mixed` 與兩路之和相符）。
- `summing_two_paths_does_not_wrap_around`：兩路都是 i16::MAX 的 chunk → `mixed` 每樣本仍是 i16::MAX（飽和，不變負）。
- `a_pair_is_emitted_only_when_both_sides_have_a_chunk`：只喂 mic → `push_mic` 全部回 `None`；補一個 sys → 該次回 `Some`，`start_ms` 依序 0、100、200…。
- `a_long_gap_on_one_side_is_padded_not_stalled`：喂 mic 8 個 chunk（> `PAIR_AHEAD`）不喂 sys → 第 6 次 `push_mic` 必須回 `Some`，且該 chunk 的 `sys` 是等長靜音。
- `drain_returns_what_is_left_when_a_path_stops`：喂 3 個 mic、2 個 sys 後 `drain()` → 得到 3 個 chunk（缺的那路補靜音），順序與 `start_ms` 遞增。

- [ ] **Step 6: 跑測試確認失敗**

Run: 同 Step 2
Expected: FAIL（`Mixer` 已有 but 沒有閘/配對邏輯，或未定義 `MixedChunk` 欄位）

- [ ] **Step 7: 實作 `Gate`、`sum`、配對與 `drain`**

`Gate`：`struct Gate { open: bool }` + `fn open(&mut self, mic_rms: f32, sys_rms: f32) -> bool`，決定式：`mic_rms >= SILENCE_RMS && (mic_rms >= sys_rms * LEAK_MARGIN || sys_rms < SILENCE_RMS * 2.0)`（后半條件就是「戴耳機／系統那路根本沒聲音」的狀態，寫成註解）。相加用 i32 中間值飽和。配對：內部兩個待處理佇列 + 一個 `emitted: u64`（`start_ms = emitted * CHUNK_MS`），任何一方落後超過 `PAIR_AHEAD` 就補靜音輸出（補了多少寫進註解：這是時鐘漂移的容忍窗）。

- [ ] **Step 8: 跑測試確認通過**

Run: 同 Step 2
Expected: 9 pass（含 Step 1 的 3 個）

- [ ] **Step 9: 寫並實作 `Sides`**

測試：
- `the_side_with_more_energy_in_the_window_wins`：push 20 個 chunk（前 5 個 mic_balanced 響、sys_balanced 靜；後 15 個相反）→ `side_of(0, 500) == Near`、`side_of(500, 2000) == Far`、`side_of(0, 2000) == Far`。
- `a_window_with_no_energy_in_either_side_has_no_winner`：全靜音區間 → `side_of(...) == None`（呼叫端照單一路處理）。
- `a_slice_returns_the_asked_side_of_the_stored_audio`：`slice(Near, 300, 600)` 長度 = 3 個 chunk 的取樣數、內容等於当初 push 的 mic_balanced 樣本。
- `the_raw_pair_and_the_balanced_pair_travel_apart`：喂振幅 0.02 的 mic（會被拉高）→ `chunk.mic` 等於輸入樣本（未被放大）、`chunk.mic_balanced` 的 RMS 接近 `TARGET_RMS`。
- `the_timeline_drops_what_is_older_than_its_cap`：`Sides::new(1)`（1 秒）後 push 30 個 chunk → `side_of(0, 3000)` 只可能由最後 1 秒決定；`slice(.., 0, 100)` 回 `None`。

實作：一條 `VecDeque<Chunk { start_ms, mic: Vec<i16>, sys: Vec<i16> }>`，`push` 後把總長度 trim 到 `cap_seconds * 1000 / CHUNK_MS` 個 chunk；`side_of` 用區間內 RMS 之和比較（不用逐樣本，避免大視窗變慢）。

- [ ] **Step 10: 跑全部 mix 測試**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml audio::mix:: 2>&1 | tail -8`
Expected: 13 pass

- [ ] **Step 11: Commit**

```bash
git add src-tauri/src/audio/mix.rs src-tauri/src/audio/mod.rs
git commit -m "feat(audio): mix two captures with per-path gain, a leak gate and a side timeline"
```

---

## Task 2: 兩條擷取 + 混合器接進 session

**Files:**
- Modify: `src-tauri/src/audio/mod.rs`（新增 `start_mix`；`find`、`build`、`Pipe` 沿用）
- Modify: `src-tauri/src/lib.rs`（`Source` enum :115-141、`AppState`、`start_stream` :289-441）
- Test: `src-tauri/src/lib.rs` 的 `recording_source_tests`（既有）＋ `audio/mod.rs` 內新增 tests

**Interfaces:**
- Consumes: Task 1 的 `Mixer`、`MixedChunk`、`Sides`、`CHUNK_MS`
- Produces:
  - `Source::Mix { mic_id: String, sys_id: String, record: bool, format: RecordingFormat }`（serde tag `kind` = `"mix"`，JSON 欄位 `micId` / `sysId`）
  - `pub fn start_mix(mic_id: &str, sys_id: &str, rate: u32, tx: Sender<Vec<i16>>, level: InputLevel, dropped: Arc<AtomicU64>, stop: Arc<AtomicBool>, exclude_self: bool, sides: Arc<Mutex<Sides>>, recording_path: Option<PathBuf>, on_recording: impl FnOnce(Result<PathBuf>) + Send + 'static) -> Result<Option<std::thread::JoinHandle<()>>>`（`src-tauri/src/audio/mod.rs`）
  - `AppState.sides: Arc<Mutex<Sides>>`（Task 3/4 從這裡讀）

- [ ] **Step 1: 寫失敗測試（wire 形態與存檔規則）**

在 `recording_source_tests` 加：
- `a_mix_source_names_both_endpoints_and_records_stereo`：`serde_json::from_value::<Source>(json!({"kind":"mix","micId":"mic|A","sysId":"sys|B","record":true,"format":"mp3"}))` 必須成功，且 `recording_extension()` == `Some("mp3")`；`record:false` → `None`。
- 更新既有 `recording_source_tests` 裡對 `Source::Device` 的断言，確認沒被改壞。

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml recording_source_tests 2>&1 | tail -12`
Expected: 編譯失敗 `variant not found` 或断言失敗

- [ ] **Step 2: 加 `Source::Mix` 與存檔規則**

`Source` 加 variant（`#[serde(rename_all = "camelCase")]` 已在 enum 上，欄位照 `mic_id`/`sys_id` 自動變 `micId`/`sysId`）；`recording_extension()` 的 guard 加 `Self::Mix { record: true, .. }`（同樣只許 mac/windows）。

- [ ] **Step 3: 實作 `audio::start_mix`**

一個 thread 內：兩條 `std::sync::mpsc::channel::<Vec<i16>>(…)` 作為麥克風/系統各自的輸出，分別呼叫既有 `start(...)`（同一個 `stop`、同一個 `rate`、麥克風那條 `exclude_self = false`、系統那條傳 `exclude_self`）；主迴圈 `recv` 兩邊餵 `Mixer`，拿到 `MixedChunk` 就：`sides.lock().push(...)`、把 `mixed` 轉 PCM 送 `tx`、更新 `level`（用混合後的峰值/RMS）、`dropped` 計數照單來源語意。存檔：`recording::start(path, rate, 2)`，每輪 `tap.feed(&[sys…, mic…] 交錯)` — 用**未處理**的 `sys`/`mic`（左＝系統、右＝麥克風），寫註解說明它刻意不等於 ASR 聽到的東西（那是自動增益＋閘之後的混合）。任一 `start` 失敗 → 整個 `start_mix` 回 `Err`，已起的另一條要 `stop`。

- [ ] **Step 4: 加 `start_mix` 的單元測試（不需要真裝置）**

把「兩條 chunk 流 → 混合輸出 + `Sides` 內容」的核心抽成 `fn run_mixer(mic: Vec<Vec<i16>>, sys: Vec<Vec<i16>>, sides: &mut Sides) -> Vec<MixedChunk>`（`audio/mod.rs` private），測試 `mixed_pairs_reach_the_session_in_order_and_both_sides_are_kept`：喂 Task 1 測試用過的兩組振幅 → 輸出 chunk 數與 `sides.side_of()` 的勝負符合預期。`start_mix` 的真實裝置部分靠這個核心 + 手動驗收，不寫裝置測試（沒有 CI 裝置）。

Run: 同上 filter `audio::`
Expected: PASS

- [ ] **Step 5: 接進 `start_stream`**

`match source` 新增 `Source::Mix { mic_id, sys_id, .. }` 分支：檔名前綴 `mix-{stamp}`、`audio::start_mix(...)`、把 handle 存進 `state.capture`（與 `Source::Device` 相同），並在 `start_stream` 開頭把 `*state.sides.lock().unwrap() = Sides::new(120);`（跟 `speaker_segments` 的 reset 放在一起 — 新 session 不能沿用上一條時間軸）。`Source::Device` 分支要同時把 `sides` 清空成 `Sides::new(0)` 之類空狀態，讓單來源的既有行為不變。

- [ ] **Step 6: 一路消失時不卡死（Review Focus 1）**

`run_mixer`／`start_mix` 迴圈：任一邊 `recv` 拿到 `Disconnected`（裝置被拔、該條 cpal stream 結束）→ 呼叫 `Mixer::drain()` 把剩下的送出，之後該路補靜音繼續跑，並用 `realtime::note(&app, "warn", …)` 發一行警告（文案含「其中一個聲音來源已結束，另一個繼續」的英文原文，前端已有 note 顯示路徑）。測試：`a_path_that_stops_does_not_stop_the_other_one` — `run_mixer` _variant_接受 `Option` 輸入？改用可測的 seam：`fn finish_one_path(mixer: &mut Mixer, sides: &mut Sides, tx: ...) -> Vec<Vec<i16>>` 只測 `drain()` 後的輸出完整性（chunk 數 = 較長那條的chunk 數，缺的補靜音）。

- [ ] **Step 7: 跑 Rust 全套**

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8`
Expected: 全 pass（目前基線 193 passed / 5 ignored），無 warning

- [ ] **Step 8: Commit**

```bash
git add src-tauri/src/audio/mod.rs src-tauri/src/lib.rs
git commit -m "feat(audio): capture the microphone and system audio together into one stream"
```

---

## Task 3: 本地 labelling 用「贏的那一路」，並標出側別

**Files:**
- Modify: `src-tauri/src/local/session.rs`（`process_window` :709-760、`Event` 結構、group/emit :640-700）
- Modify: `src/core/stream.ts`（`Line`/`Turn`/`RtEvent` 加 `side?: "near" | "far"`）
- Test: `src-tauri/src/local/session.rs` 的 tests + `tests/speaker-core.test.mjs`

**Interfaces:**
- Consumes: `AppState.sides`（Task 2）、`Sides::{side_of, slice, is_empty}`、`Side`
- Produces: `Event { …, side: Option<String> }`（值由 `mix::side_key` 產生，`realtime.rs` 的 `RtEvent` 透傳）；前端 `Line.side`。**側別不掛在 `speaker_enabled` 分支上**：沒有開講者辨識也要標（spec 決定 6）

- [ ] **Step 1: 寫失敗測試（本地 labelling 選路）**

在 `local/session.rs` tests 加一個可測 seam 的測試：把「挑哪一路的音訊去做 embedding」抽成 `fn label_source(sides: &Sides, start_ms: u64, end_ms: u64, window: &[f32]) -> (Vec<f32>, Option<Side>)`（無 `Sides` 內容時原樣回傳 `window` + `None`）。測試：
- `the_embedding_comes_from_the_side_that_won_the_window`：建一個 `Sides`（mic_balanced 響 / sys_balanced 靜）→ 回傳的音訊等於 mic 那一路（長度一致、樣本相符）、side = `Some(Near)`。
- `a_single_source_window_is_labelled_as_it_arrives`：空 `Sides` → 音訊等於傳進來的 `window`，side `None`（單來源行為不變）。

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml local::session 2>&1 | tail -12`
Expected: 編譯失敗 `cannot find function label_source`

- [ ] **Step 2: 實作 `label_source` 並在 `process_window` 使用**

`process_window` 現有：`window.offset_ms`（起）與 `window_end_ms`（`session.rs:732`）。改成先 `let (audio, side) = label_source(&sides, window.offset_ms as u64, window_end_ms as u64, &window.samples);`，`engine.label(&audio, roster)`；`sides: &Arc<Mutex<Sides>>` 與 `speaker: Option<&Arc<Mutex<SpeakerEngine>>>` 分開傳入 — **側別要在 `speaker` 是 `None`（講者辨識關著）時照樣算出來**並送進事件。

- [ ] **Step 3: 把 side 放進 segment 與事件**

`GroupMessage::Segment` / emit 的 `Event` 加 `side: Option<String>`（用 `mix::side_key`），`realtime.rs` 的 `RtEvent` 加 `side?: string`。段表 `SpeakerSegment` 不加 side（側別由時間軸查，不需要身分化）。測試（同檔 tests）：`a_line_gets_a_side_even_when_speaker_labels_are_off` — `speaker = None` 但 `sides` 有內容時，發出的事件仍帶 `"near"` 或 `"far"`。

- [ ] **Step 4: 前端欄位**

`src/core/stream.ts`：`Line`、`Turn`、`RtEvent` 加 `side?: "near" | "far"`；`publish()`/`settle()`/`close()` 與 `history_append` payload 帶過去（與現有 `speaker` 同样的位置）。**不要**動 `renameSpeakerLines`（側別不参与改名）。

- [ ] **Step 5: 寫並跑前端 pin 測試**

在 `tests/speaker-core.test.mjs` 加 `the near or far mark is carried through to the stored line`：讀 `src/core/stream.ts` 断言 `side?: "near" | "far"` 出現 3 次（Line/Turn/RtEvent）且 `history_append` payload 含 `side`。

Run: `node --test tests/speaker-core.test.mjs 2>&1 | tail -8`
Expected: PASS（實作後）

- [ ] **Step 6: 手動情境（USB 會議喇叭）驗一次，並重驗閾值**

`cargo test` 通過後，用 `REALINGO_PROBE_AUDIO` 那支 probe 測試（`local/speaker.rs` tests 內，見 `.superpowers/sdd` ledger 的說明）量一次「贏的那一路」的同人/異人分佈，把結果寫進 commit message 或 ledger；0.45 若明顯不合，**只調 `speaker_threshold` 預設值並留遷移**（照 `store.ts` 0.8→0.45 的寫法），不新增第二個閾值。

- [ ] **Step 7: 跑全套 + Commit**

```bash
SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml
npx vue-tsc --noEmit && npm test
git add src-tauri/src/local/session.rs src-tauri/src/speakers/segments.rs src/core/stream.ts tests/speaker-core.test.mjs
git commit -m "feat(speakers): label the winning side's own audio and mark near or far"
```

---

## Task 4: 雲端模式的側別（只有音訊時鐘可用的協議）

**Files:**
- Modify: `src-tauri/src/realtime.rs`（`emit` / `label_from_cloud` 附近，用 span 直接查時間軸）
- Modify: `src-tauri/src/lib.rs`（把 `state.sides` 交給 realtime 那條路）
- Test: `src-tauri/src/realtime.rs` 內 tests

**Interfaces:**
- Consumes: `AppState.sides: Arc<Mutex<Sides>>`（Task 2 在混合模式永遠填，與講者辨識無關）、`Sides::side_of`、`mix::side_key`、既有 `realtime::span_is_audio_clock(protocol)`
- Produces: 雲端句子的 `Event.side`；不動 `SpeakerLabel`／`span_match`（側別是**依 span 直接查時間軸**，不是附在講者標籤上）

- [ ] **Step 1: 寫失敗測試**

`realtime.rs` tests：
- `a_cloud_sentence_takes_the_side_of_the_window_it_was_spoken_in` — 抽出可測 seam `fn side_for(sides: &Sides, protocol: Protocol, span: Option<Span>) -> Option<String>`：`span_is_audio_clock(protocol)` 為 true 且時間軸有內容 → `Some("near")`/`Some("far")`。
- `a_protocol_without_an_audio_clock_gets_no_side` — Gemini／Volc／Qwen／Baidu 的 span 再完整也回 `None`（沒有可用的音訊時鐘，不猜）。
- `a_single_source_run_has_no_side` — 空 `Sides` → `None`（單來源行為不變）。

Run: `SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml realtime:: 2>&1 | tail -12`
Expected: 編譯失敗 `cannot find function side_for`

- [ ] **Step 2: 實作 `side_for` 並在 emit 使用**

`emit` 裡在 `label_from_cloud` 之外獨立呼叫 `side_for(&state.sides, protocol, span)`，结果放進 `Event.side`。雲端 labelling 開或關都不影響它（時間軸由 Mixer 填）。

- [ ] **Step 4: 跑 speakers tests + Commit**

```bash
SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml speakers::
git add src-tauri/src/realtime.rs src-tauri/src/lib.rs
git commit -m "feat(speakers): carry the near or far mark through cloud labelling too"
```

---

## Task 5: 來源設定區改成可單可多，並記住組合

**Files:**
- Modify: `src/core/store.ts`（`Settings` 新欄位 + 預設 + 遷移）
- Modify: `src-tauri/src/config.rs`（同名 `Settings` 欄位，前端传的 settings 要能反序列化）
- Modify: `src/core/session.ts`（`SourceKind`、`buildSource()`、`refreshDevices`、`pickDefaultDevice`）
- Modify: `src/desktop/App.vue`（來源 chips :685-687、兩個裝置選單、啟動檢查 :111、hint）
- Modify: `src/core/i18n.ts`（三字典）
- Test: `tests/source-mix.test.mjs`（新建）

**Interfaces:**
- Consumes: 既有 `default_device` command（`lib.rs:210`）、`caps.loopback`
- Produces:
  - `Settings.capMic: boolean`（預設 `true`）、`capSystem: boolean`（預設 `false`）、`capMicDevice: string`（預設 `""`）、`capSystemDevice: string`（預設 `""`）— 三處同步：`src/core/store.ts`、`src-tauri/src/config.rs`（`#[serde(default)]`）
  - `type SourceKind = "mic" | "system" | "mix" | "file"`，`sourceKind` 由 `capMic`/`capSystem` 推得（兩者都開 → `"mix"`）
  - `buildSource(): Source` → `{ kind: "mix", micId, sysId, record, format }`

- [ ] **Step 1: 寫失敗測試**

`tests/source-mix.test.mjs`：
- `both switches together ask for a mixed capture`：import `src/core/session.ts` 的 `buildSource`（照 `tests/speaker-core.test.mjs` 的 `registerHooks` 手法 stub `@tauri-apps/api/*`、`./store`、`./i18n`）；`capMic=true, capSystem=false` → `kind:"device"`；`capMic=true, capSystem=true` → `{ kind:"mix", micId:"mic|A", sysId:"sys|B" }`；`capSystem` only → `kind:"device"` id 是 sys 裝置。
- `a file chosen opens no capture device`：`sourceKind="file"` → `{ kind:"file", path }`，且 `capMic`/`capSystem` 都 true 也不產生 device source。
- `the last combination comes back after a restart`：`initSettings` 之後 `capMic/capSystem/capMicDevice/capSystemDevice` 等於存進去值（照 `tests/store.test.mjs` 的 stub 風格）。
- `the_same_device_on_both_paths_is_allowed_but_flagged`：USB 會議系統在 macOS 的輸入與輸出是同一個 UID（只差 `mic|`/`sys|` 前綴），這是**要能跑**的情境（spec 決定 10），所以 `canStart` 仍為 true，只有 hint key `srcSameEndpoint` 出現；真的重复（兩個 id 連前綴都相同）才由選單方向（mic 清單只列輸入、sys 清單只列輸出）自然排除。
- `a remembered device that disappeared falls back to the default`：`capMicDevice = "mic|gone"` 且裝置清單沒有它 → `pickDefaultDevice` 後選到 `default_device("mic")` 的值，`canStart` 仍 true。
- i18n pin：新鍵在 `src/core/i18n.ts` 出現恰好 3 次。

Run: `node --test tests/source-mix.test.mjs 2>&1 | tail -20`
Expected: FAIL（`buildSource` 不存在 / 欄位 undefined）

- [ ] **Step 2: 加 Settings 欄位（前後端）+ 預設**

`store.ts` `Settings` 加四個欄位與預設（`capMic: true, capSystem: false, capMicDevice: "", capSystemDevice: ""`）；`src-tauri/src/config.rs` 的 `Settings` 加同名欄位並 `#[serde(default)]`（既有手寫 `Settings { … }` 測試字面也要補 — 用 `grep -rn "Settings {" src-tauri/src` 找出所有處）。

- [ ] **Step 3: `session.ts` 推來源與組 source**

`sourceKind` 改成 computed（檔案模式優先：`filePath` 被選時是 `"file"`，否則依兩個 switch）；新增 `buildSource()` 回傳上述三種變體之一（`record`/`format` 沿用現有 `recordMic`/`recordSystem` 語意：混合時用 `recordSystem`，見 Task 6 Step 1 的說明）；`toggle()`（`session.ts:161-172`）改用 `buildSource()`。`pickDefaultDevice()` 要分別處理兩個方向：mic 方向 `invoke("default_device", { loopback: false })` 存進 `capMicDevice`，system 方向 `{ loopback: true }` 存進 `capSystemDevice`；已存 id 不在清單時退回預設（Review Focus 5）。

- [ ] **Step 4: App.vue 來源區 UI**

三個 chip 中「麥克風」「系統聲音」改成可多選的 toggle（`aria-pressed`，至少保留一個；兩個都關時自動把麥克風開回來），「音訊檔案」維持互斥；各自下方顯示自己的裝置 `Picker`（來源：既有 `devices` 清單按 `mic|`/`sys|` 前綴分流，不再共用 `deviceId`）；`sourceKind === "mix"` 時顯示 `srcMixHint`；`capMicDevice` 與 `capSystemDevice` 去掉前綴後指向同一 endpoint 時顯示 `srcSameEndpoint`（**只是提示，不擋開始** — 那是 USB 會議喇叭的正常用法）；**Windows 且 `settings.speak` 且所選系統裝置不是預設輸出**時顯示 `srcSpeakBleed` 提示（預設輸出用 `invoke("default_device", { loopback: true })` 比對）。既有「錄音」開關在混合模式顯示 `recordSystem`（語意＝存立體聲）。

- [ ] **Step 5: i18n 三字典**

新增 `srcMixHint`、`srcSameEndpoint`、`srcSpeakBleed`、`srcMicDevice`、`srcSystemDevice` 到 zh / en / zh-TW（zh-TW 要真的繁體措辭）。

Run: `npx vue-tsc --noEmit`
Expected: 無錯誤（少 zh-TW 鍵會 TS2739）

- [ ] **Step 6: 跑測試 + Commit**

```bash
node --test tests/source-mix.test.mjs && npm test
git add src/core/store.ts src-tauri/src/config.rs src/core/session.ts src/desktop/App.vue src/core/i18n.ts tests/source-mix.test.mjs
git commit -m "feat(sources): capture the microphone and system audio together, and remember the pair"
```

---

## Task 6: 側別在所有顯示與匯出出現

**Files:**
- Modify: `src/core/speaker-picker.ts`（`sideLabel`）
- Modify: `src/desktop/App.vue`（講者膠囊旁的小字）、`src/desktop/Subtitle.vue`、`src/shared/History.vue`、`src/core/stream.ts`（TXT/SRT）
- Modify: `src/mobile/StreamList.vue`、`src/mobile/LiveCard.vue`（只做「不壞」：混合是桌面功能，手機不會有 side，但型別共用）
- Test: `tests/speakers.test.mjs`、`tests/export-speaker.test.mjs`、`tests/speaker-overlay.test.mjs`

**Interfaces:**
- Consumes: `Line.side`（Task 3/4）、既有 `speakerLabel(label, tr)`
- Produces: `export function sideLabel(side: "near" | "far" | undefined, tr: (key: "sideNear" | "sideFar") => string): string`（undefined → `""`）

- [ ] **Step 1: 寫失敗測試（呈現規則）**

`tests/speakers.test.mjs` 加 `the near or far mark appears once per line, never twice`：
- `sideLabel("near", t)` == `"這側"`、`sideLabel("far", t)` == `"遠端"`、`sideLabel(undefined, t)` == `""`。
- grep pins：App.vue 有 `sideLabel(`；Subtitle.vue 的 `src`/`tgt` computed 有 `sideLabel(`；History.vue 有 `sideLabel(`；stream.ts `shownLines` 有 `sideLabel(`；且 i18n 有 `sideNear`/`sideFar` 各 3 次。

Run: `node --test tests/speakers.test.mjs 2>&1 | tail -12`
Expected: FAIL（`sideLabel` 未匯出）

- [ ] **Step 2: 實作 `sideLabel` 與五個顯示點**

規則（spec 決定 7）：串流視窗 = 講者膠囊旁一個 `.side` 小字；字幕浮窗與 TXT/SRT = **只有該行沒有講者名字時**才用 `這側：`／`遠端：` 前綴，有名字時名字在前、不加側別前綴。`shownLines` 的 src 前綴改成 `speakerLabel(...) ?? sideLabel(...)`（兩者取其先，不疊加）。手機兩個元件只需通過型別檢查（不出現 side 前綴）。

- [ ] **Step 3: 更新 export / overlay 測試的断言**

`tests/export-speaker.test.mjs`：兩行 row 加 `side: "near"` / `"far"`，断言「僅譯文」模式下前綴是 `這側：`／`遠端：`（無講者名），有 `speaker` 時仍是名字。`tests/speaker-overlay.test.mjs`（`vueScript` harness 要注入 `sideLabel` binding，否則 `ReferenceError`，見既有 `speakerLabel` 教訓）。

- [ ] **Step 4: mutation 檢查（pin 必須會咬）**

把 App.vue 的 `sideLabel(` 暫時改成 `""`、把 stream.ts 的 side 前綴拿掉 → 跑 `node --test tests/speakers.test.mjs tests/export-speaker.test.mjs` 必須 FAIL；還原後必須 PASS。把兩次的結果寫進 commit message。

- [ ] **Step 5: 跑全套 + Commit**

```bash
npm test && npx vue-tsc --noEmit
git add src/core/speaker-picker.ts src/desktop/App.vue src/desktop/Subtitle.vue src/shared/History.vue src/core/stream.ts src/mobile/StreamList.vue src/mobile/LiveCard.vue tests/speakers.test.mjs tests/export-speaker.test.mjs tests/speaker-overlay.test.mjs
git commit -m "feat(speakers): show which side spoke, in the stream and in every export"
```

---

## Task 7: 文件、建置與手動驗收

**Files:**
- Modify: `docs/settings.md`（來源組合、側別、混合存檔）
- Modify: `docs/models.md`（若聲紋/閾值有變動就記量測結果）
- Modify: `docs/release-notes/`（本專案慣例：有新版本才寫；版號照上游）
- Create: `docs/superpowers/plans/` 內本檔的完成紀錄（ledger `.superpowers/sdd/2026-12-04-dual-audio-capture/progress.md`，gitignored 也可以）

- [ ] **Step 1: 更新設定文件**

`docs/settings.md` 的來源區：兩個開關、兩個裝置選單、記住組合、Windows 的朗讀提示、混合存檔是立體聲（左＝系統、右＝麥克風）、側別標記只在桌面混合時出現。

- [ ] **Step 2: 跑全套驗證**

```bash
npm test
npx vue-tsc --noEmit
SDKROOT=$(xcrun --show-sdk-path) cargo test --manifest-path src-tauri/Cargo.toml
npm run build && npm run build:macos
```
Expected: 測試全 pass；建置成功，且 `ls -l src-tauri/target/release/bundle/dmg/*.dmg` 的 mtime 是這次，`strings src-tauri/target/release/bundle/macos/ReaLingo.app/Contents/MacOS/realingo | grep -oE "main-[A-Za-z0-9_-]{8}\.js"` 的 hash 與 `dist/assets/` 相同（只用 `strings` 找 JS 字串會被壓縮誤導，比較 hash 才算）。

- [ ] **Step 3: 手動驗收（只有你能做，寫下來交給你）**

情境一（戴 AirPods、麥克風＝Mac 內建）：兩個開關都開 → 自己與對端都出現在轉錄；關著「講者辨識」也能看出這側／遠端；開著時兩人的標籤穩定；存檔立體聲兩邊都聽得到。
情境二（USB 會議系統）：對端只被標一次；自己這邊的人照樣被收。
情境三（單來源不變）：只開麥克風 / 只開系統聲音時，轉錄、存檔、電平表跟現在一樣。
情境四（拔裝置）：跑起來後拔掉耳機或 USB 會議系統 → 另一路繼續、出現警告、session 不停。
情境五（重開 app）：組合與兩台裝置都照上次；故意把其中一台先拔掉再啟動 → 用預設頂替並提示。

- [ ] **Step 4: Commit + push**

```bash
git add docs
git commit -m "docs(sources): the paired capture, its file, and its marks"
git push
```
