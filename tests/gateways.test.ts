import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { AddressInfo } from 'node:net';

test('gateways: live catalog per source, cache-first, a failure keeps the last good list', async () => {
  const home = await mkdtemp(join(tmpdir(), 'tango-gw-'));
  let hits = 0;
  let fail = false;
  const server = createServer((req, res) => {
    hits++;
    if (fail) {
      res.writeHead(500).end('nope');
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ data: [{ id: 'm-one' }, { id: 'm-two' }] }));
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const port = (server.address() as AddressInfo).port;
  const prev = { ...process.env };
  process.env.TANGO_HOME = home;
  process.env.GW_KEY = 'sk-test';
  process.env.TANGO_GATEWAYS_JSON = JSON.stringify([
    { id: 'gw', label: 'gw', baseUrl: `http://127.0.0.1:${port}/v1`, keyEnv: 'GW_KEY' }
  ]);
  try {
    const { refreshCatalogs, catalogSpecs } = await import('../src/core/gateways.js');
    const st = await refreshCatalogs();
    assert.equal(st.length, 1);
    assert.equal(st[0].hasKey, true);
    assert.equal(st[0].count, 2);
    assert.deepEqual(catalogSpecs().map((m) => m.id), ['gw/m-one', 'gw/m-two']);
    assert.equal(catalogSpecs()[0].apiKey, 'GW_KEY');
    // cache-first: a second call inside the TTL asks the network nothing
    const before = hits;
    await refreshCatalogs();
    assert.equal(hits, before);
    // past the TTL a failing source keeps its last good catalog and reports the error
    fail = true;
    const st2 = await refreshCatalogs(Date.now() + 11 * 60_000);
    assert.equal(st2[0].count, 2, 'the cached ids survive a bad answer');
    assert.ok(st2[0].error);
    assert.deepEqual(catalogSpecs().map((m) => m.id), ['gw/m-one', 'gw/m-two']);
    // a source without a key is reported, not fetched
    delete process.env.GW_KEY;
    const st3 = await refreshCatalogs(Date.now() + 22 * 60_000);
    assert.equal(st3[0].hasKey, false);
    assert.equal(hits, before + 1, 'no key, no request');
  } finally {
    process.env = prev;
    server.close();
    await rm(home, { recursive: true, force: true });
  }
});

test('renamed source ids: old cache keys and old model ids still resolve', async () => {
  const home = await mkdtemp(join(tmpdir(), 'tango-gw-ren-'));
  const prev = process.env.TANGO_HOME;
  process.env.TANGO_HOME = home;
  try {
    const { writeFileSync, mkdirSync } = await import('node:fs');
    mkdirSync(home, { recursive: true });
    writeFileSync(join(home, 'gateway-catalog.json'), JSON.stringify({ 'hub-tknet': { fetchedAt: new Date().toISOString(), ids: ['m-one'] } }));
    const { catalogSpecs, readCatalogCache } = await import('../src/core/gateways.js');
    assert.ok(readCatalogCache()['tkhub'], 'the cached catalog moves to the new id');
    const specs = catalogSpecs();
    assert.ok(specs.some((m) => m.id === 'tkhub/m-one'));
    const { pickModel } = await import('../src/core/config.js');
    assert.equal(pickModel(specs, {}, 'hub-tknet/m-one').id, 'tkhub/m-one', 'old ids resolve');
  } finally {
    if (prev === undefined) delete process.env.TANGO_HOME;
    else process.env.TANGO_HOME = prev;
    await rm(home, { recursive: true, force: true });
  }
});
