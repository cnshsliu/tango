// M2b parity: TS runHooks vs the Rust runner over scripted hook commands.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const { runHooks } = await import('../src/core/hooks.ts');

const N = (body) => `node -e "${body.replace(/"/g, '\\"')}"`;
const cases = [
  { cfg: { Stop: [{ command: N('process.exit(0)') }] }, event: 'Stop', payload: {} },
  { cfg: { Stop: [{ command: N("process.stdout.write(JSON.stringify({additionalContext:' ctx one '}))") }] }, event: 'Stop', payload: {} },
  { cfg: { PreToolUse: [{ command: N("process.stderr.write('no rm'); process.exit(2)") }] }, event: 'PreToolUse', payload: { tool_name: 'bash' }, tool: 'bash' },
  { cfg: { PreToolUse: [{ command: N("process.stdout.write(JSON.stringify({decision:'block',reason:'json no'}))") }] }, event: 'PreToolUse', payload: {}, tool: 'bash' },
  { cfg: { Stop: [{ command: N("process.stdout.write(JSON.stringify({continue:false,stopReason:'enough'}))") }] }, event: 'Stop', payload: {} },
  { cfg: { Stop: [{ command: N('setTimeout(()=>{},5000)'), timeout: 0.5 }] }, event: 'Stop', payload: {} },
  { cfg: { PreToolUse: [{ matcher: 'edit', command: N('process.exit(2)') }] }, event: 'PreToolUse', payload: {}, tool: 'bash' },
  { cfg: { PreToolUse: [
    { command: N("process.stdout.write(JSON.stringify({additionalContext:'first'}))") },
    { command: N("process.stderr.write('second blocks'); process.exit(2)") },
    { command: N("process.stdout.write(JSON.stringify({additionalContext:'never'}))") }
  ] }, event: 'PreToolUse', payload: {}, tool: 'bash' },
  { cfg: { Stop: [{ command: N('process.exit(3)') }, { command: N("process.stdout.write(JSON.stringify({additionalContext:'after warn'}))") }] }, event: 'Stop', payload: {} },
  { cfg: { Stop: [{ command: N("process.stdout.write('not json')") }] }, event: 'Stop', payload: {} },
  { cfg: { Stop: [{ command: N("process.stdout.write(JSON.stringify({continue:false}))") }] }, event: 'Stop', payload: {} },
  { cfg: { Stop: [{ command: N("process.exit(2)") }] }, event: 'Stop', payload: {} }
];
const reqs = cases.map((c) => ({ op: 'run', cfg: c.cfg, event: c.event, payload: c.payload, cwd: process.cwd(), tool: c.tool ?? null }));
const rust = spawnSync(join(ROOT, 'target/debug/hooks'), [], { input: reqs.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8' });
if (rust.status !== 0) {
  console.error(rust.stderr);
  process.exit(1);
}
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
for (let i = 0; i < cases.length; i++) {
  const c = cases[i];
  const ts = await runHooks(c.cfg, c.event, c.payload, { cwd: process.cwd(), tool: c.tool });
  const want = {};
  if (ts.block !== undefined) want.block = ts.block;
  if (ts.context?.length) want.context = ts.context;
  if (ts.stop !== undefined) want.stop = ts.stop;
  if (JSON.stringify(want) !== JSON.stringify(got[i])) {
    bad++;
    console.error(`DIFF case ${i}\n  ts:   ${JSON.stringify(want)}\n  rust: ${JSON.stringify(got[i])}`);
  }
}
console.log(bad ? `${bad}/${cases.length} hook cases differ` : `leaf hooks parity: ${cases.length}/${cases.length} match`);
process.exit(bad ? 1 : 0);
