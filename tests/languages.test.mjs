// Two things live here: the rules for the shared language table upstream keeps as the union of
// what each vendor serves, and Traditional Chinese ("zh-TW") as a translation target — which
// protocols offer it and how the name reads. Only Gemini's API takes a script split (target_code
// maps it to zh-Hant) and local mode is free text, so the pickers of Qwen/OpenAI/Volc — whose
// APIs accept a single "zh" — must keep it out.
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';

// languages.ts value-imports ./s2t (it spells 繁體中文 for the zh-TW label) without the .ts
// extension, which Node will not resolve on its own.
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === './s2t' || specifier === './store') {
      const url = new URL(specifier + '.ts', context.parentURL);
      return { url: url.href, shortCircuit: true };
    }
    return next(specifier, context);
  },
});

const {
  LANGUAGES,
  MODEL_BAIDU,
  MODEL_GEMINI,
  MODEL_QWEN3_8,
  PRESETS,
  PROTOCOLS,
  canSpeak,
  langName,
  languageCodes,
  targetCodes,
} = await import('../src/core/languages.ts');

test('the shared table carries Gemini-only languages without widening Qwen', () => {
  const gemini = new Set(languageCodes('gemini', MODEL_GEMINI));
  const qwen = new Set(languageCodes('qwen38', MODEL_QWEN3_8));
  // Gemini's extra languages live in the table now...
  for (const code of ['ta', 'km', 'hy', 'lt', 'sr', 'uz', 'zu']) assert.ok(gemini.has(code), code);
  // ...but Qwen keeps exactly its own 60 and never offers them.
  for (const code of ['ta', 'km', 'hy', 'lt', 'sr']) assert.ok(!qwen.has(code), code);
  assert.equal(qwen.size, 60);
  // 77, not upstream's 76: our table carries one row theirs does not, 繁體中文, which Gemini's
  // API really does serve as zh-Hant. The site copy still says 76.
  assert.equal(gemini.size, 77);
  // The six Gemini still cannot do stay out.
  for (const code of ['yue', 'ast', 'bs', 'ceb', 'ky', 'tg']) assert.ok(!gemini.has(code), code);
  assert.equal(new Set(LANGUAGES.map((l) => l.code)).size, LANGUAGES.length);
});

test('every preset announces the languages its pickers actually offer', () => {
  for (const protocol of Object.keys(PROTOCOLS)) {
    const codes = languageCodes(protocol, PRESETS[protocol][0].id);
    assert.equal(PRESETS[protocol][0].langs, codes.length, protocol);
    assert.equal(new Set(codes).size, codes.length, protocol);
  }
});

test('Baidu offers the forty-five languages its own list had all along', () => {
  const codes = languageCodes('baidu', MODEL_BAIDU);
  assert.equal(codes.length, 45);
  for (const code of ['km', 'ne', 'si', 'sr', 'hy']) assert.ok(codes.includes(code), code);
  // Its TTS arrives as mp3 and this app does not play it.
  assert.equal(canSpeak('baidu', 'zh'), false);
  // Gemini speaks every language it lists, the new ones included.
  assert.equal(canSpeak('gemini', 'ta'), true);
});

test('zh-TW is one table row, speakable, and named in every UI language', () => {
  const rows = LANGUAGES.filter((l) => l.code === 'zh-TW');
  assert.equal(rows.length, 1);
  assert.equal(rows[0].tts, true);
  // The three UI locales: zh (Simplified) keeps the Traditional name as-is,
  // zh-TW s2t-normalizes it, en uses the English label.
  assert.equal(langName('zh-TW', 'zh'), '繁體中文');
  assert.equal(langName('zh-TW', 'zh-TW'), '繁體中文');
  assert.equal(langName('zh-TW', 'en'), 'Traditional Chinese');
});

test('only the protocols whose API accepts a script split list zh-TW as a source', () => {
  // The model argument only matters for the retired Qwen3 narrowing; '' is its default.
  for (const protocol of ['qwen35', 'qwen38', 'openai', 'volc', 'baidu']) {
    assert.ok(!languageCodes(protocol, '').includes('zh-TW'), `${protocol} must not offer zh-TW`);
  }
  assert.ok(languageCodes('gemini', '').includes('zh-TW'));
});

test('every protocol can still be aimed at 繁體, the split by coercion plus a display rewrite', () => {
  for (const protocol of ['qwen35', 'qwen38', 'openai', 'volc', 'gemini']) {
    const targets = targetCodes(protocol, '');
    assert.ok(targets.includes('zh-TW'), `${protocol} must offer 繁體中文 as a target`);
    // The extra code sits next to the Chinese it is a split of, so the list stays grouped.
    assert.equal(targets[targets.indexOf('zh') + 1], 'zh-TW');
  }
  // Volc speaks only its own list, and 繁體 is spoken in the Chinese voice it coerces to.
  assert.ok(canSpeak('volc', 'zh-TW'));
  assert.ok(!canSpeak('volc', 'cs'));
});
