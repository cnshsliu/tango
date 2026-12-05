// M5 parity: MCP stdio client — handshake, tools/list, tools/call, reconnect, death handling.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const M = await import('../src/core/mcp.ts');
const dir = mkdtempSync(join(tmpdir(), 'tango-parity-mcp-'));
const mock = join(dir, 'mock.mjs');
writeFileSync(mock, `
import { createInterface } from 'node:readline';
const send = (m) => process.stdout.write(JSON.stringify(m) + '\\n');
createInterface({ input: process.stdin }).on('line', (l) => {
  let msg; try { msg = JSON.parse(l); } catch { return; }
  if (msg.method === 'initialize') send({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: {}, serverInfo: { name: 'mock', version: '1' } } });
  else if (msg.method === 'tools/list') send({ jsonrpc: '2.0', id: msg.id, result: { tools: [{ name: 'echo', description: 'd', inputSchema: { type: 'object' } }, { name: 'noSchema' }] } });
  else if (msg.method === 'tools/call') {
    const n = msg.params.name;
    if (n === 'die') process.exit(0);
    if (n === 'fail') send({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'bad' }], isError: true } });
    else if (n === 'err') send({ jsonrpc: '2.0', id: msg.id, error: { message: 'boom' } });
    else send({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'echo:' + JSON.stringify(msg.params.arguments) }, { type: 'image' }], isError: false } });
  }
});
`);
const spec = { command: process.execPath, args: [mock] };
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input) => JSON.parse(spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd: dir }), encoding: 'utf8', maxBuffer: 1 << 26, timeout: 60000 }).stdout.trim());
let pass = 0, fail = 0;
const eq = (label, a, b) => { const sa = JSON.stringify(a ?? null), sb = JSON.stringify(b ?? null); if (sa === sb) pass++; else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 260)}\n RS: ${sb.slice(0, 260)}`); } };
try {
  const taken = new Set(['mcp_s_t']);
  eq('bridge 1', M.bridgeName('s', 't', taken), rust('bridge_name', { server: 's', tool: 't', taken: ['mcp_s_t'] }));
  eq('bridge 2', M.bridgeName('s', 't', taken), rust('bridge_name', { server: 's', tool: 't', taken: ['mcp_s_t', 'mcp_s_t_2'] }));
  eq('bridge sanitize', M.bridgeName('a b', 'c.d', new Set()), rust('bridge_name', { server: 'a b', tool: 'c.d', taken: [] }));
  // connect: good + disabled + bad command (error wording is runtime-specific; compare shape)
  const servers = { good: spec, off: { ...spec, enabled: false }, bad: { command: join(dir, 'nope') } };
  const tsConn = await M.connectServers(servers);
  const rsConn = rust('mcp_connect', { servers });
  eq('connect shape', tsConn.map((s) => [s.name, s.connected, !!s.lastError]), rsConn.map((s) => [s.name, s.connected, !!s.lastError]));
  const ts = new M.McpServer('good', spec);
  await ts.start();
  const rsStart = rust('mcp_start', { name: 'good', spec });
  eq('start connected', { connected: ts.connected }, rsStart);
  eq('list tools', await ts.listTools(), rust('mcp_list', { name: 'good', spec }).tools);
  eq('call echo', await ts.callTool('echo', { a: 1 }), rust('mcp_call', { name: 'good', spec, tool: 'echo', args: { a: 1 } }));
  eq('call fail', await ts.callTool('fail', {}), rust('mcp_call', { name: 'good', spec, tool: 'fail', args: {} }));
  eq('call rpc error', await ts.callTool('err', {}).catch((e) => ({ text: e.message, isError: true })), rust('mcp_call', { name: 'good', spec, tool: 'err', args: {} }));
  // death: pending/next call sees the server exited; lazy reconnect brings it back
  const tsDead = await ts.callTool('die', {}).catch((e) => ({ text: e.message, isError: true }));
  const rsDead = rust('mcp_call', { name: 'good', spec, tool: 'die', args: {} });
  eq('call die', tsDead, rsDead);
  eq('call after reconnect', await ts.callTool('echo', { b: 2 }), rust('mcp_call', { name: 'good', spec, tool: 'echo', args: { b: 2 } }));
  ts.stop();
  console.log(`mcp parity: ${pass} pass, ${fail} fail`);
  process.exit(fail ? 1 : 0);
} finally {
  rmSync(dir, { recursive: true, force: true });
}
