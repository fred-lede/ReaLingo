// The pure half of the speaker UI: what the sheet calls, and the arithmetic behind a selection.
// Only the Tauri bridge is stubbed — the wrappers and the picker math run unmodified.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';

const INVOKED = [];
globalThis.__spkInvoke = (cmd, args) => {
  INVOKED.push({ cmd, args });
  return Promise.resolve(cmd === 'list_speakers' ? [] : null);
};
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '@tauri-apps/api/core') return { url: 'spk-test:core', shortCircuit: true };
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const url = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(url)) return next(url.href);
    }
    return next(specifier);
  },
  load(url, context, next) {
    if (url === 'spk-test:core') return { format: 'module', source: 'export const invoke = globalThis.__spkInvoke;', shortCircuit: true };
    return next(url, context);
  },
});

const core = await import('../src/core/speakers.ts');
const picker = await import('../src/core/speaker-picker.ts');

test('the wrappers call the commands the backend actually registers', async () => {
  await core.listSpeakers();
  await core.saveSpeakerSample('王總', { kind: 'file', path: '/r/m.wav', startMs: 0, endMs: 5000 }, { mode: 'local' });
  await core.assignSpeaker(7, '王總', { mode: 'local' });
  await core.segmentInfo(7);
  await core.audioInfo('/r/m.wav', 240);
  await core.recordings();
  await core.playSnippet('s1');
  await core.stopSnippet();
  await core.renameSpeaker('p1', '王小明');
  await core.deleteSpeaker('p1');
  await core.deleteSample('p1', 's1');
  await core.setSessionRecording('2026-12-03', 'microphone-1.wav');
  assert.deepEqual(
    INVOKED.map((c) => c.cmd),
    [
      'list_speakers', 'save_speaker_sample', 'assign_speaker', 'speaker_segment_info',
      'audio_info', 'list_recordings', 'play_snippet', 'stop_snippet', 'rename_speaker',
      'delete_speaker', 'delete_sample', 'history_set_recording',
    ],
  );
  // Rust argument names arrive camelCase, and the settings the model path comes from are
  // passed in rather than read from a Rust-side copy that could disagree.
  assert.deepEqual(INVOKED[1].args, {
    name: '王總', source: { kind: 'file', path: '/r/m.wav', startMs: 0, endMs: 5000 }, settings: { mode: 'local' },
  });
  assert.deepEqual(INVOKED[2].args, { segmentId: 7, name: '王總', settings: { mode: 'local' } });
  assert.deepEqual(INVOKED[3].args, { segmentId: 7 });
  assert.deepEqual(INVOKED[8].args, { id: 'p1', name: '王小明' });
  assert.deepEqual(INVOKED[10].args, { speakerId: 'p1', sampleId: 's1' });
  assert.deepEqual(INVOKED[11].args, { id: '2026-12-03', file: 'microphone-1.wav' });
  // The waveform and the preview are the picker's two reads of a file.
  assert.deepEqual(INVOKED[4].args, { path: '/r/m.wav', buckets: 240 });
  assert.deepEqual(INVOKED[6].args, { sampleId: 's1' });
  assert.deepEqual(INVOKED[9].args, { id: 'p1' });
  // Unassigning keeps the shape: name null means "put the anonymous label back".
  INVOKED.length = 0;
  await core.assignSpeaker(7, null, { mode: 'local' });
  assert.equal(INVOKED[0].args.name, null);
});

test('a crop inside a live segment travels with it, not just the segment id', async () => {
  INVOKED.length = 0;
  await core.saveSpeakerSample('王總', { kind: 'segment', segmentId: 7, startMs: 11_000, endMs: 12_500 }, { mode: 'local' });
  assert.deepEqual(INVOKED[0].args.source, { kind: 'segment', segmentId: 7, startMs: 11_000, endMs: 12_500 });
});

test('a dragged range stays inside the file and keeps its order', () => {
  assert.deepEqual(picker.clampRange(1000, 4000, 10_000), { startMs: 1000, endMs: 4000 });
  assert.deepEqual(picker.clampRange(9000, 20_000, 10_000), { startMs: 9000, endMs: 10_000 });
  assert.deepEqual(picker.clampRange(-500, 100, 10_000), { startMs: 0, endMs: 100 });
  // Dragging backwards is still the same selection.
  assert.deepEqual(picker.clampRange(4000, 1000, 10_000), { startMs: 1000, endMs: 4000 });
});

test('ticked caption lines become one range from the first start to the last end', () => {
  const lines = [
    { at: 12_000, span: { startMs: 10_000, endMs: 12_500 } },
    { at: 12_600, span: { startMs: 12_500, endMs: 14_000 } },
    { at: 20_000, span: { startMs: 19_000, endMs: 21_000 } },
  ];
  assert.deepEqual(picker.rangeFromLines(lines, [0, 1]), { startMs: 10_000, endMs: 14_000 });
  assert.deepEqual(picker.rangeFromLines(lines, [2]), { startMs: 19_000, endMs: 21_000 });
  // A line with no timing cannot bound a crop.
  assert.deepEqual(picker.rangeFromLines([{ at: 1000 }, { at: 2000, span: { startMs: 5000, endMs: 6000 } }], [0, 1]), { startMs: 5000, endMs: 6000 });
  assert.equal(picker.rangeFromLines(lines, []), null);
});

test('drag wins over ticks when both are present', () => {
  const lines = [{ at: 0, span: { startMs: 1000, endMs: 2000 } }];
  assert.deepEqual(picker.rangeFromDrag({ startMs: 400, endMs: 900 }, lines, [0], 30_000), { startMs: 400, endMs: 900 });
  assert.deepEqual(picker.rangeFromDrag(null, lines, [0], 30_000), { startMs: 1000, endMs: 2000 });
  assert.equal(picker.rangeFromDrag(null, lines, [], 30_000), null);
});

test('the clock shown in the picker', () => {
  assert.equal(picker.formatTime(0), '0:00.0');
  assert.equal(picker.formatTime(9400), '0:09.4');
  assert.equal(picker.formatTime(75_500), '1:15.5');
});

test('a selection shorter than 1.5 s warns and one under 0.4 s is refused', () => {
  assert.equal(picker.sampleWarning(3000), '');
  assert.equal(picker.sampleWarning(2000), 'short');
  assert.equal(picker.sampleWarning(1499), 'tooShort');
  assert.equal(picker.sampleWarning(null), '');
});

test('history shows the name the session saved, not the anonymous label', () => {
  const saved = { '講者 2': '王總' };
  assert.equal(picker.resolveSpeaker('講者 2', saved), '王總');
  // An unmapped label, a real name, and no map at all all keep what they have.
  assert.equal(picker.resolveSpeaker('講者 5', saved), '講者 5');
  assert.equal(picker.resolveSpeaker('王總', saved), '王總');
  assert.equal(picker.resolveSpeaker('講者 5', null), '講者 5');
  assert.equal(picker.resolveSpeaker(undefined, saved), '');
});

test('an anonymous label is read in the interface language', () => {
  const zh = (k) => (k === 'speakerUnregistered' ? '讲者' : k);
  const en = (k) => (k === 'speakerUnregistered' ? 'Speaker' : k);
  // The backend sends a language-neutral token; each UI renders its own words.
  assert.equal(picker.speakerLabel('speaker#2', zh), '讲者 2');
  assert.equal(picker.speakerLabel('speaker#2', en), 'Speaker 2');
  // Files written before the token existed carry the words the backend had then.
  assert.equal(picker.speakerLabel('講者 3', en), 'Speaker 3');
  assert.equal(picker.speakerLabel('Speaker 3', zh), '讲者 3');
  // A person someone named is never rewritten, and no label is no label.
  assert.equal(picker.speakerLabel('王總', en), '王總');
  assert.equal(picker.speakerLabel('', en), '');
  assert.equal(picker.speakerLabel(undefined, en), '');
});

test('the backend sends the neutral token, not a Chinese phrase', () => {
  const rust = readFileSync(new URL('../src-tauri/src/local/speaker.rs', import.meta.url), 'utf8');
  assert.match(rust, /format!\("speaker#\{\}", self\.next_id\)/);
});

test('the near or far mark is carried through to the stored line', () => {
  const src = readFileSync(new URL('../src/core/stream.ts', import.meta.url), 'utf8');
  // Line, Turn and RtEvent each declare it: the mark travels from the backend to the row.
  assert.equal((src.match(/side\?: "near" \| "far";/g) ?? []).length, 3, 'Line, Turn and RtEvent');
  // Saved with the line, so a reopened session still says which side spoke.
  assert.match(src, /\.\.\.\(t\.side \? \{ side: t\.side \} : \{\}\)/);
  // Renaming a speaker must not move the mark: it is not a name.
  assert.doesNotMatch(src.split('export function renameSpeakerLines')[1].split('}')[0], /\.side\b/);
});

test('the live session id is reachable for the history hooks', () => {
  const src = readFileSync(new URL('../src/core/stream.ts', import.meta.url), 'utf8');
  assert.match(src, /export function currentSessionId\(\)/);
});
