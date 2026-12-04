/**
 * Whether the input is too quiet to be heard.
 *
 * The bar is not "quiet" but "no signal": a microphone at a low gain delivers audio a
 * hundred times below what a loud one does, and the server judges speech by the input
 * level rather than a fixed cutoff, so such audio is still transcribed. What must be
 * warned about is an input with nothing in it — a muted microphone, a wrong device —
 * where the transcript is empty and nothing on screen says why.
 *
 * The local mode has no such problem — Whisper hears a quiet microphone — so the warning
 * belongs to the remote one only.
 */

/** Below this the input carries no signal worth sending. */
export const QUIET_INPUT_RMS = 0.004;

export function isInputTooQuiet(
  rms: number,
  context: { running: boolean; remote: boolean }
): boolean {
  if (!context.running || !context.remote) return false;
  return rms < QUIET_INPUT_RMS;
}

/**
 * The two capture paths' own levels, present only when a session listens to both.
 *
 * Each is read on its path before the mixer balanced it, which is the point: a microphone
 * nobody can hear and a far end nobody can hear look identical in the mixed signal.
 */
export interface SideLevels {
  near: number;
  far: number;
}

/** Both paths, or null when there is nothing to split - one path leaves the fields out. */
export function sideLevels(levels: { near?: number; far?: number }): SideLevels | null {
  return levels.near == null || levels.far == null ? null : { near: levels.near, far: levels.far };
}

/**
 * How far a level fills its bar. The gain is what makes a normal voice visible instead of
 * a stub; the clamp stops a loud one from running past the end, and a negative level -
 * which the backend never sends - would shrink the bar backwards.
 */
export function bar(level: number): string {
  return `scaleX(${Math.min(1, Math.max(0, level) * 1.6)})`;
}
