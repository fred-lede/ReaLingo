// The glossary is the app's own feature - local mode applies it after Whisper, and a remote
// protocol that cannot is told so inside the editor. It must not ride along in a group that only
// one vendor's protocol opens, which is how it vanished from local mode's settings sheet.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const sheet = readFileSync(new URL("../src/desktop/components/Settings.vue", import.meta.url), "utf8");
const i18n = readFileSync(new URL("../src/core/i18n.ts", import.meta.url), "utf8");

function sectionTag(marker) {
  const at = sheet.indexOf(marker);
  assert.ok(at > 0, `${marker} is in the settings sheet`);
  const open = sheet.lastIndexOf("<section", at);
  return sheet.slice(open, sheet.indexOf(">", open) + 1);
}

test("the glossary editor is shown whatever the mode or protocol", () => {
  const tag = sectionTag("<GlossaryEditor");
  assert.doesNotMatch(tag, /v-if/, `the glossary sits in ${tag} - it has nothing to do with the vendor`);
  assert.match(tag, /^<section class="group">$/, tag);
  assert.match(sheet, /<h3>\{\{ t\("glossary"\) \}\}<\/h3>/, "the group names itself, the editor starts with its hint");
});

test("vendor hotwords stay Qwen-only", () => {
  assert.match(sectionTag("<Hotwords"), /v-if="isQwen"/, "hotwords are a field only Qwen's API has");
});

test("the glossary heading exists in every language", () => {
  assert.equal(i18n.split("  glossary:").length - 1, 3, "glossary ×3");
});
