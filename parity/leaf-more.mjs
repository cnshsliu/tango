// M4b parity: diff + background process tools, TS vs Rust (describe normalized: pid/seconds).
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const D = await import('../src/core/tools/diff.ts');
const P = await import('../src/core/tools/process.ts');
const { execSync } = await import('node:child_process');

const norm = (x) => JSON.stringify(x, (k, v) => (typeof v === 'string' ? v.replace(/pid \d+/g, 'pid <pid>').replace(/running \d+s/g, 'running <s>s').replace(/exited -?\d+/g, 'exited <code>') : v));
const dir = await mkdtemp(join(tmpdir(), 'tango-leaf-more-'));
execSync('git init -q && git config user.email t@t && git config user.name t', { cwd: dir });
await writeFile(join(dir, 'a.txt'), 'one\n');
execSync('git add . && git commit -qm init', { cwd: dir });
const ctx = { cwd: dir, sessionId: 's', callId: 'c', signal: new AbortController().signal };
const cases = [
  ['diff', {}],
  ['diff', { paths: ['a.txt'] }]
];
await writeFile(join(dir, 'a.txt'), 'two\n');
cases.push(['diff', {}], ['diff', { paths: ['a.txt'] }], ['diff', { staged: true }]);
const tsResults = [];
for (const [tool, input] of cases) tsResults.push(await D.diffTool.execute(input, ctx));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map(([tool, input]) => JSON.stringify({ tool, input, cwd: dir })).join('\n'), encoding: 'utf8' });
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
tsResults.forEach((e, i) => {
  if (norm(e) !== norm(got[i])) {
    bad++;
    console.error(`DIFF diff ${JSON.stringify(cases[i][1])}\n  ts:   ${norm(e).slice(0, 200)}\n  rust: ${norm(got[i]).slice(0, 200)}`);
  }
});
// background processes: one Rust invocation keeps the registry alive across ops
const { startProcess } = await import('../src/core/processes.ts');
const idTs = startProcess('echo bg-parity', dir);
await new Promise((r) => setTimeout(r, 600));
const tsLogs = await P.processLogsTool.execute({ id: idTs.id }, ctx);
const tsList = await P.processListTool.execute({}, ctx);
const tsMissing = await P.processLogsTool.execute({ id: 'p999' }, ctx);
const idTs2 = startProcess('sleep 30', dir);
const tsStop = await P.processStopTool.execute({ id: idTs2.id }, ctx);
const seq = [
  { tool: 'process_start', input: { command: 'echo bg-parity' }, cwd: dir },
  { tool: 'sleep', ms: 600 },
  { tool: 'process_logs', input: { id: 'p1' }, cwd: dir },
  { tool: 'process_list', input: {}, cwd: dir },
  { tool: 'process_logs', input: { id: 'p999' }, cwd: dir },
  { tool: 'process_start', input: { command: 'sleep 30' }, cwd: dir },
  { tool: 'process_stop', input: { id: 'p2' }, cwd: dir }
];
const rsSeq = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: seq.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8' });
const rs = rsSeq.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
const pidNorm = (x) => norm(x).replace(/p\d+/g, 'p<n>').replace(/pid <pid>/g, 'pid <pid>');
const pairs = [[tsLogs, rs[2]], [tsList, rs[3]], [tsMissing, rs[4]], [tsStop, rs[6]]];
for (const [t, r] of pairs) {
  if (pidNorm(t) !== pidNorm(r)) {
    bad++;
    console.error(`DIFF process\n  ts:   ${pidNorm(t).slice(0, 200)}\n  rust: ${pidNorm(r).slice(0, 200)}`);
  }
}
console.log(bad ? `${bad} more-tool cases differ` : `leaf more parity: ${cases.length + 2}/${cases.length + 2} match`);
await rm(dir, { recursive: true, force: true });
process.exit(bad ? 1 : 0);
