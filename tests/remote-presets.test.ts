import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { generateKeyPairSync, sign } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  cacheIsFresh,
  checkGatewayModels,
  diffPresets,
  enrichFromKnown,
  isGatewayAbsent,
  mergePresets,
  parseRemotePresets,
  presetsStatus,
  readPresetsCacheSync,
  refreshRemotePresets,
  verifyPresetsSignature,
  writePresetsCache
} from '../src/core/remote-presets.js';
import { presets } from '../src/core/models/registry.js';
import { loadModels, pickModel } from '../src/core/config.js';

const home = await mkdtemp(join(tmpdir(), 'tango-remote-presets-'));
process.env.TANGO_HOME = home;
// the suite's preload turns the remote presets off (tests/setup.mjs); this file is about them
delete process.env.TANGO_PRESETS;

// the publisher's key pair: the public half goes where tango reads it, the private one signs
const { publicKey, privateKey } = generateKeyPairSync('ed25519');
const publicPem = publicKey.export({ type: 'spki', format: 'pem' }) as string;
process.env.TANGO_PRESETS_PUBKEY = publicPem;
const signed = (body: string) => sign(null, Buffer.from(body), privateKey).toString('base64');

// a stand-in for tknet.ai: the presets file, its signature, and the gateway's /models
let served = { status: 200, body: '', sig: '', models: { data: [] as { id: string }[] }, modelsStatus: 200 };
let hits = { file: 0, sig: 0, models: 0 };
const server = createServer((req, res) => {
  if (req.url === '/tango/presets.json') {
    hits.file++;
    if (served.status !== 200) {
      res.writeHead(served.status);
      res.end();
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(served.body);
    return;
  }
  if (req.url === '/tango/presets.json.sig') {
    hits.sig++;
    res.writeHead(200);
    res.end(served.sig);
    return;
  }
  if (req.url === '/api/v1/models') {
    hits.models++;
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

before(() => {
  process.env.TANGO_PRESETS_URL = `${origin}/tango/presets.json`;
  process.env.TANGO_PRESETS_PUBKEY = publicPem;
});
after(async () => {
  await new Promise<void>((r) => server.close(() => r()));
  await rm(home, { recursive: true, force: true });
});

const FILE = {
  schema: 1,
  updatedAt: '2026-11-29T04:00:00.000Z',
  default: 'tknet/claude-haiku-5-5',
  remove: ['tknet/claude-fable-5-1'],
  presets: [
    // short: the gateway knows the id and the price; the window comes from the built-in haiku
    { id: 'tknet/claude-haiku-5-5', provider: 'tknet', model: 'claude-haiku-5-5', api: 'openai-completions', baseUrl: `${origin}/api/v1`, apiKey: 'TKNET_API_KEY', cost: { input: 0.0865, output: 0.43 } },
    // a partial override of a built-in: the price changes, the rest stays
    { id: 'tknet/claude-sonnet-5-5', cost: { input: 1.5, output: 7 } }
  ]
};
const serve = (doc: unknown, sig = signed(JSON.stringify(doc))) => {
  served = { ...served, status: 200, body: JSON.stringify(doc), sig };
};
const reset = () => {
  served = { status: 200, body: '', sig: '', models: { data: [] }, modelsStatus: 200 };
  hits = { file: 0, sig: 0, models: 0 };
};

test('parseRemotePresets: a schema this tango reads, presets that carry what a request needs', () => {
  const ok = parseRemotePresets(JSON.stringify(FILE));
  assert.equal(ok.schema, 1);
  assert.deepEqual(ok.remove, ['tknet/claude-fable-5-1']);
  assert.equal(ok.default, 'tknet/claude-haiku-5-5');
  assert.equal(ok.presets?.length, 2);
  assert.equal(parseRemotePresets('{"schema":1}').presets, undefined, 'a bare schema is a valid, empty file');
  assert.throws(() => parseRemotePresets('{"schema":2}'), /schema 2 is newer/, 'a newer file is refused whole');
  assert.throws(() => parseRemotePresets('{"schema":1,"presets":[{"model":"b","baseUrl":"x"}]}'), /has no id/, 'a patch still names its id');
  assert.throws(() => parseRemotePresets('{"schema":1,"presets":[{"id":"a/b","model":"b","baseUrl":"x","api":"grpc"}]}'), /unknown api/);
  assert.throws(() => parseRemotePresets('{"schema":1,"presets":[{"id":"a/b","baseUrl":7}]}'), /bad baseUrl/);
  assert.throws(() => parseRemotePresets('{"schema":1,"expiresHours":0}'), /expiresHours/);
  assert.throws(() => parseRemotePresets('{"schema":1,"remove":"a"}'), /remove must be an array/);
  assert.throws(() => parseRemotePresets('not json'), /invalid JSON/);
  assert.throws(() => parseRemotePresets('[1]'), /not an object/);
});

test('verifyPresetsSignature: the exact bytes, the pinned key, nothing else', () => {
  const body = Buffer.from(JSON.stringify(FILE));
  assert.equal(verifyPresetsSignature(body, signed(JSON.stringify(FILE)), publicPem), true);
  assert.equal(verifyPresetsSignature(Buffer.from(JSON.stringify(FILE) + ' '), signed(JSON.stringify(FILE)), publicPem), false, 'one more byte');
  assert.equal(verifyPresetsSignature(body, signed(JSON.stringify(FILE)), generateKeyPairSync('ed25519').publicKey.export({ type: 'spki', format: 'pem' }) as string), false, 'another key');
  assert.equal(verifyPresetsSignature(body, 'not base64 at all!!', publicPem), false);
  assert.equal(verifyPresetsSignature(body, '', publicPem), false, 'unsigned');
});

test('mergePresets: remove, override, add (filled in from the built-ins), then the user wins', () => {
  const remote = parseRemotePresets(JSON.stringify(FILE));
  const user = [{ id: 'tknet/claude-opus-5-5', provider: 'tknet', model: 'claude-opus-5-5', api: 'openai-completions' as const, baseUrl: 'https://mine.example/v1', apiKey: 'MINE' }];
  const out = mergePresets(presets, remote, user);
  const byId = new Map(out.map((m) => [m.id, m]));
  assert.equal(byId.has('tknet/claude-fable-5-1'), false, 'removed by the file');
  const haiku = byId.get('tknet/claude-haiku-5-5')!;
  assert.equal(haiku.contextWindow, 1000000, 'the window of the built-in haiku, any provider');
  assert.equal(haiku.maxTokens, 32768);
  assert.equal(haiku.reasoning, true);
  assert.equal(haiku.cost?.input, 0.0865, 'its own price');
  const sonnet = byId.get('tknet/claude-sonnet-5-5')!;
  assert.equal(sonnet.cost?.input, 1.5, 'the file\'s price over the built-in one');
  assert.equal(sonnet.baseUrl, 'https://tknet.ai/api/v1', 'the rest of the built-in stays');
  assert.equal(sonnet.contextWindow, 1000000);
  assert.equal(byId.get('tknet/claude-opus-5-5')!.baseUrl, 'https://mine.example/v1', 'models.json over the file');
  assert.equal(new Set(out.map((m) => m.id)).size, out.length, 'ids stay unique');
  assert.equal(out[0].id, presets[0].id, 'built-ins keep their order; new ids follow');
  // enrichFromKnown leaves a model nobody knows alone
  const unknown = { id: 'tknet/new-thing', provider: 'tknet', model: 'new-thing', api: 'openai-completions' as const, baseUrl: 'x' };
  assert.deepEqual(enrichFromKnown(unknown), unknown);
});

test('diffPresets: what a notice says', () => {
  const before = mergePresets(presets, undefined, []);
  const after = mergePresets(presets, parseRemotePresets(JSON.stringify(FILE)), []);
  const d = diffPresets(before, after);
  assert.deepEqual(d.added, ['tknet/claude-haiku-5-5']);
  assert.deepEqual(d.changed, ['tknet/claude-sonnet-5-5']);
  assert.deepEqual(d.removed, ['tknet/claude-fable-5-1']);
  assert.equal(d.summary, '+1 ~1 −1');
});

test('loadModels applies the cached file without a request; remotePresets: false ignores it', async () => {
  await writePresetsCache({ url: process.env.TANGO_PRESETS_URL!, fetchedAt: new Date().toISOString(), sha256: 'x', data: parseRemotePresets(JSON.stringify(FILE)) });
  hits = { file: 0, sig: 0, models: 0 };
  const models = await loadModels();
  assert.ok(models.some((m) => m.id === 'tknet/claude-haiku-5-5'));
  assert.ok(!models.some((m) => m.id === 'tknet/claude-fable-5-1'));
  assert.equal(hits.file + hits.sig, 0, 'no network');
  // the file's default, when its key is set; else the first preset with a key
  process.env.TKNET_API_KEY = 'test-key';
  try {
    assert.equal(pickModel(models, {}).id, 'tknet/claude-haiku-5-5', 'named by the file');
    delete process.env.TKNET_API_KEY;
    assert.notEqual(pickModel(models, {}, 'tknet/claude-opus-5-5').id, undefined, 'an explicit id still resolves');
  } finally {
    delete process.env.TKNET_API_KEY;
  }
  await writeFile(join(home, 'config.json'), JSON.stringify({ remotePresets: false }));
  const off = await loadModels();
  assert.ok(!off.some((m) => m.id === 'tknet/claude-haiku-5-5'), 'the cache is not applied when off');
  assert.ok(off.some((m) => m.id === 'tknet/claude-fable-5-1'), 'the built-ins are whole again');
  await rm(join(home, 'config.json'));
});

test('refreshRemotePresets: the lifecycle against a stand-in for tknet.ai', async () => {
  await rm(join(home, 'presets.cache.json'), { force: true });

  // not published yet: nothing applied, nothing to retry every minute
  reset();
  served.status = 404;
  let r = await refreshRemotePresets();
  assert.equal(r.outcome, 'absent');
  assert.equal(existsSync(join(home, 'presets.cache.json')), false, 'a 404 leaves no cache');
  assert.equal(presetsStatus().source, 'builtin');
  // tknet.ai is a single-page app: an unknown path answers 200 with its HTML, not 404
  served = { ...served, status: 200, body: '<!doctype html><html><head><title>tknet</title></head></html>' };
  r = await refreshRemotePresets();
  assert.equal(r.outcome, 'absent', 'an HTML page is "not published", not a bad signature');
  assert.match(r.reason!, /not a JSON document/);
  assert.equal(existsSync(join(home, 'presets.cache.json')), false);

  // published and signed: applied, cached, and the diff is what the notice says
  reset();
  serve(FILE);
  r = await refreshRemotePresets();
  assert.equal(r.outcome, 'updated');
  assert.equal(r.diff?.summary, '+1 ~1 −1');
  const cache = readPresetsCacheSync()!;
  assert.equal(cache.data.default, 'tknet/claude-haiku-5-5');
  assert.equal(cacheIsFresh(cache), true);
  assert.equal(presetsStatus().source, 'remote');
  assert.equal(hits.file, 1);
  assert.equal(hits.sig, 1);

  // fresh: not fetched again
  r = await refreshRemotePresets();
  assert.equal(r.outcome, 'fresh');
  assert.equal(hits.file, 1, 'no request while the cache is fresh');
  // stale (the file said 12 h; 13 have passed): fetched, identical → unchanged
  r = await refreshRemotePresets({ now: Date.now() + 13 * 3_600_000 });
  assert.equal(r.outcome, 'unchanged');
  assert.equal(hits.file, 2);
  // forced with the same body: unchanged, not a second notice
  r = await refreshRemotePresets({ force: true });
  assert.equal(r.outcome, 'unchanged');

  // a bad signature: refused, the previous copy stays, the failure is on record
  serve({ ...FILE, default: 'tknet/claude-sonnet-5-5' }, signed(JSON.stringify(FILE)));
  r = await refreshRemotePresets({ force: true });
  assert.equal(r.outcome, 'failed');
  assert.match(r.reason!, /signature/);
  assert.equal(readPresetsCacheSync()!.data.default, 'tknet/claude-haiku-5-5', 'the signed copy is kept');
  assert.match(presetsStatus().error!, /signature/);

  // unsigned, bad JSON, a newer schema: the same
  serve(FILE, '');
  assert.equal((await refreshRemotePresets({ force: true })).outcome, 'failed');
  served.body = '{not json';
  served.sig = signed('{not json');
  assert.match((await refreshRemotePresets({ force: true })).reason!, /invalid JSON/);
  serve({ schema: 99, presets: [] });
  assert.match((await refreshRemotePresets({ force: true })).reason!, /newer/);
  serve({ schema: 1, presets: [{ id: 'tknet/orphan', cost: { input: 1, output: 1 } }] });
  assert.match((await refreshRemotePresets({ force: true })).reason!, /incomplete/);

  // unreachable: fails fast, keeps the cache, and does not knock again for an hour
  process.env.TANGO_PRESETS_URL = 'http://127.0.0.1:9/tango/presets.json';
  r = await refreshRemotePresets({ force: true });
  assert.equal(r.outcome, 'failed');
  assert.equal(readPresetsCacheSync()!.data.default, 'tknet/claude-haiku-5-5');
  const again = await refreshRemotePresets();
  assert.equal(again.outcome, 'failed');
  assert.match(again.reason!, /last attempt/, 'not knocked again for an hour');
  process.env.TANGO_PRESETS_URL = `${origin}/tango/presets.json`;

  // off: nothing is fetched, nothing applied
  process.env.TANGO_PRESETS = 'off';
  try {
    assert.equal((await refreshRemotePresets({ force: true })).outcome, 'disabled');
    assert.equal(presetsStatus().enabled, false);
  } finally {
    delete process.env.TANGO_PRESETS;
  }
});

test('checkGatewayModels: what the gateway lists now decides what the picker hides', async () => {
  const tk = (model: string) => ({ id: `tknet/${model}`, provider: 'tknet', model, api: 'openai-completions' as const, baseUrl: `${origin}/api/v1`, apiKey: 'TKNET_API_KEY' });
  const other = { id: 'anthropic/claude-opus-5-5', provider: 'anthropic', model: 'claude-opus-5-5', api: 'anthropic-messages' as const, baseUrl: 'https://api.anthropic.com/v1' };
  reset();
  // no key: the gateway is not asked, nothing hidden
  delete process.env.TKNET_API_KEY;
  await checkGatewayModels([tk('claude-sonnet-5-5')]);
  assert.equal(hits.models, 0);
  assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false);

  process.env.TKNET_API_KEY = 'test-key';
  try {
    served.models = { data: [{ id: 'claude-sonnet-5-5' }, { id: 'gpt-6.2-sol' }] };
    await checkGatewayModels([tk('claude-sonnet-5-5'), tk('claude-haiku-5-5'), other]);
    assert.equal(hits.models, 1, 'one call per gateway, not per preset');
    assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false);
    assert.equal(isGatewayAbsent(tk('claude-haiku-5-5')), true, 'not on the gateway any more');
    assert.equal(isGatewayAbsent(other), false, 'only tknet presets are judged');
    // the listing fails: the last answer stands, nothing new is hidden
    served.modelsStatus = 500;
    served.models = { data: [{ id: 'gpt-6.2-sol' }] };
    await checkGatewayModels([tk('claude-sonnet-5-5')]);
    assert.equal(isGatewayAbsent(tk('claude-sonnet-5-5')), false, 'a bad answer hides nothing');
  } finally {
    delete process.env.TKNET_API_KEY;
  }
});
