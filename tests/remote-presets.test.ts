import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { writeFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { checkGatewayModels, isGatewayAbsent, mergePresets } from '../src/core/remote-presets.js';
import { presets } from '../src/core/models/registry.js';
import { loadModels } from '../src/core/config.js';

const home = await mkdtemp(join(tmpdir(), 'tango-remote-presets-'));
process.env.TANGO_HOME = home;

let served = { models: { data: [] as { id: string }[] }, modelsStatus: 200 };
let hits = 0;
const server = createServer((req, res) => {
  if (req.url === '/api/v1/models') {
    hits++;
    if (!req.headers.authorization?.startsWith('Bearer ')) {
      res.writeHead(401);
      res.end();
      return;
    }
    res.writeHead(served.modelsStatus);
    res.end(JSON.stringify(served.models));
    return;
  }
  res.writeHead(404);
  res.end();
});
await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

after(async () => {
  await new Promise<void>((r) => server.close(() => r()));
  await rm(home, { recursive: true, force: true });
});

test('mergePresets: models.json wins on the same id and can add one', () => {
  const builtin = presets.slice(0, 1);
  const user = [
    { ...builtin[0], model: 'renamed' },
    { id: 'mine/a', provider: 'openai', model: 'a', api: 'openai-completions' as const, baseUrl: 'https://a' }
  ];
  const out = mergePresets(builtin, user);
  assert.equal(out.find((m) => m.id === builtin[0].id)?.model, 'renamed');
  assert.equal(out.find((m) => m.id === builtin[0].id)?.contextWindow, builtin[0].contextWindow);
  assert.ok(out.some((m) => m.id === 'mine/a'));
});

test('loadModels ignores a leftover remote cache', async () => {
  const junk = {
    url: 'https://tknet.ai/tango/presets.json',
    fetchedAt: new Date().toISOString(),
    sha256: 'x',
    data: { schema: 1, presets: [{ id: 'tknet/claude-haiku-5-5', provider: 'tknet', model: 'claude-haiku-5-5', api: 'openai-completions', baseUrl: 'https://x', apiKey: 'K' }] }
  };
  await writeFile(join(home, 'presets.cache.json'), JSON.stringify(junk));
  await writeFile(join(home, 'builtin-models.cache.json'), JSON.stringify(junk));
  const models = await loadModels();
  assert.ok(!models.some((m) => m.id === 'tknet/claude-haiku-5-5'), 'the unpublished remote file is not a model source');
  assert.ok(models.some((m) => m.id === 'tknet/claude-fable-5-1'), 'the shipped table stays whole');
});

test('checkGatewayModels: what the gateway lists now decides what the picker hides', async () => {
  const tk = (model: string) => ({ id: `tknet/${model}`, provider: 'tknet', model, api: 'openai-completions' as const, baseUrl: `${origin}/api/v1`, apiKey: 'TKNET_API_KEY' });
  const other = { id: 'anthropic/claude-opus-5-5', provider: 'anthropic', model: 'claude-opus-5-5', api: 'anthropic-messages' as const, baseUrl: 'https://api.anthropic.com/v1' };
  delete process.env.TKNET_API_KEY;
  hits = 0;
  await checkGatewayModels([tk('claude-sonnet-5-5')]);
  assert.equal(hits, 0);
  assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false);

  process.env.TKNET_API_KEY = 'test-key';
  try {
    served.models = { data: [{ id: 'claude-sonnet-5-5' }, { id: 'gpt-6.2-sol' }] };
    served.modelsStatus = 200;
    await checkGatewayModels([tk('claude-sonnet-5-5'), tk('claude-haiku-5-5'), other]);
    assert.equal(hits, 1, 'one call per gateway, not per preset');
    assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false);
    assert.equal(isGatewayAbsent(tk('claude-haiku-5-5')), true, 'not on the gateway any more');
    assert.equal(isGatewayAbsent(other), false, 'only tknet presets are judged');
    served.modelsStatus = 500;
    served.models = { data: [{ id: 'gpt-6.2-sol' }] };
    await checkGatewayModels([tk('claude-sonnet-5-5')]);
    assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false, 'a bad answer hides nothing');
  } finally {
    delete process.env.TKNET_API_KEY;
  }
});
