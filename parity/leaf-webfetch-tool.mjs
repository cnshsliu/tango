// M4c④ parity: web_fetch execute against a local HTTP server (both implementations).
// Sandboxed shells may block grandchild sockets; PARITY_SPLIT=1 PARITY_DIR=<dir> lets the shell
// launch the Rust driver at the same process depth and exchange reqs.jsonl/rust.jsonl files.
import { spawnSync } from 'node:child_process';
import { writeFileSync, readFileSync, existsSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const WF = await import('../src/core/tools/web-fetch.ts');
const gbk = Buffer.concat([Buffer.from('<html><head><title>'), Buffer.from([0xc4, 0xe3, 0xba, 0xc3]), Buffer.from('</title></head><body><p>'), Buffer.from([0xc4, 0xe3, 0xba, 0xc3]), Buffer.from('</p></body></html>')]);
const server = createServer((req, res) => {
  const p = req.url;
  if (p === '/html') { res.setHeader('content-type', 'text/html; charset=utf-8'); res.end('<html><head><title>T &amp; t</title></head><body><h1>H</h1><p>para <a href="/rel">link</a></p><ul><li>a</li></ul></body></html>'); }
  else if (p === '/json') { res.setHeader('content-type', 'application/json'); res.end('{"a":1}'); }
  else if (p === '/text') { res.setHeader('content-type', 'text/plain'); res.end('plain body'); }
  else if (p === '/404') { res.statusCode = 404; res.setHeader('content-type', 'text/plain'); res.end('missing thing'); }
  else if (p === '/bin') { res.setHeader('content-type', 'application/pdf'); res.end('%PDF-1.4'); }
  else if (p === '/redir') { res.statusCode = 302; res.setHeader('location', '/html'); res.end(); }
  else if (p === '/gbk') { res.setHeader('content-type', 'text/html; charset=gb2312'); res.end(gbk); }
  else { res.statusCode = 200; res.setHeader('content-type', 'text/html'); res.end('<body>fallback</body>'); }
});
await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
const base = `http://127.0.0.1:${server.address().port}`;
const ctx = { cwd: ROOT, sessionId: 's', callId: 'c', signal: new AbortController().signal };
const cases = [
  { url: base + '/html' },
  { url: base + '/html', raw: true },
  { url: base + '/json' },
  { url: base + '/text' },
  { url: base + '/404' },
  { url: base + '/bin' },
  { url: base + '/redir' },
  { url: base + '/gbk' },
  { url: 'not a url' },
  { url: 'ftp://x/y' },
];
const ts = [];
for (const input of cases) ts.push(await WF.webFetchTool.execute(input, ctx));
const reqs = cases.map((input) => JSON.stringify({ tool: 'web_fetch', input, cwd: ROOT })).join('\n');
let rustOut;
if (process.env.PARITY_SPLIT) {
  // sandboxed local runs: grandchildren cannot open sockets, so the Rust driver is launched
  // by the shell (same depth as this node process) and exchanges files with us.
  const dir = process.env.PARITY_DIR;
  writeFileSync(join(dir, 'reqs.jsonl'), reqs);
  writeFileSync(join(dir, 'ts.json'), JSON.stringify(ts));
  const t0 = Date.now();
  while (!existsSync(join(dir, 'rust.jsonl')) && Date.now() - t0 < 120000) await new Promise((ok) => setTimeout(ok, 200));
  rustOut = readFileSync(join(dir, 'rust.jsonl'), 'utf8');
} else {
  const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: reqs, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, timeout: 120000 });
  if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
  rustOut = rust.stdout;
}
server.close();
const got = rustOut.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify({ content: ts[i].content, isError: !!ts[i].isError });
  const b = JSON.stringify({ content: got[i]?.content, isError: !!got[i]?.isError });
  if (a !== b) { bad++; console.log(`MISMATCH ${c.url} raw=${!!c.raw}\n TS: ${a.slice(0, 300)}\n RS: ${b.slice(0, 300)}`); }
});
console.log(`webfetch-tool parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
