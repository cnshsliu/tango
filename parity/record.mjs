// Record golden frames from the reference implementation (TS serve) for every scenario.
//   node parity/record.mjs [name...]
import { readdir, writeFile, mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';

const dir = join(ROOT, 'parity/fixtures');
const names = process.argv.slice(2);
const all = (await readdir(join(ROOT, 'parity/scenarios'))).filter((f) => f.endsWith('.mjs')).map((f) => f.replace(/\.mjs$/, ''));
for (const name of names.length ? names : all) {
  const mod = await import(join(ROOT, 'parity/scenarios', name + '.mjs'));
  const runs = await mod.default();
  await mkdir(join(dir, name), { recursive: true });
  await writeFile(join(dir, name, 'golden.json'), JSON.stringify(runs, null, 1) + '\n');
  console.log(`recorded ${name}: ${runs.length} run(s), ${runs.reduce((a, r) => a + r.length, 0)} frames`);
}
