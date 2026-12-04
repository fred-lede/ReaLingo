<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { t } from "../../core/i18n";
import { settings } from "../../core/store";
import {
  clampRange,
  formatTime,
  rangeFromDrag,
  sampleWarning,
  type TimeRange,
} from "../../core/speaker-picker";
import {
  audioInfo,
  closeCrop,
  previewSource,
  recordings,
  saveSpeakerSample,
  segmentInfo,
  stopSnippet,
  type RecordingFile,
  type SampleSource,
  type SpeakerProfile,
} from "../../core/speakers";
import Sheet from "../../shared/Sheet.vue";

const props = defineProps<{
  /** Fixed when adding a sample to someone already in the roster. */
  name?: string;
  /** A stretch of the running session: no file, no captions, the whole segment preselected. */
  segmentId?: number;
}>();
const emit = defineEmits<{ created: [SpeakerProfile]; close: [] }>();

/** One transcript row of the session that made this recording. */
interface Caption {
  at: number;
  span?: { startMs?: number; endMs?: number };
  text: string;
}

const durationMs = ref(0);
const peaks = ref<number[]>([]);
const captions = ref<Caption[]>([]);
const ticked = ref<number[]>([]);
const drag = ref<TimeRange | null>(null);
const path = ref("");
const files = ref<RecordingFile[]>([]);
const draft = ref(props.name ?? "");
const err = ref("");
const busy = ref(false);
const wave = ref<HTMLElement | null>(null);
// A segment's own timeline starts at 0 here; this is where it starts on the session clock.
const segStart = ref(0);

// One rule for both inputs: a drag the user made wins, otherwise the ticked lines do.
const range = computed(() => rangeFromDrag(drag.value, captions.value, ticked.value, durationMs.value));
const lengthMs = computed(() => (range.value ? range.value.endMs - range.value.startMs : null));
const warning = computed(() => sampleWarning(lengthMs.value));
const who = computed(() => (props.name ?? draft.value).trim());
const canSave = computed(() => !!who.value && !!range.value && warning.value !== "tooShort" && !busy.value);

onMounted(async () => {
  try {
    if (props.segmentId) {
      const info = await segmentInfo(props.segmentId);
      segStart.value = info.startMs;
      durationMs.value = info.durationMs;
      peaks.value = info.peaks;
      drag.value = { startMs: 0, endMs: info.durationMs };
      return;
    }
    files.value = await recordings();
    if (!path.value && files.value.length) path.value = files.value[0].path;
    if (path.value) await loadFile(path.value);
  } catch (e) {
    err.value = String(e);
  }
});

async function loadFile(next: string) {
  path.value = next;
  ticked.value = [];
  drag.value = null;
  captions.value = [];
  err.value = "";
  try {
    const info = await audioInfo(next);
    durationMs.value = info.durationMs;
    peaks.value = info.peaks;
    await loadCaptions(next);
  } catch (e) {
    err.value = String(e);
  }
}

/**
 * The transcript belongs to the session that recorded this file — history keeps the file name
 * in the session's meta. Without it the waveform is the only way to choose, which the sheet
 * says rather than leaving an empty list to explain.
 */
async function loadCaptions(file: string) {
  const base = file.slice(file.lastIndexOf("/") + 1);
  const sessions = await invoke<{ id: string; meta?: { recording?: string } | null }[]>("history_list");
  const session = sessions.find((row) => row.meta?.recording === base);
  if (!session) return;
  const rows = await invoke<{ source: string; start?: number | null; end?: number | null }[]>("history_read", {
    id: session.id,
  });
  captions.value = rows
    .filter((row) => row.source)
    .map((row) => ({
      at: row.start ?? 0,
      span: row.start != null && row.end != null ? { startMs: row.start, endMs: row.end } : undefined,
      text: row.source,
    }));
}

async function chooseFile() {
  const picked = await openDialog({ multiple: false, filters: [{ name: "audio", extensions: ["wav", "mp3", "m4a", "flac", "ogg", "aac"] }] });
  if (typeof picked === "string") await loadFile(picked);
}

let anchor = 0;
let dragging = false;

function msAt(event: PointerEvent): number {
  const el = wave.value;
  if (!el) return 0;
  const box = el.getBoundingClientRect();
  const ratio = Math.min(1, Math.max(0, (event.clientX - box.left) / box.width));
  return Math.round(ratio * durationMs.value);
}

function onDown(event: PointerEvent) {
  if (!durationMs.value) return;
  // Choosing again makes whatever is playing the wrong audio.
  if (playing.value) void stopPlay();
  anchor = msAt(event);
  dragging = true;
  drag.value = { startMs: anchor, endMs: anchor };
}

function onMove(event: PointerEvent) {
  if (!dragging) return;
  drag.value = clampRange(anchor, msAt(event), durationMs.value);
}

/** Releasing the pointer commits the drag; ticking lines can then move it again. */
function onUp() {
  dragging = false;
}

function toggle(index: number) {
  ticked.value = ticked.value.includes(index)
    ? ticked.value.filter((i) => i !== index)
    : [...ticked.value, index];
  // The ticks only speak when the user is not holding a drag.
  if (drag.value && drag.value.endMs === drag.value.startMs) drag.value = null;
}

async function create() {
  if (!canSave.value || !range.value) return;
  busy.value = true;
  err.value = "";
  try {
    emit("created", await saveSpeakerSample(who.value, pickedSource(), settings));
    closeCrop();
  } catch (e) {
    err.value = String(e);
  } finally {
    busy.value = false;
  }
}

/**
 * Where the chosen stretch lives. A live segment carries the crop as well: named without it, the
 * backend keeps the whole window and the narrowed selection is thrown away. The ruler here runs
 * from the segment's own start, so the crop is added back to it.
 */
function pickedSource(): SampleSource {
  const picked = range.value ?? { startMs: 0, endMs: 0 };
  return props.segmentId
    ? segmentSource(props.segmentId, segStart.value + picked.startMs, segStart.value + picked.endMs)
    : fileSource(picked.startMs, picked.endMs);
}

function segmentSource(segmentId: number, startMs: number, endMs: number): SampleSource {
  return { kind: "segment", segmentId, startMs, endMs };
}

function fileSource(startMs: number, endMs: number): SampleSource {
  return { kind: "file", path: path.value, startMs, endMs };
}

// The preview plays the very audio the 新增講者 button would keep, so it is worth hearing first.
const playing = ref(false);

async function stopPlay() {
  if (!playing.value) return;
  playing.value = false;
  await stopSnippet();
}

// Choosing different audio makes whatever plays the wrong audio, so it stops with the choice.
watch(path, () => {
  if (playing.value) void stopPlay();
});

async function togglePlay() {
  if (playing.value) {
    await stopPlay();
    return;
  }
  if (!durationMs.value) return;
  err.value = "";
  // Nothing chosen yet: the button simply means "hear this audio", so the whole of it plays.
  const heard = range.value
    ? pickedSource()
    : props.segmentId
      ? { kind: "segment" as const, segmentId: props.segmentId }
      : fileSource(0, durationMs.value);
  try {
    await previewSource(heard);
    playing.value = true;
  } catch (e) {
    err.value = String(e);
  }
}

// A new choice makes the audio that is playing the wrong one.
onUnmounted(() => {
  if (playing.value) void stopSnippet();
});

/** Peaks are 0..1; a 2 px floor keeps a silent stretch visible. */
function bar(peak: number): string {
  return `${Math.max(4, Math.round(peak * 100))}%`;
}
function left(ms: number): string {
  return `${durationMs.value ? (ms / durationMs.value) * 100 : 0}%`;
}

/** The dragged band and the ticked lines are one choice seen two ways, so the rows the band covers
 *  light up: a drag has to show up in the list the user is reading, not only on the waveform. */
function covered(caption: Caption): boolean {
  const picked = range.value;
  const from = caption.span?.startMs;
  const to = caption.span?.endMs;
  if (!picked || from == null || to == null) return false;
  return to > picked.startMs && from < picked.endMs;
}
</script>

<template>
  <Sheet :title="t('speakerCrop')" @close="$emit('close')">
    <div v-if="!props.segmentId" class="row source">
      <select :value="path" @change="loadFile(($event.target as HTMLSelectElement).value)">
        <option v-for="file in files" :key="file.path" :value="file.path">{{ file.name }}</option>
      </select>
      <button class="chip" @click="chooseFile">{{ t("speakerFromFile") }}</button>
    </div>

    <p v-if="err" class="err">{{ err }}</p>

    <div
      ref="wave"
      class="wave"
      @pointerdown="onDown"
      @pointermove="onMove"
      @pointerup="onUp"
      @pointerleave="onUp"
    >
      <i v-for="(peak, i) in peaks" :key="i" :style="{ height: bar(peak) }" />
      <span v-if="range" class="sel" :style="{ left: left(range.startMs), width: left((range.endMs - range.startMs)) }" />
    </div>

    <div class="row times">
      <span>{{ range ? formatTime(range.startMs) : "0:00.0" }}</span>
      <span class="len">{{ lengthMs ? `${(lengthMs / 1000).toFixed(1)}s` : "—" }}</span>
      <span>{{ formatTime(durationMs) }}</span>
    </div>

    <!-- Under the waveform, where the stretch just chosen is being read: hear it before keeping it. -->
    <div class="row play">
      <button class="chip" :class="{ on: playing }" :disabled="!durationMs" @click="togglePlay">
        {{ playing ? t("speakerStop") : t("speakerPlay") }}
      </button>
    </div>

    <p v-if="!props.segmentId && !captions.length" class="hint">{{ t("speakerNoCaptions") }}</p>

    <ul v-if="captions.length" class="lines">
      <li v-for="(caption, i) in captions" :key="i">
        <label :class="{ on: ticked.includes(i), over: covered(caption) }">
          <input type="checkbox" :checked="ticked.includes(i)" @change="toggle(i)" />
          <span class="when">{{ formatTime(caption.at) }}</span>
          <span class="text">{{ caption.text }}</span>
        </label>
      </li>
    </ul>

    <div class="foot">
      <input v-if="!props.name" v-model="draft" :placeholder="t('speakerNew')" @keyup.enter="create" />
      <button class="chip" @click="$emit('close')">{{ t("close") }}</button>
      <button class="chip primary" :disabled="!canSave" @click="create">{{ t("speakerAdd") }}</button>
    </div>
    <p v-if="warning === 'short'" class="hint">{{ t("speakerShort") }}</p>
    <p v-if="warning === 'tooShort'" class="err">{{ t("speakerTooShort") }}</p>
  </Sheet>
</template>

<style scoped>
.source {
  gap: 8px;
  margin-bottom: 10px;
}
.source select {
  flex: 1;
  min-width: 0;
  padding: 7px 9px;
  border: 1px solid var(--hairline);
  border-radius: var(--r-sm);
  background: var(--shade);
  color: var(--ink);
  font: inherit;
  font-size: 12.5px;
}
.err {
  margin: 0 0 8px;
  font-size: 12px;
  color: var(--danger);
}
.hint {
  margin: 8px 0 0;
  font-size: 11.5px;
  line-height: 1.5;
  color: var(--ink-3);
}
.wave {
  position: relative;
  display: flex;
  align-items: flex-end;
  gap: 1px;
  height: 76px;
  padding: 6px 0;
  border-radius: var(--r-sm);
  background: var(--shade);
  cursor: crosshair;
  touch-action: none;
  user-select: none;
}
.wave i {
  flex: 1;
  min-width: 1px;
  border-radius: 1px;
  background: var(--ink-4);
}
.sel {
  position: absolute;
  top: 0;
  bottom: 0;
  border-left: 1px solid var(--accent);
  border-right: 1px solid var(--accent);
  background: color-mix(in srgb, var(--accent) 16%, transparent);
  pointer-events: none;
}
.times {
  justify-content: space-between;
  margin-top: 6px;
  font-family: "SF Mono", "Cascadia Code", ui-monospace, monospace;
  font-size: 11.5px;
  color: var(--ink-3);
}
.times .len {
  color: var(--ink);
}
.play {
  justify-content: center;
  margin-top: 8px;
}
.play .chip.on {
  border-color: var(--accent);
  color: var(--accent);
}
.lines {
  max-height: 34vh;
  margin: 12px 0 0;
  padding: 0;
  list-style: none;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.lines label {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 4px 6px;
  border-radius: var(--r-sm);
  font-size: 12.5px;
  color: var(--ink-2);
  cursor: pointer;
}
.lines label.over {
  background: color-mix(in srgb, var(--accent) 10%, transparent);
}
.lines label.on {
  background: color-mix(in srgb, var(--accent) 12%, transparent);
  color: var(--ink);
}
.lines .when {
  font-family: "SF Mono", "Cascadia Code", ui-monospace, monospace;
  font-size: 11px;
  color: var(--ink-3);
}
.lines .text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.foot {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 14px;
  padding-top: 12px;
  border-top: 1px solid var(--hairline);
}
.foot input {
  flex: 1;
  min-width: 0;
  padding: 7px 9px;
  border: 1px solid var(--hairline);
  border-radius: var(--r-sm);
  background: var(--shade);
  color: var(--ink);
  font: inherit;
  font-size: 12.5px;
}
.chip.primary {
  border-color: var(--accent);
  color: var(--accent);
}
.chip.primary:disabled {
  opacity: 0.4;
}
</style>
