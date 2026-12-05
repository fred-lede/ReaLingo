# 工作階段生命週期與模型鎖 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 讓「第二次按開始」得到明確錯誤而不是無限期等待，讓關窗與結束按鈕不可能被擷取執行緒卡住，並讓任何一次 panic 都不會毒化鎖到讓 app 永久開不了工作階段。

**Architecture:** `AppState` 多一個 `session_active` 旗標，回答「有工作階段正在跑嗎」；模型鎖分成兩種等待——合法載入模型的無限期等待（跑在 blocking 執行緒上，不佔 UI）與工作階段收尾的 5 秒上限。`held()` 從 lib.rs 的私有函式變成 crate 共用的毒化容忍取鎖，policy 從「teardown 容忍、讀活狀態嚴格」改成「全部容忍」，因為毒化只代表某個執行緒在持鎖時 panic，鎖內資料本身仍然有效。

**Tech Stack:** Rust（std `Mutex` / `AtomicBool`）、Tauri 2。

**Spec:** `docs/superpowers/specs/2026-12-05-windows-silent-failure-hardening-design.md`（先讀它，再讀本計畫；本計畫只做 D4、D5、D6）

## Global Constraints

- **不新增 crate**；只用標準庫。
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
- 後端給使用者的訊息一律**英文**；錯誤訊息開頭大寫、句尾不加分號（repo 既有風格，例如 `"audio device did not start within 10s"`）。
- 測試命令一律 `cargo test --manifest-path src-tauri/Cargo.toml <filter>`（Windows 不需要 `SDKROOT`）。
- **本機尚未設定 `git user.name` / `git user.email`** → 執行前先向使用者要一個 name/email（只設在這個 repo），或每個 commit 用 `git -c user.name="…" -c user.email="…" commit`。
- `held()` 是 repo 既有的取鎖名稱；**不要改名**（lib.rs 裡有二十幾處呼叫），只改它的可見性與文件註解。

## Review Focus

1. **模型正在載入時按開始**：`load_for` 會載入 GGUF + ASR 並跑暖身 decode，可能超過 5 秒 → 不得被誤判成「上一個工作階段還在收尾」。→ Task 2
2. **上一個工作階段真的還在收尾時按開始**：不得無限期等待 → 必須在 5 秒內得到明確錯誤。→ Task 2
3. **關窗時擷取執行緒不回來**：視窗必須在 2 秒內不再凍結（關閉請求返回），且不得強制砍掉正在解碼的行程。→ Task 3
4. **持鎖的執行緒 panic 之後**：之後的每一次取鎖都不得再 panic（否則一次 panic 就讓 app 必須重開）。→ Task 1
5. **關閉時工作階段仍在跑**：不得在此刻 drop 掉正在被原生程式使用的模型（那正是 ggml abort 的來源之一）。→ Task 3

---

## Task 1: 毒化容忍政策放寬（`held()` 變成 crate 共用）

**Files:**
- Modify: `src-tauri/src/lib.rs`（`held()` 改為 `pub(crate)`、更新文件註解）
- Modify: `src-tauri/src/local/backend_status.rs`（`:152`、`:153`、`:157`、`:163`、`:164`、`:168`）
- Modify: `src-tauri/src/local/asr.rs`（`:132`、`:158`、`:206`）
- Modify: `src-tauri/src/local/session.rs`（`:883`、`:885`、`:955`、`:974`、`:980`）
- Modify: `src-tauri/src/speakers/cloud.rs`（`:121`）
- Modify: `src-tauri/src/realtime.rs`（`:1294`、`:1312`）
- Modify: `src-tauri/src/player.rs`（`:51`、`:85`、`:95`、`:170`）

**Interfaces:**
- Consumes: 無
- Produces:
  - `pub(crate) fn held<T>(cell: &Mutex<T>) -> std::sync::MutexGuard<'_, T>`（在 `src-tauri/src/lib.rs`；其他模組用 `crate::held(&…)`）

**背景（實作者必須知道的事實）：**
- 目前 `held()` 的文件註解寫的是「teardown/replace 的狀態容忍毒化，讀取活狀態維持嚴格」。這次**政策改變**：連讀活狀態也容忍。
- 理由：Rust 的 mutex 一旦被 panic 毒化，裡面的資料仍然有效（沒有記憶體損毀）；`unwrap()` 會把「某個執行緒 panic 過」變成「這個 app 從此以後每個操作都 panic」。
- 現況會被毒化的鎖包含**行程全域 static**（`local/backend_status.rs` 的 `WHISPER_CAPTURE_LOCK` / `WHISPER_LINES` / `LLAMA_CAPTURE_LOCK` / `LLAMA_LINES`）——那四個被毒化之後，之後每一次載入模型都會 panic。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/lib.rs` 既有的 `#[cfg(test)] mod state_lock_tests`（約在 `:394-415`）裡加一個測試：

- `a_lock_left_by_a_panicking_thread_can_still_be_read`：在一個會 panic 的執行緒裡取得 `Mutex<i32>` 的鎖並 panic（用 `std::thread::spawn` + `catch_unwind` 或直接讓它 panic 並 join），之後在主執行緒用 `held(&cell)` 取鎖 → **不得 panic**，且讀到的值是 panic 前寫入的值。

（既有的 `a_lock_left_by_a_panicking_thread_can_still_be_replaced` 保持不動——它釘住的是既有行為。）

- [ ] **Step 2: 跑測試確認失敗或通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml state_lock_tests 2>&1 | tail -20
```
Expected: 新測試**可能直接通過**（`held()` 已經容忍毒化）。若通過 → 這個 task 的價值在 Task 1 的 Step 4（把其他模組的嚴格 `unwrap()` 換掉），Step 3 就直接做 Step 4。

- [ ] **Step 3: 把 `held()` 變成 crate 共用並更新註解**

在 `src-tauri/src/lib.rs`：

```rust
/// Takes a lock and tolerates a poisoned one.
///
/// A poisoned lock means some thread panicked while holding it; the data inside is still
/// valid, so reading it is better than turning one panic into "every later call panics".
/// Use this for every lock whose contents are plain data. Only reach for `lock().unwrap()`
/// in a test that is *creating* a poisoned lock.
pub(crate) fn held<T>(cell: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
```

- [ ] **Step 4: 把 production 的嚴格取鎖換成 `held()`**

逐檔換掉上列行號的 `.lock().unwrap()`：

- `local/backend_status.rs`：六處 → `crate::held(&WHISPER_CAPTURE_LOCK)`、`crate::held(&WHISPER_LINES)`、`crate::held(&LLAMA_CAPTURE_LOCK)`、`crate::held(&LLAMA_LINES)`。注意 `std::mem::take(&mut *crate::held(&WHISPER_LINES))` 的借用形狀要編譯得過（必要時先綁一個 `let mut lines = crate::held(&WHISPER_LINES);`）。
- `local/asr.rs`、`local/session.rs`、`speakers/cloud.rs`、`realtime.rs`、`player.rs`：同樣把 `x.lock().unwrap()` 換成 `crate::held(&x)`。
- **不要**動 `#[cfg(test)]` 裡的 `.lock().unwrap()`（測試需要嚴格語意來製造毒化）；`src/lib.rs:405` 的測試也保持不動。

- [ ] **Step 5: 跑測試確認通過**

```bash
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 測試全過、clippy 無警告。

- [ ] **Step 6: Commit**

```bash
git add src-tauri/src/lib.rs src-tauri/src/local/backend_status.rs src-tauri/src/local/asr.rs src-tauri/src/local/session.rs src-tauri/src/speakers/cloud.rs src-tauri/src/realtime.rs src-tauri/src/player.rs
git commit -m "fix(app): a poisoned lock no longer makes every later call panic"
```

---

## Task 2: 模型鎖的兩種等待 + `session_active` 旗標

**Files:**
- Modify: `src-tauri/src/lib.rs`（`AppState` 加欄位、加兩個取鎖 helper、加 `session_busy_error`、改 `load_local_models` 與 `start_stream`）

**Interfaces:**
- Consumes: Task 1 的 `crate::held`
- Produces:
  - `AppState.session_active: Arc<AtomicBool>`（新欄位；`AppState` 是 `#[derive(Default)]`，`Arc<AtomicBool>` 的 Default 就是 false）
  - `fn lock_models_wait<'a>(cell: &'a Mutex<local::LocalModelCache>) -> std::sync::MutexGuard<'a, local::LocalModelCache>`（無限期、毒化容忍；給合法載入模型用）
  - `fn lock_models<'a>(cell: &'a Mutex<local::LocalModelCache>, timeout: Duration) -> Result<std::sync::MutexGuard<'a, local::LocalModelCache>, String>`（有上限、毒化容忍；逾時回 `Err(SESSION_BUSY.to_string())`）
  - `const SESSION_BUSY: &str = "The previous translation session is still shutting down; please try again in a moment"`
  - `fn session_busy_error(state: &AppState) -> Option<String>`（`session_active` 為 true 時回 `Some(SESSION_BUSY.to_string())`）

**背景（實作者必須知道的事實）：**
- `lib.rs:604` 的 `models.lock().unwrap()` **整個工作階段都持有**（工作階段在 `spawn_blocking` 裡跑 `local::LocalSession::run`）。`halt()`（`:764-768`）只設停止旗標並 abort 遠端 task，**不等待**本機工作階段執行緒結束 → 鎖什麼時候釋放沒有保證。
- `lib.rs:462`（第二次開始時載入模型）會在同一個鎖上等待 → 使用者看到的是「按了開始，什麼都沒發生」。
- **同一把鎖也被合法地長時間持有**：`load_local_models`（`:316`）與 `start_stream` 自己的載入（`:462`）在 `load_for` 期間持有同一把鎖，而 `load_for`（`local/mod.rs:47-69`）會載入 GGUF + ASR 並跑暖身 decode → 4B Q4 模型很容易超過 5 秒。前端的 `preloadLocalModels`（`src/desktop/App.vue:193-207`）也會拿這把鎖 → 使用者可能在「正在載入模型」時按開始。**所以「鎖被持有」不能一律當成「工作階段還在收尾」。**
- `MutexGuard` 是 `!Send` → 鎖**不能**在 async 指令裡取得再搬進 `spawn_blocking`。權威的鎖必須在工作階段執行緒裡取得。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/lib.rs` 的 `#[cfg(test)] mod state_lock_tests` 裡加：

- `lock_models_times_out_instead_of_blocking_forever`：在一個背景執行緒裡用 `cell.lock()` 持住一把 `Mutex<local::LocalModelCache>`（`LocalModelCache` 需要 `Default`；若沒有就用 `LocalModelCache::new()`／既有建構方式，並在測試裡 `std::mem::forget` 掉那把 guard 之外的資源），主執行緒呼叫 `lock_models(&cell, Duration::from_millis(100))` → 得到 `Err`，且整段耗時 < 2 秒。
- `lock_models_takes_over_a_poisoned_lock`：先讓另一個執行緒在持鎖時 panic（毒化），再 `lock_models(&cell, Duration::from_millis(100))` → 得到 `Ok`（不得 panic）。
- `lock_models_wait_gets_the_lock_even_when_it_is_poisoned`：同上，但用 `lock_models_wait` → `Ok`。
- `a_second_start_is_refused_while_a_session_is_still_running`：`let state = AppState::default();` → `session_busy_error(&state)` 回 `None`；把 `state.session_active` 設成 true → 回 `Some(SESSION_BUSY.to_string())`。

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml lock_models 2>&1 | tail -20
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml session_is_still_running 2>&1 | tail -20
```
Expected: FAIL（`lock_models`、`session_busy_error`、`SESSION_BUSY` 尚未定義；`AppState` 也還沒有 `session_active` 欄位）。

- [ ] **Step 3: 實作欄位與 helper**

在 `src-tauri/src/lib.rs`：

1. `AppState` 加欄位（放在 `local_models` 旁邊）：
```rust
    /// Whether a local session thread is running. The models lock is held for the whole
    /// session, so a second start has to be able to tell "the previous session is still
    /// shutting down" from "a model is being loaded right now".
    session_active: Arc<AtomicBool>,
```
2. 加 helper（放在 `held()` 旁邊）：
```rust
const SESSION_BUSY: &str = "The previous translation session is still shutting down; please try again in a moment";

/// The models lock, waiting as long as it takes. A model load takes as long as it takes,
/// and it runs on a blocking thread, so waiting here does not freeze the window.
fn lock_models_wait<'a>(cell: &'a Mutex<local::LocalModelCache>) -> std::sync::MutexGuard<'a, local::LocalModelCache> {
    held(cell)
}

/// The models lock with a deadline. The only thing that holds it for a long time is a
/// session that is still shutting down, and that must not freeze the window.
fn lock_models<'a>(cell: &'a Mutex<local::LocalModelCache>, timeout: Duration) -> Result<std::sync::MutexGuard<'a, local::LocalModelCache>, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match cell.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline { return Err(SESSION_BUSY.to_string()); }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn session_busy_error(state: &AppState) -> Option<String> {
    if state.session_active.load(Ordering::SeqCst) { Some(SESSION_BUSY.to_string()) } else { None }
}
```

- [ ] **Step 4: 把三個取鎖點換掉**

- `lib.rs:316`（`load_local_models`）：`let mut cache = models.lock().unwrap();` → `let mut cache = lock_models_wait(models.as_ref());`
  - 另外在這個指令的最前面加一道快速拒絕（避免 preload 在工作階段跑著時整個卡住）：
```rust
    if let Some(message) = session_busy_error(&state) {
        return Err(message);
    }
```
  （`state` 是 `State<'_, AppState>`，要 `&state` 借成 `&AppState`。）
- `lib.rs:462`（`start_stream` 裡的模型載入）：`models.lock().unwrap().load_for(...)` → `lock_models_wait(models.as_ref()).load_for(...)`。
- `lib.rs:604`（工作階段執行緒裡）：改成
```rust
                let models_guard = match lock_models(models.as_ref(), Duration::from_secs(5)) {
                    Ok(guard) => guard,
                    Err(message) => {
                        realtime::note(&app, "error", message);
                        realtime::emit(&app, realtime::Event { kind: "status", text: "closed".into(), done: true, ..Default::default() });
                        finish_session(&app2, &stop2);
                        return;
                    }
                };
                state.session_active.store(true, Ordering::SeqCst);
                let result = { let mut models = models_guard; local::LocalSession::run(&app, &settings, &target_language_name, live_capture, dual, rx, &stop, models.models_mut()?) };
                state.session_active.store(false, Ordering::SeqCst);
```
  - 實作者要依實際程式碼調整 `realtime::Event` 的欄位（該 struct 的定義在 `src-tauri/src/realtime.rs`；既有 `:597-629` 已經有一個同樣的 `emit` 呼叫，直接沿用它的寫法）。
  - **`session_active` 必須在 guard 釋放後才設 false** → 確保不會有兩個工作階段同時以為自己是唯一的那個。
  - `models.models_mut()` 在 Plan 1 之後回傳 `Result<&mut LocalModels, String>` → 這裡的錯誤要用 `realtime::note(&app, "error", …)` 回報並結束工作階段（不要 panic）。

- [ ] **Step 5: 在 `start_stream` 開頭加快速拒絕**

`start_stream`（約 `:417-429`）在 `halt(&state)` **之後**、做任何事情之前加：
```rust
    if let Some(message) = session_busy_error(&state) {
        return Err(message);
    }
```
- 位置很重要：**必須在 `:462` 的模型載入之前**，否則還是會無限期等。
- `halt(&state)` 會停掉上一個工作階段 → 所以這個檢查要放在 `halt` 之後：上一個工作階段正在收尾時，旗標還是 true → 回錯誤。

- [ ] **Step 6: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml state_lock_tests 2>&1 | tail -20
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
```
Expected: 全部 passed。

- [ ] **Step 7: Commit**

```bash
git add src-tauri/src/lib.rs
git commit -m "fix(app): a second start says the session is still shutting down instead of hanging"
```

---

## Task 3: 有上限的 join，關窗不會被擷取執行緒卡住

**Files:**
- Modify: `src-tauri/src/lib.rs`（`join_capture`、`finish_shutdown`）

**Interfaces:**
- Consumes: Task 2 的 `session_active`、`SESSION_BUSY`
- Produces:
  - `const CAPTURE_JOIN_TIMEOUT: Duration = Duration::from_secs(2)`
  - `fn join_bounded(handle: std::thread::JoinHandle<()>) -> bool`（true = 已 join；false = 逾時，放手讓執行緒自己結束）
  - `fn join_capture(state: &AppState, stop: &Arc<AtomicBool>) -> bool`（改成有上限，回傳是否真的 join）
  - `fn should_clear_models(state: &AppState) -> bool`（`!state.session_active.load(Ordering::SeqCst)`）

**背景（實作者必須知道的事實）：**
- `lib.rs:706-714` 的 `join_capture` 直接 `handle.join()` → 擷取執行緒不回來就一直卡住。呼叫者是 `request_stop`（`:696-704`，由結束按鈕與 `stop_stream` 觸發）、`request_exit`（`:716-729`，**關窗**時在 UI 執行緒上跑）與 `finish_session`（`:731-745`）。
- `lib.rs:747-755` 的 `finish_shutdown` 也有一次無上限的 `handle.join()`，而且 `held(&state.local_models).clear()` 是**無上限**的——工作階段執行緒正持有同一把鎖，所以關窗路徑會被整個工作階段的長度卡住。
- 在原生 decode 中途 drop 掉模型，正是 ggml abort 的來源之一（macOS 已經為了這件事加了 `configure_metal_backend()`，Windows 沒有對應的保護）。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/lib.rs` 的 `#[cfg(test)] mod state_lock_tests` 裡加：

- `join_bounded_gives_up_instead_of_blocking`：spawn 一個睡 5 秒的執行緒 → `join_bounded(handle)` 回 `false`，且呼叫耗時 < 4 秒（上限是 2 秒）。
- `join_bounded_returns_true_when_the_thread_is_already_done`：spawn 一個立刻結束的執行緒 → 回 `true`。
- `the_models_are_not_cleared_while_a_session_is_still_running`：`let state = AppState::default();` → `should_clear_models(&state)` 為 true；把 `session_active` 設 true → 為 false。

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml join_bounded 2>&1 | tail -20
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml should_clear_models 2>&1 | tail -20
```
Expected: FAIL（函式尚未定義）。

- [ ] **Step 3: 實作 `join_bounded` 與 `should_clear_models`**

```rust
/// How long the window waits for a capture thread before letting it go. A device that
/// never comes back must not freeze the window, and killing the thread would kill the
/// decode it is in the middle of.
const CAPTURE_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Waits for a thread to finish, but not forever. Returns false when it was left running.
fn join_bounded(handle: std::thread::JoinHandle<()>) -> bool {
    let deadline = std::time::Instant::now() + CAPTURE_JOIN_TIMEOUT;
    while !handle.is_finished() {
        if std::time::Instant::now() >= deadline { return false; }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = handle.join();
    true
}

fn should_clear_models(state: &AppState) -> bool {
    !state.session_active.load(Ordering::SeqCst)
}
```

- [ ] **Step 4: 換掉兩個無上限的 join**

- `join_capture`（`:706-714`）改成：
```rust
fn join_capture(state: &AppState, stop: &Arc<AtomicBool>) -> bool {
    let capture = {
        let mut capture = held(&state.capture);
        if capture.as_ref().is_some_and(|(current, _)| Arc::ptr_eq(current, stop)) {
            capture.take()
        } else { None }
    };
    match capture {
        Some((_, handle)) => join_bounded(handle),
        None => true,
    }
}
```
（呼叫端 `request_stop` / `request_exit` / `finish_session` 可以忽略回傳值；它們的行為因此從「無限等」變成「最多等 2 秒」。）
- `finish_shutdown`（`:747-755`）改成：
```rust
fn finish_shutdown(app: &AppHandle, state: &AppState) {
    if let Some((stop, handle)) = held(&state.capture).take() {
        stop.store(true, Ordering::Relaxed);
        join_bounded(handle);
    }
    #[cfg(windows)]
    if should_clear_models(state) {
        held(&state.local_models).clear();
    }
    #[cfg(target_os = "macos")]
    {
        // macOS keeps the explicit teardown: ggml's Metal finalizer is guarded by
        // GGML_METAL_NO_RESIDENCY (see configure_metal_backend), and the pinned
        // test metal_process_exit_with_live_translation_model_does_not_abort covers
        // this exact path. Do not change macOS behaviour here.
        held(&state.local_models).clear();
    }
    app.exit(0);
}
```
- **macOS 的行為完全不變**（使用者決定，m00774 之後的 ruling）：`should_clear_models` 這個「工作階段還在跑就不 drop 模型」規則**只用在 Windows**；macOS 維持今天的「一定 `clear()` 再 `app.exit(0)`」。`should_clear_models` 這個函式本身是跨平台的（測試照寫），只是 macOS 不使用它。
- **不要**加「逾時就強制 `app.exit(0)`」：關閉請求回應即可，視窗由背景收尾完成後關閉（見 spec D5）。

- [ ] **Step 5: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml state_lock_tests 2>&1 | tail -20
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 6: Commit**

```bash
git add src-tauri/src/lib.rs
git commit -m "fix(app): closing the window waits at most two seconds for the capture thread"
```

---

## 完成條件

- `cargo test --lib` 全過、`cargo clippy --all-targets` 無警告、`npx vue-tsc --noEmit` 無錯（本計畫不動前端）。
- `AppState` 有 `session_active`；`start_stream` 在模型載入之前就會用它拒絕第二次開始，回 `SESSION_BUSY`。
- `load_local_models` / `start_stream` 的模型載入走 `lock_models_wait`（無限期），工作階段走 `lock_models(…, 5 s)`。
- 關窗路徑（`request_exit` → `join_capture` / `finish_shutdown`）最多等 2 秒。
- 工作階段還在跑時，`finish_shutdown` 不會 `clear()` 模型。
- production 程式碼裡不再有 `local_models.lock().unwrap()`、`sides.lock().unwrap()`、`cloud_labels.lock().unwrap()`、`queue.lock().unwrap()` 與 `backend_status.rs` 的四個 static `.lock().unwrap()`。
