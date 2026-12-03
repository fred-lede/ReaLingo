<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { t } from "../../core/i18n";
import { formatTime } from "../../core/speaker-picker";
import {
  deleteSample,
  deleteSpeaker,
  listSpeakers,
  playSnippet,
  renameSpeaker,
  requestCrop,
  rosterRev,
  stopSnippet,
  type SpeakerProfile,
} from "../../core/speakers";
import Sheet from "../../shared/Sheet.vue";

defineEmits<{ close: [] }>();

const people = ref<SpeakerProfile[]>([]);
const err = ref("");
/** Whose samples are open, whose name is being edited, and which delete button is waiting
 *  for its second click — three different things, all keyed by id. */
const opened = ref("");
const editing = ref("");
const draft = ref("");
const armed = ref("");
const playing = ref("");

// Names sort the way a person would read them, so 講者 2 comes before 講者 10.
const sorted = computed(() =>
  [...people.value].sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true })),
);

async function load() {
  try {
    people.value = await listSpeakers();
    err.value = "";
  } catch (e) {
    err.value = String(e);
  }
}

onMounted(load);
// A sample made in the crop window shows up here without closing the sheet.
watch(rosterRev, () => {
  if (!mine) void load();
});
// The preview belongs to this window: closing the sheet must not leave a voice playing.
onUnmounted(() => {
  if (playing.value) void stopSnippet();
});

/** A change is only reported once the list has been re-read, so the sheet never shows a row
 *  the backend no longer has. The mutation also bumps `rosterRev`; `mine` keeps that watcher from
 *  reading the list a second time for a change this sheet made itself. */
let mine = false;
async function run(change: () => Promise<unknown>) {
  err.value = "";
  mine = true;
  try {
    await change();
  } catch (e) {
    err.value = String(e);
  }
  await load();
  mine = false;
}

// The sample keeps the WAV it came from: a long meeting is easier to recognise by its file name
// than by its row number.
function leaf(file: string) {
  return file.split("/").pop() ?? file;
}

function dateOf(seconds: number) {
  return new Date(seconds * 1000).toLocaleDateString(undefined, { year: "numeric", month: "2-digit", day: "2-digit" });
}

function startRename(person: SpeakerProfile) {
  editing.value = person.id;
  draft.value = person.name;
}

async function commitRename() {
  const id = editing.value;
  const name = draft.value.trim();
  editing.value = "";
  const current = people.value.find((person) => person.id === id);
  if (!id || !name || name === current?.name) return;
  await run(() => renameSpeaker(id, name));
}

async function togglePlay(sampleId: string) {
  err.value = "";
  if (playing.value === sampleId) {
    playing.value = "";
    await stopSnippet();
    return;
  }
  try {
    await playSnippet(sampleId);
    playing.value = sampleId;
  } catch (e) {
    err.value = String(e);
  }
}

/** Two clicks on the same button before anything is destroyed; touching another button
 *  disarms the first, exactly as deleting a saved session does. */
function arm(key: string): boolean {
  if (armed.value === key) {
    armed.value = "";
    return true;
  }
  armed.value = key;
  return false;
}

async function removePerson(person: SpeakerProfile) {
  if (!arm(`p:${person.id}`)) return;
  if (playing.value && person.samples.some((sample) => sample.id === playing.value)) await stopSnippet();
  await run(() => deleteSpeaker(person.id));
}

async function removeSample(person: SpeakerProfile, sampleId: string) {
  if (!arm(`s:${sampleId}`)) return;
  if (playing.value === sampleId) await stopSnippet();
  await run(() => deleteSample(person.id, sampleId));
}
</script>

<template>
  <Sheet :title="t('speakers')" @close="$emit('close')">
    <p class="hint">{{ t("speakerGlobalHint") }}</p>

    <button class="chip primary add" @click="requestCrop({})">＋ {{ t("speakerAdd") }}</button>
    <p v-if="err" class="err">{{ err }}</p>

    <p v-if="!sorted.length" class="empty">{{ t("speakerEmpty") }}</p>

    <ul v-else class="people">
      <li v-for="person in sorted" :key="person.id" class="person">
        <div class="head">
          <button class="toggle" @click="opened = opened === person.id ? '' : person.id">
            {{ opened === person.id ? "▾" : "▸" }}
          </button>

          <input
            v-if="editing === person.id"
            class="name editing"
            v-model="draft"
            @keyup.enter="commitRename"
            @keyup.esc="editing = ''"
            @blur="commitRename"
          />
          <span v-else class="name">{{ person.name }}</span>

          <span class="count">{{ person.samples.length }} {{ t("speakerSamples") }}</span>

          <button class="chip" @click="requestCrop({ name: person.name })">＋ {{ t("speakerSamples") }}</button>
          <button v-if="editing !== person.id" class="chip" @click="startRename(person)">
            {{ t("speakerRename") }}
          </button>
          <button
            class="chip"
            :class="{ danger: armed === `p:${person.id}` }"
            @click="removePerson(person)"
          >
            {{ armed === `p:${person.id}` ? t("speakerConfirm") : t("speakerDelete") }}
          </button>
        </div>

        <ul v-if="opened === person.id" class="samples">
          <li v-for="sample in person.samples" :key="sample.id" class="sample">
            <span class="when">{{ formatTime(sample.startMs) }}–{{ formatTime(sample.endMs) }}</span>
            <span class="from">{{ sample.source === "file" ? t("speakerFromFile") : t("speakerFromRecording") }}</span>
            <span class="when" :title="t('speakerCreated')">{{ dateOf(sample.createdAt) }}</span>
            <span class="file" :title="sample.file">{{ leaf(sample.file) }}</span>
            <button
              class="chip"
              :class="{ on: playing === sample.id }"
              @click="togglePlay(sample.id)"
            >
              {{ playing === sample.id ? t("speakerStop") : t("speakerPlay") }}
            </button>
            <button
              class="chip"
              :class="{ danger: armed === `s:${sample.id}` }"
              @click="removeSample(person, sample.id)"
            >
              {{ armed === `s:${sample.id}` ? t("speakerConfirm") : t("speakerDeleteSample") }}
            </button>
          </li>
        </ul>
      </li>
    </ul>
  </Sheet>
</template>

<style scoped>
.add {
  margin-bottom: 12px;
  border-color: var(--accent);
  color: var(--accent);
}
.hint {
  margin: 0 0 12px;
  font-size: 11.5px;
  line-height: 1.5;
  color: var(--ink-3);
}
.err {
  margin: 0 0 12px;
  font-size: 12px;
  color: var(--danger);
}
.empty {
  margin: 8px 0;
  font-size: 12.5px;
  color: var(--ink-3);
}
.people,
.samples {
  margin: 0;
  padding: 0;
  list-style: none;
}
.person + .person {
  margin-top: 4px;
  padding-top: 8px;
  border-top: 1px solid var(--hairline);
}
.head,
.sample {
  display: flex;
  align-items: center;
  gap: 8px;
}
.head {
  min-height: 30px;
}
.toggle {
  width: 18px;
  padding: 0;
  border: 0;
  background: none;
  color: var(--ink-3);
  font-size: 11px;
  cursor: pointer;
}
.name {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ink);
}
.name.editing {
  padding: 4px 8px;
  border: 1px solid var(--accent);
  border-radius: var(--r-sm);
  background: var(--shade);
  font: inherit;
  font-weight: 600;
  color: var(--ink);
}
.count {
  flex: 1;
  font-size: 11.5px;
  color: var(--ink-3);
}
.samples {
  margin: 6px 0 8px 26px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.when {
  font-family: "SF Mono", "Cascadia Code", ui-monospace, monospace;
  font-size: 11.5px;
  color: var(--ink-2);
}
.from {
  flex: 1;
  font-size: 11.5px;
  color: var(--ink-3);
}
.chip.on {
  border-color: var(--accent);
  color: var(--accent);
}
</style>
