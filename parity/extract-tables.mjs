// M0: extract the shared single-source-of-truth tables the Rust port will read.
// strings: every zh/en pair literal in src (t / tr! / uiText); efforts + presets from the TS modules.
import { readdir, readFile, writeFile, mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';

const files = [];
const walk = async (d) => {
  for (const e of await readdir(d, { withFileTypes: true })) {
    const p = join(d, e.name);
    if (e.isDirectory()) await walk(p);
    else if (p.endsWith('.ts')) files.push(p);
  }
};
await walk(join(ROOT, 'src'));

const pairs = new Map();
// TS-side bilingual strings live in uiText(zh, en); the Rust TUI owns its own t()/tr! literals.
const re = /uiText\(\s*(`[^`]*`|"[^"]*")\s*,\s*(`[^`]*`|"[^"]*")/g;
const unq = (q) => q.slice(1, -1).replace(/\\n/g, '\n');
for (const f of files) {
  const src = await readFile(f, 'utf8');
  re.lastIndex = 0;
  let m;
  while ((m = re.exec(src))) {
    const zh = unq(m[1]);
    const en = unq(m[2]);
    if (zh && en && !pairs.has(zh)) pairs.set(zh, en);
  }
}
const strings = Object.fromEntries([...pairs.entries()].sort((a, b) => a[0].localeCompare(b[0])));
const { EFFORT_NOTES, DEFAULT_EFFORTS } = await import('../src/core/models/reasoning.ts');
const { presets } = await import('../src/core/models/registry.ts');
await mkdir(join(ROOT, 'shared'), { recursive: true });
await writeFile(join(ROOT, 'shared/strings.json'), JSON.stringify(strings, null, 1) + '\n');
await writeFile(join(ROOT, 'shared/efforts.json'), JSON.stringify({ notes: EFFORT_NOTES, default: DEFAULT_EFFORTS }, null, 1) + '\n');
await writeFile(join(ROOT, 'shared/builtin-models.json'), JSON.stringify(presets, null, 1) + '\n');
console.log(`extracted ${Object.keys(strings).length} string pairs, ${presets.length} presets`);
