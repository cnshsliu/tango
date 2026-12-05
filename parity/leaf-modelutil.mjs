// M5 parity: models/util decision functions (retry, refusal detection, stream-error class).
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const U = await import('../src/core/models/util.ts');
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
for (const spec of [{ apiKey: 'ZHIPU_API_KEY' }, { apiKey: 'sk-literal' }, { apiKey: '$BAD' }, {}]) add('key_env_name', spec, U.keyEnvName(spec) ?? null);
for (const [spec, req] of [[{}, undefined], [{ retries: 3 }, undefined], [{ retries: 3 }, 5], [{}, 99], [{}, -2], [{}, 2.7], [{}, NaN]]) add('retry_count', { ...spec, requested: req }, U.retryCount(spec, req));
for (const info of [{ attempt: 1, max: 10, reason: 'HTTP 503', delayMs: 2000 }, { attempt: 2, max: 3, reason: 'upstream_error: x', delayMs: 400 }, { attempt: 1, max: 10, reason: 'r', delayMs: 0 }]) add('retry_text', info, U.retryText(info));
for (const data of ['{"a":1}', 'not json', '[DONE]']) {
  let ts;
  try { ts = { ok: U.parseEvent({ id: 'm' }, data) }; } catch (e) { ts = { error: e.message }; }
  add('parse_event', { specId: 'm', data }, ts);
}
const bodies = [
  '{"error":{"message":"不安全或敏感内容","code":"1301"}}',
  '{"error":{"code":1301,"message":"sensitive"}}',
  '{"error":{"type":"content_filter","message":"blocked"}}',
  'data_inspection_failed',
  '{"errcode":1301}',
  'Content Exists Risk',
  'request is declined due to high risk',
  'normal upstream failure',
  '{"error":{"message":"敏感词命中"}}',
  '敏感词',
];
for (const text of bodies) add('content_block_detail', { text }, U.contentBlockDetail(text));
const errs = [
  { status: 503 }, { status: 401 }, { http_status: 429 }, { code: 529 }, { code: '503' }, { code: 'abc' },
  { type: 'overloaded_error', message: 'Overloaded' }, { type: 'invalid_request_error', message: 'bad' },
  { message: 'something went wrong' }, { type: 'gateway_own_name' }, 'plain string error',
  { status: 'x', message: 'rate limit' }, null, {},
];
for (const err of errs) add('api_error_retry', { err }, U.apiErrorRetry(err));
for (const err of [...errs, { error: 'x' }, '{"error":{"code":"1301","message":"不安全或敏感内容"}}']) {
  const e = U.streamApiError({ id: 'm' }, err);
  add('stream_api_error', { specId: 'm', err }, { message: e.message, retry: e.retry ?? 'no', reason: e.reason ?? '', blocked: e.detail ?? null });
}
for (const [message, code] of [['getaddrinfo ENOTFOUND x', 'ENOTFOUND'], ['connect ECONNREFUSED', 'ECONNREFUSED'], ['socket hang up', 'ECONNRESET'], ['weird', 'OTHER'], ['plain', undefined]]) add('describe_net_error', { message, code }, U.describeNetError(Object.assign(new Error(message), code ? { code } : {})));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts ?? null), b = JSON.stringify(got[i] ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} ${JSON.stringify(c.input).slice(0, 70)}\n TS: ${a.slice(0, 220)}\n RS: ${b.slice(0, 220)}`); }
});
console.log(`modelutil parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
