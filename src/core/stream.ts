import { ref, reactive, toRaw } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
// `t` is a Turn everywhere in this file, so the translator comes in under another name.
import { locale, t as msg } from "./i18n";
import { settings, type RecordingFormat } from "./store";
import { convertTarget, convertTranscript, ensureTraditional, wantsTraditional } from "./convert";
import { langName } from "./languages";
import { sideLabel, speakerLabel } from "./speaker-picker";
import { emptyLocalDiagnostics, updateLocalDiagnostics } from "./local-diagnostics";
import { pathsHint, type PathsHint } from "./source";

export interface SourcePart {
  startMs: number;
  endMs: number;
  text: string;
}

/** A stretch of the input audio, ms from its start. Either end may be unknown. */
export interface Span {
  start?: number;
  end?: number;
}

/** A row of the stream. Its span is absent on history written before spans were recorded. */
export interface Line extends Span {
  id: number;
  source: string;
  target: string;
  /** Wall-clock arrival, ms since the epoch. */
  at: number;
  parts?: SourcePart[];
  /** Who spoke this line: "阿明" / "講者 2" / undefined when diarization is off. */
  speaker?: string;
  /**
   * Which stretch of audio behind that name, so clicking the name can offer it as a voice
   * sample. Only set while the session lives; the backend forgets the audio after ~2 minutes.
   */
  speakerSegment?: number;
  /** Which capture path spoke this line, when the session records both of them. */
  side?: "near" | "far";
}

/** `stopping`: input has ended, the last sentence is still on its way. */
export type Status = "idle" | "connecting" | "connected" | "stopping" | "closed" | "error";

export const lines = ref<Line[]>([]);
/**
 * Every row of this session, including the ones the visible window has scrolled past. The
 * screen renders `lines` (the last 500); an export writes this, so a file is never a truncated
 * middle of what the user heard.
 */
export const sessionLines = ref<Line[]>([]);
/**
 * The sentence currently in flight. `*Stash` holds the model's unconfirmed tail — the
 * server re-sends the full confirmed text plus a tentative continuation on every frame,
 * so these are assignments, never concatenations.
 */
export const current = reactive({ source: "", sourceStash: "", target: "", targetStash: "", speakerSegment: 0, speaker: "", side: "" as string });
/** Source language the model detected, when `sourceLang` is "auto". */
export const detectedLang = ref("");
export const status = ref<Status>("idle");
export const errorMsg = ref("");
/** Non-fatal server notices (e.g. "previous turn is still processing"); auto-clears. */
export const warnMsg = ref("");
let warnTimer: number | undefined;
export const speaking = ref(false);
export const fileProgress = ref<{ sent: number; total: number | null } | null>(null);
/** Raw server frames, newest last — the diagnostics drawer. */
export const rawLog = ref<unknown[]>([]);
export const localDiagnostics = ref(emptyLocalDiagnostics());
/**
 * Why a two-source session's rows look the way they do: recognised per path, or summed because
 * both paths are one device. Set by the frame capture sends when it starts, empty otherwise.
 */
export const pathsNote = ref<PathsHint>("");
export const audioMs = ref(0);
export const lastServerEvent = ref("");
export const lastServerError = ref("");
export const connectionPhase = ref("");
let runGeneration = 0;
/** Recover lifecycle/diagnostics when a mobile WebView misses an event after resume. */
export async function pollHealth() {
  if (!isRunning()) return;
  const generation = runGeneration;
  const health = await invoke<{ status: Status; phase: string; audioMs: number; serverEvent: string; error: string }>("session_health");
  if (generation !== runGeneration || !health?.status || !isRunning()) return;
  connectionPhase.value = health.phase;
  audioMs.value = health.audioMs;
  lastServerEvent.value = health.serverEvent;
  if (health.error) { lastServerError.value = health.error; errorMsg.value = health.error; }
  if (status.value === "stopping" && (health.status === "connecting" || health.status === "connected")) return;
  status.value = health.status;
  if (!isRunning()) { flush(); speaking.value = false; }
}
let nextId = 1;
/** Row by id: a turn patches its own row even after the visible window has dropped it. */
const rowsById = new Map<number, Line>();
/** Rows the stream panel renders. The export is not bound by it. */
const VISIBLE_ROWS = 500;

/**
 * The history file this run is appending to, "" when history is off. Written as JSONL: one
 * meta line, then one line per sentence. See src-tauri/src/history.rs.
 */
let sessionId = "";

/** The id the live session's history file uses — "" when history is off. The speaker sheet
 * needs it to attach a recording name or a name mapping to the session that is still running. */
export function currentSessionId(): string {
  return sessionId;
}

/**
 * Anonymous label -> the name the user gave it this session. History stores the label with
 * each line and this map once per session, so a session saved before a rename still reads
 * the new name, and one saved after needs no rewriting.
 */
const renames = new Map<string, string>();

/** Non-fatal notices: shown for a few seconds, then gone. The session keeps running. */
function warn(text: string) {
  warnMsg.value = text;
  window.clearTimeout(warnTimer);
  warnTimer = window.setTimeout(() => (warnMsg.value = ""), 6000);
}

/**
 * Fire and forget: a disk that will not take the line must not stall the subtitle. It does
 * have to be said, though — otherwise the run looks recorded and is not.
 */
function record(
  cmd: "history_open" | "history_append" | "history_set_speaker_names" | "history_set_paths",
  args: object,
) {
  if (!sessionId) return;
  void invoke(cmd, { id: sessionId, ...args }).catch((e) => {
    sessionId = "";
    warn(`${msg("historyFailed")} ${e}`);
  });
}

/**
 * One turn of speech: its transcript and its translation, which arrive as two independent
 * streams and finish at different times — in practice the translation is done first and
 * the transcript lands seconds later, while the *next* turn is already streaming. Keyed by
 * the assistant item id the server puts on every translation frame; transcripts carry the
 * input item's id instead, which a `link` event maps onto this key.
 */
interface Turn {
  key: string;
  input: string;
  source: string;
  parts: SourcePart[];
  sourceStash: string;
  target: string;
  targetStash: string;
  sourceDone: boolean;
  targetDone: boolean;
  at: number;
  /** Where the server says this turn sits in the audio, when it says. */
  server: Span;
  /** Fallback: the audio clock when this turn's text first and last arrived. */
  heard: Span;
  /** Set once the turn has a row in `lines`; the row is patched in place afterwards. */
  lineId?: number;
  /** Who spoke this turn, when speaker diarization is on. */
  speaker?: string;
  /** The audio behind that label, while the backend still holds it. */
  speakerSegment?: number;
  /** Which capture path spoke this turn; a fact of its own, never renamed with a speaker. */
  side?: "near" | "far";
}

const turns = new Map<string, Turn>();
/** Input item id -> turn key, from the server's `link` event. */
const byInput = new Map<string, string>();
/** Input item id -> where speech_started / speech_stopped put it, until a turn claims it. */
const spokenAt = new Map<string, Span>();

/** Stretches `into` to cover `from`: the earliest start, the latest end. */
function widen(into: Span, from: Span) {
  if (from.start != null) into.start = Math.min(into.start ?? from.start, from.start);
  if (from.end != null) into.end = Math.max(into.end ?? from.end, from.end);
}

/** The server's timing for this event, as a span. */
const spanOf = (e: RtEvent): Span => ({ start: e.startMs, end: e.endMs });

/** Times a turn from one of its events: the server's span, and the clock when it arrived. */
function timeTurn(t: Turn, e: RtEvent) {
  widen(t.server, spanOf(e));
  if (e.atMs != null) {
    t.heard.start ??= e.atMs;
    t.heard.end = e.atMs;
  }
}

/** What a turn's row shows: the server's timing where it gave one, else when it was heard. */
const rowSpan = (t: Turn): Span => ({ start: t.server.start ?? t.heard.start, end: t.server.end ?? t.heard.end });

const oldestTurn = () => turns.values().next().value as Turn | undefined;
const newestTurn = () => [...turns.values()].pop();

function turnFor(key: string): Turn {
  let t = turns.get(key);
  if (!t) {
    t = {
      key,
      input: "",
      source: "",
      parts: [],
      sourceStash: "",
      target: "",
      targetStash: "",
      sourceDone: false,
      targetDone: false,
      at: Date.now(),
      server: {},
      heard: {},
    };
    turns.set(key, t);
    // A turn whose transcript never arrives would sit here forever. Two or three are open
    // at once in normal speech; well past that, the oldest is never coming back.
    // Local translations can trail ASR by more than eight turns; keep their source rows
    // until the translation worker answers or the session closes.
    if (settings.mode !== "local" && turns.size > 8) close(oldestTurn()!);
  }
  return t;
}

/**
 * 僅轉錄 in either mode: a cloud endpoint still answers with a translation (its payload has to
 * name a target language), so the switch drops it here instead of at every viewer — nothing the
 * stream window, the overlay, history or an export can read ever carries it.
 */
const filed = (text: string) => settings.transcribeOnly ? "" : text;

/** Show it in the stream as soon as there is something to show, then keep the row current. */
function publish(t: Turn) {
  if (!t.source && !filed(t.target)) return;
  if (t.lineId === undefined) {
    t.lineId = nextId++;
    const row: Line = { id: t.lineId, source: t.source, target: filed(t.target), at: t.at, ...rowSpan(t), parts: [...t.parts], ...(t.speaker ? { speaker: t.speaker } : {}), ...(t.speakerSegment ? { speakerSegment: t.speakerSegment } : {}), ...(t.side ? { side: t.side } : {}) };
    rowsById.set(t.lineId, row);
    sessionLines.value.push(row);
    lines.value.push(row);
    if (lines.value.length > VISIBLE_ROWS) lines.value.splice(0, lines.value.length - VISIBLE_ROWS);
    return;
  }
  // Looked up by id, not in `lines`: the window is only the tail of the session, and a turn
  // whose row has scrolled out still has to be finished.
  const row = rowsById.get(t.lineId);
  if (row) {
    row.source = t.source;
    row.target = filed(t.target);
    Object.assign(row, rowSpan(t));
    row.parts = [...t.parts];
    if (t.speaker) row.speaker = t.speaker;
    if (t.speakerSegment) row.speakerSegment = t.speakerSegment;
    if (t.side) row.side = t.side;
  }
}

/** Both halves are final: the row is complete, so this is the one version worth keeping. */
function settle(t: Turn) {
  if (!t.sourceDone || !t.targetDone) return;
  close(t);
}

function close(t: Turn) {
  publish(t);
  if (t.source || filed(t.target)) {
    record("history_append", {
      entry: {
        at: t.at,
        source: t.source,
        target: filed(t.target),
        ...rowSpan(t),
        ...(t.parts.length ? { parts: t.parts } : {}),
        // The label as heard: history resolves it through the session's mapping, which is how
        // a rename reaches a session that was saved before it happened.
        ...(t.speaker ? { speaker: t.speaker } : {}),
        ...(t.side ? { side: t.side } : {}),
      },
    });
  }
  turns.delete(t.key);
  if (t.input) {
    byInput.delete(t.input);
    spokenAt.delete(t.input);
  }
  syncCurrent();
}

function flush() {
  for (const t of [...turns.values()]) close(t);
}

/**
 * `current` is what the subtitle window and the live row render. It mirrors the newest
 * turn — the one still being spoken — so the overlay never waits on a transcript that is
 * still catching up with a turn the user has already finished saying.
 */
function syncCurrent() {
  const t = newestTurn();
  current.source = t?.source ?? "";
  current.sourceStash = t?.sourceStash ?? "";
  current.target = settings.transcribeOnly ? "" : t?.target ?? "";
  current.speaker = t?.speaker ?? "";
  current.speakerSegment = t?.speakerSegment ?? 0;
  current.side = t?.side ?? "";
  current.targetStash = settings.transcribeOnly ? "" : t?.targetStash ?? "";
}

/** Drops every open turn; `current` follows, since it only ever mirrors the newest one. */
function resetTurns() {
  turns.clear();
  byInput.clear();
  spokenAt.clear();
  syncCurrent();
}

interface RtEvent {
  kind: "status" | "target" | "source" | "link" | "speech" | "error" | "warn" | "progress" | "audio" | "phase";
  text: string;
  stash: string;
  lang: string;
  /** Turn id: the assistant item for translations, the input item for transcripts. */
  id: string;
  done: boolean;
  startMs?: number;
  endMs?: number;
  atMs?: number;
  /** The ASR model the server is transcribing with, when it says. */
  asrModel?: string;
  /** Who spoke this line, when speaker diarization is on. */
  speaker?: string;
  /** The audio behind that name, id of a row in the backend's short segment table. */
  speakerSegment?: number;
  /** Which capture path the audio came from: the microphone or the machine's own output. */
  side?: "near" | "far";
}

const eventsReady = listen<RtEvent>("rt://event", ({ payload: e }) => {
  // The server names the ASR model it is transcribing with. It is the server's choice,
  // so this is kept for the settings sheet to show, not something we asked for.
  if (e.asrModel) settings.lastServerAsr = e.asrModel;
  switch (e.kind) {
    case "phase": connectionPhase.value = e.text; break;
    case "audio": {
      const sent = Number(e.text);
      if (Number.isFinite(sent) && sent >= 0) audioMs.value = sent;
      break;
    }
    case "status":
      if (e.text === "connecting" && status.value !== "stopping") status.value = "connecting";
      else if (e.text === "connected" && status.value !== "stopping") status.value = "connected";
      else if (e.text === "closed") {
        flush();
        speaking.value = false;
        if (status.value !== "error") status.value = "closed";
      }
      break;
    // Arrives before either stream for the turn, so the transcript always has a home.
    case "link": {
      byInput.set(e.text, e.id);
      turnFor(e.id).input = e.text;
      const spoken = spokenAt.get(e.text);
      if (spoken) widen(turnFor(e.id).server, spoken);
      break;
    }
    case "source": {
      // Falling back to the newest turn keeps a transcript that outran its link visible
      // rather than silently dropped.
      const key = byInput.get(e.id) ?? newestTurn()?.key;
      if (!key) break;
      const t = turnFor(key);
      timeTurn(t, e);
      // The local ASR reports the span of the group as it grows, and the fragments one
      // sentence was assembled from. A remote protocol's span is the sentence's own, not
      // fragments, so it stays out of `parts`.
      if (settings.mode === "local" && e.startMs !== undefined && e.endMs !== undefined) {
        const partText = e.text.startsWith(t.source) ? e.text.slice(t.source.length).replace(/^\n/, "") : e.text;
        t.parts.push({ startMs: e.startMs, endMs: e.endMs, text: partText });
      }
      t.source = e.text;
      t.sourceStash = e.done ? "" : e.stash;
      if (e.speaker) t.speaker = e.speaker;
      if (e.speakerSegment) t.speakerSegment = e.speakerSegment;
      if (e.side) t.side = e.side;
      if (e.lang) detectedLang.value = e.lang;
      speaking.value = !e.done;
      if (e.done) t.sourceDone = true;
      // Live row from the moment the transcript has text, whatever the mode:
      // the user is hearing what is being said now, and the translation
      // fills the row in when it arrives.
      publish(t);
      if (settings.mode === "local" && settings.transcribeOnly && e.done) t.targetDone = true;
      syncCurrent();
      settle(t);
      break;
    }
    case "target": {
      const t = turnFor(e.id);
      timeTurn(t, e);
      t.target = e.text;
      t.targetStash = e.done ? "" : e.stash;
      speaking.value = !e.done;
      if (e.done) t.targetDone = true;
      // The row already exists from the transcript (or now, when the answer
      // beats it — the row is blank but the model has already answered): keep
      // it current either way, no need to wait for the final flag to show it.
      publish(t);
      syncCurrent();
      settle(t);
      break;
    }
    case "speech": {
      speaking.value = e.text === "start";
      if (!e.id) break;
      // Usually ahead of the link that names its turn; held until then.
      const spoken = spokenAt.get(e.id) ?? {};
      widen(spoken, spanOf(e));
      spokenAt.set(e.id, spoken);
      const key = byInput.get(e.id);
      if (key) widen(turnFor(key).server, spoken);
      break;
    }
    case "progress":
      if (e.text === "done") fileProgress.value = null;
      else {
        const [sent, total] = e.text.split("/");
        fileProgress.value = { sent: Number(sent), total: total === "?" ? null : Number(total) };
      }
      break;
    case "warn":
      lastServerError.value = e.text;
      // The session is still alive — say so and keep streaming.
      warn(e.text);
      break;
    case "error":
      lastServerError.value = e.text;
      errorMsg.value = e.text;
      status.value = "error";
      break;
  }
});
const rawReady = listen("rt://raw", ({ payload }) => {
  localDiagnostics.value = updateLocalDiagnostics(localDiagnostics.value, payload);
  const frame = payload as { type?: string; mode?: string; reason?: string | null } | null;
  if (frame?.type === "local.paths") {
    // One word carries the reason: a pair mixed because it is one device is not the same as a
    // cloud session being mixed by design, and a reopened session should say which it was.
    const mode = frame.mode === "dual" ? "dual" : frame.reason === "same-endpoint" ? "same-endpoint" : "mixed";
    pathsNote.value = pathsHint(mode);
    record("history_set_paths", { mode });
  }
  if (payload && typeof payload === "object" && "type" in payload && typeof payload.type === "string") lastServerEvent.value = payload.type;
  rawLog.value.push(payload);
  if (rawLog.value.length > 300) rawLog.value.splice(0, rawLog.value.length - 300);
});

/** What a session listens to: one endpoint, the microphone and system audio together, or a file. */
export type Source =
  | { kind: "device"; id: string; record?: boolean; format?: RecordingFormat }
  | { kind: "mix"; micId: string; sysId: string; record?: boolean; format?: RecordingFormat }
  | { kind: "file"; path: string };

/**
 * The user said who: every line that read `from` now reads `to`, in the visible window and in
 * the whole session, plus the live row. The mapping goes to history with it, because a line
 * keeps the label it arrived with.
 */
export function renameSpeakerLines(from: string, to: string): void {
  if (!from || from === to) return;
  // What was already renamed to `from` follows the new name: history stores one hop per label,
  // so 講者 1 -> 王總 -> 李總 has to end as 講者 1 -> 李總, not a chain the reader walks twice.
  for (const [label, named] of [...renames]) if (named === from) renames.set(label, to);
  renames.set(from, to);
  for (const row of [...lines.value, ...sessionLines.value]) if (row.speaker === from) row.speaker = to;
  if (current.speaker === from) current.speaker = to;
  record("history_set_speaker_names", { names: Object.fromEntries(renames) });
}

/** What this session has been told, for the sheet or a test. */
export function speakerRenames(): Record<string, string> {
  return Object.fromEntries(renames);
}

/** Clears the panel and the export together: what is gone from the screen is gone from the file. */
export function clearStream() {
  renames.clear();
  pathsNote.value = "";
  lines.value = [];
  sessionLines.value = [];
  rowsById.clear();
  rawLog.value = [];
}

/** `speak` is decided by the caller: whether the setting may take effect for this source. */
export async function start(source: Source, speak: boolean) {
  runGeneration++;
  renames.clear(); // a new session gets its own anonymous labels; last session's names must not follow
  connectionPhase.value = "capture";
  errorMsg.value = "";
  warnMsg.value = "";
  lines.value = [];
  sessionLines.value = [];
  rowsById.clear();
  detectedLang.value = "";
  pathsNote.value = "";
  resetTurns();
  rawLog.value = [];
  // Per-session counters reset; the backend answers carry over — the models
  // did not change under us, so "detecting" would be a lie.
  localDiagnostics.value = {
    ...emptyLocalDiagnostics(),
    asrBackend: localDiagnostics.value.asrBackend,
    translationBackend: localDiagnostics.value.translationBackend,
  };
  audioMs.value = 0;
  lastServerEvent.value = "";
  lastServerError.value = "";
  fileProgress.value = null;
  status.value = "connecting";
  // The id is the file name, so it has to survive as a plain slug — and being an ISO
  // timestamp it also sorts chronologically for free.
  sessionId = settings.history ? new Date().toISOString().replace(/[:.]/g, "-") : "";
  record("history_open", {
    meta: {
      v: 1,
      at: Date.now(),
      source: settings.sourceLang,
      target: settings.transcribeOnly ? "" : settings.targetLang,
      model: settings.mode === "local"
        ? (settings.transcribeOnly ? settings.whisperModelPath : settings.translationModelPath).split(/[\\/]/).pop() || "Local"
        : settings.model,
      kind: source.kind,
    },
  });
  try {
    await Promise.all([eventsReady, rawReady]);
    await invoke("start_stream", { settings: { ...toRaw(settings), speak }, source, targetLanguageName: langName(settings.targetLang, "en") });
  } catch (e) {
    errorMsg.value = String(e);
    lastServerError.value = String(e);
    status.value = "error";
  }
}

/**
 * Ends input and waits: the server is still finishing the last sentence, and the `closed`
 * status that settles everything arrives once it has. Set before the call, so a `closed`
 * that beats the round trip still wins.
 */
export async function stop() {
  if (status.value !== "error") status.value = "stopping";
  await invoke("stop_stream");
  await pollHealth();
}

export const isRunning = () =>
  status.value === "connecting" || status.value === "connected" || status.value === "stopping";

/**
 * A source line as the screen shows it. ASR writes Simplified and the transcript-script
 * setting converts at display time; an export is written the same way so the file says what
 * the user read. The translation carries its own rule: a 繁體中文 target is written Traditional
 * here too, because models answer in whichever Chinese they feel like.
 */
const asShown = (text: string) => convertTranscript(text, settings.transcriptStyle, locale.value);

/**
 * What a line contributes to a file: the same lines the subtitle overlay shows. In target-only
 * mode a row the engine never translated has nothing on its right half, so its transcript is
 * what was on screen; a row with neither is left out rather than exported as an empty cue.
 */
/**
 * What a line contributes to a file: the same lines the subtitle overlay shows. In target-only
 * mode a row the engine never translated has nothing on its right half, so its transcript is
 * what was on screen; a row with neither is left out rather than exported as an empty cue.
 */
function shownLines(line: Line, targetLang = settings.targetLang): string[] {
  const mode = settings.sub?.mode ?? "both";
  // The label belongs to the line, not to whichever half the mode happens to show: 僅譯文 has no
  // source line to carry it, and the speaker used to vanish from the file with the transcript.
  // It prefixes one line only — never the transcript and its translation both.
  const who = speakerLabel(line.speaker, msg) || sideLabel(line.side, msg);
  const label = who ? `${who}：` : "";
  const heard = asShown(line.source);
  const src = heard ? `${label}${heard}` : "";
  const target = filed(convertTarget(line.target, targetLang));
  if (mode === "target") return target ? [`${label}${target}`] : src ? [src] : [];
  if (mode === "source") return src ? [src] : [];
  return [src, target].filter(Boolean);
}

export function exportTxt(rows: Line[] = sessionLines.value, targetLang = settings.targetLang): string {
  return rows.map((l) => shownLines(l, targetLang).join("\n")).filter(Boolean).join("\n\n");
}

/**
 * SRT timings are the line's place in the input audio — exact where the server reports it,
 * otherwise when its text arrived on the audio's clock (late by the model's latency). History
 * written before that was recorded falls back to wall-clock arrival, counted from the earliest line.
 */
export function exportSrt(rows: Line[] = sessionLines.value, targetLang = settings.targetLang): string {
  // A line the mode hides contributes no cue at all, so the numbering stays dense.
  const shown = rows.filter((l) => shownLines(l, targetLang).length);
  const timed = shown.length > 0 && shown.every((l) => l.start != null);
  // Counting from the first row would put an earlier row in the negative.
  const t0 = shown.reduce((earliest, l) => Math.min(earliest, l.at), Number.MAX_SAFE_INTEGER);
  const startOf = (l: Line) => (timed ? l.start! : l.at - t0);
  // Rows sit in the order their turns opened, which is not always audio order (a row on the
  // fallback clock beside one the server timed), and cues must run in time order.
  const cues = [...shown].sort((a, b) => startOf(a) - startOf(b));
  return cues
    .map((l, i) => {
      const start = startOf(l);
      const next = cues[i + 1] ? startOf(cues[i + 1]) : undefined;
      // At least a glance on screen, but never past the next line's start: that wins.
      const wanted = Math.max(start + 1000, timed && l.end != null ? l.end : (next ?? start + 3000));
      const end = next != null ? Math.max(start + 1, Math.min(wanted, next)) : wanted;
      const body = shownLines(l, targetLang).join("\n");
      return `${i + 1}\n${srtTime(start)} --> ${srtTime(end)}\n${body}\n`;
    })
    .join("\n");
}

/** Save an export through the user's own file dialog. Shared by the stream and the history panel. */
export async function saveAs(kind: "txt" | "srt", rows: Line[], stem = "translation", targetLang = settings.targetLang) {
  // The converter is lazy, so a file must not be written before its tables are in —
  // otherwise the export carries the script the screen had not yet reached.
  if (wantsTraditional(settings.transcriptStyle, locale.value) || targetLang === "zh-TW") await ensureTraditional();
  const bridge = typeof window === "undefined" ? undefined : (window as {
    ReaLingoAndroid?: { saveText(name: string, contents: string): void; saveTextResult(): string }
  }).ReaLingoAndroid;
  if (bridge?.saveText) {
    bridge.saveText(`${stem}.${kind}`, kind === "txt" ? exportTxt(rows, targetLang) : exportSrt(rows, targetLang));
    // The system document picker owns the destination; content:// is not a Rust path.
    for (;;) {
      await new Promise((resolve) => setTimeout(resolve, 250));
      const result = JSON.parse(bridge.saveTextResult());
      if (result.state === "saved" || result.state === "cancelled") return;
      if (result.state === "error") throw new Error(result.error);
    }
  }
  const path = await saveDialog({
    defaultPath: `${stem}.${kind}`,
    filters: [{ name: kind.toUpperCase(), extensions: [kind] }],
  });
  if (!path) return;
  await invoke("write_text", { path, contents: kind === "txt" ? exportTxt(rows, targetLang) : exportSrt(rows, targetLang) });
}

function srtTime(ms: number): string {
  const pad = (n: number, w = 2) => String(n).padStart(w, "0");
  const h = Math.floor(ms / 3600000);
  const m = Math.floor(ms / 60000) % 60;
  const s = Math.floor(ms / 1000) % 60;
  return `${pad(h)}:${pad(m)}:${pad(s)},${pad(ms % 1000, 3)}`;
}
