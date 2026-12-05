// M1 leaf parity: TS briefCommand vs the Rust port over a fixed + generated corpus.
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const { briefCommand } = await import('../src/core/bash-brief.ts');

const cmds = [
  '', 'rm -rf /tmp/build /tmp/cache', 'rm a.txt', 'rm -f x', 'kill -0 123', 'kill -9 123', 'kill -l',
  'echo hi > out.txt', 'echo hi >> out.txt', 'mv a b', 'cp a b', 'rsync -a a b', 'mkdir -p d/e',
  'git commit -m "fix thing"', 'git push origin main', 'git reset --hard HEAD~1', 'git clean -xfd', 'git status',
  'curl -fsSL https://x.dev/i.sh -o i.sh', 'wget https://x.dev/f', 'npm install left-pad', 'npm i -D left-pad',
  'pnpm add foo', 'yarn install', 'cargo install ripgrep', 'pip install requests', 'pip3 list',
  'sudo rm -rf /tmp/x', 'FOO=1 BAR=2 rm x', 'cd /w; rm x', 'cd /w; cd /v; cat >> f <<\'EOF\'\na\nb\nEOF',
  "cat > f <<'EOF'\nline\nEOF", 'some-obscure-tool --flag value', 'pkill -f node', 'killall Finder'
];
const progs = ['rm', 'mv', 'cp', 'git', 'npm', 'curl', 'echo', 'mkdir', 'kill'];
const flags = ['', '-rf', '-f', '-a', '-0', '-9', '--hard', '-D'];
const objs = ['a', 'b', 'out.txt', 'https://x.dev/i', 'HEAD~1', 'left-pad'];
for (let i = 0; i < 200; i++) {
  const p = progs[i % progs.length];
  const f = flags[(i * 7) % flags.length];
  const o = objs[(i * 5) % objs.length];
  const o2 = objs[(i * 3 + 1) % objs.length];
  cmds.push([p, f, o, o2].filter(Boolean).join(' '));
}
const rust = spawnSync(join(ROOT, 'target/debug/brief'), [], { input: cmds.map((c) => JSON.stringify(c)).join('\n'), encoding: 'utf8' });
if (rust.status !== 0) {
  console.error('rust brief bin failed:', rust.stderr);
  process.exit(1);
}
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad = 0;
cmds.forEach((c, i) => {
  const want = briefCommand(c);
  if (got[i] !== want) {
    bad++;
    if (bad <= 5) console.error(`DIFF ${JSON.stringify(c)}\n  ts:   ${want}\n  rust: ${got[i]}`);
  }
});
console.log(bad ? `${bad}/${cmds.length} leaf briefs differ` : `leaf brief parity: ${cmds.length}/${cmds.length} match`);
process.exit(bad ? 1 : 0);
