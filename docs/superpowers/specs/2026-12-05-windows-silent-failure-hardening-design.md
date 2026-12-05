# Windows 無痕跡失效點的修補（擷取失聯、模型鎖卡死、原生崩潰沒紀錄）

日期：2026-12-05
狀態：設計，尚未實作

## 意圖與原因

使用者回報「Windows 會當機，macOS 正常」（m00060）。調查後（見 `docs/superpowers/specs/` 之前的紀錄與本檔「現況」）確認這是**兩個不同的問題**：

1. **整台機器硬死機**（畫面凍結、要長按電源）：8 次 Kernel-Power 41，其中 3 次 ReaLingo 根本沒在跑，沒有 bugcheck、沒有 dump。屬於硬體／韌體／驅動層級（Intel DTT UMDF 失敗、2023 年的 Iris Xe 驅動、混插 RAM、BIOS F.14）。**這不是 app 的 bug，本設計不處理**；系統面另有 `scripts/freeze-evidence.ps1` 的取证流程。
2. **App 側的「無痕跡失效」**：Windows 上有幾條路徑會讓功能悄悄死掉——擷取執行緒中途死掉沒有任何錯誤、第二次按「開始」會無限期卡住、原生函式庫（CUDA / ONNX Runtime）崩潰時整個行程被 `abort()` 掉卻連一行紀錄都沒留下。macOS 正常，因為那些路徑多半是 Windows 專屬（WASAPI）或在 macOS 有對應的保護（`configure_metal_backend()`）。

使用者決定（m00504、m00562）：**先修 app 側的無痕跡失效點**，做法是「B. 無痕跡全修 + 自動重連」。

## 目標

- 任何一次擷取失敗（WASAPI 裝置失效、麥克風被拔、COM 錯誤）都要**讓使用者看見**，不是只有沒有輸出。
- 被擷取的輸出裝置消失時**自動改抓現在的預設輸出裝置**並繼續工作，而不是整個工作階段啞掉。
- 第二次按「開始」時要得到**明確錯誤**（或乾淨地排隊），不能無限期等待、畫面像當機。
- 任何一次 Rust panic 或原生崩潰都要在 app 資料目錄留下**可讀的檔案紀錄**（Rust panic 已有 `panic.log`；原生崩潰要新增）。
- 翻譯模型在 GPU 初始化失敗時**自動退回 CPU** 並告訴使用者，而不是無聲退出。

## 非目標

- 不修硬體死機（見意圖第 1 點）。
- 不改 macOS 行為（`configure_metal_backend()` 與既有的 macOS 測試保持不動）。
- 不做 UI 診斷面板、不重構模型快取的擁有權模型、不加 session watchdog（這些是做法 C 的範圍）。
- 不改 ASR 引擎、翻譯提示詞、混音演算法、錄音格式。
- 不追查 2026-11-22 的 `RADAR_PRE_LEAK_64`（Windows 回報的 256 MB 記憶體成長）——那是獨立議題，本次只在「重用 context」時順帶減少 GPU 記憶體 churn。
- 不處理「使用者主動切換預設輸出、但舊裝置還活著」的情況（見 D2 的已知限制）。

## 反目標（做錯這些就算失敗）

- 為了修失效點，讓正常工作的階段**變慢或譯錯**（特別是 context 重用若沒清 KV cache 會串味）。
- 讓錯誤訊息出現在**每一個正常狀況**（例如沒有聲音時就報錯），把使用者洗版。
- 重連邏輯造成**無限重試迴圈**或大量 COM 資源洩漏。
- 為了追蹤而讓 app 啟動時**輸出被吞掉**（使用者從命令列啟動時仍要看得見輸出）。
- 讓「系統音訊中斷」變成「整個工作階段被砍掉」，害使用者丢掉已經翻好的內容。

## 現況（要建立在這些事實之上）

### 擷取這條路

- `src-tauri/src/audio/wasapi.rs` 是 Windows 專屬（`#[cfg(windows)]`），只有 `exclude_self && is_default_output(id)` 時才會走（`audio/mod.rs:223-227`）；macOS 不會編譯到它。
- **常見情況**（只擷取系統聲音、沒開朗讀，或選的不是預設輸出）走的是 **cpal loopback**，不是 WASAPI 那條。
- `wasapi.rs:105-110`：`ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, …)` 的 `params` 是**堆疊上的**值（`:79-87`），PROPVARIANT 的 `pBlobData` 指向它（`:88-103`）；5 秒逾時（`:108-110`）後 `params` 可能已經離開作用域 → use-after-free。檔案裡的註解已經記錄過一次同類的 heap corruption（PROPVARIANT 被 `PropVariantClear` 釋放）。
- `wasapi.rs:129-136`：手刻 `WAVEFORMATEX`（PCM16 / 48 kHz / 2ch）+ `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`。這是微軟 process-loopback 範例的做法（process loopback 的 `GetMixFormat` 會回 E_NOTIMPL，必須自己指定格式），**維持不變**。
- `wasapi.rs:143-164`：擷取迴圈有檢查 `stop`（`:144`），所以停止旗標能讓執行緒在 ~100 ms 內退出；但迴圈裡**任何 `?`**（例如 `AUDCLNT_E_DEVICE_INVALIDATED` = 0x88890004）都會直接結束擷取執行緒，**沒有重連、沒有錯誤回報**。
- 擷取執行緒結束後，錯誤被送進 `ready_tx`（`wasapi.rs:110` 建立的 channel）——但那個 channel 只有啟動前有人在讀（`wasapi.rs:55` 的 `recv_timeout(10s)`），**啟動後的錯誤送進去就沒人讀，錯誤消失**。
- cpal 那條路（麥克風、非預設輸出）：錯誤 callback 只 `eprintln!`（`audio/mod.rs:344`），GUI 版看不到。
- **切換預設輸出不會讓已啟動的 process-loopback 失效**（它在啟動時綁定當時的預設 render endpoint）；只有 endpoint 被移除／失效才會得到 `AUDCLNT_E_DEVICE_INVALIDATED`。這決定了 D2 的範圍。
- 2026-12-05 08:13 的工作階段：只寫出 header、42 分鐘零輸出、之後機器硬死機。系統記錄顯示那段時間**沒有任何裝置變更事件**，所以不能只靠「裝置失效」解釋；但「擷取死了卻沒人知道」這件事本身是確定的。

### 模型鎖這條路

- `lib.rs:604` 的 `models.lock().unwrap()` **整個工作階段都持有**（工作階段在 `spawn_blocking` 裡跑 `local::LocalSession::run`）。
- `lib.rs:764-768` 的 `halt()` 只設停止旗標並 abort 遠端 task，**不等待**本機工作階段執行緒結束 → 鎖什麼時候釋放沒有保證。
- `lib.rs:462`（第二次開始時載入模型）會在同一個鎖上等待 → 使用者看到的是「按了開始，什麼都沒發生」。
- **同一把鎖也被合法的長時間持有**：`load_local_models`（`lib.rs:316`）與 `start_stream` 自己的載入（`lib.rs:462`）在 `load_for` 期間持有同一把鎖，而 `load_for`（`local/mod.rs:47-69`）會載入 GGUF + ASR 並跑暖身 decode → 4B Q4 模型很容易超過 5 秒。前端的 `preloadLocalModels`（`src/desktop/App.vue:193-207`，由設定變更 watcher `:223-235` 觸發）也會拿這把鎖 → 使用者可能在「正在載入模型」時按開始。**所以「鎖被持有」不能一律當成「工作階段還在收尾」。**
- `held()`（`lib.rs:384-392`）是 repo 既有的毒化容忍取鎖輔助函式，註解明說「teardown/replace 的狀態容忍毒化，讀取活狀態維持嚴格」；`src/lib.rs:406` 有對應的釘住測試。
- `lib.rs:753` 的 `held(&state.local_models).clear()` 是**無上限**的，而工作階段執行緒正持有同一把鎖 → 關窗路徑會被整個工作階段的長度卡住。

### 行程全域 static 的鎖

- `local/backend_status.rs:149-169`：`WHISPER_CAPTURE_LOCK` / `WHISPER_LINES` / `LLAMA_CAPTURE_LOCK` / `LLAMA_LINES` 四個**行程全域** static，四個 `.lock().unwrap()`（`:151,:152,:157` 與 `:162,:163,:168`）。任何一次 panic 會毒化它們，之後**每次**載入模型都 panic。log callback（`:123-147`）用的是 `if let Ok(...)`，是安全的。

### 原生崩潰這條路

- ggml 的 `GGML_ABORT`（`ggml/src/ggml.c:253-273`）會 `fprintf(stderr, …)` 後 `abort()` → **整個行程被殺，沒有 Rust panic，所以 `panic.log` 沒有任何東西**。CUDA 的 `CUDA_CHECK` 走這條（`ggml-cuda.cu:88-96`，另有 `:1704`、`:3800`）。
- GUI 版的 stderr 沒有去處 → 即使訊息有產生也看不到。
- `llama-cpp-2 0.1.160` **沒有**暴露 `llama_set_abort_callback`（`llama.h:1123` 有這個 C API，但 crate 沒包），`llama-cpp-sys` 也沒有綁 `ggml_set_abort_callback` → 想掛 abort callback 只能自己宣告 `extern "C"`，成敗取決於符號是否被鏈進來。
- `local/translation.rs:126` `with_n_gpu_layers(1000)` = 整個 GGUF 強制丟到 4 GB 的 RTX 3050 Laptop；`:133-136` 的 CPU 退回**只覆蓋載入失敗**，`:238`/`:263` 的 `ctx.decode()` 裡出錯**不會**退回（而且 ggml abort 不可攔）。
- `translation.rs:109`、`:252` 的 `batch.n_tokens() - 1` 在 token 數為 0 時是 `usize` 下溢（release 模式 `opt-level="s"`、無 debug 斷言 → `usize::MAX` 送進 `llama_sampler_sample`）。
- `local/mod.rs:86` `models_mut().expect("models loaded before local session")` 是個會 panic 的 expect。
- `translation.rs:226-232` **每翻一句就新建一個 context**（`ctx_size = tokens.len()+256`）→ GPU 上每次都重新配置 compute buffer（啟動日誌：`sched_reserve: CUDA0 compute buffer size = 493.52 MiB`）。

### 已經取得的證據（不需要重做）

- 2026-12-05 的實際操作證明：0.8.1 CUDA 版在正常流程下**不會崩**（09:18 的工作階段 61 秒產生 8 段、全部有正確中文翻譯；stderr 檔 1.6 MB 沒有 `CUDA error` / `GGML_ABORT` / assert）。→ 要修的是「失效時看不見」，不是「每天都崩」。
- 0.8.3 的兩個安裝檔已建好，可作為 manual 驗收的底線：
  - `src-tauri/target/release/bundle/nsis/ReaLingo CPU_0.8.3_x64-setup.exe`（17,712,828 bytes，10:02:35）
  - `src-tauri/target/release/bundle/nsis/ReaLingo_0.8.3_x64-setup.exe`（144,284,760 bytes，11:32:17，CUDA 版）
- 0.8.3 已經包含 `panic.log` hook 與 `held()`（commit 2567596）、WASAPI 毒化修正（6dfb282）、錄音 deadlock 修正（abacd5f）。已用字串掃描確認 `target/release/realingo.exe`（186,038,784 bytes）含 `panic.log` / `session_health` / `panic at` / `ggml-cuda` ×100 / `cublas` ×78（對照 0.8.1 的 `panic.log` ×0）。

## 用戶決定的部分

- 做法 **B：無痕跡全修 + 自動重連**（m00562）。即：A（最小防呆）的全部，再加上擷取重連、原生日誌落檔、llama context 重用、GPU 初始化失敗退 CPU。
- **輸出裝置消失時自動改抓現在的預設輸出裝置**並繼續工作（m00603）；「預設輸出被切換但舊裝置還活著」不跟著切（已知限制）。
- **macOS 的行為完全不變**（m00784）：macOS 只拿到「毒化容忍、`native.log`、不再靜默、不卡模型鎖」；**自動重連、llama context 重用、暖身失敗退 CPU 只在 Windows 生效**。macOS 的退出路徑維持「一定先 `clear()` 模型再 `app.exit(0)`」（`GGML_METAL_NO_RESIDENCY` 與釘住的測試 `metal_process_exit_with_live_translation_model_does_not_abort` 都在那條路上）。簽章變更若影響到 macOS 專屬測試模組（`src-tauri/src/local/mod.rs:103-147`），要一併修正成能編譯，但不得改變 macOS 的行為。
- 範圍限於 app 側；機器死機另案處理。

## 我做的決定（用戶可以否）

### D1. 擷取錯誤要有一條通到 UI 的路

- `audio::start` / `audio::start_mix` / `wasapi::start` / `build` / `typed` 都多帶一個錯誤回呼（`on_error: impl Fn(String) + Send + 'static`）。
- WASAPI：擷取執行緒非正常結束（不是被 stop 旗標關掉的）→ 呼叫 `on_error`，訊息含 HRESULT 與一句英文說明。**後端的訊息一律英文**（repo 既有慣例，例如 `"audio device did not start within 10s"`），前端 `src/core/stream.ts:438-447` 直接顯示原文。
- cpal：把 `audio/mod.rs:344` 的 `eprintln!` 換成同一個回呼。
- 上層（`lib.rs`）把 `on_error` 接到既有的 `realtime::note(&app, …)` → 不需要動前端。前端已有 `warn` 與 `error` 兩種 note（`src/core/stream.ts:326`），`error` 會把 UI 翻成 error 狀態（`:443-447`），`warn` 不會。
- 決定：**啟動後的錯誤不再送 `ready_tx`**（那個 channel 只服務啟動握手）。
- 決定（工作階段存續）：某一側的擷取無法復原時——
  - **系統音訊**那一側 → 工作階段**繼續**（只剩麥克風），並顯示 `warn`：`"System audio capture stopped; only the microphone is left."`。理由：砍掉整個工作階段會讓使用者丢掉已翻好的內容，而現況本來就是繼續跑（只是不說）。
  - **麥克風**那一側 → 沒有麥克風就沒有內容 → 工作階段結束，顯示 `error`。

### D2. 輸出裝置消失 → 自動改抓新的預設輸出

- 使用者決定（m00603）：被擷取的輸出裝置消失時，**自動改抓「現在的預設輸出裝置」**並繼續工作。
- **cpal 系統音訊路徑**（常見情況）：收到 stream error → 重新解析目前的預設輸出裝置 id → 用新 id 重建 stream → 接回**同一條** pipe → 繼續。若新裝置也建不起來 → `on_error`（訊息說明「輸出裝置消失且無法改抓新的預設輸出」）→ 這一側結束。
- **WASAPI process-loopback 路徑**：`AUDCLNT_E_DEVICE_INVALIDATED` → 釋放 client → 退避 300 ms / 1 s / 2 s，最多 3 次 → 重新 `ActivateAudioInterfaceAsync`（引擎會綁到新的預設輸出）→ 繼續。退避用 `stop` 旗標可提前中止。
- **麥克風被拔**：不做重連（裝置真的不存在了）→ 直接報錯。
- **已知限制**：使用者「切換預設輸出」但舊裝置還活著時，**不會**跟著切（process-loopback 與 cpal loopback 都綁在啟動時那個 endpoint）。要處理需要 IMMNotificationClient 或定期比對預設裝置 id，超出本次範圍。
- 重連期間沿用同一個 `Pipe` 物件 → 混音那條不需要重啟，音訊不中斷。
- 重連成功 → 在 `native.log` 記一筆（「已改抓新的預設輸出裝置 <id>」）；**UI 不跳錯誤**（避免洗版）。
- 重連嘗試次數與退避是有限制的 → 不會無限迴圈。

### D3. COM 衛生（UAF 與資源洩漏）

- `params` 改成 `Box::leak(Box::new(params))`：保證 activation 逾時後指標仍有效（每次啟動洩漏幾十 bytes，可接受）。PROPVARIANT 仍用 `ManuallyDrop`（避免 `PropVariantClear` 把它交給 `CoTaskMemFree`）。
- `CoInitializeEx` 的結果要記錄：S_OK / S_FALSE → 離開時配對 `CoUninitialize()`；`RPC_E_CHANGED_MODE` → 不配對。
- event handle 改成 RAII guard（`Drop` 裡 `CloseHandle`）→ 所有錯誤路徑都會釋放，不再漏。

### D4. 模型鎖：分清楚「正在載入」與「工作階段還在收尾」

- 新增 `state.session_active: AtomicBool`：工作階段取得模型鎖後設 true、釋放後設 false。它是「有工作階段正在跑」的唯一權威訊號。
- 三個取鎖點的語意不同：
  - `lib.rs:316`（`load_local_models` / preload）與 `lib.rs:462`（開始時載入模型）：**可能在合法地載入大模型**（GGUF + ASR + 暖身 decode 常常超過 5 秒）→ 這兩處**無期限等待**（它們跑在 `spawn_blocking` 裡，不佔 UI 執行緒），但取鎖一律毒化容忍。
  - `lib.rs:604`（工作階段持有鎖）：這才是「工作階段還在收尾」的來源 → 用有上限的等待（5 秒）。
- 開始路徑（`start_stream`）的新語意：
  - 若 `session_active` 為 true → **立即**回 `Err("The previous translation session is still shutting down; please try again in a moment")`。`start_stream` 回傳 `Result<(), String>` → 前端 `src/core/stream.ts:545-550` 會設 errorMsg 與 `status = "error"`。不排隊、不等待。
  - 否則 → 啟動工作階段執行緒，執行緒內用有上限的 `lock_models` 取鎖；逾時 → `realtime::note(&app, "error", …)`。
- **實作約束（重要）**：`MutexGuard` 是 `!Send`，不能從 async 指令搬到 `spawn_blocking` → 「開始前先拿到鎖」在型別上做不到。因此鎖**必須在工作階段執行緒裡取得**；`session_active` 旗標只負責「快速判斷、避免開一個注定失敗的工作階段」。權威的鎖仍在執行緒內取得。
- 兩個取得鎖的函式都毒化容忍（`unwrap_or_else(|p| p.into_inner())`）：模型鎖被毒化不應該讓 app 永久開不了工作階段。

### D5. `join_capture` 與關窗路徑不得卡住

- `JoinHandle::is_finished()` 輪詢，上限 2 秒；逾時就不 join（detach 掉），並回報「擷取執行緒未在時限內結束，已略過等待」。
- 影響 `request_stop`（`lib.rs:696-704`）、`request_exit`（`:716-729`）、`finish_session`（`:731-745`）→ 關窗與「結束」按鈕不再可能被擷取執行緒卡住。
- `finish_shutdown`（`lib.rs:747-755`）的 `held(&state.local_models).clear()` 是**無上限**的，且工作階段執行緒正持有同一把鎖 → 決定：**若 `session_active` 為 true 就不要在此刻 clear**（行程結束時自然釋放；在原生 decode 中途 drop 模型正是我們想避免的）；只有在沒有工作階段時才 clear。
- 關窗的語意：**關閉請求立即返回（≤2 秒）、UI 不凍結**；背景收尾（把最後一句翻完、寫完 history）完成後視窗才關閉。不做「2 秒後強制 `app.exit(0)`」——那會在原生 decode 中途殺掉行程，正是本設計想留下紀錄的那種死法。

### D6. 毒化容忍的政策放寬

- `local/backend_status.rs` 的四個 static 鎖改成毒化容忍。
- **政策變更**：`lib.rs:384-392` 的 `held()` 註解目前寫「讀取活狀態維持嚴格」。本次改成：**活狀態的讀取也容忍毒化**。理由：毒化只代表「某個執行緒在持鎖時 panic」，鎖內的資料本身仍然有效；用 `unwrap()` 會讓一次 panic 變成「app 必須重開才能繼續」。受影響的點：`local/session.rs:883,885,955,974,980`、`speakers/cloud.rs:121`、`realtime.rs:1294,1312`、`player.rs:51,85,95,170`、`local/asr.rs:132,158,206`。
- 這條會改動 repo 既有的刻意決策（`held()` 的註解與釘住測試 `src/lib.rs:406`），所以在文件裡明講；實作時要更新註解並補一個「活狀態被毒化後仍可讀」的測試。

### D7. GPU 初始化失敗 → 退 CPU（含暖身）

- `LocalTranslator::load`：GPU 載入成功後跑 `ready()`（暖身 decode）；若 `ready()` 失敗 → 丟掉 GPU model、用 CPU params 重新載入、再 `ready()`；成功就以 CPU 模式繼續。
- 執行期的 `ctx.decode()` 失敗**不做**執行期退回（ggml abort 不可攔）→ 暖身是目前唯一能可靠攔到的點，這也是為什麼暖身必須包含真正的 decode。
- 保留既有的「GPU 載入失敗就退 CPU」（`translation.rs:133-136`）。
- **什麼情況會產生「已改用 CPU」通知**：只有「嘗試過 GPU 但失敗」（GPU 載入失敗、GPU 暖身失敗）兩種。
  - 模型路徑壞掉 → 那是載入錯誤，走既有的錯誤路徑，**不是**「改用 CPU」。
  - 機器沒有 GPU、或 0 層 offload → `classify_llama` 回 `BackendStatus::Cpu`（`backend_status.rs:29-36`），既有的 `backend_report_event`（`lib.rs:302-334`）**已經**把後端狀態報到 UI → 不需要新通知。
- 通道：用 `warn`（前端 `src/core/stream.ts:326,438` 已有），**不要**用 `error`（會把 UI 翻成 error 狀態，`:443-447`），因為工作階段仍然正常跑。訊息文字：`"Translation model fell back to CPU."`。
- 傳遞：`LocalTranslator::load` 與 `LocalModelCache::load_for` 都沒有 `AppHandle` → `load_for` 的回傳值要帶著警告（例如 `LoadOutcome { warning: Option<String> }`），由有 AppHandle 的 `load_local_models`（`lib.rs:302-334`）與 `start_stream` 用 `realtime::note(&app, "warn", …)` 發出。

### D8. llama context 重用（減少 GPU churn）

- 目標：每個工作階段只建立**一個** context（`n_ctx = 2048`、`n_threads = min(available_parallelism, 8)`），每句翻譯前 `clear_kv_cache()`（`llama-cpp-2` 的 `LlamaContext::clear_kv_cache()`，`context/kv_cache.rs:103`）→ 不再每句重建／銷毀 493 MB 的 compute buffer。
- 借用問題：`LlamaContext<'a>` 借用 `&'a LlamaModel`，不能存進 `LocalTranslator`（自我借用）。解法：`translate` / `generate` 改成 `&self`（`backend_status` 改成 `Cell<BackendStatus>`），context 在 `translate_loop` 裡從 `&translator.model` 建立後以 `&mut ctx` 傳入。（builder check 已驗證這個形狀在型別上可行：`model.rs:406`、`context.rs:44` 的 `Send`。）
- **退路（實作時若借用解不掉就用這個）**：保留每句新建 context，但把 `n_ctx` 固定為 1024 上限、`n_threads` 明確設定；並在文件記錄為已知限制。**不為此冒險改壞譯文品質**。

### D9. 原生日誌（讓原生崩潰留下紀錄）

- 新增 `src-tauri/src/diagnostics.rs`，與既有 `paniclog.rs` 並列：
  - **麵包屑**：在危險的原生呼叫前後寫一行（例如 `llm.decode.start n_ctx=2048 layers=25`、`asr.window engine=sensevoice`、`capture.reconnect attempt=1`）→ 崩潰後看得到最後走到哪一步。
  - **stderr/stdout 轉向**：啟動時若 `GetConsoleMode(GetStdHandle(STD_ERROR_HANDLE))` 失敗（表示沒有 console）→ 用 `CreateFileW` 開檔 → `_open_osfhandle` + `_dup2(fd, 2)`（自己宣告 UCRT 的 `extern "C"`）把 fd 2（及 fd 1）轉到 `<app data>\native-stderr.log`。有 console 時**不**轉向（使用者從命令列啟動仍看得到輸出）。
  - 若 `_dup2` / `_open_osfhandle` 連結不到（UCRT 符號），改用 `SetStdHandle` 的簡化版，或整層取消 —— 麵包屑層一定要留。
- `windows` crate 需要加兩個 feature：`Win32_System_Console`（`GetConsoleMode` / `GetStdHandle`）、`Win32_Storage_FileSystem`（`CreateFileW`）。
- 檔案規則沿用 `paniclog.rs`：append、512 KB 上限、同一個 app data 目錄。
- 決定：**不取代 `panic.log`**：Rust panic 仍寫 `panic.log`，原生 abort 寫 `native.log`。
- 決定（**code review 後的修正**）：麵包屑與原生輸出**分檔** —— `native.log` 只放我們寫的麵包屑（512 KB 到了就截斷重寫），原生 stderr 導向 `native-stderr.log`。理由：同檔時原生輸出（實測 1.6 MB）會把檔案擠過上限，下一條麵包屑就整檔截斷，把要留的證據洗掉；實測過一次：`local models: ready` 那條被截掉、檔案縮到 18 KB。

### D10. 順手的小修

- `translation.rs:109`、`:252` → `batch.n_tokens().saturating_sub(1)`。
- `local/mod.rs:86` `models_mut()` → 改成回傳 `Result<&mut LocalModels, String>`，呼叫端處理而不是 panic。

### D11. 不做的事（明確畫線）

- 不掛 `ggml_set_abort_callback`（crate 沒綁、只能自己宣告 `extern "C"`，成敗看連結結果）；改用 D9 的 fd 轉向 + 麵包屑，效果相同且不依賴符號。
- 不改 `is_default_output` 的判斷邏輯（`audio/mod.rs:281-291`）。
- 不實作 IMMNotificationClient / 預設輸出切換偵測（見 D2 的已知限制）。
- 不為 2026-11-22 的 `RADAR_PRE_LEAK_64` 做記憶體調查（另案）。

## 留給實作者的問題

- cpal 那條路要怎麼把「重新解析預設輸出裝置 id」接進擷取執行緒（`audio/mod.rs:200-279` 的 thread 結構、`build`/`typed` 的簽名）——由實作者決定，但必須保持「同一條 pipe、同一個錄音 tap」的語意。
- `diagnostics.rs` 的 fd 轉向要宣告哪些 UCRT 符號、失败時怎麼降級 —— 由實作者決定，麵包屑層不可省略。
- 重連的退避實作（`stop` 旗標如何提前中止等待）—— 由實作者決定。

## 平台上限與已知風險

- **重連路徑沒有自動化測試**：要真的拔掉輸出裝置才會觸發。必須靠 manual 驗收（見下）。實作時要把「是否可重連」判斷與「重新解析預設輸出 id」抽成純函式並對它們寫單元測試。
- **GPU abort 仍然殺行程**：D9 只能留下紀錄，不能防止死亡。要真正防止，需要限制 offload 層數或改用 CPU 模式，那超出本次範圍。
- **`clear_kv_cache()` 的正確性**：context 重用若漏掉清 KV cache，會把上一句的內容帶進下一句（譯文串味）。這是本次最需要小心的一點，必須有用真實模型的驗證步驟。
- **毒化容忍政策放寬**會讓「某個執行緒 panic 時正在寫的資料」有可能是不完整的；這是取捨，不是免費的。
- **`session_active` 是旗標不是鎖**：它用來快速判斷，可能與實際鎖狀態有極短的落差（工作階段剛結束時旗標已清、鎖還在釋放）。兩者都用上限等待，所以不會造成永久卡死。

## 驗收

### 自動測試（Rust，`cargo test`）

- `poisoned_lock_is_still_readable`：在另一執行緒持鎖時 panic → 之後 `held()` 與新的毒化容忍 helper 仍可取得鎖並讀到資料（對應 D6）。
- `lock_models_times_out_instead_of_blocking_forever`：另一執行緒持著模型鎖 → 有上限的取得回傳 Err，且整體耗時 < 1 s（對應 D4）。
- `lock_models_succeeds_after_the_holder_releases`：正常路徑（對應 D4）。
- `bounded_join_gives_up_instead_of_blocking`：假執行緒不結束 → 有上限的 join 回報逾時且不超過時限（對應 D5）。
- `token_index_does_not_underflow`：token 數為 0 → 取樣索引是 0 不是 `usize::MAX`（對應 D10）。
- `wasapi_device_invalidated_is_reconnectable`：純函式測試 HRESULT → 是否重連（對應 D2）。
- `default_output_is_re_resolved_after_device_loss`：純函式測試「舊裝置 id 消失 → 改抓新的預設輸出 id」（對應 D2）。
- `native_log_writes_a_breadcrumb`：麵包屑寫進暫存檔且內容可讀（對應 D9）。

### 手動驗收（Windows 實機，用 0.8.3 的兩個安裝檔）

1. 正常流程：麥克風 + 系統聲音工作階段 → 轉錄與翻譯正常；`<app data>\native.log` 有內容；`panic.log` 沒有東西。
2. 工作進行中**把被擷取的輸出裝置拔掉**（例如拔耳機）→ 期望：`native.log` 出現重連紀錄，工作階段**繼續**（自動改抓新的預設輸出）；不再是「沒輸出沒錯誤」。（已知限制：只是「切換」預設輸出而不拔裝置時不會跟著切。）
3. 工作進行中**拔掉麥克風** → 期望：UI 出現錯誤訊息，工作階段結束。
4. **結束**後立刻再按「開始」→ 期望：得到明確錯誤訊息（`"The previous translation session is still shutting down; please try again in a moment"`），畫面仍可操作。（注意：開始鈕是 start/stop toggle，連按兩下等於 start→stop，不是兩次 start。）
5. 視窗關閉 → **關閉請求在 2 秒內返回**、UI 不凍結；背景收尾完成後視窗才關閉；且不得因為模型鎖而卡住（`finish_shutdown` 不得在工作階段仍持有鎖時 clear）。
6. 對照組：用 `ReaLingo CPU_0.8.3_x64-setup.exe` 跑同一個工作階段 → 應該一切正常（GPU 不參與）。若只有 CUDA 版會出事，問題就鎖在 GPU 路徑。
7. （需要時）把翻譯模型指向壞掉／無 GPU 支援的路徑 → 期望：壞路徑顯示載入錯誤；GPU 初始化失敗時顯示 `warn`「已改用 CPU 執行」而不是無聲退出。
