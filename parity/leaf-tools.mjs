// M4a parity: TS file/search/shell tools vs the Rust port over a temp tree and commands.
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile, mkdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const FS = await import('../src/core/tools/fs.ts');
const SE = await import('../src/core/tools/search.ts');
const BA = await import('../src/core/tools/bash.ts');
const tools = { read: FS.readTool, write: FS.writeTool, edit: FS.editTool, grep: SE.grepTool, find: SE.findTool, ls: SE.lsTool, bash: BA.bashTool };

const dir = await mkdtemp(join(tmpdir(), 'tango-leaf-tools-'));
await mkdir(join(dir, 'src'), { recursive: true });
await writeFile(join(dir, 'src/a.ts'), 'export const need = 1;\n// needle\nline3\n');
await writeFile(join(dir, 'src/b.ts'), 'export const other = 2;\n');
await writeFile(join(dir, 'dup.txt'), 'dup\ndup\n');
const cases = [
  ['read', { path: 'src/a.ts' }],
  ['read', { path: 'src/a.ts', offset: 2, limit: 1 }],
  ['read', { path: 'missing.txt' }],
  ['write', { path: 'new/deep/f.txt', content: 'hello' }],
  ['edit', { path: 'src/a.ts', old: 'need = 1', new: 'need = 2' }],
  ['edit', { path: 'dup.txt', old: 'dup', new: 'x' }],
  ['edit', { path: 'dup.txt', old: 'nope', new: 'x' }],
  ['grep', { pattern: 'needle' }],
  ['grep', { pattern: 'NEEDLE', ignoreCase: true }],
  ['grep', { pattern: 'zzz-no-match' }],
  ['grep', { pattern: 'export', glob: '*.ts' }],
  ['find', { pattern: '**/*.ts' }],
  ['find', { pattern: '*.md' }],
  ['ls', {}],
  ['ls', { path: 'src' }],
  ['ls', { path: 'nope' }],
  ['bash', { command: 'echo hi' }],
  ['bash', { command: 'exit 3' }],
  ['bash', { command: 'echo out; echo err >&2' }],
  ['bash', { command: 'sleep 5', timeout: 0.5 }]
];
// run TS first (writes/edits mutate the tree), snapshot tree, then Rust on a fresh copy
const reqs = cases.map(([tool, input]) => ({ tool, input, cwd: dir }));
const tsResults = [];
for (const [tool, input] of cases) {
  const ctx = { cwd: dir, sessionId: 's', callId: 'c', signal: new AbortController().signal };
  tsResults.push(await tools[tool].execute(input, ctx));
}
// rebuild an identical tree for Rust
const dir2 = await mkdtemp(join(tmpdir(), 'tango-leaf-tools-rs-'));
await mkdir(join(dir2, 'src'), { recursive: true });
await writeFile(join(dir2, 'src/a.ts'), 'export const need = 1;\n// needle\nline3\n');
await writeFile(join(dir2, 'src/b.ts'), 'export const other = 2;\n');
await writeFile(join(dir2, 'dup.txt'), 'dup\ndup\n');
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map(([tool, input]) => JSON.stringify({ tool, input, cwd: dir2 })).join('\n'), encoding: 'utf8' });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
const norm = (x, cwd) => JSON.stringify(x, (k, v) => (typeof v === 'string' ? v.split(cwd).join('<cwd>') : v));
tsResults.forEach((e, i) => {
  const a = norm(e, dir);
  const b = norm(got[i], dir2);
  if (a !== b) {
    bad++;
    if (bad <= 6) console.error(`DIFF ${cases[i][0]} ${JSON.stringify(cases[i][1])}\n  ts:   ${a.slice(0, 240)}\n  rust: ${b.slice(0, 240)}`);
  }
});
console.log(bad ? `${bad}/${cases.length} tool cases differ` : `leaf tools parity: ${cases.length}/${cases.length} match`);
await rm(dir, { recursive: true, force: true });
await rm(dir2, { recursive: true, force: true });
process.exit(bad ? 1 : 0);
