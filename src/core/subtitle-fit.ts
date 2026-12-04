/**
 * How wide the subtitle plate may be.
 *
 * The plate is a window, so its width — not any CSS inside it — decides how much of a sentence
 * is on screen. A fixed width long enough for the longest sentence would be a slab across the
 * video for a short one, so the window is fitted to the text instead, with this share of the
 * display it sits on as the ceiling: past that the text wraps, and what the wrapped plate does
 * — grow taller, or stay one line and keep its tail — is the user's 長句處理 choice, not this
 * module's.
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

/** Air left between the plate and the Dock, so the last row is not half covered by icons. */
export const PLATE_MARGIN = 8;

/**
 * The plate's bottom edge, kept out of the Dock's strip.
 *
 * The plate pins its bottom edge and grows upward, so a bottom that starts inside the Dock
 * stays there through every resize — and macOS puts the default window position exactly there.
 * `workBottom` is the bottom of the display's usable area (`monitor.workArea`), which already
 * stops where the Dock begins and reaches the screen edge when the Dock is set to hide, so a
 * plate parked higher than that is returned untouched.
 */
export function clampBottom(bottom: number, workBottom: number, margin = PLATE_MARGIN): number {
  return Math.min(bottom, workBottom - margin);
}

/** A display's usable area in logical px — `monitor.workArea`, already clear of taskbar and Dock. */
export interface WorkArea {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Where a plate that has never been moved goes: bottom-centred in the usable area.
 *
 * `tauri.conf.json` carries one fixed pixel spot, which is a guess at one display on one OS —
 * on a wide Windows screen it sits left of centre, and a second monitor's area starts at its own
 * coordinates. The usable area is what every OS knows, taskbar included, so the first-run spot is
 * derived from it instead. Once the user drags the plate, the saved spot wins and this is not used.
 */
export function initialSpot(work: WorkArea, winW: number, winH: number, margin = PLATE_MARGIN): { x: number; y: number } {
  return {
    x: Math.round(work.x + (work.w - winW) / 2),
    y: Math.round(work.y + work.h - margin - winH),
  };
}
