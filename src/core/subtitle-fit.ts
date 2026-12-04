/**
 * How wide the subtitle plate may be.
 *
 * The plate is a window, so its width — not any CSS inside it — decides how much of a sentence
 * is on screen. A fixed width long enough for the longest sentence would be a slab across the
 * video for a short one, so the window is fitted to the text instead, with this share of the
 * display it sits on as the ceiling: past that the text wraps, and two wrapped lines is the
 * most the plate will ever grow to.
 */
export const WIDTH_CAP = 0.8;

/** Below this the plate is not worth its own window: menus and captions would overlap it. */
export const MIN_PLATE_W = 320;

/** The plate's horizontal padding, which sits outside the measured text. */
export const PLATE_PAD = 52;

/**
 * Window width for text measured `textWidth` px wide on a display `displayWidth` px across.
 * Short lines get a small plate; long ones stop at the ceiling and let the text wrap.
 */
export function plateWidth(textWidth: number, displayWidth: number, pad = PLATE_PAD, min = MIN_PLATE_W): number {
  const cap = Math.round(displayWidth * WIDTH_CAP);
  return Math.max(min, Math.min(Math.round(textWidth + pad), cap));
}

/**
 * How far the window has to move for the plate to keep its centre as it changes width. Without
 * this the plate grows to the right and the text the user was reading slides sideways.
 */
export function centerShift(prevWidth: number, nextWidth: number): number {
  return Math.round((prevWidth - nextWidth) / 2);
}
