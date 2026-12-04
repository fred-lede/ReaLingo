import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const i18n = readFileSync(new URL("../src/core/i18n.ts", import.meta.url), "utf8");

const SPEAKER_KEYS = [
  "speaker",
  "speakerHint",
  "speakerEnv",
  "speakerEnvOnSite",
  "speakerEnvOnline",
  "speakerGranularity",
  "speakerGranularityVad",
  "speakerGranularityTurn",
  "speakerThreshold",
  "speakerModel",
  "speakerAudioWarn",
  "speakerUnregistered",
];

test("every speaker i18n key occurs exactly 3 times in i18n.ts", () => {
  for (const key of SPEAKER_KEYS) {
    const count = i18n.split(`  ${key}:`).length - 1;
    assert.equal(count, 3, `key "${key}" occurs ${count} times, expected 3`);
  }
});

const store = readFileSync(new URL("../src/core/store.ts", import.meta.url), "utf8");

test("Settings has the five speaker fields with correct defaults", () => {
  assert.match(store, /speakerEnabled:\s*boolean/);
  assert.match(store, /speakerEnvironment:\s*"on-site"\s*\|\s*"online"/);
  assert.match(store, /speakerGranularity:\s*"vad"\s*\|\s*"turn"/);
  assert.match(store, /speakerThreshold:\s*number/);
  assert.match(store, /speakerModelPath:\s*string/);
  // defaults in the reactive object
  assert.match(store, /speakerEnabled:\s*false/);
  assert.match(store, /speakerEnvironment:\s*"on-site"/);
  assert.match(store, /speakerGranularity:\s*"vad"/);
  assert.match(store, /speakerThreshold:\s*0\.45/);
  assert.match(store, /speakerModelPath:\s*""/);
});

const settings = readFileSync(new URL("../src/desktop/components/Settings.vue", import.meta.url), "utf8");

// The slider has to reach the measured band: same-voice 2 s windows score 0.52-0.87,
// different voices top out near 0.17, so a floor of 0.5 could not show that.
test("the threshold slider reaches below the voices' own similarity", () => {
  const field = settings.slice(settings.indexOf("speakerThreshold"), settings.indexOf("speakerThreshold") + 700);
  assert.match(field, /min="0\.3"/);
  assert.match(field, /max="0\.7"/);
});

const stream = readFileSync(new URL("../src/core/stream.ts", import.meta.url), "utf8");

test("Line interface has an optional speaker field", () => {
  assert.match(stream, /speaker\?:\s*string/);
});

test("current reactive has a speaker field", () => {
  assert.match(stream, /current\s*=\s*reactive\(\{[^}]*speaker:\s*""/s);
});

// The label is a token, so every place that shows one has to put words on it.
const RENDERED = [
  "../src/desktop/App.vue",
  "../src/desktop/Subtitle.vue",
  "../src/shared/History.vue",
  "../src/mobile/StreamList.vue",
  "../src/mobile/LiveCard.vue",
  "../src/core/stream.ts",
];

test("every view and the export put the label in the reader's language", () => {
  for (const file of RENDERED) {
    const src = readFileSync(new URL(file, import.meta.url), "utf8");
    assert.match(src, /speakerLabel\(/, `${file} shows a speaker label but never localizes it`);
  }
});
