// M2 interop parity: config save/load and model picking agree between TS and Rust.
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const cfgMod = await import('../src/core/config.ts');

const home = await mkdtemp(join(tmpdir(), 'tango-interop-cfg-'));
const prev = process.env.TANGO_HOME;
process.env.TANGO_HOME = home;
const bin = join(ROOT, 'target/debug/config');
const rust = (reqs) => {
  const r = spawnSync(bin, [], { input: reqs.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8', env: { ...process.env } });
  if (r.status !== 0) throw new Error(r.stderr);
  return r.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
};
let bad = 0;
const eq = (a, b, label) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    bad++;
    console.error(`DIFF ${label}\n  ts:   ${JSON.stringify(a).slice(0, 300)}\n  rust: ${JSON.stringify(b).slice(0, 300)}`);
  }
};
try {
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'x/one', provider: 'x', model: 'one', api: 'openai-completions', baseUrl: 'http://127.0.0.1:1/v1', apiKey: 'sk-literal' },
    { id: 'x/one-air', provider: 'x', model: 'one-air', api: 'openai-completions', baseUrl: 'http://127.0.0.1:1/v1', apiKey: 'sk-literal' },
    { id: 'y/two', provider: 'y', model: 'two', api: 'openai-completions', baseUrl: 'http://127.0.0.1:1/v1', apiKey: 'NOPE_KEY' }
  ]));
  // TS saves, Rust loads
  await cfgMod.saveConfig({ model: 'x/one', theme: 'dark' });
  const [r1] = rust([{ op: 'load' }]);
  eq(r1, await cfgMod.loadConfig(), 'rust loads TS config');
  // Rust saves, TS loads
  rust([{ op: 'save', cfg: { theme: 'light', extra: 1 } }]);
  eq(await cfgMod.loadConfig(), rust([{ op: 'load' }])[0], 'TS loads Rust config');
  // picking agreement
  for (const wanted of ['x/one', 'one', 'x/one-air', 'oneair', 'zzz', undefined]) {
    let ts;
    try {
      ts = { id: cfgMod.pickModel(await cfgMod.loadModels(), await cfgMod.loadConfig(), wanted).id };
    } catch (e) {
      ts = { error: String(e.message).split(':')[0] };
    }
    const [r] = rust([{ op: 'pick', wanted: wanted ?? null }]);
    const rr = r.error ? { error: r.error.split(':')[0] } : { id: r.id };
    eq(ts, rr, `pick ${wanted ?? '(default)'}`);
  }
  console.log(bad ? `interop config: ${bad} differ` : 'interop config parity: TS<->Rust agree');
  process.exitCode = bad ? 1 : 0;
} finally {
  if (prev === undefined) delete process.env.TANGO_HOME;
  else process.env.TANGO_HOME = prev;
  await rm(home, { recursive: true, force: true });
}
