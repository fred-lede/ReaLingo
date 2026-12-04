import { reactive, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { load, type Store } from "@tauri-apps/plugin-store";
import { MODEL_QWEN3_8, PRESETS, PROTOCOLS, currentModel, type Vendor, type VoiceList } from "./languages";
import { migrateGlossary, type GlossaryEntry } from "./glossary";
import type { TranscriptStyle } from "./convert";

/** Only the regions that serve the LiveTranslate models — see `config::Region` in Rust. */
export type Region = "beijing" | "singapore";

/** Model Studio's region id: part of every console link. */
export const REGION_ID: Record<Region, string> = { beijing: "cn-beijing", singapore: "ap-southeast-1" };
export type Theme = "system" | "light" | "dark";
/** Which language the UI text is drawn in; "system" follows `navigator.language`.
 *  Affects interface strings only, never what gets translated. */
export type UiLang = "system" | "zh" | "zh-TW" | "en";
export type SubMode = "both" | "target" | "source";
export type SubAlign = "left" | "center" | "right";

/** Where the overlay was last parked, in physical pixels. Null until it is first moved. */
export interface SubRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** Font sizes of the two rows in the main window's translation stream, in px. */
export interface StreamStyle {
  srcSize: number;
  tgtSize: number;
}

/** What the two stream sliders are allowed to reach; also clamps a hand-edited config. */
export const STREAM_SIZE = { min: 10, max: 32 } as const;

/** The same for the overlay's two sliders. Wide: it sits over video, so small is common. */
export const SUB_SIZE = { min: 12, max: 72 } as const;

export interface SubtitleStyle {
  /** Phone overlay width as a percentage of the display. */
  mobileWidth: number;
  show: boolean;
  mode: SubMode;
  opacity: number; // background alpha, 0..1
  /** The overlay's two rows, sized independently in px. */
  srcSize: number;
  tgtSize: number;
  color: string; // translation
  srcColor: string; // source transcript
  outline: boolean;
  align: SubAlign;
  /** Not style, but it travels with it: the overlay reports it, the main window stores it. */
  rect: SubRect | null;
  /** true: wrap and grow the window to the text. false: one line per row, tail-aligned. */
  grow: boolean;
  locked: boolean; // click-through
}

/**
 * The message format, which follows the protocol rather than the vendor: Qwen3.8 speaks a
 * different schema from Qwen3/3.5. Model and URL are free-form on top of it.
 */
export type Protocol = "qwen35" | "qwen38" | "openai" | "gemini" | "volc" | "baidu";
export type ExecutionMode = "remote" | "local";
export type TranslationPace = "fast" | "complete";
export type RecordingFormat = "wav" | "mp3";

/** Where each vendor's key lives. A key belongs to the account, not the protocol. */
const KEY_FIELD = { qwen: "apiKey", openai: "openaiKey", gemini: "geminiKey", volc: "volcKey", baidu: "baiduAppKey" } as const;
const keyField = (p: Protocol) => KEY_FIELD[PROTOCOLS[p].vendor];
/** One protocol per credential-store slot, for the loops that visit every key once. */
const KEY_SLOTS = ["qwen35", "openai", "gemini", "volc", "baidu"] as const;

export interface Settings {
  mode: ExecutionMode;
  transcribeOnly: boolean;
  /** How to show the transcript's own script: "system" follows the UI, else the pick. */
  transcriptStyle: TranscriptStyle;
  translationPace: TranslationPace;
  whisperModelPath: string;
  sensevoiceModelPath: string;
  /** "whisper" | "sensevoice"; empty = whatever has a model path set. */
  asrEngine: "" | "whisper" | "sensevoice";
  translationModelPath: string;
  protocol: Protocol;
  apiKey: string;
  openaiKey: string;
  geminiKey: string;
  volcKey: string;
  /** Baidu authenticates with a pair per application, both sent in the START frame. */
  baiduAppId: string;
  baiduAppKey: string;
  /** Empty: the protocol's default endpoint. */
  url: string;
  /** What each protocol / vendor was last set to, restored when switching back to it. */
  savedModels: Partial<Record<Protocol, string>>;
  savedUrls: Partial<Record<Vendor, string>>;
  /** The voice last picked from each voice list; the lists share `voice`. */
  savedVoices: Partial<Record<VoiceList, string>>;
  workspaceId: string;
  region: Region;
  sourceLang: string;
  targetLang: string;
  model: string;
  /** Off by default: translations are private, so nothing hits the disk unless asked. */
  history: boolean;
  /** Which live paths a session listens to. Both on is the meeting case: the microphone
   *  hears us, system audio hears the far end, and the two are mixed into one stream. */
  capMic: boolean;
  capSystem: boolean;
  /** Each path remembers its own endpoint, so the pair from last time comes back. */
  capMicDevice: string;
  capSystemDevice: string;
  /** Save the full microphone input as one file per run. */
  recordMic: boolean;
  /** Save the captured system audio as one file per run. */
  recordSystem: boolean;
  recordFormat: RecordingFormat;
  /** Legacy hotwords are migrated into glossary when saved settings load. */
  hotwords: Record<string, string>;
  glossary: GlossaryEntry[];
  /** The ASR model the server reported at the last connection. Server-side choice. */
  lastServerAsr: string;
  /** Cloud ASR model override; "" leaves it the protocol's own. Only some payloads have one. */
  asrModel: string;
  /** Read the translation aloud. Only takes effect where `canSpeak` allows it. */
  speak: boolean;
  voice: string;
  /** Phone only: "" follows the system; built-in kinds or a device|... identifier select an output. */
  output: string;
  /** Chinese<->English both ways in one session, where the protocol can (`twoWay`). */
  twoWay: boolean;
  theme: Theme;
  uiLang: UiLang;
  /** Phone only: keep the screen awake while a session runs (FLAG_KEEP_SCREEN_ON). */
  keepScreenOn: boolean;
  sub: SubtitleStyle;
  stream: StreamStyle;
  /** Speaker diarization: opt-in, off by default. */
  speakerEnabled: boolean;
  /** "on-site" (same mic, stable) or "online" (remote audio, compressed). */
  speakerEnvironment: "on-site" | "online";
  /** "vad" = extract per VAD window (accurate); "turn" = per complete sentence (cheaper). */
  speakerGranularity: "vad" | "turn";
  /** Cosine similarity threshold for matching against the voiceprint library. */
  speakerThreshold: number;
  /** Directory containing the 3dspeaker embedding model files. */
  speakerModelPath: string;
}

export const settings = reactive<Settings>({
  mode: "remote",
  transcribeOnly: false,
  transcriptStyle: "system",
  translationPace: "fast",
  whisperModelPath: "",
  sensevoiceModelPath: "",
  asrEngine: "",
  translationModelPath: "",
  protocol: "qwen38",
  apiKey: "",
  openaiKey: "",
  geminiKey: "",
  volcKey: "",
  baiduAppId: "",
  baiduAppKey: "",
  url: "",
  savedModels: {},
  savedUrls: {},
  savedVoices: {},
  workspaceId: "",
  region: "beijing",
  sourceLang: "auto",
  targetLang: "en",
  model: MODEL_QWEN3_8,
  history: false,
  capMic: true,
  capSystem: false,
  capMicDevice: "",
  capSystemDevice: "",
  recordMic: false,
  recordSystem: false,
  recordFormat: "wav",
  hotwords: {},
  glossary: [],
  lastServerAsr: "",
  asrModel: "",
  speak: false,
  voice: "Tina",
  output: "",
  twoWay: false,
  theme: "system",
  uiLang: "system",
  keepScreenOn: true,
  speakerEnabled: false,
  speakerEnvironment: "on-site",
  speakerGranularity: "vad",
  speakerThreshold: 0.45,
  speakerModelPath: "",
  sub: {
    mobileWidth: 88,
    show: false,
    mode: "both",
    opacity: 0.5,
    srcSize: 19,
    tgtSize: 30,
    color: "#ffffff",
    srcColor: "#a8c0dd",
    outline: true,
    align: "center",
    rect: null,
    grow: true,
    // Default to click-through: an always-on-top overlay otherwise eats every click inside
    // its window rect, transparent parts included. Turn it off to reposition the bar.
    locked: true,
  },
  stream: {
    srcSize: 13,
    tgtSize: 16,
  },
});

/** Keeps a size inside the slider's range — a hand-edited file can hold anything. */
const streamSize = (n: unknown, fallback: number) => {
  const v = Number(n);
  if (!Number.isFinite(v)) return fallback;
  return Math.min(STREAM_SIZE.max, Math.max(STREAM_SIZE.min, Math.round(v)));
};

const subSize = (n: unknown, fallback: number) => {
  const v = Number(n);
  if (!Number.isFinite(v)) return fallback;
  return Math.min(SUB_SIZE.max, Math.max(SUB_SIZE.min, Math.round(v)));
};

const FILE = "settings.json";
const KEY = "settings";
let store: Store | null = null;

/**
 * Whether the API key lives in the OS credential store. False only where there is none —
 * Linux without a Secret Service provider — and then it stays in settings.json as before.
 */
export const keyringOk = ref(true);

/** Load persisted settings; afterwards every change is written back automatically. */
export async function initSettings(persist = true) {
  store = await load(FILE, { autoSave: 200 });
  const saved = await store.get<Partial<Settings>>(KEY);
  if (saved) {
    Object.assign(settings, saved, {
      sub: { ...settings.sub, ...(saved.sub ?? {}) },
      stream: { ...settings.stream, ...(saved.stream ?? {}) },
    });
    settings.glossary = migrateGlossary(saved);
    // Saved before the protocol was a setting: the model was what picked the 3.8 schema. With
    // no model saved either there was no choice to keep, and the new defaults stand as a pair.
    if (!saved.protocol && saved.model) settings.protocol = saved.model === MODEL_QWEN3_8 ? "qwen38" : "qwen35";
    // 0.80 was the shipped default, and measured on this model it separates about 97% of one
    // voice's own two-second windows — the same person came out as many speakers. A saved copy
    // of that default is not a choice, so it moves to the value the measurement supports.
    if (saved.speakerThreshold === 0.8) settings.speakerThreshold = 0.45;
    // A preset that has since moved on carries its saved config with it. The mapping lives in
    // languages.ts, beside the presets, so nothing here has to know a protocol.
    settings.model = currentModel(settings.protocol, settings.model);
    for (const protocol of Object.keys(settings.savedModels) as Protocol[]) {
      const savedModel = settings.savedModels[protocol];
      if (savedModel) settings.savedModels[protocol] = currentModel(protocol, savedModel);
    }
    // The desktop's old UI-language toggle lived in localStorage; a user who ever pressed it
    // keeps that explicit choice rather than falling back to "follow system".
    const legacy = localStorage.getItem("locale");
    if (!saved.uiLang && (legacy === "zh" || legacy === "en")) settings.uiLang = legacy;
    // Before Traditional Chinese existed the toggle only wrote "zh"/"en" and every Chinese
    // system rendered Simplified — a saved "zh" meant "Chinese", not "Simplified". On a
    // zh-Hant system re-read it as "follow system" once, so an existing install opens in
    // Traditional; the marker keeps a later, deliberate 简体 pick from being undone.
    if (
      settings.uiLang === "zh" &&
      /-(TW|HK|MO)|Hant/i.test(navigator.language) &&
      !localStorage.getItem("ui-lang-hant")
    ) {
      settings.uiLang = "system";
      localStorage.setItem("ui-lang-hant", "1");
    }
    // Before the two rows were sized separately, the bar had one `fontSize` and the source
    // line was 0.62em of it. Carry that pair over so an existing install looks unchanged.
    const oldSub = saved.sub as (Partial<SubtitleStyle> & { fontSize?: number }) | undefined;
    if (oldSub && oldSub.srcSize == null && oldSub.tgtSize == null && oldSub.fontSize != null) {
      settings.sub.srcSize = Math.round(oldSub.fontSize * 0.62);
      settings.sub.tgtSize = oldSub.fontSize;
    }
    // The spread above carried the dead key into the live object, which would write it
    // back to the file on every save — drop it once, here.
    delete (settings.sub as { fontSize?: number }).fontSize;
  }
  settings.stream.srcSize = streamSize(settings.stream.srcSize, 13);
  if (settings.recordFormat !== "mp3") settings.recordFormat = "wav";
  settings.stream.tgtSize = streamSize(settings.stream.tgtSize, 16);
  settings.sub.srcSize = subSize(settings.sub.srcSize, 19);
  settings.sub.tgtSize = subSize(settings.sub.tgtSize, 30);

  keyringOk.value = (await invoke<{ keyring: boolean }>("platform")).keyring;
  if (keyringOk.value) {
    // Anything still in the file is from a build that predates the credential store (or a
    // hand-edited config). Move it across and blank it out — leaving the plaintext copy
    // behind would make the whole exercise pointless.
    for (const protocol of KEY_SLOTS) {
      const field = keyField(protocol);
      if (settings[field]) await invoke("set_api_key", { protocol, key: settings[field] });
      else settings[field] = await invoke<string>("get_api_key", { protocol });
    }
  }

  applyTheme();
  if (persist) {
    watch(settings, (v) => void store?.set(KEY, persistable(v)), { deep: true });
    if (keyringOk.value) {
      for (const protocol of KEY_SLOTS) {
        watch(() => settings[keyField(protocol)], (key) => saveApiKey(protocol, key));
      }
    }
  }
  watch(() => settings.theme, applyTheme);
}

/** The key of the protocol in use — the one a session will actually send. */
export function activeKey(): string {
  return settings[keyField(settings.protocol)];
}

/**
 * A model belongs to one protocol and a URL to one vendor (the two Qwens share an endpoint),
 * so each is put away on the way out and brought back on return: a round trip through
 * another protocol no longer loses a custom model or proxy address. The desktop settings
 * sheet and the phone's provider drawer both drive this, hence it lives beside the settings
 * rather than inside either component.
 */
export function switchProtocol(to: Protocol): boolean {
  const from = settings.protocol;
  if (to === from) return false;
  settings.savedModels[from] = settings.model;
  settings.savedUrls[PROTOCOLS[from].vendor] = settings.url;
  settings.protocol = to;
  settings.model = settings.savedModels[to] ?? PRESETS[to][0].id;
  settings.url = settings.savedUrls[PROTOCOLS[to].vendor] ?? "";
  return true;
}

export function setActiveKey(key: string) {
  settings[keyField(settings.protocol)] = key;
}

/** What goes to settings.json — never an API key once the credential store holds it. */
function persistable(v: Settings) {
  const plain = JSON.parse(JSON.stringify(v)) as Settings;
  if (keyringOk.value) for (const field of Object.values(KEY_FIELD)) plain[field] = "";
  return plain;
}

// Debounced: one credential-store write per pause, not one per keystroke.
const keyTimers: Partial<Record<Protocol, number>> = {};
function saveApiKey(protocol: Protocol, key: string) {
  clearTimeout(keyTimers[protocol]);
  keyTimers[protocol] = window.setTimeout(() => void invoke("set_api_key", { protocol, key }), 400);
}

const dark = window.matchMedia("(prefers-color-scheme: dark)");
dark.addEventListener("change", applyTheme);

/** The theme actually in effect, with "system" already resolved. */
export const resolvedTheme = ref<"light" | "dark">("light");

export function applyTheme() {
  resolvedTheme.value = settings.theme === "system" ? (dark.matches ? "dark" : "light") : settings.theme;
  document.documentElement.dataset.theme = resolvedTheme.value;
}
