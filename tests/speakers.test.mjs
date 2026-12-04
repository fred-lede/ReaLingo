// The frontend half of the segment ids: a labelled line carries the id of the audio
// behind its name, so a click on the name can reach that audio.
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";
import { test } from "node:test";

const stream = readFileSync(new URL("../src/core/stream.ts", import.meta.url), "utf8");

test("a line and a live turn both carry the segment id", () => {
  // Line and RtEvent declare it, and the live `current` object holds one.
  assert.match(stream, /speakerSegment\?: number/, "Line and RtEvent declare it");
  assert.match(stream, /current = reactive\({[\s\S]*?speakerSegment: 0,/, "current carries it");
});

test("the id is written when a line is created and when it is patched", () => {
  assert.match(stream, /row\.speakerSegment = t\.speakerSegment/, "publish keeps the id on both paths");
  assert.match(stream, /current\.speakerSegment = t\?\.speakerSegment \?\? 0/, "the live line carries it");
});

test("every speaker string exists in all three dictionaries", () => {
  const src = readFileSync(new URL('../src/core/i18n.ts', import.meta.url), 'utf8');
  // The three dictionaries are type-linked: a key missing from one is a build error, and a
  // key duplicated in one is a silent fallback. Both are caught by counting occurrences.
  const keys = ['speakers', 'speakerAdd', 'speakerSamples', 'speakerPlay', 'speakerStop', 'speakerRename',
    'speakerDelete', 'speakerDeleteSample', 'speakerConfirm', 'speakerEmpty', 'speakerSource', 'speakerCrop',
    'speakerFromRecording', 'speakerFromFile', 'speakerNoCaptions', 'speakerTooShort', 'speakerShort',
    'speakerAssign', 'speakerNew', 'speakerSegmentGone', 'speakerGlobalHint', 'speakerCreated'];
  for (const key of keys) {
    const hits = src.split(`\n  ${key}: `).length - 1;
    assert.equal(hits, 3, `${key} should appear once per dictionary, saw ${hits}`);
  }
});

test("the 講者 sheet opens from the icon row and the stream card", () => {
  const s = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.match(s, /const showSpeakers = ref\(false\)/);
  assert.match(s, /<Speakers v-if="showSpeakers" @close="showSpeakers = false" \/>/);
  // Two buttons, not three: a third `showSpeakers = true` re-opens the sheet when a crop
  // window finishes, so only the click handlers count as entry points.
  assert.equal((s.match(/@click="showSpeakers = true"/g) ?? []).length, 2, "exactly two entry points");
});

test("the sheet reads, renames, auditions and deletes through the core wrappers", () => {
  const s = readFileSync(new URL("../src/desktop/components/Speakers.vue", import.meta.url), "utf8");
  for (const fn of ["listSpeakers", "renameSpeaker", "deleteSpeaker", "deleteSample", "playSnippet", "stopSnippet"]) {
    assert.ok(s.includes(fn), `${fn} should be wired`);
  }
  // Two clicks before anything is destroyed, the same rule as deleting a saved session.
  assert.match(s, /const armed = ref\(""/);
});

test("the crop window drives every selection through the pure module", () => {
  const s = readFileSync(new URL("../src/desktop/components/SpeakerPicker.vue", import.meta.url), "utf8");
  assert.match(s, /from "\.\.\/\.\.\/core\/speaker-picker"/);
  assert.match(s, /rangeFromDrag\(/);
  assert.match(s, /sampleWarning\(/);
  assert.match(s, /saveSpeakerSample\(/);
  // Both sources the user asked for: a recording (with its captions) and any audio file.
  assert.match(s, /recordings\(\)/);
  assert.match(s, /openDialog|open as openDialog|plugin-dialog/);
});

test("the label in the stream is a button that opens the assignment popover", () => {
  const s = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.match(s, /class="spk"/);
  assert.match(s, /speakerSegmentGone/);
  assert.match(s, /<SpeakerPopover/);
});

test("the popover lists the roster, a new name, and is keyboard driven", () => {
  const s = readFileSync(new URL("../src/desktop/components/SpeakerPopover.vue", import.meta.url), "utf8");
  for (const fn of ["listSpeakers", "assignSpeaker"]) assert.ok(s.includes(fn), `${fn} should be wired`);
  for (const key of ["ArrowUp", "ArrowDown", "Enter", "Escape"]) assert.ok(s.includes(key), `${key} should move the popover`);
  assert.match(s, /speakerNew/);
});

test("a saved session reads its anonymous labels through meta.speakerNames", () => {
  const s = readFileSync(new URL("../src/shared/History.vue", import.meta.url), "utf8");
  assert.match(s, /meta\?\.speakerNames/);
  // One helper for live and saved lines, so a session cannot read two ways.
  assert.match(s, /resolveSpeaker\(l\.speaker, speakerNames\.value\)/);
});

test("history learns the recording name and the name mapping", () => {
  const s = readFileSync(new URL("../src/core/stream.ts", import.meta.url), "utf8");
  assert.match(s, /history_set_speaker_names/);
  assert.match(s, /export function speakerRenames/);
  const app = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.match(app, /setSessionRecording\(/);
});

// The crop sheet has to let the user hear the stretch before keeping it, and what plays must be
// the audio the save would write — one command serves both.
test("the crop sheet plays the stretch it is about to keep", () => {
  const picker = readFileSync(new URL("../src/desktop/components/SpeakerPicker.vue", import.meta.url), "utf8");
  assert.match(picker, /previewSource\(heard\)/);
  // Nothing chosen yet still plays: the whole stretch, not an empty one.
  assert.match(picker, /fileSource\(0, durationMs\.value\)/);
  // And what plays is what the save writes: both come from the same chosen range.
  assert.match(picker, /saveSpeakerSample\(who\.value, pickedSource\(\), settings\)/);
  assert.match(picker, /t\("speakerPlay"\)/);
  assert.match(picker, /t\("speakerStop"\)/);
  // Leaving the sheet must not leave a voice playing.
  assert.match(picker, /onUnmounted\(\(\) => \{[\s\S]*?stopSnippet\(\)/);
  // Choosing another file silences what plays, instead of stacking a second voice on it.
  assert.match(picker, /watch\(path, \(\) => \{[\s\S]{0,80}stopPlay\(\)/);

  const backend = readFileSync(new URL("../src-tauri/src/speakers/commands.rs", import.meta.url), "utf8");
  // Both play paths discard the previous clip, and 停止 throws away what has not played yet.
  assert.equal(
    backend.match(/slot\.replace\(player\)[\s\S]{0,60}cancel\(\)/g)?.length,
    2,
    "play_snippet and preview_source must both silence the clip they replace",
  );
  assert.match(backend, /slot\.take\(\)[\s\S]{0,60}player\.cancel\(\)/);

  const core = readFileSync(new URL("../src/core/speakers.ts", import.meta.url), "utf8");
  assert.match(core, /invoke\("preview_source", \{ source \}\)/);

  const rust = readFileSync(new URL("../src-tauri/src/lib.rs", import.meta.url), "utf8");
  assert.match(rust, /speakers::commands::preview_source/);
});

test("the near or far mark appears once per line, never twice", async () => {
  const { sideLabel } = await import("../src/core/speaker-picker.ts");
  const key = (k) => k;
  assert.equal(sideLabel("near", key), "sideNear");
  assert.equal(sideLabel("far", key), "sideFar");
  assert.equal(sideLabel(undefined, key), "", "a session with one capture path marks nothing");

  // A file line carries the name when there is one, and the side only in its place: stacking
  // 講者 1：這側： would say the same thing twice.
  assert.match(stream, /speakerLabel\(line\.speaker, msg\)\s*\|\|\s*sideLabel\(/, "the export prefix picks one label");
  const overlay = readFileSync(new URL("../src/desktop/Subtitle.vue", import.meta.url), "utf8");
  assert.match(overlay, /sideLabel\(/, "the plate marks the side when no name does");
  const app = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.equal(app.match(/sideLabel\(/g)?.length, 2, "the stored rows and the live row both mark it");
  const history = readFileSync(new URL("../src/shared/History.vue", import.meta.url), "utf8");
  assert.match(history, /sideLabel\(/, "a reopened session still says who spoke");

  const i18n = readFileSync(new URL("../src/core/i18n.ts", import.meta.url), "utf8");
  for (const k of ["sideNear", "sideFar"]) {
    assert.equal(i18n.split(`${k}: `).length - 1, 3, `${k} is missing from one language`);
  }
});
