// The overlay plate is a window, so its width is what decides how much of a sentence is
// visible. It used to be whatever tauri.conf.json said (960) forever, and a long line simply
// fell off the edges: these pin the new rule — grow to the text, stop at 80% of the display,
// wrap to two lines at most, and keep the tail when even that is not enough.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { WIDTH_CAP, centerShift, plateWidth } from "../src/core/subtitle-fit.ts";

test("the plate grows to its text but never past 80% of the display", () => {
  assert.equal(WIDTH_CAP, 0.8);
  // A short line gets a small plate: no full-width slab for four characters.
  assert.equal(plateWidth(120, 1440), 320);
  // A normal sentence widens it, padding included.
  assert.equal(plateWidth(700, 1440), 752);
  // A long one stops at 80% of this display (1152) and wraps instead of running off.
  assert.equal(plateWidth(2000, 1440), 1152);
  // The same sentence fits outright on a 4K display, whose ceiling is 3072.
  assert.equal(plateWidth(2000, 3840), 2052);
  assert.equal(plateWidth(4000, 3840), 3072);
});

test("widening keeps the plate centred where the user parked it", () => {
  assert.equal(centerShift(960, 1152), -96);
  assert.equal(centerShift(1152, 960), 96);
  assert.equal(centerShift(800, 800), 0);
});

test("the overlay window follows that rule, and caps the text at two lines", () => {
  const s = readFileSync(new URL("../src/desktop/Subtitle.vue", import.meta.url), "utf8");
  assert.match(s, /plateWidth\(/, "the window width has to be computed, not fixed");
  assert.match(s, /centerShift\(/, "and the window has to move back to stay centred");
  assert.match(s, /screen\.availWidth/, "the cap is the display the overlay actually sits on");
  assert.match(s, /new LogicalSize\(wantW, wantH\)/);
  // Two lines of its own size per row — and the newest words are the ones that stay.
  assert.match(s, /\.bar:not\(\.ticker\) p \{\s*max-height: 2\.8em; overflow: hidden; \}/);
  assert.match(s, /p\.scrollTop = p\.scrollHeight/);
  // Measured off the real styles, so letter-spacing and the two row sizes both count.
  assert.match(s, /class="src measure"/);
  assert.match(s, /class="tgt measure"/);
});

test("moving the bar is one click, not an unlock ritual", () => {
  const app = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  const s = readFileSync(new URL("../src/desktop/Subtitle.vue", import.meta.url), "utf8");
  // The main window owns the lock, so it unlocks on request and asks the overlay to come back.
  assert.match(app, /t\("subMove"\)/);
  assert.match(app, /settings\.sub\.locked = false/);
  assert.match(app, /emitTo\("subtitle", "sub:\/\/move"/);
  // It re-locks by itself once the drag is over, so the click-through default survives.
  assert.match(app, /listen<\{[^}]*\}>\("sub:\/\/moved"/);
  assert.match(app, /settings\.sub\.locked = true/);
  // Only a drag the user made counts: a resize from the text growing must not lock it back.
  assert.match(s, /listen<\{ on: boolean \}>\("sub:\/\/move"/);
  assert.match(s, /@pointerdown="dragged = true"/);
  assert.match(s, /emitTo\("main", "sub:\/\/moved",/);
});
