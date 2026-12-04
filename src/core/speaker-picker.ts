// The arithmetic behind choosing a stretch of audio to stand for a voice. Kept apart from the
// component so it can be tested without a browser: drag positions and ticked caption lines both
// end up as one range, and that is where the mistakes are.

/** A stretch of a recording, both ends ms from its start. */
export interface TimeRange {
  startMs: number;
  endMs: number;
}

/** A caption row, only the parts a selection can be built from. */
export interface Spanned {
  at: number;
  span?: { startMs?: number; endMs?: number };
}

/** Keep a selection inside a file of `durationMs` and put its ends back in order. */
export function clampRange(startMs: number, endMs: number, durationMs: number): TimeRange {
  const a = Math.max(0, Math.min(startMs, endMs));
  const b = Math.min(durationMs, Math.max(startMs, endMs));
  return { startMs: a, endMs: Math.max(a, b) };
}

/**
 * One range covering the ticked caption lines: the first line's start to the last line's end.
 * Lines without timing — everything typed, and any row the engine never placed on the audio
 * clock — cannot bound a crop and are skipped. Null when nothing ticked can be used.
 */
export function rangeFromLines(lines: Spanned[], ticked: number[]): TimeRange | null {
  const spans = ticked
    .map((i) => lines[i]?.span)
    .filter((s): s is { startMs: number; endMs: number } => !!s && s.startMs != null && s.endMs != null);
  if (!spans.length) return null;
  const startMs = Math.min(...spans.map((s) => s.startMs));
  const endMs = Math.max(...spans.map((s) => s.endMs));
  return { startMs, endMs };
}

/** A drag the user made wins; otherwise the ticked lines do. */
export function rangeFromDrag(
  drag: TimeRange | null,
  lines: Spanned[],
  ticked: number[],
  durationMs: number,
): TimeRange | null {
  if (drag) return clampRange(drag.startMs, drag.endMs, durationMs);
  const fromLines = rangeFromLines(lines, ticked);
  return fromLines ? clampRange(fromLines.startMs, fromLines.endMs, durationMs) : null;
}

/** `1:15.5` — long enough to tell two clips apart, short enough for a toolbar. */
export function formatTime(ms: number): string {
  const total = Math.max(0, ms);
  const minutes = Math.floor(total / 60_000);
  const seconds = Math.floor((total % 60_000) / 1000);
  const tenths = Math.floor((total % 1000) / 100);
  return `${minutes}:${String(seconds).padStart(2, "0")}.${tenths}`;
}

/**
 * How usable a selection is as a voice sample. Anything under 1.5 s cannot be turned into a
 * vector at all, so it is refused; under 3 s works but is thin, so the sheet says so. The
 * backend's own floor is shorter still (0.4 s) — it is the last word, not the guidance.
 */
export function sampleWarning(durationMs: number | null): "" | "short" | "tooShort" {
  if (!durationMs) return "";
  if (durationMs < 1500) return "tooShort";
  if (durationMs < 3000) return "short";
  return "";
}

/**
 * The name to show for one stored line. A line keeps the label the session knew at the time it
 * was written; a session that ended with `講者 2` renamed to `王總` carries that mapping in its
 * meta, so old lines read as the person the user named.
 */
export function resolveSpeaker(
  label: string | undefined,
  saved: Record<string, string> | undefined | null,
): string {
  if (!label) return "";
  return saved?.[label] ?? label;
}

/**
 * The words for one label in the current interface language. The backend names an unknown voice
 * `speaker#2` — a token, because the language the user reads in can change after the line was
 * written — and files from before that carry a phrase instead, so both are recognized. A name
 * someone chose is left exactly as it is.
 */
const ANONYMOUS = /^(?:speaker#|講者|Speaker)\s*(\d+)$/i;

export function speakerLabel(label: string | undefined, tr: (key: "speakerUnregistered") => string): string {
  if (!label) return "";
  const anonymous = ANONYMOUS.exec(label);
  return anonymous ? `${tr("speakerUnregistered")} ${anonymous[1]}` : label;
}

/**
 * Which capture path a line came from, when the session listened to two. A name says more,
 * so a line that has one is not also marked; a session with a single path has no side to
 * report and renders nothing.
 */
export function sideLabel(side: string | undefined, tr: (key: "sideNear" | "sideFar") => string): string {
  return side === "near" ? tr("sideNear") : side === "far" ? tr("sideFar") : "";
}
