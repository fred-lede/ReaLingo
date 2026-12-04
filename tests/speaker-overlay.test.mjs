// The subtitle overlay shows the speaker label even when 顯示內容 hides the line it usually rides
// on. The overlay is a separate window with its own copy of the mode, so this runs its real setup.
import assert from 'node:assert/strict';
import test from 'node:test';
import { computed, nextTick, ref, watch } from 'vue';
import { vueScript } from './helpers/vue-script.mjs';
import { convertTarget, convertTranscript } from '../src/core/convert.ts';
import { speakerLabel } from '../src/core/speaker-picker.ts';

const STYLE = (mode) => ({
  mode, srcSize: 25, tgtSize: 40, opacity: 0.5, align: 'center', grow: false, locked: true,
});

function overlay(mode) {
  const handlers = new Map();
  const state = vueScript(new URL('../src/desktop/Subtitle.vue', import.meta.url), {
    computed, ref, watch, nextTick,
    onMounted: () => {},
    listen: (name, cb) => { handlers.set(name, cb); return () => {}; },
    emitTo: () => {},
    settings: { sub: STYLE('both'), transcriptStyle: 'system' },
    initSettings: async () => {},
    current: { source: 'hello', target: '你好', sourceStash: '', targetStash: '', speaker: 'speaker#1' },
    lines: ref([]),
    locale: ref('en'),
    convertTranscript, convertTarget, speakerLabel,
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
