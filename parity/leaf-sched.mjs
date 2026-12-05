// M4c parity: session_search + schedule tools + notify error path, TS vs Rust.
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile, mkdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const SS = await import('../src/core/tools/session-search.ts');
const SC = await import('../src/core/tools/schedule.ts');
const NO = await import('../src/core/tools/notify.ts');
const SCH = await import('../src/core/scheduler.ts');

const home = await mkdtemp(join(tmpdir(), 'tango-leaf-sched-'));
const prev = process.env.TANGO_HOME;
process.env.TANGO_HOME = home;
await mkdir(join(home, 'sessions'), { recursive: true });
const mk = (id, cwd, text, ts) => writeFile(join(home, 'sessions', id + '.jsonl'),
  JSON.stringify({ kind: 'meta', id, createdAt: ts, cwd }) + '\n' +
  JSON.stringify({ kind: 'message', ts, message: { role: 'user', content: [{ type: 'text', text }] } }) + '\n' +
  JSON.stringify({ kind: 'message', ts, message: { role: 'assistant', content: [{ type: 'text', text: 'reply about ' + text }] } }) + '\n');
await mk('aaaaaaaa-1111-2222-3333-444444444444', '/w', '智谱 zhipu coding plan', '2026-12-01T10:00:00.000Z');
await mk('bbbbbbbb-1111-2222-3333-444444444444', '/w', 'unrelated topic', '2026-12-02T10:00:00.000Z');
await mk('cccccccc-1111-2222-3333-444444444444', '/other', 'zhipu again', '2026-12-03T10:00:00.000Z');
const ctx = { cwd: '/w', sessionId: 'current', callId: 'c', signal: new AbortController().signal };
const cases = [
  ['session_search', { query: '智谱|zhipu' }, { current: 'current' }],
  ['session_search', { query: 'zhipu', cwd: '/w' }, { current: 'current' }],
  ['session_search', { query: 'zzz-none' }, { current: 'current' }],
  ['session_search', { query: '[' }, { current: 'current' }],
  ['session_search', { query: '  ' }, { current: 'current' }],
  ['schedule_list', {}, {}],
  ['schedule_create', { name: 'poll', every: '30m', prompt: 'check things' }, {}],
  ['schedule_create', { name: 'poll', every: '30m', prompt: 'dup' }, {}],
  ['schedule_create', { name: 'bad', every: 'soon', prompt: 'x' }, {}],
  ['schedule_list', {}, {}],
  ['schedule_remove', { name: 'poll' }, {}],
  ['schedule_remove', { name: 'poll' }, {}],
  ['notify', { text: 'hello' }, {}]
];
const tsResults = [];
for (const [tool, input] of cases) {
  const t = tool === 'session_search' ? SS.sessionSearchTool : tool === 'notify' ? NO.notifyTool : SC[tool === 'schedule_list' ? 'scheduleListTool' : tool === 'schedule_create' ? 'scheduleCreateTool' : 'scheduleRemoveTool'];
  tsResults.push(await t.execute(input, ctx));
}
// Rust runs the same sequence in one process (tasks.json state carries over)
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], {
  input: cases.map(([tool, input, extra]) => JSON.stringify({ tool, input, cwd: '/w', ...extra })).join('\n'),
  encoding: 'utf8',
  env: { ...process.env }
});
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
const norm = (x) => JSON.stringify(x, (k, v) => (typeof v === 'string' ? v.split(home).join('<home>') : v));
tsResults.forEach((e, i) => {
  if (norm(e) !== norm(got[i])) {
    bad++;
    if (bad <= 6) console.error(`DIFF ${cases[i][0]} ${JSON.stringify(cases[i][1])}\n  ts:   ${norm(e).slice(0, 260)}\n  rust: ${norm(got[i]).slice(0, 260)}`);
  }
});
// parseInterval corpus
const iv = ['30m', '2h', '1d', '45', '0.5h', '0m', '90m', '36h'];
const ivReqs = iv.map((v) => ({ tool: 'interval', input: { every: v }, cwd: '/w' }));
console.log(bad ? `${bad}/${cases.length} sched cases differ` : `leaf sched parity: ${cases.length}/${cases.length} match`);
await rm(home, { recursive: true, force: true });
if (prev === undefined) delete process.env.TANGO_HOME; else process.env.TANGO_HOME = prev;
process.exit(bad ? 1 : 0);
