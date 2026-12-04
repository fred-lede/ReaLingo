// The subtitle overlay shows who spoke even when 顯示內容 hides the line that label usually rides
// on. The overlay is a separate window with its own copy of the mode, so this runs its real setup.
import assert from 'node:assert/strict';
import test from 'node:test';
import { computed, nextTick, ref, watch } from 'vue';
import { vueScript } from './helpers/vue-script.mjs';
import { convertTarget, convertTranscript } from '../src/core/convert.ts';
import { sideLabel, speakerLabel } from '../src/core/speaker-picker.ts';

const STYLE = (mode) => ({
  mode, srcSize: 25, tgtSize: 40, opacity: 0.5, align: 'center', grow: false, locked: true,
});

function overlay(mode, current = { source: 'hello', target: '你好', sourceStash: '', targetStash: '', speaker: 'speaker#1' }) {
  const handlers = new Map();
  const state = vueScript(new URL('../src/desktop/Subtitle.vue', import.meta.url), {
    computed, ref, watch, nextTick,
    onMounted: () => {},
    listen: (name, cb) => { handlers.set(name, cb); return () => {}; },
    emitTo: () => {},
    settings: { sub: STYLE('both'), transcriptStyle: 'system' },
    initSettings: async () => {},
    current,
    lines: ref([]),
    locale: ref('en'),
    convertTranscript, convertTarget, speakerLabel, sideLabel,
    t: (key) => key,
  }, ['src', 'tgt', 'showSource', 'showTarget']);
  handlers.get('sub://style')({ payload: { ...STYLE(mode), transcribeOnly: false, transcriptStyle: 'system' } });
  return state;
}

test('the overlay keeps the speaker label when only the translation is shown', () => {
  const both = overlay('both');
  assert.equal(both.showSource.value, true);
  // The label rides on the transcript line, as usual.
  assert.equal(both.src.value, '[speakerUnregistered 1]  hello');
  assert.equal(both.tgt.value, '你好');

  const only = overlay('target');
  assert.equal(only.showSource.value, false);
  // With the transcript line gone, the label moves to the line that is shown rather than vanishing.
  assert.equal(only.tgt.value, '[speakerUnregistered 1]  你好');
});

test('a line the session never named says which capture path carried it', () => {
  // The meeting case without voiceprints: the audio is marked near/far, and a line has to say
  // something about who talked. The path stands in for the name, it never joins it.
  const unnamed = { source: 'hello', target: '你好', sourceStash: '', targetStash: '', side: 'far' };
  assert.equal(overlay('both', unnamed).src.value, '[sideFar]  hello');
  assert.equal(overlay('target', unnamed).tgt.value, '[sideFar]  你好');

  const named = { source: 'hello', target: '你好', sourceStash: '', targetStash: '', speaker: 'speaker#1', side: 'far' };
  assert.equal(overlay('both', named).src.value, '[speakerUnregistered 1]  hello');

  // One capture path: nothing to say.
  assert.equal(overlay('both', { source: 'hello', target: '你好', sourceStash: '', targetStash: '' }).src.value, 'hello');
});
