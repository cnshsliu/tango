// CLI parity: each case runs the same command lines through `node bin/tango.js` and the Rust
// `tango-tui` (tui/target/release/tango-tui, which embeds the same cli::run) in fresh homes
// against the same mock model, and diffs exit code,
// stdout and stderr (normalized). TS is the reference, live.
//   node parity/cli.mjs [case names]
import { spawn } from 'node:child_process';
import { readFile, writeFile, mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { ROOT, mockModel, say, toolThen, tmpHome, writeModels, cleanup, normalize } from './lib.mjs';

const RUST = join(ROOT, 'tui/target/release/tango-tui');
const only = process.argv.slice(2);
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const ISO = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z/g;

/** JSON lines → normalized objects; other text → ids/paths/times replaced. */
function normText(text, home, work, c) {
  let ids = 0;
  const map = () => `S${++ids}`;
  const lines = text.split('\n').map((l) => {
    if (l.startsWith('{"type":"')) {
      try {
        return JSON.stringify(normalize([JSON.parse(l)])[0]);
      } catch {}
    }
    return l;
  });
  let out = lines.join('\n');
  out = out.replaceAll(' — or log in to Grok: tango login grok', ''); // Rust-only hint (Grok login)
  // Rust-only commands (login/logout) are not in the TS reference's help
  out = out.split('\n').filter((l) => !/^\s*tango (login|logout)|no argument shows who|forget that login/.test(l)).join('\n');
  if (c.dropLines) {
    const plain = (l) => l.replace(/\x1b\[[0-9;]*m/g, '');
    out = out.split('\n').filter((l) => !c.dropLines.some((re) => re.test(plain(l)))).join('\n');
  }
  return out
    .replaceAll(home, '<home>')
    .replaceAll(work, '<work>')
    .replace(new RegExp(`${tmpdir().replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/[^\\s"']*tango-parity-[A-Za-z0-9]+`, 'g'), '<tmp>')
    .replace(UUID, map)
    .replace(/\b[0-9a-f]{12}\b/g, map)
    .replace(/\b[0-9a-f]{8}\b/g, map)
    .replace(ISO, '<t>')
    .replace(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}\b/g, '<t>');
}

function baseEnv(home, work) {
  const env = { ...process.env };
  for (const k of Object.keys(env)) if (/^TANGO_(RESUME|CONTINUE|HOME|MODE|PRESETS|GATEWAYS_JSON|LAUNCH_NOTICE)$/.test(k) || /_API_KEY$/.test(k)) delete env[k];
  return { ...env, TANGO_HOME: home, MOCK_SERVE_KEY: 'sk-test', TANGO_LANGUAGE: 'zh', HOME: home, TANGO_NO_GROK_SESSION: '1' };
}

async function runSide(c, rust) {
  const m = await mockModel(c.scripts ?? [() => say('ok')]);
  const { home, work } = await tmpHome();
  await writeModels(home, m.port, c.model ?? {});
  if (c.offline !== false) await writeFile(join(home, 'config.json'), JSON.stringify({ model: 'mock/mock', remotePresets: false, ...(c.config ?? {}) }) + '\n');
  if (c.setup) await c.setup({ home, work });
  const results = [];
  for (const step of c.steps) {
    const env = { ...baseEnv(home, work), ...(step.env ?? {}) };
    // async spawn: the mock model server lives in this process's event loop
    const r = await new Promise((resolve) => {
      const p = spawn(rust ? RUST : process.execPath, rust ? step.args : [join(ROOT, 'bin/tango.js'), ...step.args], { cwd: work, env });
      let out = '', err = '';
      p.stdout.on('data', (d) => (out += d));
      p.stderr.on('data', (d) => (err += d));
      p.stdin.end(step.stdin);
      const t = setTimeout(() => { err += '\n[timeout 60s]'; p.kill('SIGKILL'); }, 60000);
      p.on('exit', (code) => { clearTimeout(t); resolve({ status: code, stdout: out, stderr: err }); });
    });
    results.push({ code: r.status, out: normText(r.stdout, home, work, c), err: normText(r.stderr, home, work, c) });
  }
  const extra = c.inspect ? await c.inspect({ home, work }) : null;
  m.server.close();
  await cleanup(home, work);
  const extraN = extra ? Object.fromEntries(Object.entries(extra).map(([k, v]) => [k, typeof v === 'string' ? normText(v, home, work, c).replace(/tango-parity-work-[A-Za-z0-9]+/g, '<tmpwork>') : v])) : null;
  return [...results, { extra: extraN }];
}

const CASES = [
  {
    name: 'help-version-errors',
    steps: [
      { args: ['--help'] }, { args: ['--version'] }, { args: ['-V'] },
      { args: ['--format', 'xml', 'x'] }, { args: ['--max-tool-rounds', '0', 'x'] }, { args: ['--max-tool-rounds', '12.5', 'x'] },
      { args: ['--language', 'fr'] }, { args: ['--language'] }, { args: ['-y', '--readonly'] },
      { args: ['--format', 'json'] }, { args: ['-c'] }, { args: ['-r', 'zzzz'] },
      { args: ['task', 'add', 'x'] }, { args: ['task', 'add', 'x', 'soon', 'p'] }, { args: ['task', 'add', 'x', '5m', 'p', '--mode', 'bogus'] },
      { args: ['task', 'rm'] }, { args: ['task', 'rm', 'nope'] }, { args: ['task', 'bogus'] }
    ]
  },
  {
    name: 'models-sessions-doctor',
    // doctor rows that depend on the runtime (node vs native) and on this machine's tools
    dropLines: [/\b(node|runtime|proxy)\s+\S/, /\blsp (typescript|python|rust|go|c)\s/],
    steps: [
      { args: ['--models'] }, { args: ['--sessions'] },
      { args: ['hello one'] },
      { args: ['--sessions'] },
      { args: ['doctor'] },
      { args: ['-m', 'nope/model', 'x'] },
      { args: ['--models', '--cwd', '/nonexistent-dir-xyz'] }
    ]
  },
  {
    name: 'oneshot-json-task',
    scripts: [() => say('plain answer'), () => toolThen('read', { path: 'a.txt' }, 'after read'), () => say('task ran'), () => say('…')],
    setup: async ({ work }) => { await writeFile(join(work, 'a.txt'), 'content here\n'); },
    steps: [
      { args: ['first prompt'] },
      { args: ['repl'] }, // gone: an ordinary one-shot prompt now
      { args: ['--format', 'json', 'read the file'] },
      { args: ['--readonly', 'try something'] },
      { args: ['task', 'list'] },
      { args: ['task', 'add', 'poller', '5m', 'check things'] },
      { args: ['task', 'add', 'auto one', '1h', 'do it', '--mode', 'auto'] },
      { args: ['task', 'list'] },
      { args: ['task', 'run'] },
      { args: ['task', 'rm', 'poller'] },
      { args: ['task', 'rm', 'poller'] },
      { args: ['--sessions'] }
    ],
    inspect: async ({ home }) => {
      const r = (p) => readFile(p, 'utf8').catch(() => null);
      return { tasks: await r(join(home, 'tasks.json')), runs: await r(join(home, 'task-runs.json')) };
    }
  }
];

let failed = 0;
for (const c of CASES) {
  if (only.length && !only.includes(c.name)) continue;
  const [ts, rs] = [await runSide(c, false), await runSide(c, true)];
  const problems = [];
  const n = Math.max(ts.length, rs.length);
  for (let i = 0; i < n; i++) {
    const a = ts[i] ?? null, b = rs[i] ?? null;
    if (JSON.stringify(a) !== JSON.stringify(b)) problems.push({ step: i, ts: a, rust: b });
  }
  if (problems.length) {
    failed++;
    console.log(`FAIL ${c.name}`);
    for (const p of problems.slice(0, 4)) {
      console.log(` step ${p.step}`);
      if (p.ts?.code !== p.rust?.code) console.log(`  exit: ts=${p.ts?.code} rust=${p.rust?.code}`);
      for (const k of ['out', 'err']) {
        const x = (p.ts?.[k] ?? JSON.stringify(p.ts?.[k === 'out' ? 'extra' : 'extra'])) ?? '';
        const y = (p.rust?.[k] ?? '') ?? '';
        if (x !== y) {
          const xl = String(x).split('\n'), yl = String(y).split('\n');
          for (let j = 0; j < Math.max(xl.length, yl.length); j++) if (xl[j] !== yl[j]) { console.log(`  ${k} #${j}\n   ts:   ${xl[j]}\n   rust: ${yl[j]}`); break; }
        }
      }
      if (JSON.stringify(p.ts?.extra) !== JSON.stringify(p.rust?.extra)) console.log(`  files:\n   ts:   ${JSON.stringify(p.ts?.extra)}\n   rust: ${JSON.stringify(p.rust?.extra)}`);
    }
  } else console.log(`ok   ${c.name}`);
}
console.log(failed ? `cli parity: ${failed} case(s) differ` : 'cli parity: all cases match');
process.exit(failed ? 1 : 0);
