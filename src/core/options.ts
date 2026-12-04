export interface SearchOption {
  value: string;
  label: string;
  note?: string;
  /** Alternate names or descriptions, including other interface languages. */
  keywords?: string;
  /** Shown, but not choosable — an option the current state does not allow. */
  disabled?: boolean;
}

/** Formats the app can read as audio — the file dialog's filter and a dropped file's test. */
export const AUDIO_EXT = ["mp3", "wav", "m4a", "mp4", "aac", "flac", "ogg", "oga"];

/**
 * A drag onto the window carries whatever the folder held, so pick the first file the decoder
 * would accept. A directory has no extension to match and falls through, which is what makes
 * dropping a folder a polite no-op rather than a broken session.
 */
export function audioFromDrop(paths: string[]): string {
  return paths.find((path) => AUDIO_EXT.includes(path.slice(path.lastIndexOf(".") + 1).toLowerCase())) ?? "";
}

/** Keep the original items and order so selection metadata survives filtering. */
export const POP_WIDTH_CAP = 360;
export const POP_EDGE = 12;

/**
 * The width a picker's popup may grow to.
 *
 * The popup is teleported to <body>, so the trigger's width was all it knew: a device name
 * like "Mac mini 的 AI 調音麥克風" got cut to the sidebar column and read as a broken control.
 * The trigger width is therefore a floor, the cap stops one pathological name from spanning the
 * window, and the window's right edge beats both — past that the label ellipsises again.
 */
export function popWidth(triggerLeft: number, triggerWidth: number, viewportWidth: number, cap = POP_WIDTH_CAP): number {
  return Math.max(triggerWidth, Math.min(cap, viewportWidth - triggerLeft - POP_EDGE));
}

export function filterOptions<T extends SearchOption>(options: T[], query: string): T[] {
  const needle = query.trim().toLowerCase();
  return needle ? options.filter(option =>
    `${option.value} ${option.label} ${option.note ?? ""} ${option.keywords ?? ""}`.toLowerCase().includes(needle)
  ) : options;
}
