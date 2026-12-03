<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { t } from "../../core/i18n";
import { settings } from "../../core/store";
import { assignSpeaker, listSpeakers, type AssignResult, type SpeakerProfile } from "../../core/speakers";

const props = defineProps<{
  /** The stretch of audio behind the label — what gets saved as a sample. */
  segmentId: number;
  /** The label as it is shown now: an anonymous one can be cleared back to it. */
  label: string;
  /** Where the label sat, so the menu opens on top of it. */
  x: number;
  y: number;
}>();
const emit = defineEmits<{ assigned: [AssignResult]; create: [number]; close: [] }>();

const people = ref<SpeakerProfile[]>([]);
const at = ref(0);
const err = ref("");
const box = ref<HTMLElement | null>(null);

// The last row is always 「建立新講者」, and the one before it clears the label again.
const rows = ref<string[]>([]);
function rowKeys() {
  rows.value = [...people.value.map((p) => p.name), "__new", "__none"];
}

// Keys and outside clicks are heard on the window: the menu is not a form the user tabs into, and
// a click that lands outside it never reaches this element, so `@click.self` alone could not close it.
function outside(event: PointerEvent) {
  if (box.value && !box.value.contains(event.target as Node)) emit("close");
}

onMounted(async () => {
  window.addEventListener("keydown", onKey);
  window.addEventListener("pointerdown", outside, true);
  box.value?.focus();
  try {
    people.value = await listSpeakers();
  } catch (e) {
    err.value = String(e);
  }
  rowKeys();
});

onUnmounted(() => {
  window.removeEventListener("keydown", onKey);
  window.removeEventListener("pointerdown", outside, true);
});

async function choose(key: string) {
  try {
    if (key === "__new") {
      emit("create", props.segmentId);
      return;
    }
    // An empty name means "this was not that person": the segment goes back to the label it
    // arrived with, and the mapping that made the name is dropped.
    emit("assigned", await assignSpeaker(props.segmentId, key === "__none" ? null : key, settings));
  } catch (e) {
    err.value = String(e);
  }
}

function onKey(event: KeyboardEvent) {
  if (event.key === "Escape") return emit("close");
  const keys = rows.value;
  if (!keys.length) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    const step = event.key === "ArrowDown" ? 1 : -1;
    at.value = (at.value + step + keys.length) % keys.length;
    event.preventDefault();
    return;
  }
  if (event.key === "Enter") {
    event.preventDefault();
    void choose(keys[at.value]);
  }
}
</script>

<template>
  <div ref="box" class="pop" :style="{ left: `${x}px`, top: `${y}px` }">
    <p v-if="err" class="err">{{ err }}</p>
    <button
      v-for="(key, i) in rows"
      :key="key"
      class="opt"
      :class="{ on: i === at }"
      @click="choose(key)"
      @pointerenter="at = i"
    >
      <template v-if="key === '__new'">＋ {{ t("speakerNew") }}</template>
      <template v-else-if="key === '__none'">{{ t("speakerUnassign") }}</template>
      <template v-else>
        {{ key }}
        <span class="count">{{ people[i]?.samples.length ?? 0 }}</span>
      </template>
    </button>
  </div>
</template>

<style scoped>
.pop {
  position: fixed;
  z-index: 60;
  min-width: 190px;
  max-width: 300px;
  padding: 6px;
  border: 1px solid var(--hairline);
  border-radius: var(--r-md);
  background: var(--glass);
  backdrop-filter: blur(18px);
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.45);
}
.err {
  margin: 2px 4px 6px;
  font-size: 11.5px;
  color: var(--danger);
}
.opt {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  width: 100%;
  padding: 6px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: none;
  color: var(--ink-2);
  font: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
}
.opt.on {
  background: color-mix(in srgb, var(--accent) 18%, transparent);
  color: var(--ink);
}
.count {
  font-family: "SF Mono", "Cascadia Code", ui-monospace, monospace;
  font-size: 10.5px;
  color: var(--ink-3);
}
</style>
