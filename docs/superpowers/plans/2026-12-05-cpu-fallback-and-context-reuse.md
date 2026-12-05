# 翻譯後端的 CPU 退場與 context 重用 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** GPU 跑不動時（模型載入失敗、或第一次推論就死）自動改用 CPU 並讓使用者知道；同一個工作階段只建立一次 llama context，逐句沿用並清空 KV cache。

**Architecture:** `LocalTranslator::load` 現在只會在「模型載入失敗」時退到 CPU，**第一次推論（warm-up）失敗就整個載入失敗**。這個計畫把退場做成兩段：載入失敗 → 換 CPU 重試；載入成功但 warm-up 失敗 → 丟掉 GPU 模型、換 CPU 重試一次。退場的訊息沿著 `load` → `LocalModelCache::load_for` → `lib.rs` 一路往上，用既有的 `warn` note 送達前端（不動前端）。Context 重用則把 context 的所有權從「每次 `generate` 建一個」改成「翻譯工作階段建立一個、`translate` 收進來」。

**Tech Stack:** Rust、`llama-cpp-2` 0.1.160（`LlamaContext::clear_kv_cache` 存在於 `llama-cpp-2-0.1.160\src\context\kv_cache.rs:103`）。

**Spec:** `docs/superpowers/specs/2026-12-05-windows-silent-failure-hardening-design.md`（D7、D8）

## Global Constraints

- **不新增 crate**；不動前端（`realtime::note(&app, "warn", text)` 已有對應的 toast）。
- 提交前必須全過（CODING_STANDARDS.md）：
  ```bash
  npx vue-tsc --noEmit
  cd src-tauri && cargo clippy --all-targets          # 不得有警告
  cd src-tauri && cargo test --lib
  ```
- **倉庫不跑 `cargo fmt`**；行寬約 120。
- 註解用英文，說明「為什麼」。Rust 單元測試寫在模組自己的 `#[cfg(test)] mod tests`。
- 倉庫文字檔案一律 **LF**。
- 後端訊息一律英文。
- **本機尚未設定 `git user.name` / `git user.email`** → 執行前先向使用者要，或每個 commit 用 `git -c user.name="…" -c useremail="…" commit`。
- `local/translation.rs` 在 macOS 與 Windows 都會編譯；**不得**在這個計畫裡改任何 macOS 專屬行為（`configure_metal_backend()` 的 `GGML_METAL_NO_RESIDENCY` 順序守衛維持原樣）。
- 真實模型（`D:\Ai\asr_tts_models\translation\Qwen3.5-0.8B-Q4_K_M.gguf`）**不在版本庫裡** → 單元測試不得依賴它；模型相關行為只能手動驗證。
- `LlamaContext<'a>` 的 `'a` 綁在模型借用上；`translate` 要同時拿到 `&self` 與 `&mut LlamaContext<'a>`，所以 `LocalTranslator` 的可變狀態（`backend_status`）必須改成內部可變（`Cell`）。

## Review Focus

標【手動】者需要真模型（`D:\Ai\asr_tts_models\translation\Qwen3.5-0.8B-Q4_K_M.gguf`）或真 GPU，寫不成單元測試；其餘每一行都要在它所屬的 task 裡有對應測試。

1. **退場只在真的退場時發生**：GPU 正常時不得出現「已改用 CPU」；GPU 載入失敗、**或 GPU 載入成功但第一次推論失敗**，都要退到 CPU 並讓使用者知道。→ Task 1
2. **退場後 CPU 也失敗時要報錯**，不得靜默。→ Task 1
3. **context 重用不能讓上一句的內容滲到下一句**【手動】：每次 `generate` 前都要清空 KV cache。→ Task 2
4. **context 重用不能改變輸出品質**【手動】：同一段文字在重用前後要翻出同樣的結果。→ Task 2
5. **長提示詞不能因此失敗**：提示詞超過 context 容量時要退回「每次一個臨時 context」的舊行為。→ Task 2

---

## Task 1: GPU 失敗（含 warm-up 失敗）時退到 CPU 並回報

**Files:**
- Modify: `src-tauri/src/local/translation.rs`（`load`、`ready`、新增 `load_on_cpu`）
- Modify: `src-tauri/src/local/mod.rs`（`LocalModelCache`、`load_for`、`clear`）
- Modify: `src-tauri/src/lib.rs`（`load_local_models` 的 `:316` 附近、`start_stream` 的 `:461-465`）

**Interfaces:**
- Consumes: 無
- Produces:
  - `pub const CPU_FALLBACK_NOTICE: &str = "Translation model fell back to CPU.";`（`local/translation.rs`）
  - `pub struct LoadedTranslator { pub translator: LocalTranslator, pub cpu_fallback: Option<String> }`（`local/translation.rs`）
  - `pub fn load(path: &Path) -> Result<LoadedTranslator, String>`（**簽名改變**：原本回傳 `Result<Self, String>`）
  - `fn load_on_cpu(path: &Path, backend: &'static LlamaBackend) -> Result<LocalTranslator, String>`（private）
  - `pub fn load_for(&mut self, backend: AsrBackend, asr_path: &Path, translation_path: Option<&Path>) -> Result<Option<String>, String>`（**簽名改變**：原本回傳 `Result<(), String>`；回傳值是「這次載入發生的退場通知」）
  - `pub fn cpu_fallback(&self) -> Option<&str>`（`LocalModelCache`；記住最近一次載入的退場通知）

**背景（實作者必須知道的事實）：**
- `translation.rs:117-155` 的 `load`：GPU 用 `with_n_gpu_layers(1000)`；GPU 載入失敗才用 `cpu_model_params()`（`with_n_gpu_layers(0).with_devices(&[])`）重試一次（`:134-135`）；然後 `translator.ready()?`（`:153`）做 warm-up —— **warm-up 失敗就是整個載入失敗，沒有 CPU 退路**。
- `ready()`（`:90-115`）會建立一個 512 的 context、塞一句 "Ready?"、解碼、取一個 token；GPU 在這裡死掉（`ggml_cuda_error` → `GGML_ABORT`）時 Rust 只會看到一個 `Err`，或直接被 C 層 abort 帶走整個行程。
- `local/mod.rs:61` 的 `translation_path.map(LocalTranslator::load).transpose()?` 會受簽名改變影響；`:63-65` 的 `t.ready()?` 也會受 `ready` 改成 `&self` 影響（呼叫端不用改，只是不能拿到 `&mut`）。
- `lib.rs:316`（`load_local_models`）與 `lib.rs:462`（`start_stream` 裡的 `spawn_blocking`）是 `load_for` 的兩個呼叫點；`start_stream` 的那個 closure **沒有** capture `app`，所以 await 之後還拿得到 `app` 來發 note。
- `backend_report()`（`local/mod.rs:75-81`）會回報 backend 狀態；退場後狀態應該是 `Cpu`（`classify_llama` 在 0 layers 時回 `Cpu`）。

- [ ] **Step 1: 寫失敗測試**

在 `src-tauri/src/local/translation.rs` 的 `#[cfg(test)] mod tests` 裡加（純邏輯，不碰真模型）：

- `a_cpu_fallback_is_announced_once`：`assert_eq!(CPU_FALLBACK_NOTICE, "Translation model fell back to CPU.");`
- `the_cpu_is_used_when_the_gpu_load_failed`：`assert!(needs_cpu_fallback(true, false));`
- `the_cpu_is_used_when_the_gpu_loaded_but_the_first_decode_failed`：`assert!(needs_cpu_fallback(false, true));`
- `the_gpu_is_kept_when_nothing_failed`：`assert!(!needs_cpu_fallback(false, false));`

其中 `needs_cpu_fallback(gpu_load_failed: bool, gpu_warmup_failed: bool) -> bool` 是要新增的 private 純函式。

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml needs_cpu_fallback 2>&1 | tail -20
```
Expected: FAIL（函式與常數尚未定義）。

- [ ] **Step 3: 實作退場判斷與兩段式載入**

在 `translation.rs`：

```rust
pub const CPU_FALLBACK_NOTICE: &str = "Translation model fell back to CPU.";

/// Whether the loader has to try the CPU after the GPU attempt.
fn needs_cpu_fallback(gpu_load_failed: bool, gpu_warmup_failed: bool) -> bool {
    gpu_load_failed || gpu_warmup_failed
}

pub struct LoadedTranslator {
    pub translator: LocalTranslator,
    /// Set when the GPU backend was refused, so the caller can tell the user.
    pub cpu_fallback: Option<String>,
}
```

`load` 改寫成（決策不可自行改動）：
1. GPU 載入（`with_n_gpu_layers(1000)` + `capture_llama`）。
2. GPU 載入失敗 → **CPU 載入 + warm-up**；成功 → `LoadedTranslator { translator, cpu_fallback: Some(CPU_FALLBACK_NOTICE.to_string()) }`；失敗 → 回傳 `Err`（訊息沿用現有的 `Could not load translation GGUF {path}: {e}`）。
3. GPU 載入成功 → 建立 translator → `ready()`：
   - 成功 → `cpu_fallback: None`。
   - 失敗 → **丟掉 GPU 模型，改用 CPU 重新載入 + warm-up**；成功 → `cpu_fallback: Some(CPU_FALLBACK_NOTICE.to_string())`；失敗 → 回傳 `Err`，訊息要把兩次失敗都帶上（例：`"Translation model failed on the GPU ({gpu_error}) and on the CPU ({cpu_error})"`）。
   - **平台**：這一條（暖身失敗後的退場）**只用在 Windows**（`#[cfg(windows)]`）；macOS 維持今天的行為——暖身失敗就是 `Err`，不重試 CPU（使用者決定：macOS 行為完全不變）。下面第 2 條（載入失敗後的退場）是**既有行為**，兩個平台都保留。
4. `load_on_cpu(path, backend)` = 以 `cpu_model_params()` 載入 + 取 chat template + `ready()`；`candidate_backend` 固定 `BackendStatus::Cpu`。
5. **決策**：只有「真的退場」才帶 `cpu_fallback`。GPU 正常載入但 llama 報告 0 layers（`classify_llama` 回 `Cpu`）→ **不算退場**、不發通知（那是機器本來就沒有可用 GPU，不是失敗）。
6. `BackendStatus` 需要是 `Copy`（`backend_status` 欄位會改成 `Cell`，見 Task 2）；若目前沒有 `Copy` 就補上。

在 `local/mod.rs`：
- `LocalModelCache` 多一個欄位 `cpu_fallback: Option<String>`。
- `load_for` 改回傳 `Result<Option<String>, String>`：只有在**這次真的載入**（`paths` 變了）且發生退場時回傳 `Some(notice)`；路徑沒變（早先就載好了）→ 回傳 `Ok(None)`，但把通知記在 `self.cpu_fallback` 裡。
- `clear()` 要把 `self.cpu_fallback` 清成 `None`。

在 `lib.rs`：
- `load_local_models`（`:316` 附近）：`load_for` 的結果若是 `Some(notice)` → `realtime::note(&app, "warn", notice)`。
- `start_stream`（`:461-465`）：`spawn_blocking` 的閉包改成回傳 `Result<Option<String>, String>`；await 之後若為 `Some(notice)` → `realtime::note(&app, "warn", notice)`。**注意**：這裡是 `warn` 不是 `error`（前端 `error` 會把整個工作階段的狀態設成 `error`，但模型其實還能翻）。
- 兩處都要用 `CPU_FALLBACK_NOTICE` 的**同一個字串**（不要各自硬寫一份）。
- **macOS 專屬測試模組要跟著改簽章**（`src-tauri/src/local/mod.rs:133`，`#[cfg(all(test, target_os = "macos"))]`）：`let mut translator = LocalTranslator::load(&qwen).unwrap();` → `let mut translator = LocalTranslator::load(&qwen).unwrap().translator;`（`load` 現在回傳 `LoadedTranslator`）。這是**編譯修正**，macOS 的行為不變；不改的話 macOS 的 `cargo test` 會編譯失敗。

- [ ] **Step 4: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml local:: 2>&1 | tail -16
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 5: 手動驗證退場（需要真模型，選用）**

在這台機器上（`D:\Ai\asr_tts_models\translation\Qwen3.5-0.8B-Q4_K_M.gguf` 存在）把 `CUDA_VISIBLE_DEVICES` 設成空值再啟動 0.8.3 → 應該看到一次 `warn` 提示「Translation model fell back to CPU.」，而且翻譯仍然出來。**若不做這一步，要在使用者驗收清單裡註明「退場路徑未經真機驗證」。**

- [ ] **Step 6: Commit**

```bash
git add src-tauri/src/local/translation.rs src-tauri/src/local/mod.rs src-tauri/src/lib.rs
git commit -m "fix(local): a translation model that cannot use the GPU falls back to the CPU and says so"
```

---

## Task 2: 一個工作階段只建立一次 llama context

**Files:**
- Modify: `src-tauri/src/local/translation.rs`（`ready`、`translate`、`generate`、新增 `new_context`）
- Modify: `src-tauri/src/local/session.rs`（`translate_loop` 與 `:638-690` 的 scope 區塊）

**Interfaces:**
- Consumes: Task 1 的 `LoadedTranslator`
- Produces:
  - `pub const TRANSLATION_CONTEXT: u32 = 2048;`（`local/translation.rs`）
  - `pub fn new_context(&self) -> Result<LlamaContext<'_>, String>`（`local/translation.rs`；`n_ctx = TRANSLATION_CONTEXT`、`n_threads = translation_threads()`）
  - `pub fn translation_threads() -> u32`（`local/translation.rs`；`available_parallelism().map(|n| n.get().min(8)).unwrap_or(4)`）
  - `pub fn fits_in_session_context(tokens: usize) -> bool`（`local/translation.rs`；`tokens.saturating_add(256) <= TRANSLATION_CONTEXT as usize`）
  - `pub fn translate<'a>(&'a self, ctx: Option<&mut LlamaContext<'a>>, text: &str, target_language: &str, context: &str, target_is_chinese: bool, hints: &[(String, String)], possible: &[(String, String)]) -> Result<String, String>`（**`&mut self` → `&self`，多一個 `ctx` 參數**）
    - `Some(ctx)` → 重用這個工作階段的 context（每次 `generate` 前 `clear_kv_cache()`）；`None` → **每次呼叫自己建一個臨時 context**（`ctx_size = tokens.len() + 256`，與今天完全相同）→ macOS 走這條路徑，行為不變。
  - `pub fn ready(&self) -> Result<(), String>`（**`&mut self` → `&self`**）
  - `fn translate_loop(app: &AppHandle, settings: &Settings, target: &str, translator: &LocalTranslator, ctx: Option<&mut LlamaContext<'_>>, matcher: &GlossaryMatcher, jobs: std::sync::mpsc::Receiver<TranslationJob>) -> Result<(), String>`（**多一個 `ctx` 參數**）

**背景（實作者必須知道的事實）：**
- 現在每個 `generate`（`translation.rs:198-269`）都 `new_context`（`:229-232`），而且 `translate`（`:161-196`）最多會呼叫 `generate` 三次（一般、換成沒有提示詞的重試、context 外洩的重試）→ **一句話最多建立三個 context**。GPU 上每次都重新配置 KV cache，是記憶體碎片化的來源（Windows 端 2026-11-22 的 `RADAR_PRE_LEAK_64` 256 MB 指標）。
- `LlamaContext::clear_kv_cache(&mut self)` 存在（`llama-cpp-2-0.1.160\src\context\kv_cache.rs:103`）→ 重用之前必須清。
- `ctx` 的生命週期綁在模型的借用上 → `translate` 只能拿 `&self`（不可變），所以 `backend_status` 欄位要從 `BackendStatus` 改成 `Cell<BackendStatus>`，`backend_status()` 回傳 `self.backend_status.get()`。
- `local/session.rs:643` 現在是 `translator.as_mut().ok_or("Translation model not loaded")?` → 改成 `translator.as_ref().ok_or("Translation model not loaded")?`（context 需要模型的不可變借用）。
- `local/session.rs:644-646` 的 `scope.spawn(move || …)` 會把 translator 帶進翻譯執行緒；**context 也在那裡建立**（跟著同一個執行緒走）。
- `translate_loop`（`local/session.rs:1063-1105`）裡 `translator.translate(...)` 在 `:1079`，`translator.backend_status()` 在 `:1072` 與 `:1080`。
- 目前的 `ctx_size` 是 `tokens.len().saturating_add(256).max(512)`（`:226`）→ 改成固定 2048 後，提示詞變長時必須有退路。

- [ ] **Step 1: 寫失敗測試**

在 `local/translation.rs` 的 `#[cfg(test)] mod tests` 裡加：

- `the_session_context_is_big_enough_for_a_normal_sentence`：`assert!(fits_in_session_context(200)); assert!(!fits_in_session_context(2_000));`
- `the_translation_uses_at_most_eight_threads`：`assert!(translation_threads() >= 1 && translation_threads() <= 8);`

- [ ] **Step 2: 跑測試確認失敗**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml fits_in_session_context 2>&1 | tail -20
```
Expected: FAIL。

- [ ] **Step 3: 讓 translator 可以在 `&self` 下運作**

- `backend_status: BackendStatus` → `backend_status: std::cell::Cell<BackendStatus>`。
- `backend_status(&self) -> BackendStatus` → `self.backend_status.get()`。
- `ready(&mut self)` → `ready(&self)`；裡面的 `self.backend_status = self.candidate_backend;` → `self.backend_status.set(self.candidate_backend);`。
- `generate(&mut self, …)` → `generate(&self, ctx: Option<&mut LlamaContext<'_>>, …)`；裡面的 `self.backend_status = self.candidate_backend;` → `.set(...)`。
- `translate(&mut self, …)` → `translate(&self, ctx: Option<&mut LlamaContext<'_>>, …)`，並把 `ctx` 傳給三次 `self.generate(ctx, …)`。
- `LocalTranslator` 必須是 `Sync`（`&LocalTranslator` 要能送進 `scope.spawn`）→ 若編譯器抱怨缺 `Sync`，檢查有沒有 `Cell` 之外的不可同步欄位（`Cell<BackendStatus>` 本身是 `Sync`）。

- [ ] **Step 4: 建立可重用的 context**

```rust
pub const TRANSLATION_CONTEXT: u32 = 2048;

pub fn translation_threads() -> u32 {
    std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4)
}

pub fn fits_in_session_context(tokens: usize) -> bool {
    tokens.saturating_add(256) <= TRANSLATION_CONTEXT as usize
}

/// The context the translation worker keeps for the whole session. Creating one
/// context per sentence churns the GPU's KV cache; one per session does not.
pub fn new_context(&self) -> Result<LlamaContext<'_>, String> {
    let params = LlamaContextParams::default()
        .with_n_ctx(std::num::NonZeroU32::new(TRANSLATION_CONTEXT))
        .with_n_threads(translation_threads());
    self.model.new_context(self.backend, params).map_err(|e| format!("GGUF context: {e}"))
}
```
（`with_n_threads` 的實際簽名以 `llama-cpp-2-0.1.160\src\context\params\get_set.rs:172` 為準；若它吃的是 `NonZeroU32` 或 `u32`，照實際型別寫。）

- [ ] **Step 5: `generate` 改成沿用 context**

`generate` 的開頭要：
1. 若有傳入 `ctx` → `ctx.clear_kv_cache();` —— **每次 generate 都必須清**（`translate` 內部最多三次 generate，中間的重試不能看到上一次嘗試的 token）。
2. 建立 prompt、tokenize（既有程式碼）。
3. 選 context：
   - 傳入的是 `None`（macOS 路徑）→ **建立一個一次性的臨時 context**（大小 `tokens.len() + 256`，沿用舊行為）給這次呼叫用完即棄。
   - 傳入的是 `Some(ctx)` 且 `fits_in_session_context(tokens.len())` 為真 → 用傳進來的 `ctx`。
   - 傳入的是 `Some(ctx)` 但放不下 → **建立一個一次性的臨時 context**（大小 `tokens.len() + 256`）給這次呼叫用完即棄。
   - 實作上會需要一個 `owned_ctx` 區域變數 + if/else 讓兩邊都得到 `&mut LlamaContext<'a>`（兩個 context 都借用同一個模型，所以 `'a` 相同；生命週期只有外層那圈比較短）。
4. 之後的 `batch`、`decode`、`sample` 都用這個選好的 context（既有程式碼把 `ctx` 換成這個變數即可）。

- [ ] **Step 6: 讓工作階段只建立一次 context**

在 `local/session.rs`：
- `:643` 的 `translator.as_mut()` → `translator.as_ref()`。
- `:644-646` 的 closure 改成：
```rust
Some(scope.spawn(move || {
    // One context for the whole session: creating one per sentence churns the
    // GPU's KV cache and fragments memory. macOS keeps the old behaviour and
    // passes None, so every sentence still gets its own temporary context.
    #[cfg(windows)]
    let mut ctx = translator.new_context()?;
    #[cfg(not(windows))]
    let mut ctx: Option<&mut LlamaContext<'_>> = None;
    Self::translate_loop(app, settings, target_language_name, translator, ctx.as_deref_mut(), translation_matcher, translation_rx)
}))
```
- `translate_loop`（`:1063`）多一個 `ctx: Option<&mut LlamaContext<'_>>` 參數（放在 `translator` 後面），並把 `:1079` 的呼叫改成 `translator.translate(ctx, &job.text, …)`（每次用之前重新借一次：`ctx.as_deref_mut()`）。
- **macOS 專屬測試模組要跟著改簽章**（`src-tauri/src/local/mod.rs:134`）：`translator.translate("Hello, world.", …)` → `translator.translate(None, "Hello, world.", …)`（macOS 傳 `None` → 每句自己建臨時 context，行為與今天相同）。這是**編譯修正**；不改的話 macOS 的 `cargo test` 會編譯失敗。

- [ ] **Step 7: 跑測試確認通過**

```bash
cd src-tauri && cargo test --manifest-path src-tauri/Cargo.toml local:: 2>&1 | tail -16
cd src-tauri && cargo test --lib --manifest-path src-tauri/Cargo.toml 2>&1 | tail -10
cd src-tauri && cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml 2>&1 | tail -8
```
Expected: 全部 passed、clippy 無警告。

- [ ] **Step 8: 手動驗證（需要真模型）**

用 0.8.3 的 CUDA build 跑一段 5 分鐘的翻譯：
- 輸出品質與 0.8.1 相同（同一段中文/英文測試稿比對）。
- `nvidia-smi -l 1` 觀察 VRAM：**不應**每句跳動（重用前會看到週期性的配置/釋放）。
- 翻譯 30 分鐘後看工作階段的記憶體（`typeperf "\Process(realingo)\Private Bytes" -i 5`）→ 應為平緩上升而非階梯式暴衝。

- [ ] **Step 9: Commit**

```bash
git add src-tauri/src/local/translation.rs src-tauri/src/local/session.rs
git commit -m "perf(local): one llama context per session instead of one per sentence"
```

---

## 完成條件

- `cargo test --lib` 全過、`cargo clippy --all-targets` 無警告、`npx vue-tsc --noEmit` 無錯（本計畫不動前端）。
- GPU 載入失敗**或** GPU warm-up 失敗 → 自動改用 CPU + 一次 `warn` 提示「Translation model fell back to CPU.」；CPU 也失敗 → 回傳錯誤。
- GPU 正常 → 不出現退場提示。
- 一個工作階段只建立一個 `LlamaContext`；每次 `generate` 前 `clear_kv_cache()`。
- 提示詞超過 2048 tokens 時退回「一次一個臨時 context」，不失敗。
- 手動驗收（Windows 實機）：翻譯品質不變；30 分鐘工作階段的記憶體曲線平緩；GPU 不可用時有提示且仍能翻譯。
