import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { bar, sideLevels } from '../src/core/input-level.ts';

const read = (p) => readFileSync(new URL(p, import.meta.url), 'utf8');

test('a meeting hands the meter both paths, a single source neither', () => {
  assert.deepEqual(sideLevels({ near: 0.3, far: 0.8 }), { near: 0.3, far: 0.8 });
  assert.equal(sideLevels({}), null, 'one capture path has no second level to show');
  assert.equal(sideLevels({ near: 0.3 }), null, 'half a pair would draw an empty bar for a path that is not there');
});

test('the bar scale is the same for every meter', () => {
  // 1.6x so a normal voice is not a stub; capped at the width of the bar.
  assert.equal(bar(0.5), 'scaleX(0.8)');
  assert.equal(bar(1), 'scaleX(1)');
  assert.equal(bar(0), 'scaleX(0)');
  assert.equal(bar(-1), 'scaleX(0)', 'a negative level must not shrink the bar backwards');
});

test('the desktop shows the two paths under the session meter', () => {
  const app = read('../src/desktop/App.vue');
  assert.match(app, /sideLevels\(levels\)/);
  assert.match(app, /v-if="paths" class="sides"/, 'the pair appears only when the backend reports two paths');
  assert.match(app, /t\("sideNear"\)/);
  assert.match(app, /t\("sideFar"\)/);
  assert.match(app, /bar\(level\)/, 'the main meter uses the same scale');
});

test('the phone reads the level the command actually returns', () => {
  const session = read('../src/core/session.ts');
  assert.match(session, /invoke<\{ peak: number; rms: number \}>\("input_level"\)/);
  assert.doesNotMatch(session, /invoke<number>\("input_level"\)/, 'the command answers an object, so a number cast fed the bar NaN');
});
