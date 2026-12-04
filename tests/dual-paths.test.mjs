// A meeting with two capture paths can be recognised two ways, and the difference is only honest
// if the app says which one ran: per path, or mixed because both paths are the same device. The
// reason is shown once while the session runs and stored with it, so a reopened session reads the
// same explanation.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { reactive, ref } from 'vue';

const settings = reactive({
  protocol: 'qwen38', model: 'm', mode: 'local', sourceLang: 'auto', targetLang: 'en',
  transcriptStyle: 'system', sub: { mode: 'both' }, history: true,
  whisperModelPath: "/models/whisper.bin", translationModelPath: "/models/qwen.gguf",
});
globalThis.__pathsTest = { settings, locale: ref('en') };
registerHooks({
  resolve(specifier, context, next) {
    const name = specifier === '@tauri-apps/api/core' ? 'core'
      : specifier === '@tauri-apps/api/event' ? 'event'
      : specifier === '@tauri-apps/plugin-dialog' ? 'dialog'
      : /(?:^|\/)store(?:\.ts)?$/.test(specifier) ? 'store'
      : /(?:^|\/)i18n(?:\.ts)?$/.test(specifier) ? 'i18n' : null;
    if (name) return { url: `paths-test:${name}`, shortCircuit: true };
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const url = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(url)) return next(url.href);
    }
    return next(specifier);
  },
  load(url, context, next) {
    const sources = {
      core: 'export const invoke = async (cmd, args) => { (globalThis.__pathsTest.calls ??= []).push([cmd, args]); };',
      event: 'export const listen = globalThis.__pathsTest.listen;',
      dialog: 'export const save = async () => null;',
      store: 'export const { settings } = globalThis.__pathsTest;',
      i18n: 'export const { locale } = globalThis.__pathsTest; export const t = (s) => s;',
    };
    if (url.startsWith('paths-test:')) return { format: 'module', shortCircuit: true, source: sources[url.split(':')[1]] };
    return next(url, context);
  },
});

const events = new Map();
globalThis.__pathsTest.listen = async (name, cb) => { events.set(name, cb); return () => events.delete(name); };
const stream = await import('../src/core/stream.ts');
const { pathsHint } = await import('../src/core/source.ts');

const raw = (payload) => events.get('rt://raw')({ payload });

test('the note names the mode that ran, and stays silent about a plain mixed session', () => {
  assert.equal(pathsHint('dual'), 'pathsDual');
  assert.equal(pathsHint('same-endpoint'), 'pathsMixedSame');
  // A cloud session is mixed because that is how it works, not because of a device clash: the
  // user asked for nothing, so there is nothing to explain.
  assert.equal(pathsHint('mixed'), '');
  assert.equal(pathsHint(undefined), '');
});

test('the meeting mode arrives with the session, is saved, and leaves when the panel is cleared', async () => {
  await stream.start({ kind: "device", id: "mic|1" }, false);
  raw({ type: 'local.paths', mode: 'dual', reason: null });
  assert.equal(stream.pathsNote.value, 'pathsDual', 'the stream says the two paths are read apart');
  const wrote = (globalThis.__pathsTest.calls ?? []).filter(([cmd]) => cmd === 'history_set_paths');
  assert.deepEqual(wrote.map(([, args]) => [args.id ? "named" : "", args.mode]), [["named", "dual"]], 'the session file keeps the mode it ran');
  raw({ type: 'local.paths', mode: 'mixed', reason: 'same-endpoint' });
  assert.equal(stream.pathsNote.value, 'pathsMixedSame');
  stream.clearStream();
  assert.equal(stream.pathsNote.value, '', 'a cleared panel does not keep explaining the last session');
});

test('the note is rendered, saved, and readable in a reopened session', () => {
  const app = readFileSync(new URL('../src/desktop/App.vue', import.meta.url), 'utf8');
  assert.match(app, /pathsNote/, 'the desktop shows the reason once, above the stream');
  assert.match(app, /class="hint">\{\{ t\(pathsNote\) \}\}/, 'the reason is a hint line, not another control');
  const history = readFileSync(new URL('../src/shared/History.vue', import.meta.url), 'utf8');
  assert.match(history, /meta\?\.paths/, 'a reopened session says which mode ran');
  const rust = readFileSync(new URL('../src-tauri/src/history.rs', import.meta.url), 'utf8');
  assert.match(rust, /paths: Option<String>,/, 'the mode is written into the session header');
  assert.match(rust, /fn set_paths|pub fn history_set_paths/, 'and can be set once capture has chosen it');
});

test('the two explanations exist in every language', () => {
  const i18n = readFileSync(new URL('../src/core/i18n.ts', import.meta.url), 'utf8');
  for (const key of ['pathsDual', 'pathsMixedSame']) {
    assert.equal(i18n.match(new RegExp(`\\b${key}:`, 'g'))?.length ?? 0, 3, `${key} ×3`);
  }
});
