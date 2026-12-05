// M5 parity: openai chat-completions adapter — request body + SSE fold (text/thinking/tools/usage/finish).
import { spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const O = await import('../src/core/models/openai.ts');
const SSE_OK = [
  'data: {"choices":[{"delta":{"reasoning_content":"think"}}]}',
  'data: {"choices":[{"delta":{"content":"Hel"}}]}',
  'data: {"choices":[{"delta":{"content":"lo"}}]}',
  'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read","arguments":"{\\"path\\":"}}]}}]}',
  'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\\"a.ts\\"}"},"extra_content":{"google":{"thought_signature":"s"}}}]}}]}',
  'data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":4,"total_tokens":14,"prompt_tokens_details":{"cached_tokens":3}}}',
  'data: [DONE]',
].join('\n\n');
const SSE_FILTER = 'data: {"choices":[{"delta":{"content":"x"},"finish_reason":"content_filter"}]}';
const SSE_ERR = 'data: {"error":{"type":"invalid_request_error","message":"bad model"}}';
const SSE_RFIELD = 'data: {"choices":[{"delta":{"reasoning":"alt"}}]}';
const captured = [];
const server = createServer((req, res) => {
  let body = '';
  req.on('data', (c) => (body += c));
  req.on('end', () => {
    captured.push(JSON.parse(body));
    res.setHeader('content-type', 'text/event-stream');
    if (req.url.startsWith('/err')) res.end(SSE_ERR);
    else if (req.url.startsWith('/filter')) res.end(SSE_FILTER);
    else if (req.url.startsWith('/rfield')) res.end(SSE_RFIELD);
    else res.end(SSE_OK);
  });
});
await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
const base = `http://127.0.0.1:${server.address().port}`;
const spec = { id: 'm', model: 'gpt-x', baseUrl: base, apiKey: 'sk-literal' };
const messages = [
  { role: 'user', content: [{ type: 'text', text: 'hi' }, { type: 'image', mimeType: 'image/png', data: 'AA' }, { type: 'tool_result', toolCallId: 't0', content: [{ type: 'text', text: 'out' }, { type: 'image', mimeType: 'image/png', data: 'BB' }] }] },
  { role: 'assistant', content: [{ type: 'thinking', text: 'th' }, { type: 'text', text: 'txt' }, { type: 'tool_call', id: 't1', name: 'ls', input: { p: 1 }, extra: { g: 1 } }] },
];
const req = { system: 'sys', messages, tools: [{ name: 'read', description: 'd', input: { type: 'object' } }], effort: 'high', maxTokens: 4096, retries: 0, signal: new AbortController().signal };
const collect = async (sp, r) => { const out = []; for await (const ev of O.openaiAdapter.stream(sp, r)) out.push(ev); return out; };
const tsOk = await collect(spec, req);
let tsErr = null; try { await collect({ ...spec, baseUrl: base + '/err' }, req); } catch (e) { tsErr = e.message; }
const tsFilter = await collect({ ...spec, baseUrl: base + '/filter' }, req);
const tsR = await collect({ ...spec, baseUrl: base + '/rfield', reasoningField: 'reasoning' }, req);
server.close();
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
add('openai_body', { spec, req }, captured[0]);
add('openai_stream', { spec, body: SSE_OK }, { events: tsOk });
add('openai_stream', { spec, body: SSE_ERR }, { error: tsErr });
add('openai_stream', { spec, body: SSE_FILTER }, { events: tsFilter });
add('openai_stream', { spec: { ...spec, reasoningField: 'reasoning' }, body: SSE_RFIELD }, { events: tsR });
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const g = got[i];
  const b = JSON.stringify(c.tool === 'openai_stream' ? (g.events ? { events: g.events } : { error: g.error }) : g);
  const a = JSON.stringify(c.ts ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} #${i}\n TS: ${a.slice(0, 300)}\n RS: ${b.slice(0, 300)}`); }
});
console.log(`openai-adapter parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
