# 同時擷取麥克風與系統聲音（線上會議雙來源）

日期：2026-12-04
狀態：設計，尚未實作

## 意圖與原因

開線上會議時，要轉錄的聲音來自兩邊：會議對端的聲音（從耳機或會議喇叭播出來）跟自己這一邊的人（麥克風收到）。現在只能選一個，所以用戶的實際體驗是：選「系統聲音」時自己講的話完全不會被記錄，選「麥克風」時對方的聲音不會被記錄（m09043 回報）。

用戶要的是：一次開機就把兩邊都收進來，不需要自己架虛擬音效裝置（他已經有 Microsoft Teams Audio、SokujiVirtualAudio 這類驅動，但不想靠它们湊）。

## 目標

- 麥克風與系統聲音可以**同時**擷取，混成一条送給 ASR；轉錄裡同時出現兩邊的話。
- 兩路音量自動平衡：系統聲音常常比麥克風安靜很多，混完不能只剩一方清楚（m09043 明確要求「音量要注意平衡」）。
- 麥克風會收到自己喇叭的情境（USB 會議系統：陣列麥克＋喇叭同一個裝置）要有處理，否則同一個人會被標成兩個講者。
- 混合時每句話要能看出是**這一邊**還是**遠端**講的（不需要開講者辨識）。
- 來源設定區改成可單來源、可多來源（m09067），並**記住最後用的組合**（m09068：不要命名 preset）。
- Mac 與 Windows 都要（m09053）；Linux 有系統聲音擷取（Pulse monitor），順帶支援但不作為驗收重點。

## 非目標

- 不做交談的即時雙向翻譯分離（兩邊都走同一條轉錄／翻譯管線）。
- 不做真正的聲學回音消除（AEC）。只做到「讓回音不傷害辨識與講者標籤」層度（見「我做的決定」）。
- 不動雲端／本地 ASR 與翻譯的既有行為；對它们來說雙來源只是「一條更長的字串流」。
- 不做命名 preset／情境配置檔（用戶只要記住上次）。
- 不動「嵌入粒度（每 VAD 窗口／每 turn）」那個選項 — 它目前是死 UI（`src-tauri/src/config.rs:201` 的 `speaker_granularity` 沒有任何地方讀），另有一題在等決定，不在此檔範圍。

## 反目標（做錯這些就算失敗）

- 混音後只剩一方清楚，或疊加後削波（爆音）。
- 對端被標成兩個講者（干净那份 + 從麥克風洩漏那份）。
- 選錯裝置組合時靜默地收不到聲音（例如兩路選到同一個裝置）而不給任何提示。
- 把「只選一個來源」的既有行為變得更複雜或不同 — 單來源路徑必須跟現在一樣。

## 現況（要建立在這些事實之上）

- 來源是互斥的：`type SourceKind = "mic" | "system" | "file"`（`src/core/session.ts:11`、`src/desktop/App.vue:54`），三個按鈕在 `src/desktop/App.vue:685-687`，選完只有一個 `deviceId`。
- 送出的是單一來源：`Source = { kind: "device"; id: string; record?: boolean; format?: "wav" | "mp3" } | { kind: "file"; path: string }`（`src/core/stream.ts:438`），`invoke("start_stream", { settings, source, targetLanguageName })`（`src/core/stream.ts:512`），Rust 端 `source: Source`（`src-tauri/src/lib.rs:294`）。
- 擷取只開一条裝置：`audio::start(id, rate, tx, level, dropped, stop, exclude_self, recording_path, on_recording)`（`src-tauri/src/audio/mod.rs:170`）；多聲道輸入会被 `downmix(frames, self.channels, &mut mono)` 壓成單聲道（同檔 :395）。
- 系統聲音各 OS 的實作：macOS 14.4+ 自己建 Core Audio process tap 包成 private aggregate device（`src-tauri/src/audio/tap.rs`，`exclude_self` 会把我們自己的朗讀聲排除）；Windows 是 WASAPI loopback（`src-tauri/src/audio/wasapi.rs`，固定 `RATE`/`CHANNELS`）；Linux 是 `parec` monitor 管線（`src-tauri/src/audio/pulse.rs`）；Android 是 AudioPlaybackCapture（`src-tauri/src/audio/android.rs`）。可用與否由 `loopback_supported()`（`audio/mod.rs:62`）與前端 `caps.loopback` 決定。
- 裝置清單把輸出裝置也列進去（`audio/mod.rs:106-110`，前綴 `SYS`），`default_device_id(loopback)`（:115）各自取預設。
- 存檔：`src-tauri/src/recording.rs`（`recording::start(path, rate, channels)`）由擷取那條路掛上去；開關是 `settings.recordMic` / `settings.recordSystem`（`src/core/store.ts:109-111`，App.vue 依來源切換語意 :97-100）。
- 講者標記：本地每 VAD 窗口標一次（`local/session.rs:738` `engine.label(&window.samples, roster)`，窗口 HOP ≈ 2 秒），雲端每 1 秒（`speakers/cloud.rs` `WINDOW_MS = 1_000`）；比對閾值出廠 0.45；同名再命名由 `Speakers.vue`/`SpeakerPopover.vue` 負責。
- 從擷取送到 ASR 的契約是一條 `channel<Vec<i16>>`（`src-tauri/src/lib.rs` 內），消費者有三個：`realtime::run`、`local::LocalSession::run`、雲端 fan-out 的 `speakers::cloud::SpkChunk { start_ms, samples }`（`start_ms = sent * 1000 / rate`）。三個都只看得到混好的單聲道。
- 錄音是在 downmix **之前**餵原始交錯裝置框（`audio/mod.rs:274-281`），取樣率就是該裝置的率；`recording::start(path, rate, channels)` 只接受一個 rate。
- Windows 的「不排除自己」：`audio/mod.rs:196` 只在 `exclude_self && is_default_output(id)` 才走自家 WASAPI process loopback（WASAPI 的 process loopback 只掛在 default render）；其他情況落到 cpal 的一般 loopback，**不排除自己**。傳進去的就是 `settings.speak`（`lib.rs:379`）。
- 同一顆 USB 會議裝置在 macOS 的輸入清單與輸出清單是同一個 Core Audio UID（差在前綴 `mic|` / `sys|`）；Windows 的 render 與 capture 則是兩個不同的 endpoint id。
- `Settings` 沒有 `deny_unknown_fields`（`config.rs:104`），把新的來源組合存進 settings.json 是安全的；`Source` 的 JSON 形態要保持行動端可加寬（不删既有兩種變體）。
- `sourceKind` 目前**沒有**被持久化（不在 `Settings` 裡），每次啟動都從「麥克風」開始 — 順帶由這次改動修正。

## 用戶決定的部分

- 做法 A：混合錄（不是兩份 ASR、不是外部虛擬裝置）（m09043）。
- 兩路的音量差必須自動處理（m09043）。
- 兩側都可能是多人：自己这边可能跟同事同一間，遠端也不只一人（m09043）→ 「這側／遠端」只能當粗標籤，細分仍靠聲紋。
- 情境包含戴耳機（AirPods Pro）與 USB 會議系統（陣列麥克＋喇叭）（m09053、m09049 截圖）。
- 用 tap 拿對端（即使麥克風也已收到對端）：用戶回覆「利用 Tap 遠方加上本地麥克風是 ok 的」（m09056）。
- 來源設定區改成可單可多（m09067），並記住最後組合（m09068）。
- Windows 版也要（m09053）。
- 側別標記（這側／遠端）**獨立於「講者辨識」**：只要处在混合擷取就標，不需要開聲紋（Q1 用戶選 A）。
- Windows 上系統聲音**可以選任何輸出裝置**，选到非預設而朗讀開著時給一行提示，不限制選單（Q2 用戶選 A）。

## 我做的決定（用戶可以否）

1. **混音在軟體層做，各 OS 同一條路**：系統那條與麥克風那條各自擷取，匯入一個混音器，輸出單聲道給 ASR。不用 macOS aggregate device 塞兩顆 sub-device 的技巧，也不做各 OS 特殊配方 — 少三個特殊 case。取樣級對齊對 ASR 不需要，但要把兩張時鐘的漂移控制在一個小視窗內（少樣本補齊／多樣本丟棄），否則兩路會慢慢錯開幾百毫秒。
2. **自動增益每路各做，不是混完再做**：各自追蹤慢速 RMS，拉到同一個目標響度，疊加後過限幅器（limiter）才輸出。目標響度、攻擊／釋放時間、限幅閾值留給實作者定。要在設定頁顯示「目前兩路各自多大的增益」嗎 — 決定：**不顯示**，只保留現有輸入電平表（`InputLevel`，混合模式顯示混合後的電平），避免多出沒人看的數字。
3. **防洩漏用能量閘，不用 AEC**：麥克風那一路只在它的能量明顯高於「喇叭應該洩漏過來的量」時才加入混音。判準的具體式子留給實作者；條件是：戴耳機時閘幾乎不作用（兩路都正常加入），用 USB 會議喇叭時對端不會被收兩次。
4. **聲紋比對吃「贏的那一路自己的音訊」，不吃混合訊號**：某個 VAD 窗口由麥克風主導就拿麥克風那一路做 embedding，由系統主導就拿系統那一路。好處是 `speaker_threshold` 0.45 仍然是量在單一路訊號上的值（不用為混合重調，也不動單來源的既有行為 — 反目標），而「同一個人被標兩次」從源頭消失。ASR 照舊吃混合後的一條流，**不跑兩份 ASR**。
5. **兩路能量存成一條每 ~100 ms 的時間軸**（起點是已送出的取樣數換算的 ms，跟 `SpkChunk.start_ms` 同一種算法），labelling 依 ms 視窗查詢 — 與 `src-tauri/src/speakers/span_match.rs` 的 `pick()` 同一種查法。不動 `channel<Vec<i16>>` 的既有契約（不然要動 lib.rs、realtime、local session、雲端 fan-out 四處）。
6. **側別（這側／遠端）是 `Line` 上獨立於 `speaker`／`speakerSegment` 的欄位，混合模式下永遠有值**（Q1-A）：它住在擷取／session 層，不掛在 `speaker_enabled` 分支上，所以關著講者辨識也標。它不参与改名（`stream.ts` 的 `renameSpeakerLines` 只動 `speaker`），但要進 `history_append` 的 payload、歷史重現、字幕浮窗與 TXT/SRT。
7. **側別在畫面上的呈現**（我的決定）：串流視窗是講者膠囊旁的一個小字（`這側`／`遠端`）；TXT/SRT 與字幕浮窗在**沒有講者名字時**才用前綴 `這側：`／`遠端：`，有名字時名字在前、側別只出現在串流膠囊，避免一行出現兩個前綴。i18n 新鍵：`sideNear`（這側／Near side／這側）、`sideFar`（遠端／Far side／遠端）。
8. **側別能貼到哪些句子**：本地模式每 VAD 窗口一定有；雲端只有「時間軸是音訊時鐘」的協議能貼（`realtime.rs::span_is_audio_clock` 目前只有 OpenAI true），Gemini／Volc／Qwen／百度沒有可用時間軸，就不標側別（講者標籤同樣受限，這是既有行为）。
9. **混合模式下存檔是立體聲**（左＝系統、右＝麥克風），取**重取樣到共同取樣率之後、自動增益與能量閘之前**的兩路訊號：這個檔案是診斷用的（要看兩路各收到什麼、洩漏多大、閘有沒有亂壓），不是「ASR 聽到什麼」的複製。單來源時的存檔語意不變。
10. **不擋「同一顆裝置同時當兩路」**：USB 會議喇叭在 macOS 的輸入／輸出是同一個 UID，擋掉就是把驗收情境二鎖死；Windows 的 render／capture 本來是兩個 id，字面比對也擋不到東西。只擋真正重复的組合（同一個來源 id 被選兩次）。系統那一路的裝置選單只列輸出裝置，麥克風那一路只列輸入裝置，從源頭避免拿錯方向。
11. **Windows 的非預設輸出照樣讓選**（Q2-A）：當朗讀開著且選的輸出裝置不是預設裝置時，來源區顯示一行提示：這台裝置上收得到的声音會包含我們自己的朗讀。不做 per-endpoint 的程序排除（WASAPI 沒有現成 API）。
12. **UI**：來源列改成「麥克風」「系統聲音」兩顆可勾來源（至少開一個，勾兩顆就是混合）＋「音訊檔案」保持互斥（選檔案代表不擷取即時音訊）。各開時下面出現自己的裝置選單（麥克風裝置／要 tap 的輸出裝置）。新的來源組合與兩個裝置 id 持久化到 `Settings`（啟動照上次，順帶修掉現在每次從「麥克風」開始的現象）；混合模式下的錄音開關語意是「存立體聲」。i18n 三個字典都要補（zh/en/zh-TW；`const zhTW: typeof zh` 少了鍵 vue-tsc 會 TS2739）。
13. **Android／iOS 不在這一版**：行動端維持現有單來源（AudioPlaybackCapture）。桌面三 OS 優先。

## 留給實作者的問題

- 混音器的漂移補償策略與視窗大小；兩路取樣率不同（WASAPI loopback 固定 RATE、麥克風另有其 rate）時的重取樣順序。
- AGC 的目標響度／時間常数／限幅閾值，以及「誰都不說話」時不能把底噪拉大的做法。
- 能量閘的公式（含耳機情境必須幾乎不作用）。
- 兩路裝置其中一個中途被拔掉（拔耳機）時的行為：繼續跑單路＋提示，或停止。建議繼續跑並提示。
- 側別欄位在歷史 JSONL 的欄位名與舊檔相容（舊行沒有它要能讀），以及混音器模組要放哪（建議 `src-tauri/src/audio/mix.rs`）。
- 測試錨點：混音／AGC／能量閘的純數學要能單元測試（照 `src/core/subtitle-fit.ts` 的做法，把算式抽成沒接 Tauri 的模組）；Rust 端照 `src-tauri` 現有測試風格（`std::env::temp_dir()` 建臨時檔，不使用 tempfile）。

## 平台上限與已知風險

- macOS 系統聲音需要 14.4+（process tap）；不支援時既有 `caps.loopback` 提示會擋住混合選項。
- AirPods 當麥克風時 macOS 會切到 Bluetooth 通話模式，會議音質會變差 — 不自動切換裝置，只在介面上提醒（用 Mac 內建麥克收聲較佳）。
- 混音會讓聲紋比對變難，所以聲紋不吃混合訊號（見「我做的決定」4）。既有出廠閾值 0.45 是在單一路訊號上測出來的（同人 2 秒窗口 min 0.52／不同人 max 0.17），保持不變；實作後要用同样的方法重驗一次，確認「贏的那一路」選擇沒有把標籤打散。
- Windows 的 `wasapi::RATE`/`CHANNELS` 是固定值，麥克風那一路的 rate 可能不同 — 混音器必須不假設兩路同 rate。
- Linux 沒有 `try_send`/Pulse 之外的路，既有 `pulse.rs` 是外部 `parec` 管線，混合那一路要接的是它的輸出而非 cpal 裝置。

## 後續：辨識已經不必吃混音了

本 spec 寫的「對 ASR 來說雙來源只是一條更長的字串流」現在只適用於兩處：雲端模式，以及兩路其實是
同一台裝置、只能混音的退回情境。本地模式下兩路各自辨識（各自的分段與 VAD，聲紋也吃自己那一路），
所以兩邊同時講話會出現兩行、各自完整；模式會顯示在串流上方，並記在 session 的 meta 裡。細節與取捨見
`docs/superpowers/specs/2026-12-04-dual-asr-paths-design.md`。雲端要各別辨識需要第二條連線，那是下一階段。

## 驗收

- 情境一（戴 AirPods，麥克風＝Mac 內建）：兩個人（自己＋對端）都出現在轉錄；**關著講者辨識**也能看出每句是這側還是遠端；開著講者辨識時標籤能把兩人分開；存檔立體聲兩邊都聽得到。
- 情境二（USB 會議系統）：對端只被標一次（不出现同一人兩個標籤）；自己這邊的人照樣被收。
- 單來源情境：選「只有麥克風」或「只有系統聲音」時，行為、存檔、電平表與現在完全相同。
- 重開 app：來源組合與兩邊裝置都照上次（不再每次都從「麥克風」開始）。
- Windows：選非預設輸出＋朗讀開著時出現提示；單來源的既有行為不変。
- 自動化：純數學（AGC、能量閘、漂移補償、來源組合的持久化／遷移）有單元測試；Rust 有混音器與來源解析的測試；前端有來源 UI 與 i18n 三字典的 pin。
