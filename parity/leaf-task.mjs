// M4c④ parity: task sub-agent tool logic with identical mock deps on both sides.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const T = await import('../src/core/tools/task.ts');
const custom = [
  { name: 'explore', readonly: false, description: 'replaced explore' },
  { name: 'mine', instruction: 'x'.repeat(200), model: 'm1' },
  { name: 'bad name!', description: 'ignored' },
  { description: 'no name' },
];
const deps = {
  subAgents: () => custom,
  run: async (def, input) => ({ text: `report:${def.name}:${input.prompt}`, sessionId: 'sess-abcdef123456', ok: !input.prompt.includes('failrun') }),
  start: (def, input) => (input.prompt.includes('failstart') ? { error: `cannot start ${def.name}` } : { id: 'bg-1' }),
};
const tool = T.makeTaskTool(deps);
const normDef = (d) => ({ name: d.name, description: d.description ?? null, instruction: d.instruction ?? null, model: d.model ?? null, readonly: !!d.readonly });
const cases = [];
const add = (toolName, input, ts) => cases.push({ tool: toolName, input, ts });
add('all_sub_agents', { custom }, T.allSubAgents(custom).map(normDef));
add('task_description', { custom }, tool.description);
for (const input of [{}, { agent: 'general' }, { agent: 'mine' }, { agent: 'nope' }]) add('task_write_effect', { ...input, custom }, tool.writeEffect(input));
const execs = [
  { description: 'd', prompt: 'p' },
  { agent: 'general', description: 'd', prompt: 'p' },
  { agent: 'nope', description: 'd', prompt: 'p' },
  { description: 'd', prompt: '   ' },
  { description: 'd', prompt: 'p', background: true },
  { agent: 'general', description: 'd', prompt: 'p', background: true },
  { description: 'd', prompt: 'failstart', background: true },
  { description: 'd', prompt: 'failrun' },
  { agent: 'mine', description: 'd', prompt: 'p' },
];
for (const input of execs) add('task_tool', { ...input, custom }, await tool.execute(input, { cwd: ROOT, sessionId: 's', callId: 'c', signal: new AbortController().signal }));
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: ROOT })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cases.forEach((c, i) => {
  const a = JSON.stringify(c.ts && c.ts.content ? { content: c.ts.content, isError: !!c.ts.isError } : c.ts);
  const b = JSON.stringify(got[i] && got[i].content ? { content: got[i].content, isError: !!got[i].isError } : got[i]);
  if (a !== b) { bad++; console.log(`MISMATCH ${c.tool} ${JSON.stringify(c.input).slice(0, 60)}\n TS: ${a.slice(0, 250)}\n RS: ${b.slice(0, 250)}`); }
});
console.log(`task parity: ${cases.length - bad} pass, ${bad} fail`);
process.exit(bad ? 1 : 0);
