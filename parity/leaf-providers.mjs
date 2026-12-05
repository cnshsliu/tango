// M3a parity: TS provider primitives vs the Rust port (usage/args/messages/SSE fold/efforts/cost).
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const O = await import('../src/core/models/openai.ts');
const U = await import('../src/core/models/util.ts');
const R = await import('../src/core/models/reasoning.ts');
const REG = await import('../src/core/models/registry.ts');

const sse = (objs) => objs.map((o) => `data: ${JSON.stringify(o)}\n\n`).join('') + 'data: [DONE]\n\n';
const bodies = [
  sse([{ choices: [{ delta: { content: 'hi' } }, { finish_reason: 'stop' }] , usage: { prompt_tokens: 5, completion_tokens: 2 } }]),
  sse([{ choices: [{ delta: { reasoning_content: 'think' } }] }, { choices: [{ delta: { content: 'a' } }] }, { choices: [{ delta: { content: 'b' }, finish_reason: 'stop' }] }]),
  sse([{ choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'bash', arguments: '{"command":' } }] } }] }, { choices: [{ delta: { tool_calls: [{ index: 0, function: { arguments: '"echo hi"}' } }] }, finish_reason: 'tool_calls' }] }]),
  sse([{ choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'x', arguments: '{}' } }, { index: 1, id: 'c2', function: { name: 'y', arguments: '{}' } }] }, finish_reason: 'tool_calls' }] }]),
  sse([{ choices: [{ delta: { content: 'x' }, finish_reason: 'length' }] }]),
  sse([{ choices: [{ delta: { content: 'x' }, finish_reason: 'content_filter' }] }]),
  sse([{ choices: [{ delta: { content: 'x' }, finish_reason: 'sensitive' }] }]),
  sse([{ choices: [{ delta: { reasoning_content: 'r', content: 'c' }, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 0, total_tokens: 15, prompt_tokens_details: { cached_tokens: 4 } } }]),
  sse([{ choices: [{ delta: { content: 'x' } }] }]).replace('data: [DONE]', 'data: {"usage":{"prompt_tokens":1,"completion_tokens":1}}\n\ndata: [DONE]'),
  'data: not json\n\n',
  sse([{ error: { message: 'boom' } }]),
  sse([{ choices: [{ delta: { content: 'x' }, finish_reason: 'stop' }] }]).replace('"reasoning_content"', '"reasoning"')
];
const msgSets = [
  [{ role: 'user', content: [{ type: 'text', text: 'q' }] }],
  [{ role: 'user', content: [{ type: 'tool_result', toolCallId: 'c1', content: [{ type: 'text', text: 'ok' }, { type: 'image', mimeType: 'image/png', data: 'AA' }] }, { type: 'text', text: 'q' }] }],
  [{ role: 'assistant', content: [{ type: 'thinking', text: 't' }, { type: 'text', text: 'a' }, { type: 'tool_call', id: 'c1', name: 'bash', input: { command: 'x' }, extra: { sig: 's' } }] }],
  [{ role: 'assistant', content: [{ type: 'tool_call', id: 'c1', name: 'bash', input: 'rawstring' }] }],
  [{ role: 'user', content: [{ type: 'image', mimeType: 'image/png', data: 'AA' }] }, { role: 'assistant', content: [] }]
];
const models = ['claude-opus-5-5', 'claude-sonnet-4-5', 'claude-4.6-sonnet', 'glm-5.4', 'glm-5.2', 'glm-4.7', 'gpt-5.5-pro', 'gpt-5.3-codex', 'gpt-5.2', 'gpt-6.1', 'o3-mini', 'deepseek-v4-pro', 'deepseek-chat', 'kimi-k3.1', 'kimi-k2.7', 'grok-build-1', 'grok-4.7', 'gemini-3-pro', 'qwen3.8-max', 'minimax-m3', 'mistral-large-4', 'unknown-model'];
const reqs = [];
const expect = [];
for (const b of bodies) {
  const spec = { id: 'm/x', model: 'x', reasoningField: b.includes('"reasoning"') ? 'reasoning' : undefined };
  reqs.push({ op: 'stream', spec, body: b });
  // TS reference: same loop as streamOnce, over the exported primitives
  let text = '', thinking = '';
  const calls = new Map();
  const usage = { input: 0, output: 0 };
  let finish;
  let err = null;
  const events = [];
  try {
    const stream = new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode(b)); c.close(); } });
    for await (const data of U.sseLines(stream)) {
      if (data === '[DONE]') break;
      const ev = U.parseEvent(spec, data);
      if (ev.error) throw new Error('stream error: ' + JSON.stringify(ev.error));
      if (ev.usage) Object.assign(usage, O.parseUsage(ev.usage));
      const choice = ev.choices?.[0];
      if (!choice) continue;
      const d = choice.delta ?? {};
      const rd = d[spec.reasoningField ?? 'reasoning_content'];
      if (typeof rd === 'string' && rd) { thinking += rd; events.push({ type: 'thinking', delta: rd }); }
      if (d.content) { text += d.content; events.push({ type: 'text', delta: d.content }); }
      for (const tc of d.tool_calls ?? []) {
        const idx = tc.index ?? 0;
        let c = calls.get(idx);
        if (!c) { c = { id: tc.id ?? `call_${idx}`, name: tc.function?.name ?? '', args: '' }; calls.set(idx, c); events.push({ type: 'tool_call_start', id: c.id, name: c.name }); }
        if (tc.id) c.id = tc.id;
        if (tc.function?.name) c.name = tc.function.name;
        if (tc.extra_content) c.extra = tc.extra_content;
        if (tc.function?.arguments) { c.args += tc.function.arguments; events.push({ type: 'tool_call_delta', id: c.id, delta: tc.function.arguments }); }
      }
      if (choice.finish_reason) finish = choice.finish_reason;
    }
  } catch (e) { err = String(e.message); }
  if (err) { expect.push({ error: err }); continue; }
  const content = [];
  if (thinking) content.push({ type: 'thinking', text: thinking });
  if (text) content.push({ type: 'text', text });
  for (const c of calls.values()) content.push({ type: 'tool_call', id: c.id, name: c.name, input: U.parseArgs(c.args), ...(c.extra ? { extra: c.extra } : {}) });
  const blocked = finish === 'sensitive' || finish === 'content_filter' || finish === 'data_inspection_failed';
  const stopReason = calls.size > 0 ? 'tool_use' : finish === 'length' ? 'length' : blocked ? 'content_filter' : 'stop';
  const message = { role: 'assistant', content, usage, model: spec.id, stopReason };
  events.push({ type: 'done', message });
  expect.push({ events, message });
}
for (const ms of msgSets) {
  reqs.push({ op: 'messages', system: 'sys', messages: ms, systemRole: 'system' });
  expect.push(O.toOpenAIMessages('sys', ms, 'system'));
}
for (const m of models) {
  reqs.push({ op: 'efforts', spec: { model: m } });
  expect.push(R.effortsFor({ model: m }));
  reqs.push({ op: 'openai_effort', model: m, baseUrl: 'https://openrouter.ai/api/v1', level: 'high' });
  expect.push(R.openaiEffort(m, 'https://openrouter.ai/api/v1', 'high'));
  reqs.push({ op: 'anthropic_effort', model: m, level: 'medium', maxTokens: 8192 });
  expect.push(R.anthropicEffort(m, 'medium', 8192));
}
for (const u of [{ prompt_tokens: 10, completion_tokens: 2 }, { prompt_tokens: 10, completion_tokens: 0, total_tokens: 15 }, { prompt_tokens: 10, prompt_tokens_details: { cached_tokens: 4, cache_write_tokens: 2 } }, { prompt_tokens: 10, prompt_cache_hit_tokens: 3 }]) {
  reqs.push({ op: 'usage', u });
  expect.push(O.parseUsage(u));
}
for (const raw of ['', 'not json', '{"a":1}', '[1,2]']) {
  reqs.push({ op: 'args', raw });
  expect.push(U.parseArgs(raw));
}
const spec = { cost: { input: 1, output: 2, cacheRead: 0.1, tiers: [{ above: 1000, input: 3, output: 6 }] } };
for (const u of [{ input: 500, output: 100 }, { input: 2000, output: 100, cacheRead: 500 }, { input: 2000, output: 100, cacheRead: 500, cacheWrite: 200 }]) {
  reqs.push({ op: 'cost', spec, usage: u });
  expect.push(REG.costUsd(spec, u));
}
const rust = spawnSync(join(ROOT, 'target/debug/providers'), [], { input: reqs.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8' });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
expect.forEach((e, i) => {
  const g = got[i];
  const norm = (x) => JSON.stringify(x, (k, v) => (typeof v === 'number' ? Math.round(v * 1e12) / 1e12 : v));
  if (norm(e) !== norm(g)) {
    bad++;
    if (bad <= 6) console.error(`DIFF ${JSON.stringify(reqs[i]).slice(0, 140)}\n  ts:   ${norm(e).slice(0, 300)}\n  rust: ${norm(g).slice(0, 300)}`);
  }
});
console.log(bad ? `${bad}/${expect.length} provider cases differ` : `leaf providers parity: ${expect.length}/${expect.length} match`);
process.exit(bad ? 1 : 0);
