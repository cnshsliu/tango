// M4c②: office read parity — TS office_write builds docx/xlsx, both readers must agree.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const OF = await import('../src/core/tools/office/index.ts');
const root = mkdtempSync(join(tmpdir(), 'tango-parity-office-'));
const ctx = { cwd: root, sessionId: 's', callId: 'c', signal: new AbortController().signal };
const cases = [];
const check = (label, input) => cases.push([label, input]);
await OF.officeWriteTool.execute({ path: 'a.docx', content: '# Title\n\nHello **world** paragraph.\n\n- one\n- two\n\n| a | b |\n| 1 | 2 |\n' }, ctx);
check('docx basic', { path: 'a.docx' });
await OF.officeWriteTool.execute({ path: 'b.xlsx', content: 'name\tqty\napple\t3\nbanana\t4\n' }, ctx);
check('xlsx basic', { path: 'b.xlsx' });
check('xlsx sheet', { path: 'b.xlsx', sheet: '1' });
check('xlsx rows', { path: 'b.xlsx', rows: '1-2' });
await OF.officeWriteTool.execute({ path: 'c.xlsx', content: [{ name: 'S1', rows: 'x\ty\n1\t2\n' }, { name: 'S2', rows: 'p\tq\n3\t4\n' }] }, ctx);
check('xlsx multi', { path: 'c.xlsx' });
check('xlsx by name', { path: 'c.xlsx', sheet: 'S2' });
check('missing sheet', { path: 'c.xlsx', sheet: 'nope' });
check('missing file', { path: 'nope.docx' });
const ts = [];
for (const [, input] of cases) ts.push(await OF.officeReadTool.execute(input, ctx));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map(([, input]) => JSON.stringify({ tool: 'office_read', input, cwd: root })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
ts.forEach((e, i) => {
  const a = JSON.stringify({ content: e.content, isError: !!e.isError });
  const b = JSON.stringify({ content: got[i].content, isError: !!got[i].isError });
  if (a !== b) { bad++; console.log(`MISMATCH ${cases[i][0]}\n TS: ${a.slice(0, 300)}\n RS: ${b.slice(0, 300)}`); }
});
let pass = cases.length - bad, fail = bad;

// write parity: Rust writes, TS reads back; compare against TS-written + TS-read.
const root2 = mkdtempSync(join(tmpdir(), 'tango-parity-office-rs-'));
const wcases = [
  ['docx rich', 'w1.docx', '# H1\n\npara **b** and `c` and *i*\n\n- a\n  - b\n\n| x | y |\n| --- | --- |\n| 1 | 2 |\n\n```\ncode line\n```\n'],
  ['docx empty', 'w2.docx', ''],
  ['xlsx tsv', 'w3.xlsx', 'a\tb\n1\t2\n3.5\tx\n'],
  ['xlsx multi', 'w4.xlsx', [{ name: 'S1', rows: 'p\tq\n1\t2\n' }, { name: 'S1', rows: 'r\ts\n3\t4\n' }]],
  ['xlsx prose reject', 'w5.xlsx', 'one\ntwo\nthree\nfour\nfive\nsix\n'],
  ['bad ext', 'w6.txt', 'hello'],
];
const wreq = wcases.map(([label, path, content]) => JSON.stringify({ tool: 'office_write', input: { path, content }, cwd: root2 })).join('\n');
const wr = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: wreq, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
const wgot = wr.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let wbad = 0;
for (let i = 0; i < wcases.length; i++) {
  const [label, path, content] = wcases[i];
  const tsW = await OF.officeWriteTool.execute({ path, content }, ctx);
  const tsR = await OF.officeReadTool.execute({ path }, ctx);
  const rsR = await OF.officeReadTool.execute({ path: join(root2, path) }, { ...ctx, cwd: root2 });
  const norm = (x, dir) => JSON.stringify({ content: x.content, isError: !!x.isError }, (k, v) => (typeof v === 'string' ? v.split(dir).join('<cwd>') : v));
  const writeOk = !!wgot[i].isError === !!tsW.isError;
  const readSame = norm(tsR, root) === norm(rsR, root2);
  if (writeOk && readSame) pass++;
  else { wbad++; console.log(`WRITE MISMATCH ${label} writeOk=${writeOk} readSame=${readSame}\n TSread: ${norm(tsR, root).slice(0, 200)}\n RSread: ${norm(rsR, root2).slice(0, 200)}`); }
}
rmSync(root2, { recursive: true, force: true });
rmSync(root, { recursive: true, force: true });
console.log(`office parity: ${pass} pass, ${fail + wbad} fail`);
process.exit(fail + wbad ? 1 : 0);

