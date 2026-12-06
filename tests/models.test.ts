import { test } from 'node:test';
import assert from 'node:assert/strict';
import { presets, platformOf, isFreeModel, displayPlatform, groupModels } from '../src/core/models/registry.js';
import type { ModelSpec } from '../src/core/types.js';

const spec = (over: Partial<ModelSpec>): ModelSpec => ({
  id: 't/m', provider: 't', model: 'm', api: 'openai-completions', baseUrl: 'http://x', ...over
});

test('pickModel resolves fuzzily: subsequence, case-insensitive, multi-word; ambiguous lists candidates', async () => {
  const { pickModel } = await import('../src/core/config.js');
  const m = (id: string) => ({ id, provider: id.split('/')[0], model: id.split('/')[1] ?? id, api: 'openai-completions' as const, baseUrl: 'x' });
  const models = ['zhipu-plan/glm-5.4', 'zhipu-plan/glm-5.3', 'zhipu/glm-5.3', 'apikeyfan/claude-opus-5-5', 'tknet/claude-sonnet-5-5'].map(m);
  const p = (q: string) => pickModel(models, {}, q).id;
  assert.equal(p('zhipu-plan/glm-5.4'), 'zhipu-plan/glm-5.4', 'exact still wins');
  assert.equal(p('glm54'), 'zhipu-plan/glm-5.4', 'separators may be skipped');
  assert.equal(p('GLM-5.4'), 'zhipu-plan/glm-5.4', 'case-insensitive');
  assert.equal(p('opus'), 'apikeyfan/claude-opus-5-5', 'name part alone');
  assert.equal(p('zp glm5.4'), 'zhipu-plan/glm-5.4', 'every word must match');
  assert.throws(() => p('glm'), /ambiguous model "glm": zhipu-plan\/glm-5\.4, zhipu-plan\/glm-5\.3, zhipu\/glm-5\.3/);
  assert.throws(() => p('glm5'), /ambiguous/);
  assert.throws(() => p('nonexistent'), /unknown model "nonexistent"/);
});

test('platformOf: explicit platform wins, provider is the fallback', () => {
  assert.equal(platformOf(spec({ platform: 'opencode', provider: 'opencode' })), 'opencode');
  assert.equal(platformOf(spec({ provider: 'tknet' })), 'tknet');
});

test('isFreeModel: only zero input AND output cost; unknown cost is not free', () => {
  assert.ok(isFreeModel(spec({ cost: { input: 0, output: 0 } })));
  assert.ok(!isFreeModel(spec({})));
  assert.ok(!isFreeModel(spec({ cost: { input: 0, output: 1 } })));
  assert.ok(!isFreeModel(spec({ cost: { input: 1, output: 0 } })));
});

test('groupModels: virtual free platform first, sources keep first-appearance order', () => {
  const models = [
    spec({ id: 'tknet/a', provider: 'tknet', cost: { input: 1, output: 1 } }),
    spec({ id: 'oc/free', provider: 'opencode', cost: { input: 0, output: 0 } }),
    spec({ id: 'tknet/b', provider: 'tknet', cost: { input: 1, output: 1 } }),
    spec({ id: 'other/free', provider: 'other', cost: { input: 0, output: 0 } }),
    spec({ id: 'oc/paid', provider: 'opencode', cost: { input: 1, output: 1 } })
  ];
  const groups = groupModels(models);
  assert.deepEqual(groups.map(([p]) => p), ['free', 'tknet', 'opencode']);
  assert.deepEqual(groups[0][1].map((m) => m.id), ['oc/free', 'other/free']);
  assert.equal(displayPlatform(models[1]), 'free');
  assert.equal(displayPlatform(models[0]), 'tknet');
});

test('a live catalog replaces that source\'s presets and keeps price and context', async () => {
  const { foldLiveCatalog } = await import('../src/core/config.js');
  const base = [
    spec({ id: 'tknet/claude-sonnet-5-5', provider: 'tknet', model: 'claude-sonnet-5-5', contextWindow: 1_000_000, cost: { input: 1.73, output: 8.65 } }),
    spec({ id: 'tknet/claude-fable-5-1', provider: 'tknet', model: 'claude-fable-5-1', contextWindow: 1_000_000 }),
    spec({ id: 'zhipu-plan/glm-5.4', provider: 'zhipu-plan', model: 'glm-5.4' }),
  ];
  const catalog = [
    spec({ id: 'tknet/claude-sonnet-5-5', provider: 'tknet', model: 'claude-sonnet-5-5', contextWindow: 128_000 }),
    spec({ id: 'tknet/claude-haiku-5-5', provider: 'tknet', model: 'claude-haiku-5-5', contextWindow: 128_000 }),
    spec({ id: 'tkhub/gpt-6-sol', provider: 'tkhub', model: 'gpt-6-sol', contextWindow: 128_000 }),
  ];
  const folded = foldLiveCatalog(base, new Set(['zhipu-plan/glm-5.4']), catalog);
  assert.deepEqual(folded.map((m) => m.id), ['tknet/claude-sonnet-5-5', 'tknet/claude-haiku-5-5', 'zhipu-plan/glm-5.4', 'tkhub/gpt-6-sol']);
  assert.equal(folded[0].contextWindow, 1_000_000);
  assert.equal(folded[0].cost?.input, 1.73);
});

test('presets: what ships with tango is tknet only — everything else is the user\'s own', async () => {
  const { GATEWAYS } = await import('../src/core/gateways.js');
  assert.equal(new Set(presets.map((m) => m.id)).size, presets.length);
  // the built-ins are exactly the tknet gateway's three price-checked lines, cheapest first
  assert.deepEqual(presets.map((m) => m.id), ['tknet/claude-sonnet-5-5', 'tknet/claude-opus-5-5', 'tknet/claude-fable-5-1']);
  for (const m of presets) {
    assert.equal(m.provider, 'tknet');
    assert.equal(m.apiKey, 'TKNET_API_KEY');
    assert.equal(m.baseUrl, GATEWAYS.find((g) => g.id === 'tknet')!.baseUrl);
    assert.ok(m.cost, m.id);
  }
  // no other vendor ships as a preset any more
  assert.ok(!presets.some((m) => /zhipu|deepseek|openai\/|anthropic\/|xai\/|opencode|openrouter|qwen|kimi|google|local\//.test(m.id)));
  // the sources tango knows out of the box: the two tknet ones and ruaara, each saying where a key is created
  assert.deepEqual(GATEWAYS.map((g) => [g.id, g.keyEnv, g.site]), [
    ['tknet', 'TKNET_API_KEY', 'https://tknet.ai'],
    ['tkhub', 'HUB_TKNET_API_KEY', 'https://hub.tknet.ai'],
    ['ruaara', 'HUB_RUAARA_API_KEY', 'https://hub.ruaara.com']
  ]);
  assert.equal(presets[0].id, 'tknet/claude-sonnet-5-5', 'the default: the cheapest that works');
});
