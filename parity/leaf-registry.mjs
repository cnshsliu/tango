// M5 parity: models/registry platform/free/grouping/api-kind over the real preset catalog.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const R = await import('../src/core/models/registry.ts');
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
const models = [...R.presets, { provider: 'x', cost: { input: 0, output: 0 } }, { provider: 'y', platform: 'P' }, {}];
for (const m of models) {
  add('platform_of', m, R.platformOf(m) ?? null);
  add('is_free_model', m, R.isFreeModel(m));
  add('display_platform', m, R.displayPlatform(m) ?? null);
}
add('group_models', { models }, R.groupModels(models));
for (const api of ['anthropic-messages', 'openai-completions', 'bogus']) {
  let ts;
  try { ts = { adapter: R.adapterFor({ api }).stream ? 'ok' : 'ok' }; } catch (e) { ts = { error: e.message }; }
  add('adapter_for', { api }, ts);
}
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  let a = JSON.stringify(c.ts ?? null), b = JSON.stringify(got[i] ?? null);
  if (c.tool === 'adapter_for' && c.ts.adapter) b = JSON.stringify(got[i].adapter ? { adapter: 'ok' } : got[i]);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} ${JSON.stringify(c.input).slice(0, 60)}\n TS: ${a.slice(0, 200)}\n RS: ${b.slice(0, 200)}`); }
});
console.log(`registry parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
