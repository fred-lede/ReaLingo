# Speaker Diarization Design

**Goal:** 讓 ReaLingo 的輸出（串流字幕、匯出 TXT/SRT、歷史紀錄）能標示每句話是誰說的，全部用本地資源，不上雲端。

## 使用場景

1. 即時串流（麥克風 / 系統音訊）：字幕行即時顯示講者標籤
2. 離線檔案轉錄（mp3/wav 匯入）：轉錄完後整段重切，覆寫更穩的標籤
3. 音色庫：選配功能，註冊過的講者顯示名字，未註冊的顯示「講者 1 / 講者 2 / …」

## 技術基礎（全部已在本專案裡）

### 嵌入模型

`sherpa-onnx` 1.13（本專案已用的版本）內建：

- `SpeakerEmbeddingExtractor`：輸入 16 kHz 單聲道音訊 → 輸出 512 維向量
  - 模型：`3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx`（約 28 MB，Apache 2.0）
  - 支援 int8 量化版本（更小、更快）
- `SpeakerEmbeddingManager`：存「講者 ID / 名字 → 嵌入向量」，`get_best_matches` 回傳分數 + 名字

### 離線 Diarization

- `OfflineSpeakerDiarization`：兩階段
  1. `pyannote-segmentation-3-0`（約 5.7 MB，Apache 2.0）切出說話時段
  2. 嵌入模型 + `FastClusteringConfig` 聚類分到人頭
  - 官方 RTF 約 0.24（int8，CPU 單核）；1 小時音訊約 15 分鐘離線跑完
  - 聚類參數：`num_clusters`（講者數已知）或 `threshold`（人數不確定，自己判斷）

### 與現有 ASR 引擎的關係

- SenseVoice 跑在 sherpa-onnx 上，whisper-rs 獨立跑——嵌入模型跟兩個 ASR 引擎無衝突，同一個 onnxruntime 裡多一個 model
- 嵌入模型獨立於 ASR 引擎選擇，Whisper 和 SenseVoice 路徑都能用

### 功能開關

講者辨識是 opt-in，預設關。開關在設定頁的「進階」群組，與「僅轉錄」開關並列：

```
[✓] 辨識講者          預設：關
[●] 環境：● 現場會議   ○ 線上會議
[ ] 嵌入粒度：● 每 VAD 窗口（準）  ○ 每 turn（省算力）
[ ] 比對閾值：[0.80]  （0.50–0.90，預設隨環境改變）
[ ] 模型目錄：[picker]（與 Whisper / SenseVoice 同一套路徑選擇）
```

**環境選擇會連動預設閾值和提示**：

| 環境 | 預設 cosine 閾值 | 原因 |
|---|---|---|
| 現場會議（同一麥克風、距離固定） | **0.80** | 距離和麥克風一致，嵌入穩定，閾值拉高以免不同人被合併；同一人拆成兩份的風險低 |
| 線上會議（遠端音訊，有壓縮/延遲/混音） | **0.70** | 遠端音訊經過編碼壓縮，嵌入變異較大，閾值拉低才認得出來；代價是不同人偶爾被合併 |

用戶隨時可以手動覆蓋預設值（0.50–0.90 範圍）。

**遠端音訊品質偵測（線上環境，現場不偵測）**

僅在 `speakerEnvironment === "online"` 時啟動。即時路徑在提取嵌入前，對該 VAD 窗口的 PCM 做一個輕量偵測（不送嵌入模型，只在提取前跑）：

```rust
/// 回傳音訊品質評估，用來決定是否需要顯示警告
pub struct AudioQuality {
    /// 16 kHz 採樣率，16-bit 單聲道——嵌入模型的最佳輸入
    /// 若實際採樣率低於 16 kHz（例如 8 kHz 系統音訊），降頻重採樣後
    /// 高頻資訊已丟失，嵌入品質會下降
    pub sample_rate_ok: bool,
    /// 訊噪比估算（RMS 比），低於 6 dB 時嵌入不可靠
    pub snr_ok: bool,
}
```

偵測邏輯：

1. **採樣率檢查**：從 capture 端讀取 `sample_rate`；低於 16 kHz 時 `sample_rate_ok = false`
2. **訊噪比**：取 VAD 窗口內的語音段和緊鄰的靜音段各算 RMS；`snr = 20 * log10(rms_speech / rms_silence + 1e-10)`；低於 6 dB 時 `snr_ok = false`

**偵測結果的使用**：

- 任一項 `false` 時，前端在字幕區域顯示一條淡色提示條：「⚠ 音訊品質偏低，講者辨識準確度可能下降，建議提高閾值或改用現場麥克風」
- 提示條只在前端顯示，不寫進 `Line`，不影響匯出
- 不自動改閾值，讓用戶決定（自動改會造成閾值跳動，同一人跨兩個閾值會標籤不一致）

> **現場會議暫不偵測**：同一台麥克風、距離固定的場景嵌入通常很穩；實際用了再看情況，有需要再加。

## 兩條路徑

### 即時路徑（麥克風 / 串流）

每個 VAD 窗口（現有的 `VAD_END_SILENCE_CS` 控制）結尾時：

1. 取該窗口的 PCM（16 kHz）
2. `SpeakerEmbeddingExtractor.extract()` → 512 維向量
3. 跟音色庫比對（`SpeakerEmbeddingManager.get_best_matches`）
   - 分數 ≥ 閾值 → 顯示名字
   - 分數 < 閾值 → 分配新「講者 N」，把向量加進 session 內部的暫存嵌入集（不是音色庫）
4. 該窗口產生的所有字幕行打上這個講者標籤

**選項：嵌入粒度**

| 模式 | 觸發時機 | 優點 | 缺點 |
|---|---|---|---|
| 逐 VAD 窗口（預設） | 每個 2–5 秒窗口結尾 | 分母準，中途換人抓得到 | 算力多，窗口太短時嵌入不夠穩定 |
| 逐 turn | 一個完整句子（`group.ready()` 觸發）才提取 | 省算力，嵌入較穩 | 句子中間換人會抓不到 |

設為 `settings.speakerGranularity: "vad" | "turn"`，預設 `"vad"`。

### 離線路徑（檔案轉錄）

轉錄完後：

1. 把整個檔案喂給 `OfflineSpeakerDiarization`（int8 模型，CPU）
2. 回傳一組 `[start_ms, end_ms, speaker_id]` 時段
3. 對照 `sessionLines` 的 `span`（`start_ms` / `end_ms`），覆寫講者標籤
4. 離線結果比即時更穩，直接取代即時的標籤

## 音色庫

- 儲存位置：ReaLingo 現有的 SQLite 資料庫（`~/.local/share/com.nosugark.realingo/`）
- 每個講者 = 512 維 `float32` 向量（2048 bytes）+ 名字（文字）
- 註冊流程：選一個已存在的「講者 N」→ 點「註冊名字」→ 輸入名字 → 把該講者的嵌入向量存進音色庫
- 比對閾值：cosine similarity ≥ 0.75（預設，可調）

## 資料結構改動

### `Line`（src/core/stream.ts）

```ts
export interface Line extends Span {
  // 既有
  id: number;
  source: string;
  target: string;
  at: number;
  parts?: SourcePart[];
  // 新增
  speaker?: string; // "講者 1" / "阿明" / undefined（未啟用時）
}
```

### `current`（src/core/stream.ts）

```ts
export const current = reactive({
  source: "", sourceStash: "",
  target: "", targetStash: "",
  speaker: "",  // 新增
});
```

### `Settings`（src/core/store.ts）

```ts
speakerEnabled: boolean;                 // 預設 false（opt-in）
speakerEnvironment: "on-site" | "online"; // 預設 "on-site"；online 時啟動音訊品質偵測
speakerGranularity: "vad" | "turn";      // 預設 "vad"
speakerThreshold: number;                // cosine 比對閾值，預設隨環境（on-site 0.80 / online 0.70），0.50–0.90 可調
speakerModelPath: string;                // embedding 模型目錄（與 whisper/sensevoice 路徑同一個 picker 邏輯）
```

### 音色庫（SQLite 新表）

```sql
CREATE TABLE IF NOT EXISTS speaker_profiles (
  name      TEXT PRIMARY KEY,
  embedding BLOB NOT NULL,  -- 512 × float32 = 2048 bytes
  created_at INTEGER NOT NULL
);
```

## Rust 側（src-tauri）

### 新 module：`local/speaker.rs`

```rust
pub struct SpeakerEngine {
    extractor: SpeakerEmbeddingExtractor,  // 即時路徑
    manager:   SpeakerEmbeddingManager,     // 音色庫比對
}

impl SpeakerEngine {
    pub fn load(dir: &Path, profile: &SpeakerProfile) -> Result<Self, String>;
    /// 即時路徑：對一段 PCM 提取嵌入，跟 manager 比對，回傳標籤
    /// 音色庫有匹配 → 名字；沒匹配到 → 從 session 內的暫存嵌入集分配「講者 N」
    pub fn label(&mut self, pcm: &[f32]) -> (String, [f32; 512]);
}

/// 離線路徑：整段檔案重切 + 聚類
pub fn diarize_offline(
    pcm: &[f32],
    dir: &Path,  // pyannote + embedding 模型目錄
) -> Result<Vec<(u64, u64, String)>, String>;
// 回傳 [(start_ms, end_ms, speaker_label)]，speaker_label 是 "spk_0"/"spk_1"/…
```

### 即時路徑整合點（Rust 側）

現有 `src-tauri/src/local/session.rs` 的 `group_loop`（`:544`–`:580`）在 VAD 窗口結尾時：
1. 呼叫 `asr.transcribe_samples(...)` 取得 `Vec<SubtitleSegment>`
2. `event { kind: "source", text, span: {start_ms, end_ms}, done, .. }` 發給前端

新增講者標籤時，在步驟 1 之前（或之後、取窗口 PCM 之前）插入：

```rust
// 取該 VAD 窗口的 PCM（`samples` 是 16 kHz f32）
let (speaker_label, embedding) = if settings.speaker_enabled {
    let quality = AudioQuality::measure(&samples, &recent_silence);
    if !quality.is_ok() {
        app.emit("rt://audio_quality", &quality);  // 前端顯示提示條
    }
    speaker.label(&samples)
} else {
    (String::new(), [0.0f32; 512])
};

// 如果 speakerGranularity == "turn"，只在 group.ready() 時才提取，否則每窗口都提取
if settings.speaker_enabled && (settings.speaker_granularity == "vad" || group.ready(now, pace)) {
    // 提取嵌入 → 比對 → 把 speaker_label 寫進 Event.speaker
}
```

`Event` 結構（`src-tauri/src/realtime.rs`）新增：

```rust
pub struct Event {
    // ...既有欄位
    #[serde(skip_serializing_if = "String::is_empty")]
    pub speaker: String,  // "講者 1" / "阿明" / ""
}
```

### Tauri command

- `diarize_offline(file_path, speaker_model_dir)` → 回傳 `Vec<(u64, u64, String)>`，前端對齊後寫進 `sessionLines`
- `register_speaker(name, embedding: Vec<f32>)` → 存入 SQLite 音色庫
- `list_speakers()` → 回傳 `Vec<String>`（已有名字）
- `delete_speaker(name)` → 移除
- `get_audio_quality()` → 回傳目前的 `AudioQuality`（前端用來決定是否顯示提示條）

### Event 回傳（即時路徑）

`rt://event` payload 的 `RtEvent`（`src/core/stream.ts:269`）增加 `speaker?: string` 欄位；前端在 `publish` 時寫入 `Line.speaker`：

```ts
// src/core/stream.ts publish()
function publish(t: Turn) {
  if (!t.source && !filed(t.target)) return;
  if (t.lineId === undefined) {
    t.lineId = nextId++;
    const row: Line = {
      id: t.lineId,
      source: t.source,
      target: filed(t.target),
      at: t.at,
      ...rowSpan(t),
      parts: [...t.parts],
      speaker: t.speaker ?? "",  // 新增
    };
    // ...
  }
  const row = rowsById.get(t.lineId);
  if (row) {
    row.source = t.source;
    row.target = filed(t.target);
    row.speaker = t.speaker ?? "";  // 新增
    // ...
  }
}
```

### 離線路徑整合點（前端）

檔案轉錄完成後（`close()` 被呼叫、`status` 變 `"closed"` 之前）：

```ts
// src/core/stream.ts
if (settings.mode === "local" && settings.speakerEnabled) {
  const segments = await invoke<(u64, u64, string)[]>("diarize_offline", {
    filePath,
    speakerModelDir: settings.speakerModelPath,
  });
  // 對齊：用 segment 的 [start_ms, end_ms] 匹配 sessionLines 的 rowSpan，覆寫 speaker
  for (const [start, end, label] of segments) {
    for (const row of sessionLines.value) {
      if (row.start != null && row.end != null
          && row.start < end && row.end > start) {
        row.speaker = label;
      }
    }
  }
}
```

## 前端 UI

### 講者顯示格式

| 場景 | 格式 | 未啟用時 |
|---|---|---|
| 串流視窗（主畫面） | 行首 `[阿明]`，顏色按講者編號取固定色相（1→藍、2→綠、3→橙…） | 不顯示行首，維持現行格式 |
| 字幕浮窗（overlay） | `阿明：`（全形冒號；浮窗覆蓋影片，`[ ]` 佔空間太大，用名字＋冒號較乾淨） | 不顯示，維持現行格式 |
| 匯出 TXT | `阿明：今天的會議開始了。`（與浮窗同格式） | 純文字，無前綴 |
| 匯出 SRT | cue 內第一行加 `阿明：`（只加在來源行；翻譯行不加前綴，因為講者標籤屬於來源語言側） | 維持現行格式，不變 |

```
串流視窗：
[阿明]  今天的會議開始了。
[講者 2]  好的，我們先看第一個議程。

字幕浮窗：
阿明：今天的會議開始了。
講者 2：好的，我們先看第一個議程。

TXT：
阿明：今天的會議開始了。
講者 2：好的，我們先看第一個議程。

SRT：
1
00:00:01,000 --> 00:00:03,500
阿明：今天的會議開始了。
今天的会议开始了。
```

### 設定頁新增

- 開關：「辨識講者」（預設關）
- 環境：「現場會議 / 線上會議」（線上時啟動音訊品質偵測）
- 粒度：「每 VAD 窗口（準）/ 每 turn（省算力）」
- 比對閾值（0.50–0.90，預設隨環境：現場 0.80 / 線上 0.70）
- 模型目錄 picker（與 Whisper / SenseVoice 同一套路徑 picker 邏輯）
- 音色庫管理：列表 + 註冊 + 刪除

### 匯出規則

- `exportTxt` / `exportSrt` 在 `Line.speaker` 非空時，來源行前加 `speaker：`（全形冒號）
- 翻譯行不加前綴
- 離線重切後覆寫標籤，匯出用最新標籤
- 未啟用時 `Line.speaker` 為空字串，匯出格式完全不變

## 模型檔下載

| 檔案 | 大小 | 授權 | 用途 |
|---|---|---|---|
| `3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx` | ~28 MB | Apache 2.0 | 即時嵌入提取 + 離線聚類 |
| `3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.int8.onnx` | ~7 MB | Apache 2.0 | 同上（CPU 更快、記憶體省 4 倍） |
| `sherpa-onnx-pyannote-segmentation-3-0/model.onnx` | ~5.7 MB | Apache 2.0 | 離線 diarization 第一階段 |
| `sherpa-onnx-pyannote-segmentation-3-0/model.int8.onnx` | ~1.5 MB | Apache 2.0 | 同上（int8） |

模型檔放 `src-tauri/models/speaker/`（與現有的 `models/sensevoice/`、`models/whisper/` 同一層），用既有的模型目錄 picker 讓用戶選擇或自動下載。

## 假設（待你確認或調整）

1. **cosine 閾值 0.75**：這是一般 speaker verification 的合理起點；實際效果要看語境（會議室 vs. 遠端電話 vs. 同一麥克風距離不同）。預設 0.75，設為可調。
2. **音色庫只存嵌入向量**：不存音訊原件，隱私上較乾淨；缺點是如果同一个人換了麦克风距離很遠，嵌入可能比對不到，需要重新註冊。
3. **離線重切取代即時標籤**：檔案轉錄完後離線 diarization 的標籤比即時更準，直接覆寫；不保留即時標籤做對比。
4. **講者編號穩定性**：即時路徑的「講者 N」是 session 內動態分配的，同一個人跨 session 不會自動認出（除非已註冊進音色庫）。
5. **`OfflineSpeakerDiarization` 是離線 API**：對 1 小時檔案，CPU 上約跑 15–20 分鐘（RTF 0.24）；如果檔案太長需要進度條，或是分塊跑再拼接。

## 不做的範圍（目前）

- 不支援即時聚類（online clustering）——只用嵌入比對，不做流式聚類
- 不支援多人同時說話（overlapping speech）的拆分——pyannote segmentation 對 overlap 有支援但精度有限，先標「同時」不硬拆
- 不支援雲端 API 的講者辨識（本專案的雲端路徑不送音訊，只送轉錄文字）

## 測試

**即時路徑單元測試**

- 嵌入提取：餵一段已知講者的 PCM，assert 提取出的向量維度 = 512，且與同一人另一段的 cosine 相似度 > 0.85
- 音色庫比對：註冊「阿明」嵌入後，餵阿明的 PCM → label = "阿明"；餵陌生人的 PCM → label = "講者 1"（session 內暫存分配）
- 閾值行為：兩段相似度 0.75，閾值 0.80 → 不匹配，分配「講者 N」；閾值 0.70 → 匹配

**離線路徑單元測試**

- 餵兩段不同講者的 WAV 接起來 → `diarize_offline` 回傳至少 2 個時段，標籤不同
- 單人錄音 → 回傳 1 個時段（或全段同一標籤）

**前端顯示測試**

- `Line.speaker = ""` → 匯出 TXT 無前綴；`Line.speaker = "阿明"` → 來源行有 `阿明：`，翻譯行沒有
- SRT：`speaker` 存在時 cue 第一行有前綴；不存在時格式與現行完全相同

**不測試**：模型本身的辨識準確度（依賴模型檔版本）；多人同時說話的重疊分離。

## 風險與決策記錄

| 風險 | 決策 |
|---|---|
| 嵌入模型檔 28 MB 要放哪個目錄 | 跟 Whisper / SenseVoice 同一套路徑 picker，寫進 `settings.speakerModelPath`；沒有 picker 的用戶就啟用開關也正常運作（int8 模型 7 MB，或回退到 CPU float32） |
| `SpeakerEmbeddingManager` 需要管理員，即時路徑每 VAD 窗口都呼叫 | 只呼叫 `extractor.extract(pcm)` + 手動 cosine 比對（不用 manager 的 online 聚類，只用它的比對）；比對在 Rust 側做，不跨 FFI 回前端 |
| pyannote 離線聚類在慢機器上要多久 | 離線路徑顯示進度條（sherpa-onnx 回傳 `num_segments` 作為總量），不阻塞即時字幕；離線重切是可選的，用戶可以跳過 |
| 現場會議嵌入品質好，線上會議網路音訊差 | `speakerEnvironment` 預設隨環境調閾值；線上 + 偵測失敗時顯示提示條但不自動改閾值，讓用戶決定 |
| 同一人跨兩個閾值（線上 → 現場）標籤不一致 | 音色庫是永久的（SQLite），一旦註冊「阿明」就不會變「講者 N」；匿名編號只用在當次 session 內沒註冊過的聲音 |
| 重疊說話（兩句同時） | VAD 窗口內的混合音訊提取嵌入會偏掉；本期不處理，留給 pyannote 離線路徑 |
