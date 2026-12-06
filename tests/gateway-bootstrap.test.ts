import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { once } from 'node:events';

test('a hub-only fresh install fetches its catalog before explicit and default model selection', async () => {
  const home = await mkdtemp(join(tmpdir(), 'tango-gateway-bootstrap-'));
  let hits = 0;
  const server = createServer((req, res) => {
    hits++;
    assert.equal(req.url, '/v1/models');
    assert.equal(req.headers.authorization, 'Bearer hub-test-key');
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ data: [{ id: 'hub-only-model' }] }));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  assert.ok(address && typeof address === 'object');
  const saved: Record<string, string | undefined> = {};
  const env: Record<string, string | undefined> = {
    TANGO_HOME: home,
    TANGO_PRESETS: 'off',
    TANGO_ENV_FROM_FILE: undefined,
    TANGO_GATEWAYS_JSON: JSON.stringify([
      {
        id: 'tkhub',
        label: 'TokenHub',
        baseUrl: `http://127.0.0.1:${address.port}/v1`,
        keyEnv: 'HUB_TKNET_API_KEY',
        site: 'https://hub.tknet.ai'
      }
    ]),
    HUB_TKNET_API_KEY: 'hub-test-key',
    TKNET_API_KEY: undefined,
    HUB_RUAARA_API_KEY: undefined
  };
  for (const [key, value] of Object.entries(env)) {
    saved[key] = process.env[key];
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  try {
    const config = await import('../src/core/config.js');
    const select = (config as any).pickModelWithCatalogs as (cfg: object, wanted?: string) => Promise<{ models: any[]; model: any }>;
    const explicit = await select({}, 'tkhub/hub-only-model');
    assert.equal(explicit.model.id, 'tkhub/hub-only-model');
    assert.equal(hits, 1, 'the unknown explicit model triggers one live catalog fetch');

    const automatic = await select({});
    assert.equal(automatic.model.id, 'tkhub/hub-only-model', 'the hub model is a valid default too');
    assert.equal(hits, 1, 'the fresh cache avoids a second request');
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    server.close();
    await once(server, 'close');
    await rm(home, { recursive: true, force: true });
  }
});
