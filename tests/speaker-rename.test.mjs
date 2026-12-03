// A hand assignment is a rename, not a re-label of one row: every line of the session that
// carried the anonymous label reads the name, and the mapping is kept for history's meta line.
// Only OS I/O and persisted settings are stubbed; stream.ts runs unmodified.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { reactive, ref } from 'vue';

const settings = reactive({
  protocol: 'qwen38',
  model: 'm',
  sourceLang: 'auto',
  targetLang: 'en',
  transcriptStyle: 'system',
  sub: { mode: 'both' },
  history: true,
});
globalThis.__rnTest = { settings, locale: ref('en') };
registerHooks({
  resolve(specifier, context, next) {
    const name = specifier === '@tauri-apps/api/core' ? 'core'
      : specifier === '@tauri-apps/api/event' ? 'event'
      : specifier === '@tauri-apps/plugin-dialog' ? 'dialog'
      : /(?:^|\/)store(?:\.ts)?$/.test(specifier) ? 'store'
      : /(?:^|\/)i18n(?:\.ts)?$/.test(specifier) ? 'i18n'
      : /(?:^|\/)convert(?:\.ts)?$/.test(specifier) ? 'convert' : null;
    if (name) return { url: `rn-test:${name}`, shortCircuit: true };
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const url = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(url)) return next(url.href);
    }
    return next(specifier);
  },
  load(url, context, next) {
    const sources = {
      core: 'export const invoke = async () => undefined;',
      event: 'export const listen = async () => () => {};',
      dialog: 'export const open = async () => null; export const save = async () => null;',
      store: 'export const { settings } = globalThis.__rnTest;',
      i18n: 'export const { locale } = globalThis.__rnTest; export const t = (s) => s;',
      convert: 'export const convertTranscript = (s) => s; export const convertTarget = (s) => s; export const wantsTraditional = () => false; export const ensureTraditional = async () => {};',
    };
    if (url.startsWith('rn-test:')) return { format: 'module', shortCircuit: true, source: sources[url.split(':')[1]] };
    return next(url, context);
  },
});

const stream = await import('../src/core/stream.ts');

test('a hand assignment renames that speaker across every line of the session', () => {
  const a = { id: 1, source: '一句', target: '', at: 0, speaker: '講者 2', speakerSegment: 3 };
  const b = { id: 2, source: '二句', target: '', at: 1000, speaker: '講者 2', speakerSegment: 4 };
  const c = { id: 3, source: '三句', target: '', at: 2000, speaker: '講者 1', speakerSegment: 5 };
  stream.lines.value = [a, b, c];
  stream.sessionLines.value = [a, b, c];
  stream.current.speaker = '講者 2';

  stream.renameSpeakerLines('講者 2', '王總');

  assert.equal(a.speaker, '王總');
  assert.equal(b.speaker, '王總');
  assert.equal(c.speaker, '講者 1', 'another speaker keeps its label');
  assert.equal(stream.current.speaker, '王總');
  // History resolves old sessions through this mapping, so it has to be recorded.
  assert.deepEqual(stream.speakerRenames(), { '講者 2': '王總' });
});

test('a cleared session forgets the names it was given', () => {
  stream.clearStream();
  assert.deepEqual(stream.speakerRenames(), {});
});
