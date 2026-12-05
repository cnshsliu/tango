// Command-level serve parity: each case runs the same command list against the TS serve and the
// Rust serve (target/debug/tango-serve) in fresh homes and diffs the normalized frames plus the
// config.json each left behind. No goldens: TS is the reference, live.
//   node parity/serve-cmds.mjs [case names]
import { readFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { ROOT, mockModel, say, tmpHome, writeModels, serve, normalize, cleanup } from './lib.mjs';
import { CASES } from './serve-cases.mjs';

const RUST = join(ROOT, 'target/debug/tango-serve');
const only = process.argv.slice(2);

async function runOnce(c, rust) {
  const m = await mockModel(c.scripts ?? [() => say('ok')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port, c.model ?? {});
  if (c.setup) await c.setup({ home, work });
  const prev = process.env.TANGO_PARITY_SERVE;
  if (rust) process.env.TANGO_PARITY_SERVE = RUST;
  else delete process.env.TANGO_PARITY_SERVE;
  const s = serve(home, work, c.env ?? {});
  if (prev === undefined) delete process.env.TANGO_PARITY_SERVE;
  else process.env.TANGO_PARITY_SERVE = prev;
  await s.wait((f) => f.type === 'hello');
  let id = 100;
  for (const step of c.cmds) {
    const cmd = typeof step === 'function' ? step({ home, work, frames: s.frames }) : step;
    if (cmd.cmd === undefined) continue;
    const withId = { id: ++id, ...cmd };
    s.send(withId);
    await s.wait((f) => f.type === 'result' && f.id === withId.id, c.timeout ?? 15000).catch(() => {});
  }
  if (c.settle) await s.wait(() => c.settle(s.frames), c.timeout ?? 15000).catch(() => {});
  await s.close();
  m.server.close();
  const cfg = existsSync(join(home, 'config.json')) ? JSON.parse(await readFile(join(home, 'config.json'), 'utf8')) : null;
  const extra = c.inspect ? await c.inspect({ home, work }) : null;
  await cleanup(home, work);
  // case.ignore: data keys that differ by design (e.g. version's `node` runtime line)
  const drop = (f) => {
    if (c.ignore && f?.data && typeof f.data === 'object') for (const k of c.ignore) delete f.data[k];
    // c.ignoreChecks: /doctor rows that depend on the runtime (proxy, node vs native)
    if (c.ignoreChecks && Array.isArray(f?.data?.checks)) f.data.checks = f.data.checks.filter((x) => !c.ignoreChecks.includes(x.name));
    return f;
  };
  const frames = c.keepTypes ? s.frames.filter((f) => c.keepTypes.includes(f.type)) : s.frames;
  const norm = normalize([...frames, { config: cfg }, { extra }]).map(drop).map((f) => JSON.stringify(f).replaceAll(home, '<home>').replaceAll(work, '<work>'));
  // bg task ids embed a timestamp (bg-<base36 ms><3 chars>); the child serve's launch line is the runtime's
  return norm.map((l) => l.replace(/bg-m[0-9a-z]{6,}/g, '<task>').replace(/"id":"m[0-9a-z]{6,}"/g, '"id":"<task>"').replace(/"command":"[^"]*"/g, '"command":"<launch>"').replace(/\\"command\\":\\"[^\\]*\\"/g, '\\"command\\":\\"<launch>\\"'));
}

let bad = 0;
for (const c of CASES) {
  if (only.length && !only.includes(c.name)) continue;
  const [ts, rs] = [await runOnce(c, false), await runOnce(c, true)];
  const n = Math.max(ts.length, rs.length);
  const diffs = [];
  for (let i = 0; i < n; i++) if (ts[i] !== rs[i]) diffs.push({ frame: i, ts: ts[i] ?? null, rust: rs[i] ?? null });
  if (diffs.length) {
    bad++;
    console.error(`FAIL ${c.name}`);
    for (const d of diffs.slice(0, 3)) console.error(` #${d.frame}\n  ts:   ${d.ts}\n  rust: ${d.rust}`);
  } else console.log(`ok   ${c.name}`);
}
console.log(bad ? `serve-cmds parity: ${bad} case(s) differ` : 'serve-cmds parity: all cases match');
process.exit(bad ? 1 : 0);
