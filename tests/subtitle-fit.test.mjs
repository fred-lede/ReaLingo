// The overlay plate is a window, so its width is what decides how much of a sentence is
// visible. It used to be whatever tauri.conf.json said (960) forever, and a long line simply
// fell off the edges: these pin the new rule — grow to the text, stop at 80% of the display,
// then do whatever the 長句處理 switch says (grow taller, or one line that keeps its tail) —
// and keep the plate clear of the Dock.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { WIDTH_CAP, centerShift, clampBottom, initialSpot, plateWidth } from "../src/core/subtitle-fit.ts";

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

test("the overlay window follows that rule, and stays clear of the Dock", () => {
  const s = readFileSync(new URL("../src/desktop/Subtitle.vue", import.meta.url), "utf8");
  assert.match(s, /plateWidth\(/, "the window width has to be computed, not fixed");
  assert.match(s, /centerShift\(/, "and the window has to move back to stay centred");
  assert.match(s, /screen\.availWidth/, "the cap is the display the overlay actually sits on");
  assert.match(s, /new LogicalSize\(wantW, wantH\)/);
  // The height belongs to the 長句處理 switch: 自動加高 wraps and grows, 單行滾動 keeps one line.
  // The plate must not add a cap of its own on top of that choice.
  assert.doesNotMatch(s, /max-height: 2\.8em/, "no line cap the user did not ask for");
  assert.doesNotMatch(s, /p\.scrollTop = p\.scrollHeight/, "a grown plate shows all of its lines");
  // The bottom edge is pinned, so it has to stop where the Dock begins — both when the plate
  // sizes itself and when a saved spot is restored, which is what the user sees first.
  assert.match(s, /currentMonitor\(/, "the display the plate is on, not the primary one");
  assert.match(s, /workArea/, "its usable area, which is where the Dock is already subtracted");
  assert.match(s, /bottom - wantH/, "the fitted plate is placed from the clamped bottom");
  assert.equal((s.match(/clampBottom\(/g) ?? []).length, 2, "once per fit, once per saved spot");
  assert.match(s, /initialSpot\(/, "a plate that has never been moved is placed from the usable area");
  // Measured off the real styles, so letter-spacing and the two row sizes both count.
  assert.match(s, /class="src measure"/);
  assert.match(s, /class="tgt measure"/);
  // The switch row has to say what the plate now does before it gets here, or the two buttons
  // look like they decide the width too.
  const app = readFileSync(new URL("../src/desktop/App.vue", import.meta.url), "utf8");
  assert.match(app, /t\("subFitHint"\)/);
  const i18n = readFileSync(new URL("../src/core/i18n.ts", import.meta.url), "utf8");
  assert.equal((i18n.match(/subFitHint:/g) ?? []).length, 3, "one per language dictionary");
});

test("a plate that has never been moved lands bottom-centred", () => {
  // The spot in tauri.conf.json is one guess at one Mac; the usable area is what every OS knows.
  assert.deepEqual(initialSpot({ x: 0, y: 0, w: 1440, h: 836 }, 960, 220), { x: 240, y: 608 });
  assert.deepEqual(initialSpot({ x: 0, y: 0, w: 1920, h: 1032 }, 960, 220), { x: 480, y: 804 });
  // A second monitor to the right gets its own centre, negative coordinates included.
  assert.deepEqual(initialSpot({ x: 1920, y: 0, w: 1920, h: 1080 }, 960, 220), { x: 2400, y: 852 });
  assert.deepEqual(initialSpot({ x: -1920, y: 0, w: 1920, h: 1080 }, 960, 220), { x: -1440, y: 852 });
});

test("a plate that would sit on the Dock is lifted to just above it", () => {
  // The spot in tauri.conf.json (y 700 + height 220) ends at 920, which is inside the Dock
  // strip of a 1440×900 laptop whose usable area stops at 836.
  assert.equal(clampBottom(920, 836), 828);
  // A plate the user parked higher stays exactly where they put it.
  assert.equal(clampBottom(600, 836), 600);
  // A Dock set to hide leaves the usable area at the screen edge, so a low plate is fine.
  assert.equal(clampBottom(1010, 1080), 1010);
  // Dragging it down onto the Dock is allowed while dragging, but the plate is not left there
  // the next time it sizes itself.
  assert.equal(clampBottom(1200, 836), 828);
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
