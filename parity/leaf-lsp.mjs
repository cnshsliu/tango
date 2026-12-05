// M4c③ parity: lsp answer formatters (positionOn / formatLocations / formatSymbols / formatHover / notReady).
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { ROOT } from './lib.mjs';
const L = await import('../src/core/tools/lsp.ts');
const dir = mkdtempSync(join(tmpdir(), 'tango-parity-lsp-'));
writeFileSync(join(dir, 'a.ts'), 'export const need = 1;\n// needle\nline3\n');
const uri = pathToFileURL(join(dir, 'a.ts')).href;
const cases = [];
const add = async (tool, input, ts) => cases.push({ tool, input, ts: await ts });
for (const [lineText, symbol, column] of [
  ['export const need = 1;', 'need', undefined],
  ['export const need = 1;', 'need', 3],
  ['  foo(bar)', undefined, undefined],
  ['x need need', 'need', undefined],
  ['none here', 'need', undefined],
  ['a$needb need', 'need', undefined],
  ['', undefined, undefined],
]) await add('position_on', { lineText, symbol, column }, L.positionOn(lineText, symbol, column));
const locs = [
  { uri, range: { start: { line: 0, character: 13 }, end: { line: 0, character: 17 } } },
  { targetUri: uri, targetSelectionRange: { start: { line: 1, character: 3 } }, targetRange: { start: { line: 1, character: 0 } } },
  { uri, range: { start: { line: 0, character: 13 } } },
  { uri: 'https://x/y', range: { start: { line: 0, character: 0 } } },
];
await add('format_locations', { result: locs }, L.formatLocations(locs, dir));
await add('format_locations', { result: locs[0] }, L.formatLocations(locs[0], dir));
const symbols = [
  { name: 'zeta', kind: 12, selectionRange: { start: { line: 5, character: 0 } }, children: [{ name: 'inner', kind: 6, selectionRange: { start: { line: 6, character: 2 } } }] },
  { name: 'alpha', kind: 13, range: { start: { line: 1, character: 0 } } },
  { name: 'mid', kind: 99, location: { uri, range: { start: { line: 2, character: 0 } } }, containerName: 'Box' },
];
await add('format_symbols', { result: symbols }, L.formatSymbols(symbols, dir));
await add('format_symbols', { result: symbols, withPath: true }, L.formatSymbols(symbols, dir, 0, true));
for (const result of [{ contents: 'type info' }, { contents: { value: 'md' } }, { contents: ['a', { value: 'b' }, ''] }, { contents: null }, null])
  await add('format_hover', { result }, L.formatHover(result));
for (const [op, out] of [['definition', 'no definition found'], ['references', 'no references found'], ['definition', `a.ts:1:1  import { x } from 'y'`], ['definition', `a.ts:1:1  export const need = 1;`], ['hover', 'something']])
  await add('not_ready', { op, out }, L.notReady(op, out));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: dir })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts ?? null), b = JSON.stringify(got[i] ?? null);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool}\n TS: ${a.slice(0, 250)}\n RS: ${b.slice(0, 250)}`); }
});
console.log(`lsp parity: ${cases.length - bad} pass, ${bad} fail`);
rmSync(dir, { recursive: true, force: true });
process.exit(bad ? 1 : 0);
