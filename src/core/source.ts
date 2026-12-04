import type { RecordingFormat } from "./store";
import type { Source } from "./stream";

/**
 * The rules for what a session listens to. Plain functions, no reactive state and no
 * singleton: the phone shell drives the composable below, the desktop window keeps its own
 * state, and both ask these functions the same questions so the answers cannot drift.
 */
/** Which audio the session reads: one path, both together, or a file. */
export type SourceKind = "mic" | "system" | "mix" | "file";

/** The two live capture paths and the file mode, as the settings hold them. */
export interface Capture {
  mic: boolean;
  system: boolean;
  file: boolean;
}

/** What the capture path is when the switches stand like this. */
export function captureModeOf(cap: Capture): SourceKind {
  if (cap.file) return "file";
  if (cap.mic && cap.system) return "mix";
  return cap.system ? "system" : "mic";
}

/**
 * Toggle one capture path. A path is a switch, not a tab: both can be on, and the last one
 * standing cannot go off — a session with nothing to hear cannot start, so an empty pair of
 * switches would only invite a confusing error. Choosing a path leaves file mode.
 */
export function nextCapture(cap: Capture, kind: "mic" | "system"): Capture {
  const on = kind === "mic" ? cap.mic : cap.system;
  const other = kind === "mic" ? cap.system : cap.mic;
  if (on && !other) return cap;
  const next = { ...cap, file: false };
  if (kind === "mic") next.mic = !on;
  else next.system = !on;
  return next;
}

/** What to ask the backend for: one endpoint, both at once, or a file. */
export type SourceSelection =
  | { kind: "file"; path: string }
  | { kind: "device"; id: string }
  | { kind: "mix"; micId: string; sysId: string };

/**
 * Live capture can also be saved as a file; a chosen file already is one, so the recording
 * choice belongs to the two paths and nothing else.
 */
export function withRecording(source: SourceSelection, record: boolean, format: RecordingFormat): Source {
  if (source.kind === "file") return source;
  return source.kind === "device"
    ? { kind: "device", id: source.id, record, format }
    : { kind: "mix", micId: source.micId, sysId: source.sysId, record, format };
}

export function sourceOf(mode: SourceKind, micId: string, sysId: string, path: string): SourceSelection {
  if (mode === "file") return { kind: "file", path };
  if (mode === "mix") return { kind: "mix", micId, sysId };
  return { kind: "device", id: mode === "system" ? sysId : micId };
}

/**
 * Whether both paths were pointed at one physical endpoint. Device ids carry our own
 * `mic|`/`sys|` prefix (audio/mod.rs `describe`), and a USB conference bar is one device in
 * both directions on macOS, so stripping the prefix is the comparison that matters. Allowed —
 * it is what a speakerphone does — but worth telling the user, because the microphone then
 * hears the far end too.
 */
export function endpointShared(micId: string, sysId: string): boolean {
  if (!micId || !sysId) return false;
  const bare = (id: string) => (id.includes("|") ? id.slice(id.indexOf("|") + 1) : id);
  return bare(micId) === bare(sysId);
}

/**
 * The endpoint for one direction: what was remembered while it is still plugged in, else the
 * system default, else the first device of that direction.
 */
export function fallbackDevice(
  devices: { id: string; loopback: boolean }[],
  remembered: string,
  wantLoopback: boolean,
  preferred: string | null,
): string {
  const list = devices.filter((d) => d.loopback === wantLoopback);
  if (list.some((d) => d.id === remembered)) return remembered;
  return preferred ?? list[0]?.id ?? "";
}

/** Which explanation a two-path session deserves, or none. */
export type PathsHint = "pathsDual" | "pathsMixedSame" | "";

/**
 * A meeting that is recognised per path gains a second row when both sides talk, so the user is
 * told that is what happened. A pair that had to be mixed because both paths are the same device
 * is worth saying too — the far end would otherwise look like it was ignored. A mixed session
 * with no such reason (a cloud session, which is mixed by nature) asked for nothing, so it gets
 * no notice.
 */
/**
 * The mode is stored once (`dual`, `mixed`, or `same-endpoint`) and read from two places: while
 * the session runs and when it is reopened. A meeting recognised per path gains a second row when
 * both sides talk, so the user is told that is what happened; a pair that had to be mixed because
 * both paths are one device is worth saying too, because the far end would otherwise look ignored.
 * A session mixed with no such reason - a cloud session, which is mixed by nature - asked for
 * nothing, so it gets no notice.
 */
export function pathsHint(mode: string | null | undefined): PathsHint {
  if (mode === "dual") return "pathsDual";
  return mode === "same-endpoint" ? "pathsMixedSame" : "";
}
