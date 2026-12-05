# 原生日誌與診斷地基 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 讓原生崩潰（ggml 的 CUDA `GGML_ABORT`、ONNX Runtime 的 C++ throw）在 app 資料目錄留下可讀的 `native.log`，並拔掉兩個會直接殺掉行程的地雷（token 索引下溢、會 panic 的 `expect`）。

**Architecture:** 新增 `src-tauri/src/diagnostics.rs`，與既有 `paniclog.rs` 並列但分工不同：`panic.log` 繼續收 Rust panic（不動它），`native.log` 收「原生崩潰前最後走到哪一步」的麵包屑，並在 Windows GUI 行程（沒有 console）把 fd 1/2 轉向到**另一個檔案** `native-stderr.log`，讓 ggml / ONNX Runtime 自己寫的 stderr 也有去處（分檔的理由見 Task 2 與 spec D9：同檔時原生輸出會把檔案擠過 512 KB，下一條麵包屑就整檔截斷，把證據洗掉）。麵包屑核心是一個可單元測試的 `Log` struct（不依賴全域狀態），全域只有一個 `OnceLock` 指向已安裝的 `Log`。

**Tech Stack:** Rust（std、既有 `windows` 0.61 crate 加 feature）、Tauri 2。

**Spec:** `docs/superpowers/specs/2026-12-05-windows-silent-failure-hardening-design.md`（先讀它，再讀本計畫；本計畫只做 D9、D10）

## Global Constraints

- **不新增 crate**：`windows` 0.61 已在 `src-tauri/Cargo.toml`，只加 feature；其餘用標準庫（CODING_STANDARDS.md「能用標準庫或已有依賴解決的不加新依賴」）。
- 提交前必須全過（CODING_STANDARDS.md）：
  ```bash
  npx vue-tsc --noEmit
  cd src-tauri && cargo clippy --all-targets      # 不得有警告
  cd src-tauri && cargo test --lib
  ```
- **倉庫不跑 `cargo fmt`**；新程式碼跟著所在檔案的排版（行寬約 120）。
- 程式註解用英文，說明「為什麼」，不複述程式在做什麼。
- Rust 單元測試寫在被測模組自己的 `#[cfg(test)] mod tests` 裡；測試名是一句描述行為的英文句子。
- 臨時檔用 `std::env::temp_dir().join(format!("realingo-…-{}", std::process::id()))`（本專案沒有 `tempfile` dev-dependency）。
- 倉庫文字檔案一律 **LF** 行尾。
- `native.log` 的規則與 `panic.log` 一致：append-only、上限 512 KB、逾時先寫一行 `8< --- earlier lines dropped: the log was longer than 512 KB` 再繼續 append。**（code review 後修正）** 512 KB 的截斷只適用於麵包屑檔；原生 stderr 導向 `native-stderr.log`，不參與截斷。
- 後端給使用者的訊息一律**英文**（repo 既有慣例，例如 `"audio device did not start within 10s"`）；`panic.log` / `native.log` 的內容也一律英文。
- **Windows 上只有在這個行程沒有 console 時才轉向 fd**（`GetConsoleMode(GetStdHandle(STD_ERROR_HANDLE))` 失敗才算沒有）；有 console 時不得轉向，使用者從命令列啟動仍要看得到輸出。
- 測試命令一律 `cargo test --manifest-path src-tauri/Cargo.toml <filter>`（Windows 不需要 `SDKROOT`；macOS 需要 `SDKROOT=$(xcrun --show-sdk-path)`）。
- **本機尚未設定 `git user.name` / `git user.email`**（`git commit` 會報 `unable to auto-detect email address`）→ 執行前先向使用者要一個 name/email（只設在這個 repo：`git config user.name "…"`，`git config user.email "…"`），或每一個 commit 用 `git -c user.name="…" -c user.email="…" commit`。

## Review Focus

這些是 spec imply、但單一 task 的測試不一定碰得到的輸入。每一行都要在它所屬的 task 裡有對應測試：

1. **GUI 行程沒有 console**：原生函式庫寫的 stderr 必須有去處，而且不能讓 app 起不來。→ Task 2
2. **有 console 時不得轉向**：使用者從命令列啟動時，輸出還是要看得到。→ Task 2
3. **app data 目錄寫不進去**（唯讀、磁碟滿）：`install` 不得讓 app 起不來。→ Task 1
4. **`native.log` 無限成長**：每次 panic／每次原生訊息都 append，沒有上限就會變成磁碟問題。→ Task 1
5. **token 數為 0 的批次**：`batch.n_tokens() - 1` 會在 release 模式（`opt-level="s"`、無 debug 斷言）下溢成 `usize::MAX`，送進 `llama_sampler_sample` 就是越界讀。→ Task 3

---

## Task 1: `diagnostics` 模組與可單元測試的麵包屑核心

**Files:**
- Create: `src-tauri/src/diagnostics.rs`
- Modify: `src-tauri/src/lib.rs`（加 `mod diagnostics;`，本 task 不呼叫 `install`）

**Interfaces:**
- Consumes: 無（不依賴其他 task）
- Produces:
  - `pub const FILE: &str = "native.log";`
  - `pub struct Log { dir: PathBuf }`
  - `impl Log`:
    - `pub fn new(dir: PathBuf) -> Self`
    - `pub fn path(&self) -> PathBuf`（`<dir>/native.log`）
    - `pub fn note(&self, message: &str)` — append 一行 `<unix_millis> <message>`；**寫入失敗必須被吞掉**（不得 panic，也不得回傳錯誤給呼叫端）
  - `fn line(message: &str) -> String`（private；格式 `<unix_millis> <message>`，單一毫秒時間戳，與 `paniclog::report` 的風格一致）
  - `fn append(dir: &Path, line: &str) -> std::io::Result<()>`（private；append-only，逾 512 KB 時先寫 `8< --- earlier lines dropped: the log was longer than 512 KB` 再重開 append）

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/diagnostics.rs` 的 `#[cfg(test)] mod tests` 裡（照 `paniclog.rs` 的測試風格寫）：

- `a_note_names_the_moment_and_the_message`：對 `line("llm.decode.start n_ctx=2048")` 斷言它以 13 位數字的毫秒時間戳開頭（`line.split(' ').next().unwrap().parse::<u64>().unwrap() > 1_600_000_000_000`）、含 `llm.decode.start n_ctx=2048`、只有一個 `\n`、而且整行不換行。
- `notes_are_kept_in_order_and_a_missing_directory_is_made`：在 temp dir 下 `Log::new(dir).note("first")`、`note("second")` → 讀回檔案，兩行依序是 `first`、`second`（順序以 `ends_with` 斷言），且 temp dir 事先不存在（`Log::note` 會自己 `create_dir_all`）。
- `an_over_long_log_is_started_again_with_a_note`：先寫入 512 KB + 10 bytes 的檔案，再 `note("fresh")` → 檔案第一行是 `8< --- earlier lines dropped: the log was longer than 512 KB`、最後一行是 `fresh`、總長 < 1024 bytes。
- `a_note_into_a_directory_that_cannot_be_written_does_not_panic`：把 `Log` 的 dir 指到一個「是檔案不是目錄」的路徑（例如 temp dir 底下一個已存在的檔名）→ `note("x")` 不 panic（`Log::note` 回傳 `()`）。

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -20
```
Expected: 編譯錯誤 `could not find diagnostics in src` / `file not found for module diagnostics`（模組尚未建立）。

- [ ] **Step 3: 實作 `Log`、`line`、`append`**

`line(message)`：`SystemTime::now().duration_since(UNIX_EPOCH)` 取毫秒（失敗時用 0），格式 `format!("{at} {message}")`。
`append(dir, line)`：照 `paniclog.rs:68-80` 寫（`OpenOptions::new().create(true).append(true)`；若既有檔案 > 512 KB，先 `std::fs::write` 覆寫成那行 `8< --- ...` 再重新 append）。注意 **append 的每個 note 必須是一次 `write_all`**（先把整行組成 `String` 再寫），否則與原生函式庫的寫入會互相穿插成半行。
`Log::note`：組好行後呼叫 `append`，**忽略 `Err`**（寫不進去不是使用者該處理的事）。
`Log::path`：`self.dir.join(FILE)`。

- [ ] **Step 4: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -12
```
Expected: 4 passed。

- [ ] **Step 5: 註冊模組並釘住接線**

在 `src-tauri/src/lib.rs` 的模組清單（第 1-22 行附近，`mod paniclog;` 旁邊）加 `mod diagnostics;`。
在同一檔的 `#[cfg(test)] mod` 裡（或 `diagnostics.rs` 自己的 tests 裡，照 `paniclog.rs:136-140` 的寫法）加一個接線釘住測試：

- `the_app_installs_the_native_log_when_it_knows_its_data_directory`：`let app = include_str!("lib.rs"); assert!(app.contains("mod diagnostics;")); assert!(app.contains("diagnostics::install("));`

- [ ] **Step 6: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -12
```
Expected: 5 passed（此時 `diagnostics::install(` 還沒被呼叫，這一步只釘住「模組有被編譯進來」與「lib.rs 裡出現 install 呼叫字串」；Task 2 會真的呼叫它）。

- [ ] **Step 7: Commit**

```bash
git add src-tauri/src/diagnostics.rs src-tauri/src/lib.rs
git commit -m "feat(diagnostics): a native log for crashes that never reach the panic hook"
```

---

## Task 2: Windows GUI 行程的 stderr/stdout 轉向

**Files:**
- Modify: `src-tauri/Cargo.toml`（`windows` 0.61 加 feature）
- Modify: `src-tauri/src/diagnostics.rs`（`install`、`redirect_standard_streams`）
- Modify: `src-tauri/src/lib.rs`（在 setup 裡、旁邊 `paniclog::install` 的地方呼叫 `diagnostics::install`）

**Interfaces:**
- Consumes: Task 1 的 `Log`、`FILE`、`line`、`append`
- Produces:
  - `pub fn install(dir: PathBuf)` — 建立全域 `Log`（`OnceLock<Log>`）、呼叫 `redirect_standard_streams(&dir)`；**兩個步驟任何一個失敗都不得 panic**（`dir` 建不起來、檔案開不起來都不能讓 app 起不來）
  - `pub fn note(message: &str)` — 全域麵包屑；尚未 `install` 時**什麼都不做**（不 panic、不寫檔）
  - `#[cfg(windows)] fn redirect_standard_streams(dir: &Path) -> std::io::Result<Option<PathBuf>>`（private；`Ok(Some(path))` = 已導向到 `path`，`Ok(None)` = 有 console、保持原樣）
  - `#[cfg(not(windows))] fn redirect_standard_streams(_dir: &Path) -> std::io::Result<Option<PathBuf>>`（private；回 `Ok(None)`，macOS 的 GUI 行程本來就把 stderr 寫到系統 log）
  - `pub const NATIVE_FILE: &str = "native-stderr.log";` 與 `fn stderr_path(dir: &Path) -> PathBuf`（**code review 後加的修正**：原生 stderr 與麵包屑分檔，否則原生輸出會把共用檔案擠過 512 KB，下一條麵包屑整檔截斷就洗掉證據）

**背景（實作者必須知道的事實）：**
- Windows 的 GUI 行程（`.exe` 沒有 console）本來就沒有 fd 1/2 → ggml 的 `GGML_ABORT` 訊息（`ggml/src/ggml.c:253-273` 的 `fprintf(stderr, …)`）會直接消失。
- 有 console 時（例如使用者從命令列啟動，或測試用 `cargo run`）**不得**轉向，否則使用者的終端機會安靜。
- 判斷方式：`GetConsoleMode(GetStdHandle(STD_ERROR_HANDLE), &mut mode)` 成功 = 有 console。

- [ ] **Step 1: 加上 `windows` crate 的 feature**

在 `src-tauri/Cargo.toml` 的 `windows = "0.61"` 改成（feature 清單照 repo 既有寫法）：

```toml
windows = { version = "0.61", features = [
  "Win32_Media_Audio",
  "Win32_System_Console",
  "Win32_Storage_FileSystem",
  "Win32_System_Threading",
  "Win32_System_Variant",
  "Win32_System_Com",
  "Win32_Foundation",
] }
```

（以檔案裡**現有的 feature 清單**為基準，只**加上** `Win32_System_Console` 與 `Win32_Storage_FileSystem`；不要刪掉任何既有的。）

- [ ] **Step 2: 編譯確認 feature 名称正確**

```bash
cd src-tauri && cargo build --manifest-path src-tauri/Cargo.toml 2>&1 | tail -20
```
Expected: 編譯成功（feature 拼錯時 cargo 會報 `feature 'X' does not exist`）。第一次編譯會重編 `windows` 與其依賴，几分鐘。

- [ ] **Step 3: 寫失敗測試**

在 `diagnostics.rs` 的 tests 裡加：

- `a_note_before_the_log_is_installed_goes_nowhere`：直接呼叫 `diagnostics::note("before")` → 不 panic、也不會在 temp dir 產生檔案（斷言全域 `note` 在未安裝時是 no-op；用 `installed()` 判斷）。

- [ ] **Step 4: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -12
```
Expected: FAIL（`installed()` / `note()` 尚未定義）。

- [ ] **Step 5: 實作 `install`、全域 `note`、Windows 轉向**

- `static LOG: OnceLock<Log> = OnceLock::new();`
- `pub fn install(dir: PathBuf) { ... }` → 先 `let redirect = redirect_standard_streams(&dir);`，再 `LOG.set(Log::new(dir))`，然後寫兩條麵包屑：安裝位置 + 導向結果（`native stdout and stderr: <path>` / `… stay on the console` / `… were not redirected: {error}`）。
  - 順序：**先**轉向 fd，**再**設全域 → 轉向之後 `note` 的輸出也有地方落（但兩者的檔案不同）。
  - `LOG.set` 回傳 `Err` 代表已經安裝過 → 忽略（重複 install 不是錯誤）。
- `pub fn note(message: &str) { if let Some(log) = LOG.get() { log.note(message); } }`
- `pub fn installed() -> bool { LOG.get().is_some() }`
- `#[cfg(windows)] fn redirect_standard_streams(dir: &Path) -> std::io::Result<Option<PathBuf>>`：
  1. `let mut mode = 0u32; unsafe { GetConsoleMode(GetStdHandle(STD_ERROR_HANDLE), &mut mode) }.ok()?;` → **成功就代表有 console → 直接回 `Ok(None)`，不做任何事**。
  2. `let path = stderr_path(dir);`（= `<dir>\native-stderr.log`）建立目錄（`create_dir_all`）。
  3. `CreateFileW(path, FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, None)`。
  4. 轉成 C runtime 的 fd：`extern "C" { fn _open_osfhandle(osfhandle: isize, flags: i32) -> i32; fn _dup2(fd1: i32, fd2: i32) -> i32; }`（宣告時用 `#[link(name = "ucrt")]`），呼叫 `_open_osfhandle(handle.0 as isize, 0x0008 | 0x8000)`（`_O_APPEND | _O_BINARY`）。
  5. `_dup2(fd, 2)` 與 `_dup2(fd, 1)`（stderr 與 stdout 都指向同一個 append handle）。
  6. **不要**關掉那個 fd（`_dup2` 之後 fd 1/2 已經持有同一個 handle；關掉會讓 1/2 失效）。
  - 任何一步失敗 → 回 `Err`，`install` 忽略它（app 照常啟動，只是沒有 native.log 的 stderr 轉向）。

- [ ] **Step 6: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -12
```
Expected: 6 passed。

- [ ] **Step 7: 在 setup 裡安裝**

在 `src-tauri/src/lib.rs` 的 setup 裡、旁邊既有的這一行：

```rust
if let Ok(dir) = app.path().app_data_dir() { paniclog::install(dir); }
```

改成（兩者共用同一個目錄，`dir` 要 clone 給 `diagnostics::install`）：

```rust
if let Ok(dir) = app.path().app_data_dir() {
    diagnostics::install(dir.clone());
    paniclog::install(dir);
}
```

- [ ] **Step 8: 釘住接線並跑測試**

在 `diagnostics.rs` 的 tests 裡把 Step 1 Task 1 寫的那個接線測試改成同時斷言 `app.contains("diagnostics::install(dir.clone())")`（或等價字串，實作者自選一個穩定的寫法）。

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml diagnostics:: 2>&1 | tail -12
```
Expected: 全部 passed。

- [ ] **Step 9: 人工驗證（GUI 行程真的有 native.log）**

```bash
cd src-tauri && cargo build --release --manifest-path src-tauri/Cargo.toml
```
然後用 `--features cuda` 的 release 產物啟動一次（會產生 `target/release/realingo.exe`），關掉後檢查 `%APPDATA%\com.nosugark.realingo\native.log`：
- 有 console 時（從命令列啟動）：檔案**不存在**或只有一行麵包屑（不得有 ggml 的輸出被吞掉）。
- 無 console 時（從檔案總管或開始選單啟動）：檔案存在，且內容有 ggml 的啟動訊息（`ggml_cuda_init: found 1 CUDA devices …`）。

若第二種情況沒有檔案 → `_dup2` 沒有生效（多半是 `_open_osfhandle` 的 flags 或 handle 型別寫錯）。

- [ ] **Step 10: Commit**

```bash
git add src-tauri/Cargo.toml src-tauri/src/diagnostics.rs src-tauri/src/lib.rs
git commit -m "feat(diagnostics): send the native libraries' stderr to native.log on Windows"
```

---

## Task 3: 拔掉 token 索引下溢與會 panic 的 `models_mut`

**Files:**
- Modify: `src-tauri/src/local/translation.rs`（`:109`、`:252` 兩處 `batch.n_tokens() - 1`；新增 private helper）
- Modify: `src-tauri/src/local/mod.rs`（`models_mut` 改回 `Result`；`:117`、`:122` 兩處測試呼叫）
- Modify: `src-tauri/src/lib.rs`（`:613` `models.models_mut()` 的呼叫端）

**Interfaces:**
- Consumes: 無
- Produces:
  - `fn last_token_index(token_count: i32) -> i32`（`local/translation.rs` private；`(token_count - 1).max(0)`）——兩處取樣都用它
  - `LocalModelCache::models_mut(&mut self) -> Result<&mut LocalModels, String>`（錯誤訊息 `"models are not loaded"`）

**背景（實作者必須知道的事實）：**
- `local/translation.rs:109`（`ready()` 的暖身）與 `:252`（`generate()` 的取樣迴圈）都用 `batch.n_tokens() - 1` 當上一個 token 的索引。`batch.n_tokens()` 在批次是空時是 0 → `0 - 1` 在 release 模式（`Cargo.toml` 的 release profile 是 `opt-level = "s"`，沒有 debug 斷言）會下溢，送進 `llama_sampler_sample` 就是越界讀原生記憶體。
- `local/mod.rs` 的 `models_mut()` 目前是 `expect("models loaded before local session")`。`expect` 會 panic；而 `panic.log` 只會記錄 panic，若這個 panic 發生在持有其他鎖的執行緒上，就會毒化那些鎖（後續每一個 `unwrap()` 都會 panic）。

- [ ] **Step 1: 寫失敗測試**

在 `local/translation.rs` 的 `#[cfg(test)] mod tests`（若尚未有就新增）裡：

- `the_last_token_index_of_an_empty_batch_is_zero`：`assert_eq!(last_token_index(0), 0);`
- `the_last_token_index_of_a_real_batch_is_one_less`：`assert_eq!(last_token_index(1), 0); assert_eq!(last_token_index(33), 32);`

在 `local/mod.rs` 的 tests 裡：

- `asking_for_the_models_before_they_are_loaded_is_an_error_not_a_panic`：`let mut cache = LocalModelCache::default(); assert_eq!(cache.models_mut().err(), Some("models are not loaded".to_string()));`（`LocalModelCache` 若沒有 `Default`，就用 `LocalModelCache::new()`／既有建構方式）

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml last_token_index 2>&1 | tail -12
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml models_are_not_loaded 2>&1 | tail -12
```
Expected: 兩段都 FAIL（函式不存在／`models_mut` 還回 `&mut LocalModels` 而非 `Result`）。

- [ ] **Step 3: 實作 `last_token_index` 並換掉兩處**

```rust
/// The index of the last token in a batch. An empty batch has no last token, and
/// `0 - 1` would wrap to `usize::MAX` in release and read out of bounds.
fn last_token_index(token_count: i32) -> i32 { (token_count - 1).max(0) }
```
`:109` → `.sample(&ctx, last_token_index(batch.n_tokens()));`
`:252` → `let token = sampler.sample(&ctx, last_token_index(batch.n_tokens()));`

- [ ] **Step 4: 實作 `models_mut` 回傳 `Result`**

`local/mod.rs`：
```rust
pub fn models_mut(&mut self) -> Result<&mut LocalModels, String> {
    self.models.as_mut().ok_or_else(|| "models are not loaded".to_string())
}
```
更新 `local/mod.rs:117`、`:122` 兩處測試：`cache.models_mut().unwrap().translator.is_none()` / `.is_some()`。
更新 `src-tauri/src/lib.rs:613` 的呼叫端：`models.models_mut()?`（該 closure 的回傳型別是 `Result<…>`，確認 `?` 可用；若不行則改成 `match` 並回 `Err(e.to_string())`）。

- [ ] **Step 5: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml local:: 2>&1 | tail -14
```
Expected: 全部 passed。

- [ ] **Step 6: 跑整個 Rust 測試與 clippy**

```bash
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 測試全過、clippy 無警告。

- [ ] **Step 7: Commit**

```bash
git add src-tauri/src/local/translation.rs src-tauri/src/local/mod.rs src-tauri/src/lib.rs
git commit -m "fix(local): no token index underflow and no panic when the models are missing"
```

---

## 完成條件

- `cargo test --lib` 全過、`cargo clippy --all-targets` 無警告、`npx vue-tsc --noEmit` 無錯（本計畫不動前端，應仍然通過）。
- `src-tauri/src/diagnostics.rs` 存在且有 `Log`、`install`、`note`、`installed`。
- `src-tauri/src/lib.rs` 的 setup 同時安裝 `diagnostics::install` 與 `paniclog::install`。
- `%APPDATA%\com.nosugark.realingo\native.log` 在 GUI 行程啟動後會出現，且內容包含原生函式庫自己的 stderr。
- `local/translation.rs` 沒有任何 `n_tokens() - 1`；`local/mod.rs` 沒有任何 `expect("models loaded before local session")`。
