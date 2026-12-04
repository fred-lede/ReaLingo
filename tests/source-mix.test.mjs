// One session, two capture paths: the microphone and the machine's own output can run
// together, and what the backend is asked for follows the switches. The rules live in
// session.ts as plain functions so the desktop and the phone cannot drift apart; only OS I/O
// and persisted settings are stubbed here.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { reactive, ref, nextTick } from 'vue';

const settings = reactive({
  protocol: 'openai', model: 'gpt-realtime', sourceLang: 'auto', targetLang: 'zh',
  twoWay: false, speak: false, voice: 'Tina', savedVoices: {}, history: false,
  recordMic: false, recordSystem: false, recordFormat: 'wav',
  capMic: true, capSystem: false, capMicDevice: '', capSystemDevice: '',
});
const caps = ref({ os: 'macos', loopback: true, keyring: true });
const DEVICES = [
  { id: 'mic|A', name: 'Mic A', loopback: false },
  { id: 'mic|USB', name: 'Conference bar', loopback: false },
  { id: 'sys|B', name: 'Speakers', loopback: true },
  { id: 'sys|USB', name: 'Conference bar', loopback: true },
];
globalThis.__srcTest = {
  settings, caps, locale: ref('en'), activeKey: () => 'test-key',
  invoke: async (cmd, args) => {
    if (cmd === 'list_devices') return DEVICES;
    if (cmd === 'default_device') return args?.loopback ? 'sys|B' : 'mic|A';
    return undefined;
  },
  listen: async () => () => {},
};
globalThis.localStorage = { getItem: () => null, setItem: () => {} };
globalThis.window = { setTimeout, clearTimeout };

registerHooks({
  resolve(specifier, context, next) {
    const name = specifier === '@tauri-apps/api/core' ? 'core'
      : specifier === '@tauri-apps/api/event' ? 'event'
      : specifier === '@tauri-apps/plugin-dialog' ? 'dialog'
      : /(?:^|\/)store(?:\.ts)?$/.test(specifier) ? 'store'
      : /(?:^|\/)platform(?:\.ts)?$/.test(specifier) ? 'platform'
      : /(?:^|\/)i18n(?:\.ts)?$/.test(specifier) ? 'i18n' : null;
    if (name) return { url: `src-test:${name}`, shortCircuit: true };
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const url = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(url)) return next(url.href);
    }
    return next(specifier);
  },
  load(url, context, next) {
    const sources = {
      core: 'export const invoke = globalThis.__srcTest.invoke;',
      event: 'export const listen = globalThis.__srcTest.listen;',
      dialog: 'export const save = async () => null;',
      store: 'export const { settings, activeKey } = globalThis.__srcTest;',
      platform: 'export const { caps } = globalThis.__srcTest;',
      i18n: 'export const { locale } = globalThis.__srcTest; export const t = (s) => s;',
    };
    if (url.startsWith('src-test:')) return { format: 'module', shortCircuit: true, source: sources[url.split(':')[1]] };
    return next(url, context);
  },
});

const session = await import('../src/core/session.ts');
const { captureModeOf, nextCapture, sourceOf, endpointShared, fallbackDevice, useSession } = session;

test('the two paths combine, and the last one standing cannot be turned off', () => {
  const mic = { mic: true, system: false, file: false };
  assert.equal(captureModeOf(mic), 'mic');
  assert.equal(captureModeOf({ ...mic, system: true }), 'mix');
  assert.equal(captureModeOf({ mic: false, system: true, file: false }), 'system');
  assert.equal(captureModeOf({ mic: true, system: true, file: true }), 'file', 'a file replaces both');

  assert.deepEqual(nextCapture(mic, 'system'), { mic: true, system: true, file: false });
  assert.deepEqual(nextCapture({ mic: true, system: true, file: false }, 'system'), mic);
  assert.deepEqual(nextCapture(mic, 'mic'), mic, 'turning the only path off would leave nothing to hear');
  assert.deepEqual(nextCapture(mic, 'mic'), mic);
  assert.deepEqual(nextCapture({ mic: false, system: true, file: false }, 'mic'), { mic: true, system: true, file: false });
  // Picking a path from the file chip leaves file mode, so the mic switch is back on.
  assert.deepEqual(nextCapture({ mic: false, system: false, file: true }, 'mic'), { mic: true, system: false, file: false });
});

test('both paths ask the backend for one mixed capture', () => {
  assert.deepEqual(sourceOf('mix', 'mic|A', 'sys|B', ''), { kind: 'mix', micId: 'mic|A', sysId: 'sys|B' });
  assert.deepEqual(sourceOf('mic', 'mic|A', 'sys|B', ''), { kind: 'device', id: 'mic|A' });
  assert.deepEqual(sourceOf('system', 'mic|A', 'sys|B', ''), { kind: 'device', id: 'sys|B' });
  assert.deepEqual(sourceOf('file', 'mic|A', 'sys|B', '/tmp/meeting.mp3'), { kind: 'file', path: '/tmp/meeting.mp3' });
});

test('one physical endpoint on both paths is recognised, and that is allowed', () => {
  // A USB conference bar is one Core Audio device for both directions; only our prefix differs.
  assert.equal(endpointShared('mic|USB', 'sys|USB'), true);
  assert.equal(endpointShared('mic|A', 'sys|B'), false);
  assert.equal(endpointShared('', ''), false, 'nothing chosen is not the same thing');
});

test('a remembered device that disappeared falls back to the system default', () => {
  assert.equal(fallbackDevice(DEVICES, 'mic|A', false, null), 'mic|A', 'still plugged in: keep it');
  assert.equal(fallbackDevice(DEVICES, 'mic|gone', false, 'mic|A'), 'mic|A');
  assert.equal(fallbackDevice(DEVICES, 'mic|gone', false, null), 'mic|A', 'no default: take the first');
  assert.equal(fallbackDevice(DEVICES, '', true, 'sys|B'), 'sys|B');
  assert.equal(fallbackDevice([], 'mic|gone', false, null), '', 'nothing to choose from');
});

test('the session composable carries the switches through to what can start', async () => {
  Object.assign(settings, { capMic: true, capSystem: false, capMicDevice: '', capSystemDevice: '' });
  const s = useSession(false);
  await s.refreshDevices();
  assert.equal(s.sourceKind.value, 'mic');
  assert.equal(s.micOn.value, true);
  assert.equal(s.systemOn.value, false);

  s.toggleCapture('system');
  assert.equal(s.sourceKind.value, 'mix');
  assert.equal(s.canStart.value, false, 'no endpoint chosen for one side yet');
  // Choosing an endpoint asks the OS, which is a promise on top of the watcher's own tick.
  await nextTick();
  await new Promise((done) => setTimeout(done, 0));
  assert.equal(settings.capMicDevice, 'mic|A', 'the remembered microphone is picked and remembered');
  assert.equal(settings.capSystemDevice, 'sys|B');
  assert.equal(s.canStart.value, true);
  assert.deepEqual(s.buildSource(), { kind: 'mix', micId: 'mic|A', sysId: 'sys|B', record: false, format: 'wav' });
  assert.deepEqual(
    await s.toggle(),
    true,
    'the run button asks for the mix',
  );

  s.toggleCapture('system');
  assert.equal(s.sourceKind.value, 'mic');
  assert.deepEqual(s.buildSource(), { kind: 'device', id: 'mic|A', record: false, format: 'wav' });
});

test('each picker offers its own direction', async () => {
  const s = useSession(false);
  await s.refreshDevices();
  assert.deepEqual(s.micOptions.value.map((o) => o.value), ['mic|A', 'mic|USB']);
  assert.deepEqual(s.systemOptions.value.map((o) => o.value), ['sys|B', 'sys|USB']);
});

test('the switches and both endpoints are settings, and both shells use the shared rules', () => {
  const store = readFileSync('src/core/store.ts', 'utf8');
  for (const key of ['capMic', 'capSystem', 'capMicDevice', 'capSystemDevice']) {
    assert.match(store, new RegExp(`\\b${key}:`), `${key} is a setting`);
  }
  assert.match(store, /capMic: true,/, 'the microphone is on by default');
  assert.match(store, /capSystem: false,/, 'system audio is off until asked');

  const app = readFileSync('src/desktop/App.vue', 'utf8');
  assert.match(app, /nextCapture\(/, 'the desktop toggles through the shared rule');
  assert.match(app, /sourceOf\(/, 'the desktop builds its source with the shared rule');
  assert.match(app, /endpointShared\(/, 'the shared-endpoint notice uses the shared rule');
  assert.match(app, /srcSpeakBleed/, 'Windows + 朗讀 + a non-default output is explained');
  assert.match(app, /aria-pressed/, 'the two paths read as switches, not tabs');
  // Importing session.ts builds the phone's singleton, whose watchers would then fight the
  // desktop's own pickers over the shared settings. The rules live in source.ts for a reason.
  assert.doesNotMatch(app, /from "\.\.\/core\/session"/, 'the desktop takes the rules, not the phone session');

  const i18n = readFileSync('src/core/i18n.ts', 'utf8');
  for (const key of ['srcMixHint', 'srcSameEndpoint', 'srcSpeakBleed', 'srcMicDevice', 'srcSystemDevice', 'recordMix']) {
    assert.equal(i18n.split(`${key}: `).length - 1, 3, `${key} needs all three dictionaries`);
  }
});
