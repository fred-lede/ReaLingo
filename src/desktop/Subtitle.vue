<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { emitTo, listen } from "@tauri-apps/api/event";
import { CheckMenuItem, Menu, MenuItem, PredefinedMenuItem } from "@tauri-apps/api/menu";
import {
  availableMonitors,
  currentMonitor,
  getCurrentWindow,
  LogicalPosition,
  LogicalSize,
  PhysicalPosition,
  PhysicalSize,
} from "@tauri-apps/api/window";
import { initSettings, settings, type SubtitleStyle } from "../core/store";
import { current, lines } from "../core/stream";
import { locale, t } from "../core/i18n";
import { sideLabel, speakerLabel } from "../core/speaker-picker";
import { centerShift, clampBottom, initialSpot, plateWidth } from "../core/subtitle-fit";
import { convertTarget, convertTranscript, type TranscriptStyle } from "../core/convert";

const style = ref<SubtitleStyle>(settings.sub);
const transcribingOnly = ref(false);
/** The main window owns the transcript script; this mirror keeps the overlay in step. */
const transcriptStyle = ref<TranscriptStyle>(settings.transcriptStyle);
const uiLocale = ref<string>(locale.value);
/** The main window owns the target language; this mirror only follows it, so a 繁體 target
 *  reads Traditional in the overlay even when the model answered in Simplified. */
const targetLang = ref<string>(settings.targetLang);
const barEl = ref<HTMLElement | null>(null);
/** The text measured one-line-wide, off the same classes the rows use: this is what sizes the window. */
const measureSrc = ref<HTMLElement | null>(null);
const measureTgt = ref<HTMLElement | null>(null);
/** Set by a real mouse-down on the plate: a window resize from the text growing is not a drag. */
let dragged = false;
/** While the main window has asked for the plate to be movable, it reports the end of a drag. */
const moving = ref(false);

onMounted(async () => {
  // Before the await: a failure loading settings must not also cost us the height fit.
  if (barEl.value) new ResizeObserver(() => void fitPlate()).observe(barEl.value);
  // Read-only mirror: the main window owns persistence, this one just follows it.
  await initSettings(false);
  style.value = settings.sub;
  transcribingOnly.value = settings.transcribeOnly;
  transcriptStyle.value = settings.transcriptStyle;
  uiLocale.value = locale.value;
  targetLang.value = settings.targetLang;
  await restoreRect();
  const w = getCurrentWindow();
  void w.onMoved(saveRect);
  void w.onResized(saveRect);
});

/**
 * Where the overlay sits, across restarts — otherwise every launch drops it back on the
 * spot in tauri.conf.json and the user re-drags it every time.
 *
 * Physical pixels throughout, which is what the window and the monitor list both speak;
 * converting to logical would need a scale factor that differs per monitor.
 */
let rectTimer: number | undefined;
function saveRect() {
  // Growing to fit the text moves and resizes the window on its own, so this fires far more
  // often than the user actually drags. One write per pause is plenty.
  clearTimeout(rectTimer);
  rectTimer = window.setTimeout(async () => {
    const w = getCurrentWindow();
    const p = await w.outerPosition();
    const s = await w.outerSize();
    await emitTo("main", "sub://patch", { rect: { x: p.x, y: p.y, w: s.width, h: s.height } });
    // A drag the user made, now settled: the main window locks the plate back, so the
    // click-through default comes back on its own without them finding the switch again.
    if (moving.value && dragged) {
      dragged = false;
      void emitTo("main", "sub://moved", { x: p.x, y: p.y });
    }
  }, 600);
}

/**
 * The bottom of the usable area of the display the plate is on, in logical pixels: the Dock is
 * already subtracted here, and a Dock set to hide leaves it at the screen edge.
 */
async function workBottomLogical(): Promise<number | null> {
  const mon = await currentMonitor();
  if (!mon) return null;
  return (mon.workArea.position.y + mon.workArea.size.height) / mon.scaleFactor;
}

async function restoreRect() {
  const w = getCurrentWindow();
  const factor = await w.scaleFactor();
  const r = settings.sub.rect;
  if (!r) {
    // Nothing saved. The spot in tauri.conf.json is one guess at one display, so the first-run
    // plate is placed from the usable area instead: centred, and clear of the taskbar or Dock.
    const mon = await currentMonitor();
    if (!mon) return;
    const size = await w.outerSize();
    const area = {
      x: mon.workArea.position.x / mon.scaleFactor,
      y: mon.workArea.position.y / mon.scaleFactor,
      w: mon.workArea.size.width / mon.scaleFactor,
      h: mon.workArea.size.height / mon.scaleFactor,
    };
    // Both the area and the window are read in this monitor's own pixels, so a HiDPI panel's
    // scale factor cannot put the plate half off screen.
    const spot = initialSpot(area, size.width / mon.scaleFactor, size.height / mon.scaleFactor);
    await w.setPosition(new LogicalPosition(spot.x, spot.y));
    return;
  }
  // The monitor it was parked on may be gone — a docked laptop unplugged, a projector
  // disconnected. Restoring blindly would put the overlay somewhere unreachable.
  const cx = r.x + r.w / 2;
  const cy = r.y + r.h / 2;
  const monitors = await availableMonitors();
  const onScreen = monitors.some(
    (m) =>
      cx >= m.position.x &&
      cx < m.position.x + m.size.width &&
      cy >= m.position.y &&
      cy < m.position.y + m.size.height
  );
  if (!onScreen) return;
  // A spot saved under the old layout, or dragged down onto the Dock, comes back lifted clear of
  // it: the plate pins its bottom edge, so nothing else would ever move it back up.
  const work = await workBottomLogical();
  const y = work === null ? r.y : Math.round(clampBottom((r.y + r.h) / factor, work) * factor - r.h);
  await w.setPosition(new PhysicalPosition(r.x, y));
  await w.setSize(new PhysicalSize(r.w, r.h));
}

/** Keeps a one-line plate grabbable when the overlay is unlocked and otherwise idle. */
const MIN_H = 110;

/**
 * Both window edges follow the text: the height so a sentence never runs off the top, the
 * width so it does not fall off the sides either (`plateWidth` caps it at 80% of the display;
 * past that the text wraps, and whether the plate then grows or stays one line is the user's
 * 長句處理 choice). The bottom edge is pinned and the plate keeps its centre, so fitting never
 * moves the bar out from under the user — though a size they set by dragging is still
 * overridden by the next sentence. A pinned bottom also has to stop at the Dock.
 */
let fitting = false;
async function fitPlate() {
  const el = barEl.value;
  if (fitting || !el || empty.value) return;
  fitting = true;
  try {
    const w = getCurrentWindow();
    const factor = await w.scaleFactor();
    const pos = (await w.outerPosition()).toLogical(factor);
    const size = (await w.outerSize()).toLogical(factor);
    // .wrap's padding, which sits outside the measured bar.
    const wantH = Math.min(
      Math.max(Math.ceil(el.scrollHeight) + 16, MIN_H),
      Math.round(screen.availHeight * 0.6)
    );
    // `screen` here is the display this webview is on, which is the one the user is reading
    // the subtitles against — on a docked laptop that is the projector, not the built-in panel.
    const wantW = plateWidth(
      Math.max(measureSrc.value?.offsetWidth ?? 0, measureTgt.value?.offsetWidth ?? 0),
      screen.availWidth,
    );
    const work = await workBottomLogical();
    const bottom = work === null ? pos.y + size.height : clampBottom(pos.y + size.height, work);
    // Sub-pixel churn would fire a window call on every frame of the live transcript.
    if (Math.abs(wantH - size.height) < 2 && Math.abs(wantW - size.width) < 2 && bottom === pos.y + size.height) return;
    await w.setSize(new LogicalSize(wantW, wantH));
    await w.setPosition(new LogicalPosition(pos.x + centerShift(size.width, wantW), bottom - wantH));
  } finally {
    fitting = false;
  }
}

// Font size changes the text height without changing the line count, so the observer alone
// can miss it on the frame the new size lands.
watch(() => [style.value.srcSize, style.value.tgtSize, style.value.grow], () => void fitPlate());

/**
 * Ticker mode: a line that still fits stays centred like everywhere else in the overlay;
 * one that has outgrown the plate switches to left-aligned and is scrolled to its end, so
 * what falls off the left is only what was already spoken.
 *
 * The run's own width decides it, not `scrollWidth`: while the text is centred the part
 * hanging off the left is not counted as scrollable overflow, so `scrollWidth` alone
 * cannot tell "fits" from "overflows by a little".
 */
function tail() {
  if (style.value.grow) return;
  barEl.value?.querySelectorAll("p").forEach((p) => {
    const run = p.querySelector<HTMLElement>(".run");
    const over = !!run && run.offsetWidth > p.clientWidth;
    p.classList.toggle("over", over);
    if (over) p.scrollLeft = p.scrollWidth;
  });
}

void listen<SubtitleStyle & { transcribeOnly?: boolean; transcriptStyle?: TranscriptStyle; uiLocale?: string; targetLang?: string }>("sub://style", ({ payload }) => {
  style.value = payload;
  transcribingOnly.value = !!payload.transcribeOnly;
  transcriptStyle.value = payload.transcriptStyle ?? transcriptStyle.value;
  uiLocale.value = payload.uiLocale ?? uiLocale.value;
  targetLang.value = payload.targetLang ?? targetLang.value;
});

// The main window owns the click-through lock, so it also says when the plate may be dragged.
void listen<{ on: boolean }>("sub://move", ({ payload }) => {
  moving.value = payload.on;
  dragged = false;
});

/**
 * Right-click menu, for tweaking the overlay without going back to the main window.
 *
 * Only reachable while the overlay is unlocked — click-through means the window never sees
 * a mouse event at all, which is the whole point of it. The ghost text says where to undo.
 *
 * The overlay only mirrors the settings; the main window owns and persists them, so a pick
 * is sent there and comes back through the usual `sub://style` broadcast.
 */
async function openMenu() {
  const pick = <K extends keyof SubtitleStyle>(text: string, key: K, value: SubtitleStyle[K]) =>
    CheckMenuItem.new({
      text,
      checked: style.value[key] === value,
      action: () => void emitTo("main", "sub://patch", { [key]: value }),
    });
  const sep = () => PredefinedMenuItem.new({ item: "Separator" });

  const menu = await Menu.new({
    items: await Promise.all([
      ...(transcribingOnly.value ? [] : [
        pick(t("subBoth"), "mode", "both"),
        pick(t("subTarget"), "mode", "target"),
        pick(t("subSource"), "mode", "source"),
        sep(),
      ]),
      pick(t("alignLeft"), "align", "left"),
      pick(t("alignCenter"), "align", "center"),
      pick(t("alignRight"), "align", "right"),
      sep(),
      pick(t("subGrow"), "grow", true),
      pick(t("subTicker"), "grow", false),
      sep(),
      pick(t("subLockShort"), "locked", true),
      MenuItem.new({
        text: t("subHide"),
        action: () => void emitTo("main", "sub://patch", { show: false }),
      }),
    ]),
  });
  await menu.popup();
}

const last = computed(() => lines.value[lines.value.length - 1]);
const live = computed(() => !!(current.source || current.target || current.sourceStash || current.targetStash));
// Who a line shows: the name when the session has one, otherwise which capture path carried
// it. Never both - the side is what a name stands in for, not an extra label.
function who(line: { speaker?: string; side?: string }): string {
  const name = speakerLabel(line.speaker ?? "", t) || sideLabel(line.side, t);
  return name ? `[${name}]  ` : "";
}

const src = computed(() => {
  const raw = live.value ? current.source : last.value?.source ?? "";
  const text = convertTranscript(raw, transcriptStyle.value, uiLocale.value);
  return `${who(live.value ? current : last.value ?? {})}${text}`;
});
const tgt = computed(() => {
  const text = convertTarget(live.value ? current.target : last.value?.target ?? "", targetLang.value);
  // 僅譯文 hides the transcript line, which is where the speaker label normally rides: without it
  // here too, the label would vanish from the overlay exactly as it did from the export. The mode
  // is asked directly rather than through `showSource`, which is defined below and would not yet
  // exist for the watchers set up between the two.
  if (!text || style.value.mode !== "target") return text;
  return `${who(live.value ? current : last.value ?? {})}${text}`;
});
const srcStash = computed(() => convertTranscript(live.value ? current.sourceStash : "", transcriptStyle.value, uiLocale.value));
const tgtStash = computed(() => convertTarget(live.value ? current.targetStash : "", targetLang.value));

// The height observer only sees the plate grow downwards; a line growing sideways has to
// be chased separately, after the DOM has the new text.
watch(
  [src, tgt, srcStash, tgtStash, () => style.value.grow, () => style.value.srcSize, () => style.value.tgtSize, () => style.value.align],
  () => nextTick(() => {
    tail();
    // A longer sentence can need a wider plate without changing the height at all, which the
    // observer below cannot see.
    void fitPlate();
  })
);

const showSource = computed(() => (transcribingOnly.value || style.value.mode !== "target") && !!(src.value || srcStash.value));
const showTarget = computed(() => !transcribingOnly.value && style.value.mode !== "source" && !!(tgt.value || tgtStash.value));
const empty = computed(() => !showSource.value && !showTarget.value);
// At 0% the plate must vanish completely — a backdrop blur with no tint is still a
// visible frosted rectangle over video, which defeats the point of the slider.
const barStyle = computed(() => {
  // With nothing to show, the overlay must not sit on the screen as a dark slab — an idle
  // subtitle window should obscure nothing.
  const a = empty.value ? 0 : style.value.opacity;
  return {
    background: a < 0.02 ? "transparent" : `rgba(6, 8, 14, ${a})`,
    backdropFilter: a < 0.02 ? "none" : "blur(10px)",
    // The base size is the translation's: everything else on the plate (the ghost hint) is
    // em-based off it. The two text rows override it with their own variables below.
    fontSize: `${style.value.tgtSize}px`,
    "--src-fs": `${style.value.srcSize}px`,
    "--tgt-fs": `${style.value.tgtSize}px`,
    textAlign: style.value.align,
  };
});

// An 8-way shadow reads as a crisp outline and, unlike -webkit-text-stroke, does not eat
// into the glyph — it has to stay legible over arbitrary video.
const outline = computed(() =>
  style.value.outline
    ? "-1px -1px 0 #000, 1px -1px 0 #000, -1px 1px 0 #000, 1px 1px 0 #000, 0 2px 10px rgba(0,0,0,.85)"
    : "0 2px 10px rgba(0,0,0,.6)"
);
</script>

<template>
  <div class="wrap" :class="{ locked: style.locked, idle: empty }" @contextmenu.prevent="openMenu">
    <div
      ref="barEl"
      class="bar"
      :class="{ ticker: !style.grow }"
      :style="barStyle"
      :data-tauri-drag-region="style.locked ? undefined : true"
      @pointerdown="dragged = true"
    >
      <p v-if="showSource" class="src" :style="{ color: style.srcColor, textShadow: outline }">
        <span class="run">{{ src }}<span class="stash">{{ srcStash }}</span></span>
      </p>
      <p v-if="showTarget" class="tgt" :style="{ color: style.color, textShadow: outline }">
        <span class="run">{{ tgt }}<span class="stash">{{ tgtStash }}</span></span>
      </p>
      <p v-if="empty" class="ghost">{{ style.locked ? t("subLocked") : t("subTitle") }}</p>
      <!-- Each row measured one line wide, in its own style: this is the width the window is
           fitted to. Invisible, out of the flow, never wrapped. -->
      <span ref="measureSrc" class="src measure" aria-hidden="true">{{ src }}</span>
      <span ref="measureTgt" class="tgt measure" aria-hidden="true">{{ tgt }}</span>
    </div>
  </div>
</template>

<style scoped>
.wrap {
  height: 100%;
  display: flex;
  align-items: flex-end;
  padding: 8px;
}

/* While interactive the window intercepts clicks across its whole rect, transparent parts
   included — so make that rect visible instead of leaving an invisible dead zone. */
.wrap:not(.locked) {
  background: rgba(10, 132, 255, 0.07);
  outline: 1.5px dashed rgba(10, 132, 255, 0.55);
  outline-offset: -2px;
  border-radius: 12px;
}

.bar {
  position: relative;
  width: 100%;
  padding: 14px 26px;
  border-radius: 18px;
  transition: background 0.2s;
}

/* Each row measured one line wide, in its own style: this is the width the window is fitted to.
   Out of the flow and invisible — it exists only for `offsetWidth`. */
.measure {
  position: absolute;
  top: 0;
  left: 0;
  visibility: hidden;
  white-space: pre;
  pointer-events: none;
}

/* Unlocked: show where the window is and that it can be dragged. */
.wrap:not(.locked) .bar {
  outline: 1.5px dashed rgba(255, 255, 255, 0.4);
  outline-offset: 2px;
  cursor: grab;
}
.wrap:not(.locked) .bar:active { cursor: grabbing; }

/* Tauri starts a window drag only when the mousedown target itself carries
   data-tauri-drag-region. Letting pointer events fall through the text makes the whole
   plate draggable instead of just its padding. */
p { margin: 0; line-height: 1.4; word-break: break-word; pointer-events: none; }

.src { font-size: var(--src-fs); font-weight: 500; margin-bottom: 0.2em; opacity: 0.92; white-space: pre-line; }
.tgt { font-size: var(--tgt-fs); font-weight: 700; letter-spacing: -0.01em; }

/* One line per row; `tail()` decides alignment — centred while it fits, then scrolled to
   the end once it does not. */
.bar.ticker p { overflow: hidden; }
.bar.ticker p.over { text-align: left; }
.bar.ticker .run { display: inline-block; white-space: nowrap; }

/* Unconfirmed tail — still readable over video, but clearly provisional. */
.stash { opacity: 0.55; }

.ghost {
  font-size: 0.5em;
  font-weight: 600;
  color: rgba(255, 255, 255, 0.45);
  text-shadow: 0 1px 4px rgba(0, 0, 0, 0.8);
}
.wrap.idle .ghost { opacity: 0.75; }
.wrap.idle.locked .ghost { opacity: 0.3; }
</style>
