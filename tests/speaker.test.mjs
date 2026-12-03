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
  assert.match(store, /speakerThreshold:\s*0\.80/);
  assert.match(store, /speakerModelPath:\s*""/);
});

const stream = readFileSync(new URL("../src/core/stream.ts", import.meta.url), "utf8");

test("Line interface has an optional speaker field", () => {
  assert.match(stream, /speaker\?:\s*string/);
});

test("current reactive has a speaker field", () => {
  assert.match(stream, /current\s*=\s*reactive\(\{[^}]*speaker:\s*""/s);
});
