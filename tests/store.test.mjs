import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { nextTick } from 'vue';

let saved;
let secure = false;
const persisted = [];
globalThis.__settingsTest = {
  load: async () => ({ get: async () => saved, set: async (_key, value) => persisted.push(value) }),
  invoke: async (cmd) => cmd === 'platform' ? { keyring: secure } : '',
};
globalThis.localStorage = {
  __m: new Map(),
  getItem: (k) => globalThis.localStorage.__m.get(k) ?? null,
  setItem: (k, v) => globalThis.localStorage.__m.set(k, v),
};
globalThis.document = { documentElement: { dataset: {} } };
globalThis.window = { matchMedia: () => ({ matches: false, addEventListener: () => {} }), setTimeout, clearTimeout };
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '@tauri-apps/plugin-store') return { url: 'settings-test:store', shortCircuit: true };
    if (specifier === '@tauri-apps/api/core') return { url: 'settings-test:core', shortCircuit: true };
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const url = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(url)) return next(url.href);
    }
    return next(specifier);
  },
  load(url, context, next) {
    if (url === 'settings-test:store') return { format: 'module', shortCircuit: true, source: 'export const load = globalThis.__settingsTest.load;' };
    if (url === 'settings-test:core') return { format: 'module', shortCircuit: true, source: 'export const invoke = globalThis.__settingsTest.invoke;' };
    return next(url, context);
  },
});
let seq = 0;
const fresh = () => import(`../src/core/store.ts?test=${++seq}`);

test('the speaker threshold starts where one voice still matches itself', async () => {
  saved = undefined;
  const store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.speakerThreshold, 0.45);

  // 0.80 was the shipped default and the measurement says it splits about 97% of
  // one voice's own two-second windows, so a saved copy of it is not a choice.
  saved = { speakerThreshold: 0.8 };
  const moved = await fresh();
  await moved.initSettings(false);
  assert.equal(moved.settings.speakerThreshold, 0.45);

  // Anything else the user set by hand stays.
  saved = { speakerThreshold: 0.62 };
  const kept = await fresh();
  await kept.initSettings(false);
  assert.equal(kept.settings.speakerThreshold, 0.62);
});

test('Android retains a user key in its settings fallback and saves edits', async () => {
  secure = false;
  saved = { apiKey: 'existing-key', keepScreenOn: false };
  const store = await fresh();
  await store.initSettings();
  assert.equal(store.activeKey(), 'existing-key');
  assert.equal(store.settings.keepScreenOn, false);
  store.setActiveKey('updated-key');
  await nextTick();
  assert.equal(persisted.at(-1).apiKey, 'updated-key');
});

test('credentials remain separate when the phone switches vendors', async () => {
  saved = undefined;
  const store = await fresh();
  store.setActiveKey('qwen-key');
  store.switchProtocol('openai');
  assert.equal(store.activeKey(), '');
  store.setActiveKey('openai-key');
  store.switchProtocol('qwen35');
  assert.equal(store.activeKey(), 'qwen-key');
  store.switchProtocol('openai');
  assert.equal(store.activeKey(), 'openai-key');
});

test('custom models and proxy URLs survive a round trip between providers', async () => {
  const store = await fresh();
  store.settings.model = 'custom-qwen';
  store.settings.url = 'wss://proxy.example';
  assert.equal(store.switchProtocol('openai'), true);
  store.settings.model = 'custom-openai';
  store.switchProtocol('qwen38');
  assert.equal(store.settings.model, 'custom-qwen');
  assert.equal(store.settings.url, 'wss://proxy.example');
  assert.equal(store.switchProtocol('qwen38'), false);
});

test('old subtitle settings migrate without discarding explicit choices', async () => {
  secure = false;
  saved = { sub: { fontSize: 40, locked: false }, stream: { srcSize: 999, tgtSize: 'bad' } };
  const store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.sub.srcSize, 25);
  assert.equal(store.settings.sub.tgtSize, 40);
  assert.equal(store.settings.sub.locked, false);
  assert.equal(store.settings.sub.mobileWidth, 88);
  assert.equal(store.settings.sub.fontSize, undefined);
  assert.equal(store.settings.stream.srcSize, 32);
  assert.equal(store.settings.stream.tgtSize, 16);
});

test('the retired Gemini 3.5 preset moves to 4, and a custom Gemini model stays', async () => {
  secure = false;
  saved = {
    protocol: 'gemini',
    model: 'gemini-3.5-live-translate-preview',
    savedModels: { gemini: 'gemini-3.5-live-translate-preview', qwen38: 'qwen-proxy-x' },
  };
  let store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.model, 'gemini-4-live-translate');
  assert.equal(store.settings.savedModels.gemini, 'gemini-4-live-translate');
  assert.equal(store.settings.savedModels.qwen38, 'qwen-proxy-x');

  saved = { protocol: 'gemini', model: 'gemini-proxy-x' };
  store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.model, 'gemini-proxy-x');

  // The same string under another protocol is left alone: it belongs to that protocol.
  saved = { protocol: 'qwen38', model: 'gemini-3.5-live-translate-preview' };
  store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.model, 'gemini-3.5-live-translate-preview');
});

test('phone hotwords, workspace and subtitle controls persist together', async () => {
  secure = false;
  saved = { hotwords: { 人工智能: 'AI' }, workspaceId: 'llm-example', sub: { mobileWidth: 72, locked: true } };
  const store = await fresh();
  await store.initSettings();
  assert.deepEqual(store.settings.hotwords, { 人工智能: 'AI' });
  assert.equal(store.settings.workspaceId, 'llm-example');
  assert.equal(store.settings.sub.mobileWidth, 72);
  store.settings.hotwords = { 实时翻译: 'Live translation' };
  await nextTick();
  assert.deepEqual(persisted.at(-1).hotwords, { 实时翻译: 'Live translation' });
});

test('the transcript script follows the UI by default and keeps an explicit pick', async () => {
  secure = false;
  saved = undefined;
  const store = await fresh();
  await store.initSettings(false);
  assert.equal(store.settings.transcriptStyle, 'system');

  saved = { transcriptStyle: "zh-TW" };
  const restored = await fresh();
  await restored.initSettings(false);
  assert.equal(restored.settings.transcriptStyle, "zh-TW");
});

test('where a credential store exists persisted settings never contain API keys', async () => {
  secure = true;
  saved = undefined;
  const store = await fresh();
  await store.initSettings();
  store.setActiveKey('must-not-persist');
  await nextTick();
  assert.equal(persisted.at(-1).apiKey, '');
  assert.equal(store.activeKey(), 'must-not-persist');
});

test('a legacy zh choice on a zh-Hant system re-reads as follow system, and later explicit picks stick', async () => {
  const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  const setLang = (language) => Object.defineProperty(globalThis, 'navigator', { value: { language }, configurable: true });
  try {
    // Before Traditional Chinese existed the toggle only wrote "zh"/"en" and every Chinese
    // system rendered Simplified, so a saved "zh" meant "Chinese", not "Simplified".
    globalThis.localStorage.__m.delete('ui-lang-hant');
    setLang('zh-TW');
    saved = { uiLang: 'zh' };
    let store = await fresh();
    await store.initSettings(false);
    assert.equal(store.settings.uiLang, 'system');

    // The one-shot marker keeps a deliberate 简体 pick made afterwards from being undone.
    saved = { uiLang: 'zh' };
    store = await fresh();
    await store.initSettings(false);
    assert.equal(store.settings.uiLang, 'zh');
  } finally {
    if (nav) Object.defineProperty(globalThis, 'navigator', nav);
  }
});

test('a zh-CN install keeps its explicit Simplified choice', async () => {
  const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  try {
    globalThis.localStorage.__m.delete('ui-lang-hant');
    Object.defineProperty(globalThis, 'navigator', { value: { language: 'zh-CN' }, configurable: true });
    saved = { uiLang: 'zh' };
    const store = await fresh();
    await store.initSettings(false);
    assert.equal(store.settings.uiLang, 'zh');
  } finally {
    if (nav) Object.defineProperty(globalThis, 'navigator', nav);
  }
});

test('system output remains the default and old or specific device preferences are preserved', async () => {
  secure = false;
  for (const output of [undefined, 'headphones', 'speaker', 'device|AAudio:12|Buds A']) {
    saved = output === undefined ? {} : { output };
    const store = await fresh();
    await store.initSettings();
    assert.equal(store.settings.output, output ?? '');
    store.settings.output = '';
    await nextTick();
    if (output) assert.equal(persisted.at(-1).output, '');
  }
});
