import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Agent } from './core/agent.js';
import {
  hasKey,
  interfaceLanguage,
  keyProblem,
  loadConfig,
  loadModels,
  parseLanguage,
  pickModelWithCatalogs,
  saveConfig,
  sessionsDir,
  tangoDir
} from './core/config.js';
import type { Config } from './core/config.js';
import { rescueLaunchDir } from './core/launch-dir.js';
import { listDrafts, promoteDraft, saveDraft } from './core/skills.js';
import { keyEnvName, retryText } from './core/models/util.js';
import { groupModels } from './core/models/registry.js';
import { effortsFor } from './core/models/reasoning.js';
import { SessionStore, shortId, type SessionSummary } from './core/session.js';
import { resolveConfig, updateLocalConfig, type Resolved } from './core/project-config.js';
import { runDoctor } from './core/doctor.js';
import { checkGatewayModels, isGatewayAbsent } from './core/remote-presets.js';
import { refreshCatalogs } from './core/gateways.js';
import { tangoBinValue } from './core/shell.js';
import { suggestRules, type AskFn, type PermissionMode } from './core/permissions.js';
import { addTask, daemonLoop, feishuWebhook, isQuiet, lastRunAt, loadTasks, parseInterval, removeTask, runDueOnce, sendFeishu, summarizeOutput } from './core/scheduler.js';
import type { Message, ModelSpec, ToolCallBlock } from './core/types.js';
import type { RunResult, Task } from './core/scheduler.js';
import { makeAgent, openAgent, VERSION, type PermState } from './host.js';
import { runJson } from './headless.js';
import { serveStdio } from './serve.js';
import { applyEnvProxy, watchLauncher } from './core/env-proxy.js';

// http(s)_proxy: Node's fetch ignores it unless told to, and how depends on the Node version
// (env-proxy.ts). On Node 22.21–24 the switch is read once at startup, so this start may relaunch.

const HELP = `tango ${VERSION} — a light agent harness

usage:
  tango                  fullscreen TUI (new session)
  tango -c               TUI, continue the most recent session
  tango -r <id>          TUI, resume a session by id or prefix
  tango -r               TUI, pick the session from a list first, then resume it
  tango -m <model>       pick a model (see --models)
  tango [prompt...]      run one prompt and exit (scripts, pipes)
  tango --models         list models and which have keys
  tango --sessions       list sessions, newest first
  tango task             list scheduled tasks
  tango task add <name> <interval:30m|2h> <prompt...> [--mode auto]
  tango task rm <name>   remove a task
  tango task run [--loop]  run due tasks once, or keep running as a daemon
  tango serve            JSONL protocol on stdin/stdout for external UIs (TUI, web)
  tango doctor           the /doctor checks in the shell (git, keys, proxy, servers); no session
options:
  --cwd <dir>            work in <dir> (default: current directory)
  --language <lang>      TUI text in zh or en, for this run; auto (default) reads LC_ALL,
                         LC_MESSAGES, LANG — a zh locale is Chinese, anything else English
  -y / --yes             run risky commands without asking
  --format json          one-shot runs print JSON lines (start, step_start, text, tool_use,
                         step_finish, error, done) instead of text
  --max-tool-rounds [n]  cap model→tool rounds for this run (1-500; default maxTurns, 64)
  --readonly             block all writes and shell commands
  -h / --help, -V / --version

permissions (default "ask"): reads and edits inside the working directory run freely;
deletes, git push/reset, sudo, writes outside cwd and similar ask first. One-shot runs
cannot ask, so those calls are refused unless --yes is given.`;

const dim = (s: string) => `\x1b[2m${s}\x1b[0m`;
const red = (s: string) => `\x1b[31m${s}\x1b[0m`;
const cyan = (s: string) => `\x1b[36m${s}\x1b[0m`;
const yellow = (s: string) => `\x1b[33m${s}\x1b[0m`;

interface Args {
  help: boolean;
  version: boolean;
  listModels: boolean;
  listSessions: boolean;
  continue: boolean;
  resume?: string;
  /** -r with no id: the TUI opens the session picker first */
  pick?: boolean;
  model?: string;
  cwd?: string;
  /** --language: the TUI's language for this run (zh | en | auto); nothing to a one-shot prompt */
  language?: string;
  input?: string;
  yes: boolean;
  readonly: boolean;
  /** one-shot output: human text (default) or JSON lines */
  format?: 'text' | 'json';
  /** --max-tool-rounds: overrides config maxTurns for this run */
  maxToolRounds?: number;
  task?: string[];
  serve?: boolean;
  tui?: boolean;
  /** `tango doctor`: the /doctor checks in the shell, no session opened */
  doctor?: boolean;
}

function parseArgs(argv: string[]): Args {
  const a: Args = {
    help: false,
    version: false,
    listModels: false,
    listSessions: false,
    continue: false,
    yes: false,
    readonly: false
  };
  const rest: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    switch (argv[i]) {
      case '-y':
      case '--yes':
        a.yes = true;
        break;
      case '--readonly':
        a.readonly = true;
        break;
      case '--format': {
        const f = argv[++i];
        if (f !== 'json' && f !== 'text') throw new Error(`--format: expected json or text, got ${f ?? '(nothing)'}`);
        a.format = f;
        break;
      }
      case '--max-tool-rounds': {
        const raw = argv[++i];
        const n = Number(raw);
        if (!Number.isInteger(n) || n < 1 || n > 500) throw new Error(`--max-tool-rounds: expected an integer 1-500, got ${raw ?? '(nothing)'}`);
        a.maxToolRounds = n;
        break;
      }
      case '-h':
      case '--help':
        a.help = true;
        break;
      case '-V':
      case '--version':
        a.version = true;
        break;
      case '--models':
        a.listModels = true;
        break;
      case '--sessions':
        a.listSessions = true;
        break;
      case '-c':
      case '--continue':
        a.continue = true;
        break;
      case '-r':
      case '--resume': {
        // a bare -r picks from the session list first
        const value = argv[i + 1];
        if (value !== undefined && !value.startsWith('-')) {
          a.resume = value;
          i++;
        } else {
          a.pick = true;
        }
        break;
      }
      case '-m':
      case '--model':
        a.model = argv[++i];
        break;
      case '--cwd':
        a.cwd = argv[++i];
        break;
      case '--language': {
        const value = argv[++i];
        if (!parseLanguage(value ?? '')) {
          throw new Error(`--language: expected zh, en or auto, got ${value ?? '(nothing)'}`);
        }
        a.language = value;
        break;
      }
      default:
        rest.push(argv[i]);
    }
  }
  if (rest[0] === 'task') {
    a.task = rest.slice(1);
    return a;
  }
  if (rest[0] === 'serve') {
    a.serve = true;
    return a;
  }
  if (rest[0] === 'tui') {
    a.tui = true;
    return a;
  }
  if (rest[0] === 'doctor') {
    a.doctor = true;
    return a;
  }
  if (rest.length) a.input = rest.join(' ');
  return a;
}

/** Process-wide permission state; one-shot runs leave `ask` unset (nothing can answer). */
const perm: PermState = { mode: 'ask' };

function toolSummary(call: ToolCallBlock): string {
  const input = (call.input ?? {}) as Record<string, unknown>;
  const key = ['command', 'path', 'url', 'query', 'pattern'].find((k) => typeof input[k] === 'string');
  const detail = String(key ? input[key] : JSON.stringify(input));
  return (detail.length > 90 ? detail.slice(0, 90) + '…' : detail).replace(/\n/g, ' ');
}

function textOf(m: Message): string {
  return m.content
    .filter((b) => b.type === 'text')
    .map((b) => (b as { text: string }).text)
    .join('\n');
}

function printModels(models: ModelSpec[], current?: string): void {
  const labels: Record<string, string> = {
    free: 'free (zero-cost models, any source)',
    tknet: 'tknet (own gateway)',
    opencode: 'opencode (opencode.ai Console tokenhub)'
  };
  for (const [platform, list] of groupModels(models)) {
    console.log(cyan(labels[platform] ?? platform));
    for (const m of list) {
      const mark = hasKey(m) ? '✓' : '·';
      const source = keyEnvName(m) ?? (m.apiKey ? 'literal key' : 'no key');
      const tag = m.region ? `${m.region} · ` : '';
      const note = hasKey(m) ? `  ${tag}${source}` : `  ${tag}(${keyProblem(m)})`;
      const absent = isGatewayAbsent(m) ? '网关上已没有 · ' : '';
      // the reasoning levels /effort takes on this model (they differ per model)
      const efforts = effortsFor(m);
      const levels = efforts.length ? ` · effort ${efforts.join('/')}` : '';
      console.log(`  ${mark} ${m.id}${m.id === current ? cyan('  (current)') : ''}${dim(note + levels)}${absent ? yellow(`  ${absent}`) : ''}`);
    }
  }
  console.log(dim(`\nconfig: ${tangoDir()}/config.json · model overrides: ${tangoDir()}/models.json`));
}

function printSessions(sessions: SessionSummary[]): void {
  if (!sessions.length) return console.log(dim('no sessions yet'));
  for (const s of sessions) {
    // a name, else the first prompt: what tells two sessions apart when picking an id
    const what = s.name ?? (s.topic ? s.topic.slice(0, 60) : '');
    console.log(
      `${shortId(s.id).padEnd(12)}  ${s.createdAt.slice(0, 16)}  ${String(s.messages).padStart(4)} msgs  ${s.cwd}  ${what}`
    );
  }
}

/** host.openAgent + the one-shot's warnings and tool printer (stdout here is human output, not a protocol). */
async function openCliAgent(args: Args): Promise<{ agent: Agent; store: SessionStore; resolved: Resolved }> {
  const { agent, store, warning, resolved } = await openAgent(args, perm);
  if (warning) console.error(red(`⚠ ${warning}`));
  for (const src of resolved.sources) if (src.error) console.error(red(`⚠ 配置文件已跳过：${src.path}（${src.error}）`));
  // a one-shot has no trust prompt: gated project keys stay off until trusted in the TUI
  if (resolved.project && resolved.project.trusted !== true && resolved.project.gated.length) {
    console.error(dim(`项目配置中的 ${resolved.project.gated.join(', ')} 未生效（项目未信任，可在 tango TUI 中确认）`));
  }
  // registered after the gate: a vetoed call is never announced as running
  agent.events.on('before_tool', ({ call }) => {
    if (process.stdout.isTTY) process.stdout.write(dim(`⚙ ${call.name} ${toolSummary(call)}\n`));
  });
  // stderr: a piped stdout stays the model's answer only
  agent.events.on('retry', (info) => void process.stderr.write(dim(retryText(info) + '\n')));
  return { agent, store, resolved };
}

async function runOnce(agent: Agent, input: string): Promise<void> {
  let streamed = false;
  const msg = await agent.prompt(input, (ev) => {
    if (ev.type === 'text') {
      streamed = true;
      process.stdout.write(ev.delta);
    }
  });
  process.stdout.write('\n');
  await agent.end('exit');
  if (!streamed && msg.stopReason !== 'aborted') console.error(dim('[model returned no text]'));
  if (msg.stopReason === 'aborted') {
    console.error(dim('[interrupted]'));
    process.exitCode = 130;
  }
}

async function taskMain(args: Args, rest: string[]): Promise<void> {
  const [sub, ...a] = rest;
  if (!sub || sub === 'list') {
    const tasks = await loadTasks();
    if (!tasks.length) return console.log(dim('no tasks yet: tango task add <name> <every> <prompt...>  (e.g. every: 30m, 2h)'));
    for (const t of tasks) {
      const last = await lastRunAt(t.name);
      console.log(`${t.name}  every ${t.everyMinutes}m  ${t.mode ?? 'readonly'}  last: ${last ? `${last.ts.slice(0, 16)} ${last.ok ? 'ok' : 'FAILED'}` : 'never'}`);
      console.log(dim(`  ${t.prompt.slice(0, 110)}`));
    }
    return console.log(dim(`\ndaemon: tango task run --loop · run once now: tango task run`));
  }
  if (sub === 'add') {
    const [name, every, ...prompt] = a;
    if (!name || !every || !prompt.length) throw new Error('usage: tango task add <name> <interval:30m|2h> <prompt...>');
    let mode: PermissionMode = 'readonly';
    const mi = prompt.indexOf('--mode');
    if (mi >= 0) {
      const v = prompt[mi + 1];
      if (v !== 'auto' && v !== 'readonly') throw new Error('--mode must be auto or readonly (headless tasks never ask)');
      mode = v;
      prompt.splice(mi, 2);
    }
    await addTask({ name, prompt: prompt.join(' '), everyMinutes: parseInterval(every), cwd: process.cwd(), mode });
    return console.log(dim(`task "${name}" added; starts on the next "tango task run --loop" tick`));
  }
  if (sub === 'rm') {
    if (!a[0]) throw new Error('usage: tango task rm <name>');
    return console.log(dim(`removed "${(await removeTask(a[0])).name}"`));
  }
  if (sub === 'run') {
    const loop = a.includes('--loop');
    const runner = (t: Task) => runTask(t, args);
    if (!loop) return void (await runDueOnce(runner));
    console.log(dim('tango task daemon: ctrl-c to stop'));
    const ac = new AbortController();
    process.on('SIGINT', () => ac.abort());
    process.on('SIGTERM', () => ac.abort());
    await daemonLoop(runner, 1, ac.signal);
    return;
  }
  throw new Error(`unknown task command "${sub}" (list | add | rm | run [--loop])`);
}

async function runTask(t: Task, args: Args): Promise<RunResult> {
  perm.mode = t.mode === 'auto' ? 'auto' : 'readonly'; // headless: nothing can answer "ask"
  const { agent, store } = await openCliAgent({ ...args, input: undefined, resume: undefined, continue: false, cwd: t.cwd ?? args.cwd, yes: t.mode === 'auto' });
  const msg = await agent.prompt(t.prompt, () => {});
  await agent.end('exit');
  const text = (textOf(msg) ?? '').trim();
  // `…` alone: nothing to report. No card, and the run's session is not kept — a task that
  // polls and usually finds nothing leaves a line in task-runs.json and nothing else.
  const quiet = isQuiet(text);
  if (quiet) await store.remove().catch(() => {});
  const output = summarizeOutput(text || `[no text; stopReason=${msg.stopReason}]`);
  const hook = quiet ? undefined : await feishuWebhook();
  if (hook) {
    try {
      await sendFeishu(hook, `tango · ${t.name}`, output);
    } catch (e: any) {
      console.error(red(`feishu: ${e.message}`));
    }
  }
  return { ok: msg.stopReason !== 'error' && msg.stopReason !== 'aborted', output, quiet };
}

/** `tango doctor`: the same checks as /doctor, printed, then back to the shell. Opens no
 *  session: only the config layers and the model list are read. */
async function printDoctor(args: Args): Promise<void> {
  const cwd = args.cwd ?? process.cwd();
  const { config } = await resolveConfig(cwd);
  let model: Parameters<typeof runDoctor>[0]['model'];
  try {
    model = (await pickModelWithCatalogs(config, args.model)).model;
  } catch (e: any) {
    // no key anywhere, an unknown -m: a finding for doctor to report, not a reason to stop
    model = { id: args.model ?? '(default model)', problem: String(e?.message ?? e) };
  }
  for (const c of await runDoctor({ cwd, model, config })) {
    // a multi-line finding (the no-key how-to) keeps its lines, indented under the first
    let detail = '';
    if (c.detail) {
      const nameWidth = [...c.name].reduce((n, ch) => n + (ch.codePointAt(0)! > 0x2e7f ? 2 : 1), 0);
      const indent = ' '.repeat(nameWidth + 4);
      detail = `  ${dim(c.detail.replace(/\n/g, `\n${indent}`))}`;
    }
    console.log(`${c.ok ? cyan('✓') : red('✗')} ${c.name}${detail}`);
  }
}

/** `node bin/tango.js tui` (dev / TANGO_TUI): hand the terminal to the Rust client. The installed
 *  `tango` command is the Rust binary itself and never comes through here. */
async function launchTui(args: Args): Promise<void> {
  const root = join(dirname(fileURLToPath(import.meta.url)), '..');
  const bin = process.env.TANGO_TUI ?? join(root, 'tui', 'target', 'release', 'tango-tui');
  if (!existsSync(bin)) {
    throw new Error(`TUI not built: ${bin}\n  build it with: cd ${join(root, 'tui')} && cargo build --release`);
  }
  const env: NodeJS.ProcessEnv = { ...process.env };
  env.TANGO_BIN ??= tangoBinValue(process.execPath, join(root, 'bin', 'tango.js'));
  if (args.resume) env.TANGO_RESUME = args.resume;
  else if (args.pick) env.TANGO_PICK_SESSION = '1'; // the TUI opens /resume once serve says hello
  else if (args.continue) {
    const [latest] = (await SessionStore.list(sessionsDir())).filter((x) => !x.parent);
    if (!latest) throw new Error('no sessions to continue yet');
    env.TANGO_RESUME = latest.id;
  }
  if (args.model) env.TANGO_MODEL = args.model;
  if (args.language) env.TANGO_LANGUAGE = args.language; // the interface language, for this run
  if (args.yes) env.TANGO_MODE = 'auto';
  if (args.readonly) env.TANGO_MODE = 'readonly';
  // `tui`: the binary is also the `tango` entry and would hand a bare launch without a
  // terminal straight back to this CLI
  const r = spawnSync(bin, ['tui'], { stdio: 'inherit', env, cwd: args.cwd ?? process.cwd() });
  if (r.error) throw r.error;
  process.exitCode = r.status ?? 1;
}

async function main(): Promise<void> {
  // a relaunched copy leaves when its launcher is killed outright
  watchLauncher();
  // resolves to undefined at once when there is nothing to do; to the copy's exit code otherwise
  const relaunched = await applyEnvProxy();
  if (relaunched !== undefined) {
    // this process was only the launcher of the copy with NODE_USE_ENV_PROXY on
    process.exitCode = relaunched;
    return;
  }
  const args = parseArgs(process.argv.slice(2));
  // the launch notice follows the interface language too: --language (TANGO_LANGUAGE) over the
  // saved setting over the locale — the same resolution serve and the TUI use
  const launchCfg = await loadConfig().catch(() => ({}) as Config);
  const langOverride = parseLanguage(process.env.TANGO_LANGUAGE ?? '');
  const launchLang = interfaceLanguage(langOverride && langOverride !== 'auto' ? langOverride : launchCfg.language);
  const rescued = rescueLaunchDir(launchLang);
  if (rescued) {
    // serve (and so the TUI) shows it as a chat line: serve.ts reads the variable; a
    // a one-shot run prints it here
    process.env.TANGO_LAUNCH_NOTICE = rescued;
    if (!args.serve && !args.tui) {
      const tail = launchLang === 'zh' ? `本次改用 ${homedir()}` : `using ${homedir()} this run`;
      console.error(dim(`${rescued} — ${tail}`));
    }
  }
  if (args.task) return taskMain(args, args.task);
  if (args.version) return console.log(VERSION);
  if (args.help) return console.log(HELP);

  if (args.listModels) {
    const cfg = await loadConfig();
    await refreshCatalogs().catch(() => []);
    const models = await loadModels();
    await checkGatewayModels(models).catch(() => {});
    return printModels(models, cfg.model);
  }
  if (args.listSessions) return printSessions((await SessionStore.list(sessionsDir())).filter((x) => !x.parent));
  if (args.doctor) return printDoctor(args);

  if (args.yes && args.readonly) throw new Error('--yes and --readonly cannot be combined');
  if (args.serve) return serveStdio(args);
  if (args.tui) return launchTui(args);
  // the TUI is the product: an interactive terminal with no prompt opens it
  if (!args.input && process.stdin.isTTY && process.stdout.isTTY) return launchTui(args);
  perm.mode = args.yes ? 'auto' : args.readonly ? 'readonly' : 'ask';
  if (args.format === 'json') {
    if (!args.input) throw new Error('--format json needs a prompt (tango --format json "<prompt>")');
    // nothing but JSON lines on stdout: open the agent without the tool printer
    const { agent, store, warning, resolved } = await openAgent(args, perm);
    if (warning) console.error(`⚠ ${warning}`);
    for (const src of resolved.sources) if (src.error) console.error(`⚠ 配置文件已跳过：${src.path}（${src.error}）`);
    process.exitCode = await runJson(agent, args.input, store.id);
    await agent.end('exit');
    return;
  }
  const { agent, store, resolved } = await openCliAgent(args);
  if (args.input) return runOnce(agent, args.input);
}

main().catch((e) => {
  console.error(red(String(e?.message ?? e)));
  process.exit(1);
});
