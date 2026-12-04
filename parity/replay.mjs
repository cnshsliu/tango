// Replay every scenario against a serve implementation and diff against the golden frames.
//   node parity/replay.mjs            # TS (reference) — must be green
//   TANGO_PARITY_SERVE="target/release/tango-serve" node parity/replay.mjs   # later: Rust
import { readdir, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { ROOT, diffFrames } from './lib.mjs';

const only = process.argv.slice(2);
const dir = join(ROOT, 'parity/fixtures');
const names = (await readdir(dir)).filter((n) => !n.startsWith('.'));
let bad = 0;
for (const name of names) {
  if (only.length && !only.includes(name)) continue;
  const golden = JSON.parse(await readFile(join(dir, name, 'golden.json'), 'utf8'));
  const mod = await import(join(ROOT, 'parity/scenarios', name + '.mjs'));
  const runs = await mod.default();
  let problems = [];
  if (runs.length !== golden.length) problems.push({ runCount: [golden.length, runs.length] });
  else runs.forEach((r, i) => problems.push(...diffFrames(golden[i], r).map((p) => ({ run: i, ...p }))));
  if (problems.length) {
    bad++;
    console.error(`FAIL ${name}`);
    console.error(JSON.stringify(problems.slice(0, 4), null, 1));
  } else {
    console.log(`ok   ${name}`);
  }
}
console.log(bad ? `${bad} fixture(s) differ` : 'parity: all fixtures match');
process.exit(bad ? 1 : 0);
