// A speaker label must survive every 顯示內容 setting. It belongs to the line, not to whichever
// of the two lines the mode happens to show, so 僅譯文 exports must carry it too.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { reactive, ref } from 'vue';

const settings = reactive({
  protocol: 'qwen38', model: 'm', sourceLang: 'auto', targetLang: 'en',
  transcriptStyle: 'system', sub: { mode: 'both' },
});
globalThis.__spkExport = { settings, locale: ref('en') };
registerHooks({
  resolve(specifier, context, next) {
    const name = specifier === '@tauri-apps/api/core' ? 'core'
      : specifier === '@tauri-apps/api/event' ? 'event'
      : specifier === '@tauri-apps/plugin-dialog' ? 'dialog'
      : /(?:^|\/)store(?:\.ts)?$/.test(specifier) ? 'store'
      : /(?:^|\/)i18n(?:\.ts)?$/.test(specifier) ? 'i18n' : null;
    if (name) return { url: `spk-export:${name}`, shortCircuit: true };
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
      dialog: 'export const save = async () => null;',
      store: 'export const { settings } = globalThis.__spkExport;',
      // t() returns the key, so the anonymous label reads "speakerUnregistered 1" here.
      i18n: 'export const { locale } = globalThis.__spkExport; export const t = (s) => s;',
    };
    if (url.startsWith('spk-export:')) return { format: 'module', shortCircuit: true, source: sources[url.split(':')[1]] };
    return next(url, context);
  },
});

const stream = await import('../src/core/stream.ts');

const WHO = 'speakerUnregistered 1：';

function cueTexts(file) {
  return file.split('\n\n').filter(Boolean).map((cue) => cue.replace(/\n$/, '').split('\n').slice(2).join('\n'));
}

test('the speaker label is exported whatever 顯示內容 is set to', () => {
  const rows = [
    { source: 'hello', target: '你好', speaker: 'speaker#1', start: 0, end: 2000, at: 0 },
    { source: 'bye', target: '再見', speaker: 'speaker#2', start: 2000, end: 4000, at: 2000 },
  ];

  settings.sub.mode = 'both';
  assert.deepEqual(cueTexts(stream.exportSrt(rows)), [
    `${WHO}hello\n你好`,
    `speakerUnregistered 2：bye\n再見`,
  ]);

  settings.sub.mode = 'source';
  assert.equal(stream.exportTxt(rows), `${WHO}hello\n\nspeakerUnregistered 2：bye`);

  // The gap this test was written for: with only the translation shown there is no source line to
  // carry the label, and the speaker used to disappear from the file entirely.
  settings.sub.mode = 'target';
  assert.deepEqual(cueTexts(stream.exportSrt(rows)), [`${WHO}你好`, `speakerUnregistered 2：再見`]);
  assert.equal(stream.exportTxt(rows), `${WHO}你好\n\nspeakerUnregistered 2：再見`);
});

test('a line with no speaker is exported unchanged, and the label appears once per line', () => {
  settings.sub.mode = 'both';
  const rows = [{ source: 'plain', target: '普通', start: 0, end: 1000, at: 0 }];
  assert.equal(stream.exportTxt(rows), 'plain\n普通');
  const named = [{ source: 'hi', target: '嗨', speaker: '王總', start: 0, end: 1000, at: 0 }];
  // A chosen name is used as it stands, and only once.
  assert.equal(stream.exportTxt(named), '王總：hi\n嗨');
});

test('a line the session never named says which side spoke', () => {
  // The meeting case without voiceprints: the mixer knows which path carried each stretch, and an
  // unnamed line says so. The path stands in for a name; it never joins one.
  const rows = [
    { source: 'hello', target: '你好', side: 'near', start: 0, end: 2000, at: 0 },
    { source: 'bye', target: '再見', side: 'far', start: 2000, end: 4000, at: 2000 },
  ];

  settings.sub.mode = 'both';
  assert.deepEqual(cueTexts(stream.exportSrt(rows)), ['sideNear：hello\n你好', 'sideFar：bye\n再見']);

  settings.sub.mode = 'target';
  assert.equal(stream.exportTxt(rows), 'sideNear：你好\n\nsideFar：再見');

  settings.sub.mode = 'both';
  const named = [{ source: 'hi', target: '嗨', speaker: '王總', side: 'near', start: 0, end: 1000, at: 0 }];
  assert.equal(stream.exportTxt(named), '王總：hi\n嗨', 'a name says more than the path');
});
