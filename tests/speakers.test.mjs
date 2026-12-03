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
    'speakerDelete', 'speakerDeleteSample', 'speakerEmpty', 'speakerSource', 'speakerCrop',
    'speakerFromRecording', 'speakerFromFile', 'speakerNoCaptions', 'speakerTooShort', 'speakerShort',
    'speakerAssign', 'speakerNew', 'speakerSegmentGone', 'speakerModelFirst', 'speakerGlobalHint', 'speakerCreated'];
  for (const key of keys) {
    const hits = src.split(`\n  ${key}: `).length - 1;
    assert.equal(hits, 3, `${key} should appear once per dictionary, saw ${hits}`);
  }
});
