// M5 parity: MCP remote transports (streamable HTTP, HTTP+SSE, auto fallback) against a local
// server. Sandboxed shells: PARITY_SPLIT=1 PARITY_DIR=<dir> lets the shell run the Rust driver.
import { spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { writeFileSync, readFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const MR = await import('../src/core/mcp-remote.ts');
const server = createServer((req, res) => {
  const u = req.url;
  if (req.method === 'POST' && u === '/http-json') {
    let b = ''; req.on('data', (c) => (b += c)); req.on('end', () => {
      const msg = JSON.parse(b);
      res.setHeader('content-type', 'application/json');
      res.setHeader('mcp-session-id', 'sid1');
      res.end(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { echo: req.headers['mcp-session-id'] ?? null, n: msg.id } }));
    });
  } else if (req.method === 'POST' && u === '/http-sse') {
    res.setHeader('content-type', 'text/event-stream');
    res.end('event: message\ndata: {"jsonrpc":"2.0","id":1,"result":{"via":"httpsse"}}\n\n');
  } else if (req.method === 'GET' && u === '/sse') {
    res.setHeader('content-type', 'text/event-stream');
    res.write('event: endpoint\ndata: /sse-post\n\n');
    res.write('event: message\ndata: {"jsonrpc":"2.0","id":1,"result":{"via":"sse"}}\n\n');
    res.end();
  } else if (req.method === 'POST' && u === '/sse-post') {
    res.statusCode = 202; res.end();
  } else if (req.method === 'POST' && u === '/auto') {
    res.statusCode = 404; res.end('nope');
  } else if (req.method === 'GET' && u === '/auto') {
    res.setHeader('content-type', 'text/event-stream');
    res.write('event: endpoint\ndata: /auto-post\n\n');
    res.end();
  } else if (req.method === 'POST' && u === '/auto-post') {
    res.setHeader('content-type', 'application/json');
    res.setHeader('mcp-session-id', 'sid2');
    res.end('{"jsonrpc":"2.0","id":1,"result":{"ok":"sse"}}');
  } else if (req.method === 'POST' && u === '/err') {
    res.statusCode = 500; res.end('boom');
  } else { res.statusCode = 404; res.end(); }
});
await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
const base = `http://127.0.0.1:${server.address().port}`;
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));
async function tsScenario(url, kind, scene) {
  const messages = [];
  const t = new MR.RemoteTransport(url, {}, kind, (m) => messages.push(m), () => {});
  const steps = [];
  const init = { jsonrpc: '2.0', id: 1, method: 'initialize', params: {} };
  const call = { jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} };
  try { await t.open(); } catch (e) { steps.push({ open: e.message }); }
  if (!steps.length) {
    try { await t.send(init); steps.push({ send: 'ok' }); }
    catch (e) {
      steps.push({ send: e.message });
      if (scene === 'auto' && e instanceof MR.HttpStatusError && e.status >= 400 && e.status < 500) {
        try { await t.fallBackToSse(); steps.push({ fallback: 'ok' }); try { await t.send(init); steps.push({ send: 'ok' }); } catch (e2) { steps.push({ send: e2.message }); } }
        catch (e2) { steps.push({ fallback: e2.message }); }
      }
    }
    if (t.alive) { try { await t.send(call); steps.push({ send: 'ok' }); } catch (e) { steps.push({ send: e.message }); } }
  }
  await sleep(300);
  const status = { kind: t.kind, alive: t.alive, sessionId: t.sessionId ?? null, messages };
  t.close();
  return { steps, status };
}
const scenes = [
  ['http-json', base + '/http-json', 'http', 'http'],
  ['http-sse', base + '/http-sse', 'http', 'http'],
  ['sse', base + '/sse', 'sse', 'sse'],
  ['auto', base + '/auto', 'auto', 'auto'],
  ['posterr', base + '/err', 'http', 'http'],
];
const NET = process.env.PARITY_NET !== '0';
const ts = [];
if (NET) for (const [name, url, kind, scene] of scenes) ts.push(await tsScenario(url, kind, scene));
// pure parts
const pure = [];
const sseBody = 'event: endpoint\ndata: /x\n\nevent: message\ndata: a\ndata: b\n\n';
const tsSse = [];
for await (const e of MR.sseEvents(new Blob([sseBody]).stream())) tsSse.push([e.event, e.data]);
process.env.TANGO_MCP_PARITY_TOKEN = 'tok';
const tsHeaders = MR.expandHeaders({ authorization: 'Bearer ${TANGO_MCP_PARITY_TOKEN}' });
let tsHeaderErr = null;
try { MR.expandHeaders({ x: '${TANGO_MCP_PARITY_MISSING}' }); } catch (e) { tsHeaderErr = e.message; }
const reqs = [
  ...(NET ? scenes.map(([name, url, kind, scene]) => JSON.stringify({ tool: 'remote_scenario', input: { name, url, kind, scene, headers: [] }, cwd: ROOT })) : []),
  JSON.stringify({ tool: 'sse_events', input: { body: sseBody }, cwd: ROOT }),
  JSON.stringify({ tool: 'expand_headers', input: { headers: { authorization: 'Bearer ${TANGO_MCP_PARITY_TOKEN}' } }, cwd: ROOT }),
  JSON.stringify({ tool: 'expand_headers', input: { headers: { x: '${TANGO_MCP_PARITY_MISSING}' } }, cwd: ROOT }),
];
let rustOut;
if (process.env.PARITY_SPLIT) {
  const dir = process.env.PARITY_DIR;
  writeFileSync(join(dir, 'reqs.jsonl'), reqs.join('\n'));
  writeFileSync(join(dir, 'ts.json'), JSON.stringify({ ts, tsSse, tsHeaders, tsHeaderErr }));
  const t0 = Date.now();
  while (!existsSync(join(dir, 'rust.jsonl')) && Date.now() - t0 < 120000) await sleep(200);
  rustOut = readFileSync(join(dir, 'rust.jsonl'), 'utf8');
} else {
  const r = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: reqs.join('\n'), encoding: 'utf8', env: process.env, maxBuffer: 1 << 26, timeout: 120000 });
  if (r.status !== 0) { console.error(r.stderr); process.exit(1); }
  rustOut = r.stdout;
}
server.close();
const got = rustOut.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let pass = 0, fail = 0;
const eq = (label, a, b) => { const sa = JSON.stringify(a ?? null), sb = JSON.stringify(b ?? null); if (sa === sb) pass++; else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 300)}\n RS: ${sb.slice(0, 300)}`); } };
const off = NET ? scenes.length : 0;
if (NET) scenes.forEach(([name], i) => eq('scenario ' + name, ts[i], got[i]));
eq('sse_events', tsSse, got[off]);
eq('expand_headers', Object.entries(tsHeaders), (got[off + 1].headers || []).map(([k, v]) => [k, v]));
eq('expand_headers err', { error: tsHeaderErr }, got[off + 2].error ? { error: got[off + 2].error } : { error: null });
console.log(`mcp-remote parity: ${pass} pass, ${fail} fail`);
process.exit(fail ? 1 : 0);
