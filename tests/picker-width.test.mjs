// The popup used to be exactly as wide as the trigger, which cut a long device name to an
// ellipsis in a narrow sidebar. The width rule is pure, so it is tested as arithmetic first.
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";
import { test } from "node:test";

const picker = readFileSync(new URL("../src/desktop/components/Picker.vue", import.meta.url), "utf8");
const { popWidth, POP_WIDTH_CAP, POP_EDGE } = await import("../src/core/options.ts");

test("a popup grows to the name it has to show, not to the sidebar column", () => {
  // A 180px trigger in a 1200px window may grow to the cap: "Mac mini 的 AI 調音麥克風" fits.
  assert.equal(popWidth(100, 180, 1200), POP_WIDTH_CAP);
  // Near the right edge the window wins over the cap, so the list never runs off screen.
  assert.equal(popWidth(1000, 180, 1200), 1200 - 1000 - POP_EDGE);
  // A trigger wider than the room keeps its own width; the label ellipsises again past the cap.
  assert.equal(popWidth(20, 300, 320), 300);
});

test("the popup is placed by a floor and a ceiling, never by a fixed width", () => {
  assert.match(picker, /minWidth: `\$\{r\.width\}px`/);
  assert.match(picker, /maxWidth: `\$\{popWidth\(r\.left, r\.width, window\.innerWidth\)\}px`/);
  assert.doesNotMatch(picker, /^\s{4}width: `\$\{r\.width\}px`,$/m);
});
