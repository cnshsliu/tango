// M5 parity: anthropic adapter — request body, message mapping, usage merge, SSE fold.
// The TS adapter streams from an in-process HTTP server; the Rust fold reads the same SSE bytes.
import { spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const A = await import('../src/core/models/anthropic.ts');
const SSE_OK = [
  'data: {"type":"message_start","message":{"usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}',
  'data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}',
  'data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}',
  'data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig1"}}',
  'data: {"type":"content_block_stop","index":0}',
  'data: {"type":"content_block_start","index":1,"content_block":{"type":"text"}}',
  'data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hel"}}',
  'data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lo"}}',
  'data: {"type":"content_block_stop","index":1}',
  'data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"read"}}',
  'data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\\"path\\":"}}',
  'data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\\"a.ts\\"}"}}',
  'data: {"type":"content_block_stop","index":2}',
  'data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42,"input_tokens":10,"cache_read_input_tokens":5}}',
].join('\n\n');
const SSE_ERR = 'data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}';
const captured = [];
const server = createServer((req, res) => {
  let body = '';
  req.on('data', (c) => (body += c));
  req.on('end', () => {
    captured.push({ url: req.url, headers: req.headers, body: JSON.parse(body) });
    res.setHeader('content-type', 'text/event-stream');
    if (req.url.startsWith('/err')) res.end(SSE_ERR);
    else if (req.url.startsWith('/nosse')) { res.setHeader('content-type', 'text/html'); res.end('<html>404 wrapper</html>'); }
    else res.end(SSE_OK);
  });
});
await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
const base = `http://127.0.0.1:${server.address().port}`;
const spec = { id: 'm', model: 'claude-sonnet-4-5', baseUrl: base, apiKey: 'sk-literal' };
const messages = [
  { role: 'user', content: [{ type: 'text', text: 'hi' }, { type: 'image', mimeType: 'image/png', data: 'AA' }] },
  { role: 'assistant', content: [{ type: 'thinking', text: 'unsigned' }, { type: 'thinking', text: 'signed', signature: 's' }, { type: 'tool_call', id: 't0', name: 'ls', input: { path: '.' } }] },
  { role: 'user', content: [{ type: 'tool_result', toolCallId: 't0', isError: true, content: [{ type: 'text', text: 'out' }, { type: 'image', mimeType: 'image/png', data: 'BB' }] }] },
];
const req = { system: 'sys', messages, tools: [{ name: 'read', description: 'd', input: { type: 'object' } }], effort: 'high', maxTokens: 4096, retries: 0, signal: new AbortController().signal };
const tsEvents = [];
for await (const ev of A.anthropicAdapter.stream(spec, req)) tsEvents.push(ev);
let tsErr = null;
try { for await (const _ of A.anthropicAdapter.stream({ ...spec, baseUrl: base + '/err' }, req)) void _; } catch (e) { tsErr = e.message; }
let tsNoSse = null;
try { for await (const _ of A.anthropicAdapter.stream({ ...spec, baseUrl: base + '/nosse' }, req)) void _; } catch (e) { tsNoSse = e.message; }
server.close();
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
add('anthropic_body', { spec, req }, captured[0].body);
add('anthropic_messages', { messages }, captured[0].body.messages);
add('anthropic_stream', { specId: 'm', body: SSE_OK }, { events: tsEvents });
add('anthropic_stream', { specId: 'm', body: SSE_ERR }, { error: tsErr });
add('anthropic_stream', { specId: 'm', body: '<html>404 wrapper</html>' }, { error: tsNoSse });
for (const [usage, u] of [
  [{ input: 0, output: 0 }, { input_tokens: 10, cache_read_input_tokens: 5, cache_creation_input_tokens: 2 }],
  [{ input: 10, output: 0 }, { output_tokens: 3 }],
  [{ input: 10, output: 0 }, { input_tokens: 0, cache_read_input_tokens: 0 }],
  [{ input: 0, output: 0 }, { input_tokens: 0 }],
  [{ input: 7, output: 1 }, null],
  [{ input: 0, output: 0 }, { cache_read_input_tokens: 4 }],
]) {
  const u2 = { ...usage };
  A.readInputUsage(u2, u);
  add('anthropic_usage', { usage, u }, u2);
}
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts ?? null), b = JSON.stringify(got[i] ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} #${i}\n TS: ${a.slice(0, 300)}\n RS: ${b.slice(0, 300)}`); }
});
console.log(`anthropic parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
