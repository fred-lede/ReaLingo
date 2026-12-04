// Dragging an audio file onto the window should land on the same rule the file dialog uses:
// one list of readable formats, one answer about what a dropped bundle of paths contains.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { AUDIO_EXT, audioFromDrop } from '../src/core/options.ts';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');

test('the dropped paths give up the first audio file in them', () => {
  assert.equal(audioFromDrop(['/Users/fred/a.mp3']), '/Users/fred/a.mp3');
  // A dropped bundle can carry anything next to the audio; the extension is case-free.
  assert.equal(audioFromDrop(['/Users/fred/notes.txt', '/Users/fred/b.WAV']), '/Users/fred/b.WAV');
  assert.equal(audioFromDrop(['/Users/fred/notes.txt']), '');
  assert.equal(audioFromDrop([]), '');
  // A folder has no extension to match.
  assert.equal(audioFromDrop(['/Users/fred/recordings']), '');
});

test('the drop reads exactly what the file dialog offers', () => {
  for (const ext of AUDIO_EXT) {
    assert.equal(audioFromDrop([`/x/a.${ext}`]), `/x/a.${ext}`, `.${ext} must be droppable`);
  }
});

test('the window listens for a drop and lands it in the same place the picker writes', () => {
  const app = read('../src/desktop/App.vue');
  assert.match(app, /onDragDropEvent/);
  assert.match(app, /audioFromDrop\(/);
  assert.match(app, /sourceKind\.value = "file"/);
  assert.match(app, /filePath\.value = path/);
  // Dragging has to be visible: the user needs to know the window will take the file.
  assert.match(app, /dropping/);
});

test('a dropped file says so when it cannot be used', () => {
  for (const file of ['../src/core/i18n.ts']) {
    const dict = read(file);
    for (const key of ['dropHere', 'dropNotAudio', 'dropWhileRunning']) {
      assert.equal(dict.split(`${key}:`).length - 1, 3, `${key} must be in all three dictionaries`);
    }
  }
});
