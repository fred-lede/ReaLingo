# 擷取可見性與自動重連 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 讓每一次擷取失效（裝置被拔、COM 錯誤、cpal stream error）都看得見；被擷取的輸出裝置消失時自動改抓現在的預設輸出並繼續工作，而不是整個工作階段啞掉。

**Architecture:** 一條 `on_error` 回呼從最底層（WASAPI 擷取迴圈、cpal 的 stream error callback）貫穿到 `lib.rs`，再由 `lib.rs` 接到既有的 `realtime::note`（前端已有 `warn` / `error` 兩種 note，不需要動前端）。重連有兩條路：WASAPI process-loopback 在 `AUDCLNT_E_DEVICE_INVALIDATED` 後退避重試；cpal 系統音訊路徑在 stream error 後重新解析預設輸出裝置並用**同一條 pipe、同一個錄音檔**重建 stream。

**Tech Stack:** Rust（`windows` 0.61 crate 的 WASAPI COM、cpal 0.17）、Tauri 2。

**Spec:** `docs/superpowers/specs/2026-12-05-windows-silent-failure-hardening-design.md`（先讀它，再讀本計畫；本計畫只做 D1、D2、D3）

## Global Constraints

- **不新增 crate**；只用既有的 `windows` 0.61 與 cpal 0.17。
- 提交前必須全過（CODING_STANDARDS.md）：
  ```bash
  npx vue-tsc --noEmit
  cd src-tauri && cargo clippy --all-targets      # 不得有警告
  cd src-tauri && cargo test --lib
  ```
- **倉庫不跑 `cargo fmt`**；新程式碼跟著所在檔案的排版（行寬約 120）。
- 程式註解用英文，說明「為什麼」，不複述程式在做什麼。
- Rust 單元測試寫在被測模組自己的 `#[cfg(test)] mod tests` 裡；測試名是一句描述行為的英文句子。
- 倉庫文字檔案一律 **LF** 行尾。
- 後端給使用者的訊息一律**英文**；錯誤訊息開頭大寫、句尾不加分號。
- **前端不改**：`realtime::note(&app, "warn" | "error", text)` 已經對應到 `src/core/stream.ts:438-447`（`warn` → toast、`error` → `status = "error"`）。
- 測試命令一律 `cargo test --manifest-path src-tauri/Cargo.toml <filter>`（Windows 不需要 `SDKROOT`）。
- **本機尚未設定 `git user.name` / `git user.email`** → 執行前先向使用者要一個 name/email（只設在這個 repo），或每個 commit 用 `git -c user.name="…" -c user.email="…" commit`。
- `src-tauri/src/audio/wasapi.rs` 是 Windows 專屬（`#[cfg(windows)]`）；它的測試只能在 Windows 上跑，macOS 上該模組不存在（測試要放在模組內，不要放共用的地方）。
- **`exclude_self && is_default_output(id)` 才會走 WASAPI**（`audio/mod.rs:223-227`）；常見的「只擷取系統聲音、沒開朗讀」走的是 cpal loopback → **兩條路都要有重連**。

## Review Focus

標【手動】者只能用真機（實體音訊裝置）驗收，寫不成單元測試；其餘每一行都要在它所屬的 task 裡有對應測試。

1. **系統音訊那一側失效**：工作階段要繼續（只剩麥克風），並且要有一行警告；不得整個工作階段被砍掉（使用者會丢掉已翻好的內容）。→ Task 1
2. **麥克風那一側失效**：沒有麥克風就沒有內容 → 工作階段結束並顯示錯誤。→ Task 1
3. **輸出裝置被拔掉**（耳機）【手動】：要自動改抓現在的預設輸出，工作階段繼續。→ Task 3
4. **重連不能無限重試**：裝置一直不存在的話，必須在有限次之後放棄並報錯。→ Task 2、Task 3
5. **重連不能重複開檔／重複初始化 COM**：每次重連都會再走一次啟動流程 → handle 與 apartment 必須成對釋放。→ Task 2

---

## Task 1: `on_error` 從底層貫穿到 UI

**Files:**
- Modify: `src-tauri/src/audio/mod.rs`（`start`、`start_mix`、`build`、`typed`）
- Modify: `src-tauri/src/audio/wasapi.rs`（`start`、`capture`）
- Modify: `src-tauri/src/lib.rs`（`Source::Device` 與 `Source::Mix` 兩處呼叫 `audio::start*` 的地方）

**Interfaces:**
- Consumes: 無
- Produces:
  - `pub type CaptureError = (Option<mix::Side>, String);`（`src-tauri/src/audio/mod.rs`；`None` = 不知道是哪一側）
  - `pub type CaptureErrorHandler = std::sync::Arc<dyn Fn(CaptureError) + Send + Sync + 'static>;`（同一檔；用 `Arc` 是因為同一個錯誤回呼會被 cpal 的錯誤 callback 與擷取主迴圈各拿一份）
  - `audio::start(…, on_error: CaptureErrorHandler, …)`（新增參數，位置在 `on_recording` **之前**）
  - `audio::start_mix(…, on_error: CaptureErrorHandler, …)`（同上）
  - `wasapi::start(pipe: Pipe, stop: Arc<AtomicBool>, recording_path: Option<PathBuf>, on_error: CaptureErrorHandler, on_recording: impl FnOnce(Result<PathBuf>) + Send + 'static)`（新增 `on_error` 參數，位置在 `on_recording` 之前）
  - `fn capture_error_note(side: Option<mix::Side>) -> &'static str`（`src-tauri/src/lib.rs`，private；`Some(mix::Side::Near)` → `"error"`，其他 → `"warn"`）

**背景（實作者必須知道的事實）：**
- 目前 `audio/mod.rs:344` 的 cpal stream error 只 `eprintln!("[audio] stream error: {e}")` → GUI 版看不到。
- WASAPI 擷取執行緒的錯誤被送進 `ready_tx`（`wasapi.rs:110` 建立的 channel），但那個 channel 只有啟動前有人在讀（`wasapi.rs:55` 的 `recv_timeout(10s)`）→ **啟動後的錯誤送進去就沒人讀，錯誤消失**。這次要把啟動後的錯誤改送 `on_error`，`ready_tx` 只留給啟動握手。
- `mix::Side::Near` 是麥克風、`Far` 是系統聲音（`audio/mix.rs` 的定義）。
- `lib.rs` 的 `Source::Device` arm 在 `:513-524`、`Source::Mix` arm 在 `:552`；兩處都要把 `on_error` 接上 `realtime::note`。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/lib.rs` 的 `#[cfg(test)] mod`（若無則新增）裡加：

- `a_dead_microphone_is_an_error_and_a_dead_system_path_is_a_warning`：`assert_eq!(capture_error_note(Some(audio::mix::Side::Near)), "error"); assert_eq!(capture_error_note(Some(audio::mix::Side::Far)), "warn"); assert_eq!(capture_error_note(None), "warn");`

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml capture_error_note 2>&1 | tail -20
```
Expected: FAIL（`capture_error_note` 尚未定義）。

- [ ] **Step 3: 加參數與底層回呼**

- `audio/mod.rs`：
  - `pub type CaptureError = (Option<mix::Side>, String);`
  - `pub type CaptureErrorHandler = std::sync::Arc<dyn Fn(CaptureError) + Send + Sync + 'static>;`
  - `start(…)` 多一個 `on_error: CaptureErrorHandler` 參數。把它一路傳到 `build(…)` 與 `typed(…)`。
  - `typed(…)` 的 cpal error callback 從 `|e| eprintln!("[audio] stream error: {e}")` 改成呼叫 `on_error((side, format!("Audio stream error: {e}")))`（`side` 是 `build` 傳進來的）。
  - `start_mix(…)` 多一個同樣的 `on_error` 參數，並把它傳給內部兩次 `start(…)` 呼叫（麥克風那次的 `side` 是 `Near`、系統那次是 `Far`；`start` 已經知道自己的 side，直接傳 `side` 即可）。
- `audio/wasapi.rs`：
  - `start(pipe, stop, recording_path, on_error, on_recording)`：把 `on_error` 傳進 `capture(…)`。
  - `capture(…)` 裡，**啟動之後**的每一個 `?` 都要改成：把錯誤轉成訊息交給 `on_error((pipe.side, format!("System audio capture failed: {error}")))`，然後結束擷取執行緒。啟動之前的錯誤（`ready` 之前）維持走 `ready_tx`。
  - `Pipe` 的 `side` 欄位是 `audio` 模組的 private 欄位，而 `audio::wasapi` 是 `audio` 的子模組 → **可以直接讀 `pipe.side`**，不需要加 accessor。
- `lib.rs`：
  - 加 `fn capture_error_note(side: Option<audio::mix::Side>) -> &'static str`。
  - 兩處 `audio::start` / `audio::start_mix` 呼叫各接一個 closure：
```rust
let on_error = move |(side, message): audio::CaptureError| {
    realtime::note(&app, capture_error_note(side), message);
};
```
    - closure 需要 `AppHandle` 是 `Clone` → 把 `app` clone 進 closure（既有程式碼已經到處在做 `app.clone()`）。

- [ ] **Step 4: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml capture_error_note 2>&1 | tail -12
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/audio/mod.rs src-tauri/src/audio/wasapi.rs src-tauri/src/lib.rs
git commit -m "fix(audio): a capture that dies now says so instead of going quiet"
```

---

## Task 2: WASAPI 的 COM 衛生與裝置失效重連

**Files:**
- Modify: `src-tauri/src/audio/wasapi.rs`

**Interfaces:**
- Consumes: Task 1 的 `on_error`
- Produces:
  - `pub(crate) fn reconnect_delays() -> [Duration; 3]`（**放在 `src-tauri/src/audio/mod.rs`**，兩條擷取路徑共用；`[Duration::from_millis(300), Duration::from_secs(1), Duration::from_secs(2)]`）
  - `fn is_device_invalidated(hr: i32) -> bool`（private，在 `wasapi.rs`；`hr == 0x8889_0004`，即 `AUDCLNT_E_DEVICE_INVALIDATED`）
  - `fn should_uninitialize(hr: i32) -> bool`（private，在 `wasapi.rs`；`hr == S_OK || hr == S_FALSE`；`RPC_E_CHANGED_MODE` → false）
  - `struct ComGuard { uninit: bool }` + `impl ComGuard { fn enter() -> Result<Self, std::io::Error> }` + `impl Drop for ComGuard`（private；`Drop` 在 `uninit` 為 true 時呼叫 `CoUninitialize()`）
  - `struct EventHandle(HANDLE)` + `impl Drop for EventHandle`（private；`Drop` 呼叫 `CloseHandle`）

**背景（實作者必須知道的事實）：**
- `wasapi.rs:79-87` 的 `params` 是**堆疊上的**值，`:88-103` 的 PROPVARIANT 把 `pBlobData` 指向它；`:108-110` 的 `recv_timeout(5s)` 逾時後 `params` 可能已經離開作用域，而 activation 還在進行 → use-after-free。檔案裡的註解已經記錄過一次同類的 heap corruption（PROPVARIANT 被 `PropVariantClear` 交給 `CoTaskMemFree`）。
- `wasapi.rs:137` 的 event handle 在任何 `?` 提前返回時都會洩漏。
- `wasapi.rs:77` 的 `CoInitializeEx` 從來沒有配對 `CoUninitialize()`。
- `wasapi.rs:129-136` 的手刻 `WAVEFORMATEX`（PCM16 / 48 kHz / 2ch）+ `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` 是微軟 process-loopback 範例的做法（process loopback 的 `GetMixFormat` 會回 E_NOTIMPL，必須自己指定格式）→ **維持不變**，不要改格式協商。
- 切換預設輸出**不會**讓已啟動的 process-loopback 失效（它在啟動時綁定當時的預設 render endpoint）；只有 endpoint 被移除／失效才會得到 `AUDCLNT_E_DEVICE_INVALIDATED`。這就是本 task 只處理「裝置失效」不處理「切換」的原因。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/audio/wasapi.rs` 的 `#[cfg(test)] mod tests` 裡加（該模組是 `#[cfg(windows)]`，所以這些測試只在 Windows 上存在）：

- `a_device_invalidated_error_is_recognised`：`assert!(is_device_invalidated(0x8889_0004)); assert!(!is_device_invalidated(0));`
- `the_reconnect_gives_up_after_three_tries`：`let d = reconnect_delays(); assert_eq!(d.len(), 3); assert_eq!(d[0], Duration::from_millis(300)); assert_eq!(d[1], Duration::from_secs(1)); assert_eq!(d[2], Duration::from_secs(2));`
- `com_is_uninitialised_only_when_this_thread_initialised_it`：`assert!(should_uninitialize(0));`（S_OK）`assert!(should_uninitialize(1));`（S_FALSE）`assert!(!should_uninitialize(-2147417850));`（RPC_E_CHANGED_MODE = 0x80010106 的十進位 −2147417850）

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml audio::wasapi 2>&1 | tail -20
```
Expected: FAIL（三個函式尚未定義）。

- [ ] **Step 3: 實作三個純函式與兩個 RAII guard**

- `reconnect_delays()` 放在 `audio/mod.rs`（`pub(crate)`），`wasapi.rs` 用 `super::reconnect_delays()` 呼叫 → **兩條路徑的退避值必須是同一份**，不要各寫一份常數。
- `is_device_invalidated`、`should_uninitialize` 直接照上面的值寫。`windows` crate 的 `HRESULT` 是 newtype（`.0` 才是整數）→ 呼叫時傳 `hr.0`。
- `ComGuard::enter()`：`CoInitializeEx(None, COINIT_MULTITHREADED)` → S_OK / S_FALSE → `Ok(ComGuard { uninit: true })`；`RPC_E_CHANGED_MODE` → `Ok(ComGuard { uninit: false })`（這個執行緒本來就在別的 apartment 裡，我們的用法不需要 apartment，所以不必反初始化）；其他 → `Err`。
- `EventHandle`：包住 `HANDLE`，`Drop` 裡 `CloseHandle(self.0)`。

- [ ] **Step 4: 修掉三個資源問題**

- `:77` 的 `CoInitializeEx(...).ok()?` → 改成 `let _com = ComGuard::enter()?;`（RAII，執行緒結束時自動配對）。
- `:79-87` 的 `params` → `let params = Box::leak(Box::new(params));`（保證 activation 逾時後指標仍有效；每次啟動洩漏幾十 bytes，可接受，註解要寫明上限）。PROPVARIANT 仍用 `ManuallyDrop`（避免 `PropVariantClear` 把它交給 `CoTaskMemFree`）。
- `:137` 的 event handle → `let event = EventHandle(CreateEventW(None, false, false, None)?);`，之後用 `event.0` 呼叫 `SetEventHandle`；`CloseHandle` 由 `Drop` 負責，**刪掉** `:165-167` 的手動 `CloseHandle`。

- [ ] **Step 5: 實作重連迴圈**

把 `capture(…)` 的主迴圈改成「啟動 → 擷取 → 失效 → 重連」的結構：

```
let mut attempt = 0;
loop {
    // activate + initialize + start（每次重連都重做這一段）
    let client = activate_and_start(...)?;      // 失敗 → on_error + 結束
    match capture_loop(&client, ...) {
        Ok(()) => break,                          // stop 旗標 → 正常結束
        Err(error) => {
            if !is_device_invalidated(error.hr()) { on_error(...); break; }
            let Some(delay) = reconnect_delays().get(attempt) else { on_error(...); break; };
            attempt += 1;
            // 等 delay，期間 stop 旗標要能提前中止
            if wait_or_stop(delay, &stop) { break; }
            continue;                             // 重新 activate → 引擎會綁到新的預設輸出
        }
    }
}
```
- 決策（實作者不可自行改動）：
  - **最多重連 3 次**，退避 300 ms / 1 s / 2 s。
  - 重連期間 `stop` 旗標可提前中止。
  - 重連成功 → 在 `native.log` 記一筆（`crate::diagnostics::note("capture.reconnected attempt=…")`，**Plan 1 完成後才有這個 API**；若 Plan 1 尚未合併，用 `eprintln!` 並在 commit 訊息裡註明）。
  - 重連用盡 → `on_error((side, "The system audio device disappeared and no new default output could be captured".to_string()))`。
  - 重連**不得**改變音訊格式協商（沿用同一份手刻 `WAVEFORMATEX`）。
  - 裝置失效以外的錯誤（例如 `GetBuffer` 的參數錯誤）→ 不重連，直接 `on_error`。
- `capture_loop` 回傳的錯誤必須帶 HRESULT → 定義一個 private 的 `struct HresultError { hr: i32, message: String }`（或用既有 `anyhow::Error` + 一個輔助函式取出 HRESULT；**由實作者選一個**，但 `is_device_invalidated` 必須拿到正確的 HRESULT）。

- [ ] **Step 6: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml audio::wasapi 2>&1 | tail -16
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 7: Commit**

```bash
git add src-tauri/src/audio/wasapi.rs
git commit -m "fix(audio): the Windows system capture reconnects when the device disappears"
```

---

## Task 3: cpal 系統音訊路徑改抓新的預設輸出

**Files:**
- Modify: `src-tauri/src/audio/mod.rs`（`start`、`build`、`typed`、`start_mix`）

**Interfaces:**
- Consumes: Task 1 的 `on_error`、Task 2 的 `reconnect_delays()`（在 `audio/mod.rs`，`wasapi.rs` 與本 task 共用同一份）
- Produces:
  - `fn default_output_id() -> Option<String>`（private；`default_device_id(true)` 的結果，即 `sys|<id>` 形式的預設輸出 id）
  - `fn retry_target(current: &str, default: Option<&str>) -> Option<String>`（private；回傳下一次要開的裝置 id。**修正（code review 後）**：原先叫 `next_device_after_loss`，且「新的預設輸出與 `current` 相同」時回 `None`）

**背景（實作者必須知道的事實）：**
- 常見情況（只擷取系統聲音、沒開朗讀，或選的不是預設輸出）走的是 **cpal loopback**，不是 WASAPI 那條 → Task 2 的重連對它沒有作用。
- cpal 的 stream error callback 只會在裝置失效等情況被呼叫；目前只 `eprintln!`。
- `build(…)`（`:293-325`）在**內部**建立 `Pipe`（帶著 `tx` sender）與錄音 tap。重建 stream 時**必須沿用同一個 `Pipe`**，否則舊的 sender 被 drop → `pump_paths` 會看到這一條路結束 → 工作階段提前結束。
- 錄音 tap 是用**第一個裝置**的 `in_rate` 與 `channels` 建立的（`build` 裡的 `crate::recording::start(path, in_rate, channels as u16)`）；換成不同格式的裝置會讓錄音檔的內容與檔頭不一致。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/audio/mod.rs` 的 `#[cfg(test)] mod tests` 裡加：

- `a_lost_output_device_is_replaced_by_the_new_default`：用一個假的「目前裝置 id」與一個假的「新的預設輸出 id」測 `retry_target` 的判斷邏輯 → **因為它要真的去問 cpal，測試要靠注入**：把 `retry_target` 寫成 `fn retry_target(current: &str, default: Option<&str>) -> Option<String>`（純函式，呼叫端自己去取 `default_device_id(true)`）→ 測試：`retry_target("sys|old", Some("sys|new"))` 回 `Some("sys|new")`。
- `a_dead_output_that_is_still_the_default_is_reopened`（**code review 後加的修正**）：`retry_target("sys|old", Some("sys|old"))` 與 `retry_target("sys|old", None)` 都要回 `Some("sys|old")`。原本這裡回 `None`，等於「裝置還在但壞掉」時一次都不重試；而 cpal 0.17.3 把 `AUDCLNT_E_DEVICE_INVALIDATED` 與 `AUDCLNT_E_DEVICE_IN_USE` 都映成 `StreamError::DeviceNotAvailable`，所以被獨佔Grab或一時的端點故障會永久讓系統音失聲。
- `a_microphone_is_never_replaced`：`retry_target("mic|headset", Some("sys|new"))` 回 `None`（麥克風被拔不重連）。

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml retry_target 2>&1 | tail -20
```
Expected: FAIL（函式尚未定義）。

- [ ] **Step 3: 實作純函式**

```rust
/// The endpoint to open after the one we had stopped working. Only the system path follows the
/// default output; a microphone that was unplugged is simply gone. When the default is still the
/// device that died we reopen that same endpoint - cpal reports both an invalidated endpoint and
/// an endpoint that someone else grabbed as `DeviceNotAvailable`, and either can recover.
fn retry_target(current: &str, default: Option<&str>) -> Option<String> {
    if !cfg!(windows) { return None; }
    let (kind, _) = current.split_once(SEP)?;
    if kind != SYS { return None; }
    Some(default.unwrap_or(current).to_string())
}
```

- [ ] **Step 4: 讓擷取執行緒可以在同一條 pipe 上重建 stream**

把 `build(…)` 拆成兩段，讓 pipe 與錄音 tap 可以在重建時沿用：

- `build(…)` 現在同時做三件事：找裝置與格式、建立 `Pipe`、建立錄音 tap、然後開 stream。改成：
  - `struct Capture { pipe: Pipe, recording: Option<(recording::Tap, recording::Finish)>, side: Option<mix::Side> }`
    - `fn Capture::new(rate: u32, side: Option<mix::Side>, tx: Sender<PathFrame>, level: InputLevel, dropped: Arc<AtomicU64>, recording_path: Option<PathBuf>) -> Result<Self>`（`Pipe::new` 的第一組參數是**裝置自己的** rate／channels，所以 `Pipe` 的建立要等到知道裝置格式之後 → `Capture::new` 只保存 `tx`／`level`／`dropped`／`side`／`rate`／`recording_path`，`open(id)` 才知道裝置格式）
    - `fn Capture::open(&mut self, id: &str) -> Result<cpal::Stream>`：找裝置與格式 → **只在第一次**建立 `Pipe` 與錄音 tap（後續重連沿用）→ 開 stream。
    - `fn Capture::close_recording(&mut self) -> Option<Result<PathBuf>>`：重連時把錄音收掉（見下面的決策）。
  - **決策（不可自行改動）**：
    - **平台**：重連這一段用 `#[cfg(windows)]` 包起來。macOS 的擷取執行緒行為**與今天完全相同**（stream 壞掉就結束那一條路徑），macOS 的錄音與 pipe 行為不變；`Capture` 這個結構的重構本身可以跨平台，因為它不改變行為（使用者決定：macOS 行為完全不變）。
    - 重連時若錄音正在寫 → **結束錄音**（`recording::close(tap, finish)`），之後不再錄音，並在 `native.log` 記一筆。理由：錄音檔的格式是第一個裝置的格式，換裝置繼續寫會讓檔頭與內容不一致。
    - 重連時若**麥克風**失效 → 不重連，直接 `on_error((Some(Near), …))` → 工作階段結束。
    - 重連最多 3 次，退避與 Task 2 相同（300 ms / 1 s / 2 s），期間 `stop` 旗標可提前中止。
    - 重連後的裝置若開不起來 → 視為又一次失效，進入下一次退避；用盡後 `on_error((Some(Far), "The system audio device disappeared and no new default output could be captured"))`。
- 啟動流程（`start` 裡的 thread）改成：
  1. 建立 `Capture`。
  2. `let mut stream = capture.open(&id)?;` → 失敗走 `ready_tx`（啟動失敗）。
  3. `stream.play()?` → 失敗走 `ready_tx`。
  4. `ready_tx.send(Ok(()))`。
  5. 迴圈：等到 `stop` 或「stream error 旗標」被設起。
  6. 若因錯誤結束 → 決定要不要重連（見上），重連就 `capture.open(&new_id)` 再 `play()`，繼續迴圈。
  7. 正常結束（stop）→ `drop(stream)` → `on_recording(finish.complete())`。
- cpal 的 stream error callback 除了呼叫 `on_error`（**只在無法重連時才呼叫**，否則會先報錯又繼續跑，會洗版）之外，還要設起「stream 已壞」的旗標讓主迴圈知道要重建。

- [ ] **Step 5: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml audio:: 2>&1 | tail -16
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 6: Commit**

```bash
git add src-tauri/src/audio/mod.rs src-tauri/src/audio/wasapi.rs
git commit -m "fix(audio): the system path follows the default output when its device disappears"
```

---

## 完成條件

- `cargo test --lib` 全過、`cargo clippy --all-targets` 無警告、`npx vue-tsc --noEmit` 無錯（本計畫不動前端）。
- 任何擷取錯誤都會出現在 `realtime::note`：麥克風 → `error`、系統音訊 → `warn`。
- WASAPI 擷取執行緒的啟動後錯誤**不再**送進 `ready_tx`（那個 channel 只服務啟動握手）。
- 輸出裝置被拔掉時：系統音訊那一側自動改抓現在的預設輸出，最多 3 次（300 ms / 1 s / 2 s），工作階段繼續；麥克風被拔掉時工作階段結束並顯示錯誤。
- `wasapi.rs` 沒有任何手動 `CloseHandle`、沒有未配對的 `CoInitializeEx`，`params` 用 `Box::leak` 保證在 activation 期間有效。
- 手動驗收（Windows 實機，見 spec 的驗收 #2、#3）：插拔耳機 → `native.log` 出現重連紀錄且工作階段繼續；拔麥克風 → UI 出現錯誤。
