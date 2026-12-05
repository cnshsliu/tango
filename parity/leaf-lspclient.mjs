// M4c④ parity: lsp client + tool against a mock Content-Length server (both implementations).
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const L = await import('../src/core/tools/lsp.ts');
const C = await import('../src/core/lsp.ts');
const dir = mkdtempSync(join(tmpdir(), 'tango-parity-lspc-'));
writeFileSync(join(dir, 'package.json'), '{"name":"mock"}');
writeFileSync(join(dir, 'a.ts'), 'export const need = 1;\n// needle\nline3\n');
const mock = join(dir, 'mock-server.mjs');
writeFileSync(mock, `
import { pathToFileURL } from 'node:url';
if (process.argv.includes('--version')) { console.log('mock 1.0'); process.exit(0); }
let buf = Buffer.alloc(0); let uri = null;
const send = (m) => { const b = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...m })); process.stdout.write('Content-Length: ' + b.length + '\\r\\n\\r\\n'); process.stdout.write(b); };
process.stdin.on('data', (c) => {
  buf = Buffer.concat([buf, c]);
  for (;;) {
    const sep = buf.indexOf('\\r\\n\\r\\n'); if (sep < 0) return;
    const len = Number(/Content-Length:\\s*(\\d+)/i.exec(buf.subarray(0, sep).toString())[1]);
    if (buf.length < sep + 4 + len) return;
    const msg = JSON.parse(buf.subarray(sep + 4, sep + 4 + len).toString()); buf = buf.subarray(sep + 4 + len);
    if (msg.method === 'initialize') send({ id: msg.id, result: { capabilities: {} } });
    else if (msg.method === 'textDocument/didOpen') { uri = msg.params.textDocument.uri; send({ method: 'textDocument/publishDiagnostics', params: { uri, diagnostics: [{ range: { start: { line: 0, character: 0 } }, message: 'mock diag', severity: 1 }] } }); send({ id: 900, method: 'workspace/configuration', params: { items: [{}] } }); }
    else if (msg.method === 'textDocument/hover') send({ id: msg.id, result: { contents: { value: 'mock hover' } } });
    else if (msg.method === 'textDocument/definition' || msg.method === 'textDocument/references' || msg.method === 'textDocument/implementation') send({ id: msg.id, result: [{ uri, range: { start: { line: 0, character: 13 } } }] });
    else if (msg.method === 'textDocument/documentSymbol') send({ id: msg.id, result: [{ name: 'need', kind: 13, selectionRange: { start: { line: 0, character: 13 } } }] });
    else if (msg.method === 'workspace/symbol') send({ id: msg.id, result: [{ name: 'need', kind: 13, location: { uri, range: { start: { line: 0, character: 13 } } }, containerName: 'C' }] });
    else if (msg.method === 'textDocument/prepareCallHierarchy') send({ id: msg.id, result: [{ name: 'need', uri, selectionRange: { start: { line: 0, character: 13 } } }] });
    else if (msg.method === 'callHierarchy/incomingCalls') send({ id: msg.id, result: [{ from: { name: 'caller', uri, selectionRange: { start: { line: 1, character: 0 } } }, fromRanges: [{ start: { line: 1, character: 0 } }] }] });
    else if (msg.method === 'callHierarchy/outgoingCalls') send({ id: msg.id, result: [{ to: { name: 'callee', uri, selectionRange: { start: { line: 2, character: 0 } } } }] });
    else if (msg.id !== undefined && msg.method) send({ id: msg.id, result: null });
    else if (msg.id !== undefined) send({ id: msg.id, result: null });
  }
});
`);
const shim = join(dir, 'typescript-language-server');
writeFileSync(shim, `#!/bin/sh\nexec node "${mock}" "$@"\n`);
chmodSync(shim, 0o755);
process.env.PATH = dir + ':' + process.env.PATH;
const ctx = { cwd: dir, sessionId: 's', callId: 'c', signal: new AbortController().signal };
const toolCases = [
  { op: 'hover', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'definition', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'references', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'implementation', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'symbols', path: 'a.ts' },
  { op: 'workspace_symbols', path: 'a.ts', query: 'need' },
  { op: 'incoming_calls', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'outgoing_calls', path: 'a.ts', line: 1, symbol: 'need' },
  { op: 'bogus', path: 'a.ts' },
  { op: 'hover', path: 'a.ts' },
  { op: 'hover', path: 'a.ts', line: 99 },
  { op: 'hover', path: 'a.ts', line: 1, symbol: 'nope' },
  { op: 'workspace_symbols', path: 'a.ts' },
  { op: 'hover', path: 'x.txt', line: 1 },
];
const ts = [];
for (const input of toolCases) ts.push(await L.lspTool.execute(input, ctx));
const pure = [
  ['server_for', { file: 'a.ts' }, C.serverFor('a.ts')?.language ?? null],
  ['server_for', { file: 'x.txt' }, C.serverFor('x.txt')?.language ?? null],
  ['find_root', { file: join(dir, 'a.ts'), markers: ['package.json'] }, C.findRoot(join(dir, 'a.ts'), ['package.json'])],
  ['on_path', { name: 'typescript-language-server' }, C.onPath('typescript-language-server') ?? null],
  ['install_command', { file: 'a.ts' }, C.installCommand(C.serverFor('a.ts')) ?? null],
  ['resolve_command', { file: 'a.ts', root: dir }, C.resolveCommand(C.serverFor('a.ts'), dir) ?? null],
];
const reqs = [...toolCases.map((input) => JSON.stringify({ tool: 'lsp_tool', input, cwd: dir })), ...pure.map(([tool, input]) => JSON.stringify({ tool, input, cwd: dir }))];
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: reqs.join('\n'), encoding: 'utf8', env: process.env, maxBuffer: 64 * 1024 * 1024, timeout: 120000 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
const norm = (x) => JSON.stringify({ content: x?.content, isError: !!x?.isError });
ts.forEach((e, i) => {
  const a = norm(e), b = norm(got[i]);
  if (a !== b) { bad++; console.log(`MISMATCH lsp ${toolCases[i].op}\n TS: ${a.slice(0, 250)}\n RS: ${b.slice(0, 250)}`); }
});
pure.forEach(([tool, , expect], k) => {
  const g = got[toolCases.length + k];
  const a = JSON.stringify(expect), b = JSON.stringify(g ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${tool}\n TS: ${a.slice(0, 250)}\n RS: ${b.slice(0, 250)}`); }
});
console.log(`lspclient parity: ${ts.length + pure.length - bad} pass, ${bad} fail`);
C.stopAllLsp();
rmSync(dir, { recursive: true, force: true });
process.exit(bad ? 1 : 0);
