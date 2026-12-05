/**
 * tango serve — the boundary between core and any UI (the Rust TUI, later web/IDE).
 * stdio is the transport: no flags, no port, no token.
 *
 * stdin: one JSON command per line.
 * stdout: one JSON frame per line, protocol only — human logs never touch stdout.
 *
 * commands:  prompt | btw | interrupt | permission | models | set_model | set_mode | set_nvim_viewer
 *            set_theme | set_mouse | set_animations | set_ascii | set_clipboard | diff | compact | sessions | history | save_skill | status
 * frames:    hello | stream | btw_stream | message | notice (chat line) | tool_result | permission_request | turn_end | error | result
 */
import { spawn, spawnSync } from 'node:child_process';
import { shellInvocation } from './core/shell.js';
import { goalAchieved, goalPrompt } from './core/goal.js';
import { childEnv } from './core/env-file.js';
import { existsSync, mkdirSync, readFileSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { createRequire as nodeCreateRequire } from 'node:module';
import { createInterface } from 'node:readline';
import { createHash, randomUUID } from 'node:crypto';
import { cwdMissingMessage } from './core/agent.js';
import { buildContext, discoverSkills } from './core/context.js';
import { reconcileTasks, startBgTask, stopTask, updateTask, type BgTask } from './core/bgtask.js';
import { bridgeName, connectServers } from './core/mcp.js';
import { MCP_CATALOG } from './core/mcp-catalog.js';
import { worktreeCreate, worktreeList, worktreeMerge, worktreeRemove } from './core/worktrees.js';
import { parseRule, suggestRules } from './core/permissions.js';
import { briefCommand } from './core/bash-brief.js';
import { pruneSnapshots, restoreSnapshot, snapshotFileList, snapshotInventory, STALE_SESSION_MS } from './core/git-snapshot.js';
import { type Config, hasKey, interfaceLanguage, keyProblem, loadConfig, loadModels, parseLanguage, pickModel, saveConfig, sessionsDir, snapshotsDir, tangoDir } from './core/config.js';
import { loadImages } from './core/images.js';
import { listDrafts, promoteDraft, saveDraft } from './core/skills.js';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { listCwds, rememberCwd } from './core/cwds.js';
import { SessionStore, relativeTime, shortId } from './core/session.js';
import { allSubAgents } from './core/tools/task.js';
import { cancelHandoff, drainHandoffs, fullTranscript, listHandoffs, purgeExpiredHandoffs, queueHandoff } from './core/handoff.js';
import { estTokens, itemAgeDays, loadUsage, markSeen, markUsed, type HygieneItem } from './core/hygiene.js';
import { refreshCatalogs } from './core/gateways.js';
import { drainMail, sendMail } from './core/mail.js';
import { cleanStaleLocks, holdSessionLock, liveSessionLocks, sessionHolder } from './core/session-lock.js';
import { stillHolds } from './core/liveness.js';
import { costUsd, displayPlatform, groupModels } from './core/models/registry.js';
import { BlockedError, retryText } from './core/models/util.js';
import { effortsFor } from './core/models/reasoning.js';
import { runDoctor } from './core/doctor.js';
import { checkGatewayModels, isGatewayAbsent, refreshRemotePresets } from './core/remote-presets.js';
import type { AskFn, PermissionMode } from './core/permissions.js';
import type { ToolResult } from './core/types.js';
import { describeSources, localFile, projectFile, projectRoots, readLayerJson, resolveConfig, setTrust, updateLocalConfig, type Resolved } from './core/project-config.js';
import { buildTools, loadPluginHooks, openAgent, resolveSessionId, VERSION, type HostArgs, type PermState } from './host.js';
import { diffTool } from './core/tools/diff.js';

const nodeRequire = nodeCreateRequire(import.meta.url);

/** `~` and `~/…` expand before resolve, so a missing cwd does not swallow an absolute home path. */
function expandHome(dir: string): string {
  if (dir === '~') return homedir();
  if (dir.startsWith('~/')) return join(homedir(), dir.slice(2));
  return dir;
}

export const PROTOCOL = 1;

interface Command {
  id?: number;
  cmd: string;
  [k: string]: unknown;
}

const ruleNote = (rule: string) =>
  rule.startsWith('tool:')
    ? 'always allow this tool'
    : rule.startsWith('path:')
      ? 'allow writes under this path'
      : 'allow bash commands with this prefix';

const resultText = (r: ToolResult) =>
  r.content
    .map((c) => (c.type === 'text' ? c.text : `[image ${c.mimeType}]`))
    .join('\n');

export async function serveStdio(args: HostArgs & { readonly?: boolean }): Promise<void> {
  const out = (frame: Record<string, unknown>): void => {
    process.stdout.write(JSON.stringify(frame) + '\n');
  };
  const perm: PermState = { mode: args.readonly ? 'readonly' : 'ask' };
  // session resume without flags: the TUI respawns this child with TANGO_RESUME=<id or prefix>
  if (!args.resume && process.env.TANGO_RESUME) args.resume = process.env.TANGO_RESUME;
  // launch options ride the environment too (tango tui -m / -y / --readonly)
  if (!args.model && process.env.TANGO_MODEL) args.model = process.env.TANGO_MODEL;
  const envMode = process.env.TANGO_MODE;
  if (!args.readonly && (envMode === 'confirm' || envMode === 'ask' || envMode === 'auto' || envMode === 'readonly')) perm.mode = envMode;

  let opened: Awaited<ReturnType<typeof openAgent>>;
  try {
    opened = await openAgent(args, perm);
  } catch (e: any) {
    out({ type: 'error', fatal: true, message: String(e?.message ?? e) });
    process.exitCode = 1;
    return;
  }
  const { agent, store } = opened;
  let cwd = opened.cwd; // /cd moves it (agent.cwd is the same truth)
  const resolvedAtStart = opened.resolved;
  // The interface language for serve's own notices, resolved the way the TUI resolves it:
  // TANGO_LANGUAGE (--language) over the setting over auto (LC_ALL/LC_MESSAGES/LANG). /language
  // updates langSetting below, so a mid-session switch is reflected in the next notice.
  let langSetting: 'auto' | 'zh' | 'en' = resolvedAtStart.config.language ?? 'auto';
  const uiZh = () => {
    const override = parseLanguage(process.env.TANGO_LANGUAGE ?? '');
    const setting = override && override !== 'auto' ? override : langSetting;
    return interfaceLanguage(setting) === 'zh';
  };
  const uiText = (zh: string, en: string) => (uiZh() ? zh : en);
  // Hooks and MCP stay those of the directory the session opened in (/restart re-reads). The live
  // keys — permission rules, extra write roots, what /permissions and /trust show — follow the
  // directory the session is in now, so they agree with each other and with every decision.
  const effectiveConfig = () => resolveConfig(agent.cwd);

  // same-repo concurrency guard (single-writer convention): warn when another live serve
  // holds this cwd — its snapshots/checkpoints could interleave with ours
  {
    const { createHash } = await import('node:crypto');
    const key = createHash('sha1').update(cwd).digest('hex').slice(0, 16);
    const lockDir = join(tangoDir(), 'locks');
    const lockFile = join(lockDir, `${key}.json`);
    const fsp = await import('node:fs/promises');
    try {
      const prev = JSON.parse(await fsp.readFile(lockFile, 'utf8'));
      // only a tango that is still the same process counts: a stale lock whose pid the kernel
      // has handed to something else is not a second session here
      if (prev.pid > 1 && prev.pid !== process.pid && stillHolds(prev.pid, prev.at)) {
        // a notice (chat line), not an error frame: concurrent UIs are a convention
        // violation, not a protocol failure
        out({
          type: 'notice',
          text: uiText(
            `⚠ 另一个 tango 会话正在此目录运行（pid ${prev.pid}${prev.sessionId ? ', session ' + shortId(String(prev.sessionId)) : ''}）— 主工作区是单写者约定，回滚/快照可能互相冲突；建议在不同 worktree 里并行（/worktree、/bg）`,
            `⚠ Another tango session is running in this directory (pid ${prev.pid}${prev.sessionId ? ', session ' + shortId(String(prev.sessionId)) : ''}) — the main workspace is single-writer by convention; rewinds/snapshots could conflict. Run in separate worktrees (/worktree, /bg) instead.`
          )
        });
      }
    } catch {}
    try {
      await fsp.mkdir(lockDir, { recursive: true });
      await fsp.writeFile(lockFile, JSON.stringify({ pid: process.pid, sessionId: store.id, cwd, at: new Date().toISOString() }), 'utf8');
    } catch {}
    process.on('exit', () => {
      try {
        const fs = nodeRequire('node:fs') as typeof import('node:fs');
        const cur = fs.readFileSync(lockFile, 'utf8');
        if (JSON.parse(cur).pid === process.pid) fs.unlinkSync(lockFile);
      } catch {}
    });
  }
  // per-session liveness, so /handoff can tell the target is open in another window
  await holdSessionLock(store.id, cwd).catch(() => {});
  // locks of processes that died (or were killed) pile up: each start sweeps them, in the background
  void cleanStaleLocks().catch(() => {});
  // Permission rules and extra roots are not the snapshot taken at startup: an "always allow"
  // saved in another window, or a /cd into another project, applies from the next decision on.
  // Cheap check per decision — the mtimes of the files rules can come from, and the directory.
  const ruleStamp = () => {
    const roots = projectRoots(agent.cwd);
    const files = [
      join(tangoDir(), 'config.json'),
      join(tangoDir(), 'trusted.json'),
      ...(roots ? [projectFile(roots.root), localFile(roots.localRoot)] : [])
    ];
    return JSON.stringify([
      agent.cwd,
      files.map((f) => {
        try {
          return statSync(f).mtimeMs;
        } catch {
          return -1;
        }
      })
    ]);
  };
  let rulesStamp = ruleStamp();
  const refreshLiveRules = async (): Promise<void> => {
    const now = ruleStamp();
    if (now === rulesStamp) return;
    rulesStamp = now;
    const r = await resolveConfig(agent.cwd).catch(() => undefined);
    if (!r) return;
    if (perm.rules) perm.rules.allow = r.config.permissions?.allow ?? [];
    if (perm.extraDirs) perm.extraDirs.dirs = r.config.extraDirs ?? [];
  };
  perm.refreshRules = refreshLiveRules;
  /** the project layer wants trust before its rules apply: the UI asks once per project */
  const askTrust = (r: Resolved) => {
    const project = r.project;
    if (!project?.needsTrust) return;
    // until answered the gated keys stay off (headless runs never ask)
    out({
      type: 'trust_request',
      root: project.localRoot,
      keys: project.gated,
      files: r.sources.filter((x) => x.scope !== 'global' && x.ignored.some((i) => i.why === 'untrusted')).map((x) => x.path)
    });
  };
  const config = opened.resolved.config;
  // the persisted threshold (or 'off') must survive restarts
  if (config.autocompact === 'off') agent.compactAt = 0;
  else if (typeof config.autocompact === 'number') agent.compactAt = config.autocompact;
  // MCP servers: connect before hello so their tools ride the tool list
  const mcpServers = await connectServers(config.mcpServers);
  const mcpChars: Record<string, number> = {};
  const takenBridgedNames = new Set<string>();
  for (const server of mcpServers) {
    if (!server.connected) continue;
    for (const t of await server.listTools().catch(() => [])) {
      mcpChars[server.name] = (mcpChars[server.name] ?? 0) + t.description.length + JSON.stringify(t.inputSchema ?? {}).length;
      agent.tools.register({
        name: bridgeName(server.name, t.name, takenBridgedNames),
        description: t.description,
        input: t.inputSchema,
        writeEffect: true, // external tools: unknown side effects, checkpoint them
        execute: async (input) => {
          // no connected-guard here: callTool lazily reconnects a dead server itself
          try {
            const r = await server.callTool(t.name, (input ?? {}) as Record<string, unknown>);
            return { content: [{ type: 'text', text: r.text }], isError: r.isError };
          } catch (e: any) {
            return { content: [{ type: 'text', text: String(e?.message ?? e) }], isError: true };
          }
        }
      });
    }
  }
  process.on('exit', () => mcpServers.forEach((s) => s.stop()));
  // context hygiene: remember first sight so "never used" has an age; mark real uses below
  const hygieneSkills = await discoverSkills(cwd, true);
  const hygieneDisabled = new Set(config.disabledSkills ?? []);
  const hygieneDays = typeof config.hygieneDays === 'number' ? config.hygieneDays : 14;
  await markSeen('skills', hygieneSkills.map((k) => k.name));
  await markSeen('mcp', Object.keys(config.mcpServers ?? {}));
  const hygieneItems = (): HygieneItem[] => {
    const u = loadUsage();
    const cfgH = config;
    const skills: HygieneItem[] = hygieneSkills.map((k) => ({
      kind: 'skill',
      name: k.name,
      enabled: !hygieneDisabled.has(k.name),
      days: itemAgeDays(u, 'skills', k.name),
      // path length is platform/tmp-dir dependent; the estimate counts name + description only
      tokens: estTokens(k.name.length + k.description.length + 8),
      stale: false
    }));
    const mcps: HygieneItem[] = Object.entries(cfgH.mcpServers ?? {}).map(([name, spec]) => ({
      kind: 'mcp',
      name,
      enabled: spec.enabled !== false,
      days: itemAgeDays(u, 'mcp', name),
      tokens: estTokens(mcpChars[name] ?? 0),
      stale: false
    }));
    for (const it of [...skills, ...mcps]) it.stale = it.enabled && it.days >= hygieneDays;
    return [...skills, ...mcps];
  };
  // a polite kill (not the UI's SIGKILL fallback) still lets SessionEnd hooks run
  process.once('SIGTERM', () => {
    void agent.end('sigterm').catch(() => {}).finally(() => process.exit(0));
  });
  const pricedModels = await loadModels();
  // tknet's living presets file and the gateway's own /models: fetched in the background, never
  // holding up the start. A changed list is announced here; the picker reads the new one the
  // next time it opens, the next start takes the file's default.
  void (async () => {
    const r = await refreshRemotePresets({ cfg: await loadConfig() });
    await checkGatewayModels(await loadModels()).catch(() => {});
    const d = r.diff;
    if (r.outcome === 'updated' && d && (d.added.length || d.changed.length || d.removed.length)) {
      const names = [...d.added, ...d.changed, ...d.removed.map((id) => `−${id}`)].slice(0, 8).join(' · ');
      out({ type: 'notice', text: uiText(`⇣ 预设已更新 ${d.summary}：${names}`, `⇣ Presets updated ${d.summary}: ${names}`) });
    }
  })().catch(() => {});
  let sessionCostUsd = store.allMessages().reduce((sum, m) => {
    if (m.role !== 'assistant' || !m.usage) return sum;
    const model = pricedModels.find((p) => p.id === m.model) ?? agent.model;
    return sum + costUsd(model, m.usage);
  }, 0);

  // permission bridge: gate asks → client answers by request id
  let reqSeq = 0;
  const pending = new Map<number, (allow: boolean) => void>();
  perm.ask = ((call, reason) =>
    new Promise<boolean>((resolve) => {
      const request = ++reqSeq;
      pending.set(request, resolve);
      out({ type: 'permission_request', request, call: { id: call.id, name: call.name, input: call.input }, reason,
      brief: typeof (call.input as any)?.command === 'string' ? briefCommand(String((call.input as any).command)) : '',
      // the rules "a" should save. The TUI used to re-parse the command and stored
      // shell keywords and `2>&1` fragments; the server's list is the one decide() honors.
      rules: suggestRules(call) });
    })) satisfies AskFn;

  // /autorun: cross-session wake requests (/send --run, /share --run) may auto-start a turn.
  // Default auto = auto-recv + auto-start + auto-feedback; bounded so two sessions cannot loop:
  // a wake carries a depth, auto-start only below autoRunMaxDepth, and the feedback it sends back
  // carries depth+1 (non-wake once at the cap). Plus an hourly cap and idle-only starts.
  const autoCfg = config as { autoRun?: string; autoRunMaxDepth?: number; autoRunPerHour?: number };
  // the ask-policy confirm reuses the permission dialog; a named const keeps the frame scanner happy
  const AUTORUN_CALL_TYPE = 'tool_call' as const;
  let autoPolicy: 'auto' | 'ask' | 'off' =
    autoCfg.autoRun === 'ask' || autoCfg.autoRun === 'off' ? autoCfg.autoRun : 'auto';
  const autoMaxDepth = Number.isFinite(autoCfg.autoRunMaxDepth) ? Number(autoCfg.autoRunMaxDepth) : 2;
  const autoPerHour = Number.isFinite(autoCfg.autoRunPerHour) ? Number(autoCfg.autoRunPerHour) : 6;
  const autoRunsAt: number[] = [];
  const autoQueue: { from: string; text: string; depth: number }[] = [];
  let autoTurn: { from: string; depth: number; lastText: string } | null = null;
  const autoRunsLastHour = () => {
    const cut = Date.now() - 3600_000;
    while (autoRunsAt.length && autoRunsAt[0] < cut) autoRunsAt.shift();
    return autoRunsAt.length;
  };
  const autoFeedback = (a: { from: string; depth: number; lastText: string }) => {
    const nextDepth = a.depth + 1;
    const body = a.lastText.trim().slice(0, 1500) || '(no text output)';
    void sendMail(a.from, {
      from: store.id,
      text: `⚡ auto-feedback · session ${shortId(store.id)} ran your request automatically; result:\n${body}`,
      wake: nextDepth < autoMaxDepth,
      depth: nextDepth
    }).catch(() => {});
    out({ type: 'notice', text: uiText(`⚡ 自动反馈已发回会话 ${shortId(a.from)}（深度 ${nextDepth}）`, `⚡ Auto-feedback sent back to session ${shortId(a.from)} (depth ${nextDepth})`) });
  };
  const pumpAuto = () => {
    if (promptInFlight || autoTurn || !autoQueue.length) return;
    const it = autoQueue.shift()!;
    autoTurn = { from: it.from, depth: it.depth, lastText: '' };
    autoRunsAt.push(Date.now());
    out({ type: 'notice', text: uiText(`⚡ 自动开工（来自会话 ${shortId(it.from)} · 深度 ${it.depth} · 授权 ${autoPolicy}）`, `⚡ Auto-start (from session ${shortId(it.from)} · depth ${it.depth} · policy ${autoPolicy})`) });
    dispatch({ cmd: 'prompt', text: it.text, auto: true } as Command);
  };
  const maybeAutoRun = async (items: { from: string; text: string; wake?: boolean; depth?: number }[]) => {
    for (const it of items) {
      if (!it.wake || autoPolicy === 'off') continue;
      const depth = it.depth ?? 0;
      if (depth >= autoMaxDepth) {
        out({ type: 'notice', text: uiText(`⚡ 来自会话 ${shortId(it.from)} 的开工请求到深度上限（${autoMaxDepth}），只并入不开跑`, `⚡ Wake from session ${shortId(it.from)} hit the depth cap (${autoMaxDepth}); merged, not started`) });
        continue;
      }
      if (autoRunsLastHour() >= autoPerHour) {
        out({ type: 'notice', text: uiText(`⚡ 自动开工达到每小时上限（${autoPerHour}），只并入不开跑`, `⚡ Auto-start hit the hourly cap (${autoPerHour}); merged, not started`) });
        continue;
      }
      if (autoPolicy === 'ask') {
        const allow = await perm.ask!(
          { type: AUTORUN_CALL_TYPE, id: 'autorun', name: 'autorun', input: { from: shortId(it.from), text: it.text.slice(0, 400) } },
          uiText(`会话 ${shortId(it.from)} 请求你自动开工`, `Session ${shortId(it.from)} asks you to auto-start`)
        );
        if (!allow) continue;
      }
      autoQueue.push({ from: it.from, text: it.text, depth });
    }
    // defer: at open-time merge the dispatch const is not initialised yet
    setTimeout(pumpAuto, 0);
  };

  agent.events.on('message', ({ message }) => {
    if (autoTurn && message.role === 'assistant')
      autoTurn.lastText = message.content.filter((b) => b.type === 'text').map((b) => (b as { text: string }).text).join('');
    out({ type: 'message', message });
  });
  // /goal state: auto-continue until the model confirms the goal is done (cap: maxRounds)
  const goal = { text: null as string | null, paused: false, rounds: 0, maxRounds: 20 };
  // The standing goal also lives on disk (TANGO_HOME/goal/<session>.json): it survives a restart,
  // and — like /send mail — an external writer (another session, a script, the agent itself) can
  // set it while this serve idles; the idle poll adopts the file within ~2s.
  const goalFile = join(tangoDir(), 'goal', `${store.id}.json`);
  const persistGoal = () => {
    try {
      mkdirSync(join(tangoDir(), 'goal'), { recursive: true });
      writeFileSync(goalFile, JSON.stringify({ text: goal.text, maxRounds: goal.maxRounds, paused: goal.paused }) + '\n', 'utf8');
    } catch {}
  };
  const adoptGoalFile = (announce: boolean) => {
    let raw: { text?: string | null; maxRounds?: number; paused?: boolean };
    try {
      raw = JSON.parse(readFileSync(goalFile, 'utf8'));
    } catch {
      return; // missing or torn: keep the in-memory goal
    }
    if (!raw || typeof raw !== 'object') return;
    const text = typeof raw.text === 'string' && raw.text.trim() ? raw.text.trim() : null;
    const maxRounds = typeof raw.maxRounds === 'number' && Number.isFinite(raw.maxRounds) && raw.maxRounds >= 0 && raw.maxRounds <= 50 ? Math.floor(raw.maxRounds) : goal.maxRounds;
    const paused = raw.paused === true;
    if (text === goal.text && maxRounds === goal.maxRounds && paused === goal.paused) return;
    goal.text = text;
    goal.maxRounds = maxRounds;
    goal.paused = paused;
    goal.rounds = 0;
    if (announce) {
      out({ type: 'notice', text: text ? uiText(`● goal（外部设置）：${text} · 上限 ${maxRounds === 0 ? '不限' : maxRounds + ' 轮'}`, `● goal (set externally): ${text} · cap ${maxRounds === 0 ? 'unlimited' : maxRounds + ' rounds'}`) : uiText('goal 已清除（外部）', 'goal cleared (externally)') });
    }
  };
  adoptGoalFile(false);

  // /subagent write-backs: the registry remembers the parent session (survives /restart and
  // /resume); checked on commands, at turn end and on the 2s idle poll, never mid-turn (RF#4)
  const subagentPrompts = new Map<string, string>(); // task id → the user's own words (hook payload)
  let checkingSubtasks = false;
  // /bg tasks this serve started: TaskCompleted hooks fire when each one stops running
  const bgWatch: { taskId: string; prompt: string }[] = [];
  const checkBgTasks = async (): Promise<void> => {
    if (!bgWatch.length) return;
    const tasks = await reconcileTasks();
    for (const w of [...bgWatch]) {
      const t = tasks.find((x) => x.id === w.taskId);
      if (t && t.status === 'running') continue;
      bgWatch.splice(bgWatch.indexOf(w), 1);
      const status = t?.status ?? 'failed';
      await agent.events.emit('task_completed', { agentType: 'bg', description: w.prompt, taskId: w.taskId, success: status === 'done', status });
    }
  };
  // a finished subagent is seen (SubagentStop) once; idle, its summary is written into the session
  // and then shown; mid-turn it is shown at once and written when the turn ends (never mid-turn, RF#4)
  const seen = new Map<string, { name: string; summary: string | null; shown: boolean }>(); // task id →
  const checkSubtasks = async (): Promise<void> => {
    void checkBgTasks().catch(() => {});
    if (checkingSubtasks) return;
    checkingSubtasks = true;
    try {
      for (const t of await reconcileTasks()) {
        if (t.parent !== store.id || t.reported || t.status === 'running') continue;
        const s = seen.get(t.id) ?? (await seeSubtask(t));
        if (promptInFlight) {
          if (!s.shown) notifySubtask(t, s, true);
          continue; // the turn-end check writes it back
        }
        await updateTask(t.id, { reported: true });
        seen.delete(t.id);
        if (s.summary != null) {
          await store.appendMessage({
            role: 'assistant',
            content: [{ type: 'text', text: `⑂ subagent ${s.name} 完成：${s.summary}` }]
          });
        }
        if (!s.shown) notifySubtask(t, s, false);
      }
    } finally {
      checkingSubtasks = false;
    }
  };
  const seeSubtask = async (t: BgTask) => {
    const name = t.name || t.worktreeName;
    const prompt = subagentPrompts.get(t.id) ?? t.prompt.split('\n\n（你是子代理')[0];
    subagentPrompts.delete(t.id);
    let summary: string | null = null;
    if (t.status === 'done' && t.sessionId) {
      try {
        const sub = await SessionStore.open(sessionsDir(), t.sessionId);
        const last = [...sub.allMessages()].reverse().find((m) => m.role === 'assistant' && m.content.some((b) => b.type === 'text'));
        const text = last?.content.filter((b) => b.type === 'text').map((b) => (b as { text: string }).text).join('') ?? '';
        summary = text.trim().split('\n').filter(Boolean).slice(-6).join(' ').slice(0, 500);
      } catch {}
    }
    const s = { name, summary, shown: false };
    seen.set(t.id, s);
    await agent.events.emit('subagent_stop', { agentType: 'subtask', description: prompt, taskId: t.id, success: t.status === 'done', status: t.status });
    return s;
  };
  const notifySubtask = (t: BgTask, s: { name: string; summary: string | null; shown: boolean }, later: boolean) => {
    s.shown = true;
    if (s.summary != null) {
      const tail = later ? uiText(' · 本回合结束后写入会话', ' · written to the session after this turn') : '';
      out({ type: 'notice', text: uiText(
        `⑂ subagent ${s.name} 完成：${s.summary || '（没有文字回复）'}（/resume ${t.sessionId} 看全程${tail}）`,
        `⑂ subagent ${s.name} done: ${s.summary || '(no text reply)'} (/resume ${t.sessionId} for the full run${tail})`
      ) });
    } else {
      out({ type: 'notice', text: uiText(`⑂ subagent ${s.name} ${t.status === 'failed' ? '失败' : '停止'}`, `⑂ subagent ${s.name} ${t.status === 'failed' ? 'failed' : 'stopped'}`) });
    }
  };

  // /loop state: interval-repeated prompt; off/interrupt/EOF must stop the timer chain
  const loop = { timer: null as NodeJS.Timeout | null, everySec: 0, prompt: '' };
  const stopLoop = () => {
    if (loop.timer) clearTimeout(loop.timer);
    loop.timer = null;
    loop.prompt = '';
  };

  // token-plan users watch tokens more than dollars (qwen4 plan T5)
  const sessionTokens = { input: 0, output: 0, cacheRead: 0 };
  agent.events.on('turn_end', (e) => {
    if (!warmInFlight) warmLastRealAt = Date.now(); // warming never extends its own window
    sessionCostUsd += e.costUsd;
    sessionTokens.input += e.usage.input;
    sessionTokens.output += e.usage.output;
    sessionTokens.cacheRead += e.usage.cacheRead ?? 0;
    out({
      type: 'turn_end',
      ...e,
      totalCostUsd: sessionCostUsd,
      // a gateway that reports no input count must not show ctx 0
      contextTokens: e.usage.input || agent.contextTokenEstimate(),
      contextWindow: agent.model.contextWindow ?? 128_000
    });
  });
  // in-process `task` sub-agents (core/tools/task.ts): cost joins the session total;
  // a background one also says it finished (its report is already with the model)
  agent.events.on('task_done', (e) => {
    sessionCostUsd += e.costUsd;
    if (!e.background) return;
    const tail = agent.busy ? uiText('报告已交给模型', 'report handed to the model') : uiText('报告已写入会话，下一条消息时模型会读到', 'report written to the session; the model reads it with the next message');
    out({ type: 'notice', text: uiText(
      `⑂ 后台 ${e.agent} ${e.id}「${e.description}」${e.ok ? '完成' : '失败'} · ${tail} · /resume ${shortId(e.sessionId)} 看全程`,
      `⑂ background ${e.agent} ${e.id} "${e.description}" ${e.ok ? 'done' : 'failed'} · ${tail} · /resume ${shortId(e.sessionId)} for the full run`
    ) });
  });
  // a running `task` sub-agent's steps: the UI shows the latest under that task's line
  agent.events.on('task_progress', (e) => out({ type: 'task_progress', ...e }));
  agent.events.on('after_tool', ({ call, result, ms }) => {
    // context hygiene: a touch counts as a use (MCP by bridged name, skills by path)
    if (call.name.startsWith('mcp_')) {
      const server = call.name.split('_')[1];
      if (server) void markUsed('mcp', server).catch(() => {});
    } else {
      const path = String((call.input as any)?.path ?? (call.input as any)?.file_path ?? '');
      const hit = hygieneSkills.find((k) => path && path.startsWith(k.path.slice(0, k.path.lastIndexOf('/'))));
      if (hit) void markUsed('skills', hit.name).catch(() => {});
    }
    out({
      type: 'tool_result',
      call: { id: call.id, name: call.name, input: call.input },
      isError: !!result.isError,
      ms,
      // the UI shows a peek; the model already saw the full text in its context
      output: resultText(result).slice(0, 4_000)
    });
  });
  agent.events.on('error', ({ error }) => out({ type: 'error', message: error.message }));
  agent.events.on('retry', (info) => out({ type: 'retry', ...info, text: retryText(info) }));
  agent.events.on('diagnostics', (d) => out({ type: 'diagnostics', ...d }));

  const denyPending = () => {
    for (const resolve of pending.values()) resolve(false);
    pending.clear();
  };

  // /handoff briefs other sessions queued for this one; merged by the owner only
  const mergeInbox = async () => {
    const got = await drainHandoffs(store).catch(() => ({ merged: [], expired: [] }));
    for (const h of got.merged)
      out({
        type: 'notice',
        text: h.via === 'copy'
          ? uiText(`⇠ 收到来自会话 ${shortId(h.from)} 的完整对话记录，已并入上下文`, `⇠ Full transcript from session ${shortId(h.from)} received and merged into the context`)
          : uiText(`⇠ 收到来自会话 ${shortId(h.from)} 的进展摘要，已并入上下文`, `⇠ Brief from session ${shortId(h.from)} received and merged into the context`)
      });
    for (const h of got.expired)
      out({ type: 'notice', text: uiText(`⌛ 丢弃来自会话 ${shortId(h.from)} 的过期摘要（排队于 ${h.queuedAt.slice(0, 10)}，超过 7 天）`, `⌛ Dropped an expired brief from session ${shortId(h.from)} (queued ${h.queuedAt.slice(0, 10)}, over 7 days)`) });
    void maybeAutoRun(got.merged.map((h) => ({ from: h.from, text: h.summary, wake: h.wake, depth: h.depth })));
  };
  await mergeInbox();

  // /send mail: merged while idle (never mid-turn — a message must not slip into a
  // running turn's context unnoticed). The poll also covers mail that arrives while
  // this session sits open in another window.
  const receiveMail = async () => {
    const got = await drainMail(store).catch(() => ({ received: [], expired: [] }));
    for (const m of got.received) {
      const head = m.text.split('\n')[0].slice(0, 160);
      out({ type: 'notice', text: uiText(
        `✉ 来自会话 ${shortId(m.from)} 的消息：${head}${m.text.length > head.length ? '…' : ''}（下次提问时并入上下文 · /send ${shortId(m.from)} 可回复）`,
        `✉ Message from session ${shortId(m.from)}: ${head}${m.text.length > head.length ? '…' : ''} (merged into the context with your next prompt · reply with /send ${shortId(m.from)})`
      ) });
    }
    for (const m of got.expired)
      out({ type: 'notice', text: uiText(`⌛ 丢弃来自会话 ${shortId(m.from)} 的过期消息（排队于 ${m.queuedAt.slice(0, 10)}，超过 7 天）`, `⌛ Dropped an expired message from session ${m.from} (queued ${m.queuedAt.slice(0, 10)}, over 7 days)`) });
    void maybeAutoRun(got.received.map((m) => ({ from: m.from, text: m.text, wake: m.wake, depth: m.depth })));
  };
  await receiveMail();

  out({
    type: 'hello',
    protocol: PROTOCOL,
    version: VERSION,
    sessionId: store.id,
    // whether anything was ever said in, sent to or handed over to this session: one without
    // is deleted when serve closes (SessionStore.removeIfEmpty), so the TUI's /restart opens a
    // new one instead of resuming a file that is gone by then
    holdsContent: store.holdsContent(),
    // tar snapshots of OTHER sessions idle for 7+ days: what a bare /snapshot prune would remove.
    // The TUI asks once per launch whether to prune them (git-snapshot.ts keeps the policy line).
    staleSnapshots: (() => {
      const stale = snapshotInventory().filter((s) => s.id !== store.id && Date.now() - s.mtimeMs >= STALE_SESSION_MS);
      return { sessions: stale.length, bytes: stale.reduce((a, s) => a + s.bytes, 0), days: STALE_SESSION_MS / 86_400_000 };
    })(),
    snapshotAsk: config.snapshotAsk !== false, // config.json's switch for that question
    model: agent.model.id,
    cwd,
    branch: store.meta()?.branch ?? '',
    sessionName: store.meta()?.name ?? '',
    mode: perm.mode,
    effort: agent.effort ?? 'off',
    efforts: effortsFor(agent.model), // what /effort may take for this model
    totalCostUsd: sessionCostUsd,
    contextTokens: store.allMessages().filter((m) => m.role === 'assistant').at(-1)?.usage?.input || agent.contextTokenEstimate(),
    contextWindow: agent.model.contextWindow ?? 128_000,
    theme: config.theme,
    language: config.language ?? 'auto', // the interface language setting (--language may override it for this run)
    mouse: config.mouse ?? true,
    bubble: config.bubble ?? true,
    bubbleFill: config.bubbleFill ?? false,
    animations: config.animations ?? true,
    ascii: config.ascii ?? false,
    clipboard: config.clipboard ?? 'auto',
    editor: config.editor,
    keys: config.keys,
    nvimViewer: config.nvimViewer,
    autocompact: agent.compactAt,
    statusline: config.statusline,
    tools: agent.tools.schemas().map(({ name, description }) => ({ name, description }))
  });
  // context hygiene: idle skills/MCP still ride every request; say so once, non-blocking
  {
    const idle = hygieneItems().filter((i) => i.stale);
    if (idle.length && !config.hygieneSnooze) {
      const tok = idle.reduce((a, i) => a + i.tokens, 0);
      out({
        type: 'notice',
        text: uiText(
          `🧹 ${idle.length} 项技能/MCP 已 ≥${hygieneDays} 天未使用，约 ${tok} token 随每次请求携带 · /hygiene 查看或一键关闭`,
          `🧹 ${idle.length} skill(s)/MCP unused for ≥${hygieneDays} days, ~${tok} tokens riding every request · /hygiene to review or close them`
        )
      });
    }
  }
  // started from a directory that no longer exists: the CLI moved to the home directory first
  const rescued = process.env.TANGO_LAUNCH_NOTICE;
  delete process.env.TANGO_LAUNCH_NOTICE; // the tools' children don't need it
  // Started from a directory that no longer exists (`rescued`) and/or resumed a session whose own
  // directory is gone (`movedFrom`): say what happened, and what this session runs in now.
  const movedFrom = opened.movedFrom;
  if (rescued || movedFrom) {
    const what = [rescued, movedFrom && uiText(`会话目录 ${movedFrom} 已不存在`, `the session directory ${movedFrom} no longer exists`)].filter(Boolean).join(uiText('；', '; '));
    let here = '';
    try {
      here = realpathSync(cwd);
    } catch {}
    const tail =
      movedFrom || here === process.cwd()
        ? uiText(`— 本次改用 ${cwd}；/cd <目录> 可切换`, `— using ${cwd} this run; switch with /cd <dir>`)
        : uiText(`— 会话仍在 ${cwd} 里运行，不受影响`, `— the session still runs in ${cwd}, unaffected`);
    out({ type: 'notice', text: `⚠ ${what.replace(/^⚠ /, '')} ${tail}` });
  }
  if (existsSync(cwd)) rememberCwd(cwd);
  else out({ type: 'cwd_missing', cwd, dirs: await cwdChoices() });
  for (const src of opened.resolved.sources) {
    if (src.error) out({ type: 'notice', text: uiText(`⚠ 配置文件已跳过：${src.path}（${src.error}）`, `⚠ Config file skipped: ${src.path} (${src.error})`) });
  }
  askTrust(opened.resolved);

  /** /goal auto-continuation: ask (no tools) whether the goal is done; continue or clear. */
  async function maybeContinueGoal(): Promise<void> {
    if (!goal.text || goal.paused) return;
    if (goal.maxRounds > 0 && goal.rounds >= goal.maxRounds) {
      // pause, don't erase: the standing goal survives so /goal resume (or a bigger max) carries on
      goal.paused = true;
      persistGoal();
      out({ type: 'notice', text: uiText(`目标连续 ${goal.maxRounds} 轮未达成，自动继续已暂停（/goal resume 继续，/goal max N 调整上限，0 为不限）`, `Goal not met after ${goal.maxRounds} rounds; auto-continue paused (/goal resume to carry on, /goal max N to adjust, 0 = unlimited)`) });
      return;
    }
    try {
      const check = await agent.ask(`目标是否已达成？目标：${goal.text}\n只回答 YES 或 NO。`);
      const ans = check.content.filter((b: any) => b.type === 'text').map((b: any) => b.text).join('');
      // the ask may have been aborted or the goal cleared/paused while it was in flight — re-check
      if (!goal.text || goal.paused || check.stopReason === 'aborted' || !ans.trim()) return;
      if (goalAchieved(ans)) {
        out({ type: 'notice', text: uiText(`✓ 目标完成：${goal.text}`, `✓ Goal done: ${goal.text}`) });
        goal.text = null;
        goal.rounds = 0;
        persistGoal();
        return;
      }
    } catch {
      return; // ask failed (aborted/no key): stop auto-continuing
    }
    goal.rounds++;
    out({ type: 'notice', text: uiText(`● goal 自动继续（第 ${goal.rounds}/${goal.maxRounds} 轮）：${goal.text}`, `● goal auto-continue (round ${goal.rounds}/${goal.maxRounds}): ${goal.text}`) });
    enqueue({ id: undefined, cmd: 'prompt', text: goalPrompt(goal.text) });
  }

  /** serialize read-modify-write cycles on config.json (fast-lane commands run concurrently) */
  let configMutex: Promise<void> = Promise.resolve();
  const withConfig = <T>(fn: () => Promise<T>): Promise<T> => {
    const run = configMutex.then(fn, fn);
    // keep the chain alive regardless of failures
    configMutex = run.then(() => undefined, () => undefined);
    return run;
  };

  /**
   * Edit the file user-made permission changes belong in: the project's personal file when
   * there is a project, else the global one. Returns that path and the merged view after.
   */
  const editNearest = (fn: (c: Config) => Config) =>
    withConfig(async () => {
      const project = (await effectiveConfig()).project;
      let path: string;
      if (project) path = updateLocalConfig(project.localRoot, fn);
      else {
        await saveConfig(fn(await loadConfig()));
        path = join(tangoDir(), 'config.json');
      }
      const r = await effectiveConfig();
      if (perm.rules) perm.rules.allow = r.config.permissions?.allow ?? [];
      if (perm.extraDirs) perm.extraDirs.dirs = r.config.extraDirs ?? [];
      return { path, config: r.config };
    });
  const addRules = (rules: string[]) =>
    editNearest((c) => ({ ...c, permissions: { allow: [...new Set([...(c.permissions?.allow ?? []), ...rules])] } }));

  const reply = (cmd: Command, ok: boolean, data?: unknown, error?: string) => {
    if (cmd.id === undefined) return;
    // data rides a failed result too: the content-policy refusal below puts the prompt text
    // there so the UI can hand it back for rephrasing
    out(ok ? { type: 'result', id: cmd.id, ok: true, data } : { type: 'result', id: cmd.id, ok: false, error, data });
  };

  /** The error text a content-policy refusal gets: what happened, and the two ways out. */
  const blockedReply = (e: BlockedError) =>
    `${e.specId} 的内容审查拒绝了这条提问（${e.detail}）。\n` +
    '原文已移出后续上下文（会话文件仍保留，/find 可找回）；原句已放回输入框，改写后重发，或 /model 换一个模型。';

  // ---------- time travel: turns, rewind, undo, redo ----------

  /** one prompt turn: its user-message entry, its last entry, and its pre-turn snapshot */
  function turns(): { entryIndex: number; end: number; ts: string; firstLine: string; hash?: string }[] {
    const indexed = store.indexedEntries();
    const list: { entryIndex: number; end: number; ts: string; firstLine: string; hash?: string }[] = [];
    for (const { entry, index } of indexed) {
      if (entry.kind !== 'message' || entry.message.role !== 'user') continue;
      const first = entry.message.content[0];
      if (!first || first.type !== 'text') continue; // tool-result messages are not turns
      list.push({
        entryIndex: index,
        end: index,
        ts: entry.ts,
        firstLine: first.text.split('\n')[0].slice(0, 80)
      });
    }
    // a checkpoint entry belongs to the turn whose user message precedes it: the
    // snapshot taken BEFORE that turn's first write (state after the previous turn)
    for (const { entry, index } of indexed) {
      if (entry.kind !== 'checkpoint') continue;
      for (let i = list.length - 1; i >= 0; i--) {
        if (list[i].entryIndex < index) {
          if (!list[i].hash) list[i].hash = entry.hash;
          break;
        }
      }
    }
    for (let i = 0; i < list.length; i++)
      list[i].end = (i + 1 < list.length ? list[i + 1].entryIndex : indexed.length) - 1;
    return list;
  }

  let promptInFlight = false;
  /** set while plan mode runs on roles.plan: the model to go back to, and the plan model itself */
  let modelBeforePlan: { prev: string; plan: string } | undefined;
  // idle poll for /send mail (declared here: the callback reads promptInFlight)
  const mailTimer = setInterval(() => {
    if (!promptInFlight) {
      adoptGoalFile(true);
      void receiveMail();
      // a live idle session picks up queued handoff briefs on its own, within ~2s — no need
      // to wait for the user to send a message there (same idle lane as /send mail)
      void mergeInbox();
    }
    void checkSubtasks().catch(() => {}); // runs TaskCompleted checks too; write-backs wait for idle
  }, 2000);
  mailTimer.unref?.();
  // warming state: keep provider prompt caches warm between real prompts (opencode parity).
  // Real activity (a prompt turn) restarts the window; warming itself never extends it.
  const warmingCfg = (() => {
    const w = (config as { warming?: boolean | { interval?: number | 'auto'; duration?: number } }).warming;
    if (!w || w === true) return w ? { intervalMs: 240_000, durationMs: 1_800_000 } : null;
    const intervalSec = w.interval === 'auto' || w.interval === undefined ? 240 : w.interval;
    const durationSec = w.duration ?? 1800;
    if (!(intervalSec > 0) || intervalSec >= durationSec) return null; // nonsense: skip
    return { intervalMs: intervalSec * 1000, durationMs: durationSec * 1000 };
  })();
  let warmLastRealAt = Date.now();
  let warmInFlight = false;
  let warmTimer: NodeJS.Timeout | null = null;
  const stopWarming = () => {
    if (warmTimer) clearTimeout(warmTimer);
    warmTimer = null;
  };
  if (warmingCfg) {
    const tick = () => {
      warmTimer = null;
      const idle = Date.now() - warmLastRealAt;
      if (!promptInFlight && !warmInFlight && idle >= warmingCfg.intervalMs && idle <= warmingCfg.durationMs) {
        warmInFlight = true;
        // ask() rides the full context with no tools and writes nothing to the session —
        // exactly a keep-alive; the response is discarded
        agent
          .ask('（保活）请只回复 OK，不要调用任何工具。', undefined)
          .then((msg) => {
            // cache-miss guard: reads far below input means the cache is gone —
            // stop burning tokens until the next real request
            const usage = msg.usage;
            if (usage && usage.input > 0 && (usage.cacheRead ?? 0) * 2 < usage.input) {
              warmLastRealAt = -Infinity; // halt the window; a real turn_end reopens it
            }
          })
          .catch(() => {})
          .finally(() => {
            warmInFlight = false;
            schedule();
          });
        return;
      }
      schedule();
    };
    const schedule = () => {
      if (warmTimer || promptInFlight) return;
      const idle = Date.now() - warmLastRealAt;
      const next = Math.max(200, Math.min(warmingCfg.intervalMs, warmingCfg.durationMs - idle));
      warmTimer = setTimeout(tick, next);
      warmTimer.unref?.();
    };
    schedule();
  }

  // queue introspection: what's running and what is waiting behind it
  let runningText: string | null = null;
  const queuedTexts: { text: string; images?: string[]; enqueuedAt: number }[] = [];

  /**
   * Drop turns[k..]: restore code to the workspace state at the boundary just
   * before turns[k] ran, then truncate the projection to match.
   *
   * boundary(k) = the last checkpoint logged before turns[k]'s user message
   * (= post-snapshot of turn k-1), falling back to the first checkpoint after
   * it (= turn k's own pre-snapshot) when k is the first writing turn.
   */
  async function rewindToTurn(k: number): Promise<{ ok: true; data: Record<string, unknown> } | { ok: false; error: string }> {
    const list = turns();
    // k == list.length is the redo-to-latest case: drop nothing, keep every turn
    if (k < 0 || k > list.length || list.length === 0) return { ok: false, error: 'nothing to rewind/redo' };
    const dropAll = k === list.length;
    const target = list[dropAll ? list.length - 1 : k];
    const cutEntry = dropAll ? target.end : target.entryIndex - 1;
    let code: { restored?: number; deleted?: string[]; kept?: string[] } = {};
    const cps = store
      .indexedEntries()
      .filter(({ entry }) => entry.kind === 'checkpoint')
      .map(({ entry, index }) => ({ hash: (entry as { hash: string; note?: string }).hash, note: (entry as { note?: string }).note, index }));
    // boundary = the FIRST checkpoint logged at/after the cut: the snapshot taken as the
    // dropped range began, which includes files the user made between turns (C1). When the
    // dropped range had no writes at all, no checkpoint exists there — code is untouched.
    let boundaryIdx = cps.findIndex((cp) => cp.index > target.entryIndex);
    if (!dropAll && boundaryIdx < 0) {
      // the dropped range begins with a no-write turn: fall back to the previous turn's
      // end state; user between-turn files are outside the snapshot system and stay put
      for (let i = 0; i < cps.length; i++) if (cps[i].index < target.entryIndex) boundaryIdx = i;
    }
    if (dropAll) boundaryIdx = cps.length - 1; // redo-to-latest: restore the last known state
    if (boundaryIdx >= 0) {
      const chain = cps.slice(boundaryIdx);
      const later = chain.slice(1).map((c) => c.hash);
      // pair-diff protection: files present in a turn's PRE snapshot but absent from the
      // previous turn's POST snapshot were created BETWEEN turns — by the user, not the
      // agent — so smart delete must never remove them (scope limitation A)
      const protect = new Set<string>();
      for (let i = 1; i < chain.length; i++) {
        const prev = chain[i - 1];
        const cur = chain[i];
        if (prev.note !== 'post' || cur.note === 'post') continue; // post(k) → pre(k+1) pair
        const prevFiles = await snapshotFileList(cwd, prev.hash);
        for (const f of await snapshotFileList(cwd, cur.hash)) {
          if (!prevFiles.has(f)) protect.add(f);
        }
      }
      code = await restoreSnapshot(cwd, chain[0].hash, later, protect);
    }
    await store.rewindTo(cutEntry);
    return { ok: true, data: { codeRestored: boundaryIdx >= 0, turnDropped: k, ...code } };
  }

  /** index of the last turn visible in the current projection (C3: set membership, not length) */
  function lastVisibleTurn(list: ReturnType<typeof turns>): number {
    const entries = store.indexedEntries();
    let R = -1;
    let to = -1;
    for (const { entry, index } of entries) {
      if (entry.kind === 'rewind') {
        R = index;
        to = (entry as { to: number }).to;
      }
    }
    const visible = (i: number) => (R < 0 ? true : i <= to || i > R);
    let last = -1;
    for (let i = 0; i < list.length; i++) if (visible(list[i].entryIndex)) last = i;
    return last;
  }

  /** last raw entry index visible in the current projection (fork's default position) */
  function lastVisibleEntry(): number {
    const entries = store.indexedEntries();
    for (let i = entries.length - 1; i >= 0; i--) {
      const { entry } = entries[i];
      if (entry.kind === 'rewind') {
        const to = (entry as { to: number }).to;
        return Math.max(to, entries.length - 1);
      }
    }
    return entries.length - 1;
  }

  function timeTravel(cmd: Command): Promise<void> | void {
    if (promptInFlight) return reply(cmd, false, undefined, 'a turn is running — interrupt it first');
    const list = turns();
    // visibility predicate shared by timeline flags and lastVisibleTurn (rewind-aware)
    const visibleFn = (() => {
      let R = -1;
      let to = -1;
      for (const { entry, index } of store.indexedEntries()) {
        if (entry.kind === 'rewind') {
          R = index;
          to = (entry as { to: number }).to;
        }
      }
      return (i: number) => (R < 0 ? true : i <= to || i > R);
    })();
    if (cmd.cmd === 'timeline') {
      reply(cmd, true, {
        nodes: list.map((t) => ({
          entryIndex: t.entryIndex, ts: t.ts, firstLine: t.firstLine, hasSnapshot: !!t.hash,
          orphaned: !visibleFn(t.entryIndex)
        }))
      });
      return;
    }
    const last = lastVisibleTurn(list);
    const finish = (r: Awaited<ReturnType<typeof rewindToTurn>>) =>
      r.ok ? reply(cmd, true, r.data) : reply(cmd, false, undefined, r.error);
    if (cmd.cmd === 'rewind') {
      const entryIndex = Number(cmd.entryIndex);
      const k = list.findIndex((t) => t.entryIndex === entryIndex);
      if (k < 0) return reply(cmd, false, undefined, `rewind: no turn at entry ${entryIndex}`);
      // include: true = recover that turn (e.g. an orphaned /find hit): keep it, drop after
      return rewindToTurn(cmd.include === true ? k + 1 : k).then(finish);
    }
    if (cmd.cmd === 'undo') {
      if (last < 0) return reply(cmd, false, undefined, 'nothing to undo');
      return rewindToTurn(last).then(finish);
    }
    if (cmd.cmd === 'redo') {
      // last + 2 == list.length means "restore everything" — a valid redo
      if (last + 2 > list.length) return reply(cmd, false, undefined, 'nothing to redo');
      return rewindToTurn(last + 2).then(finish);
    }
  }

  async function cwdChoices(): Promise<string[]> {
    const sessions = await SessionStore.list(sessionsDir()).catch(() => []);
    return listCwds(sessions.map((s) => s.cwd));
  }

  /** The directory is gone: tell the UI to open the picker. The caller replies with the error. */
  async function missingCwd(): Promise<boolean> {
    if (existsSync(cwd)) return false;
    out({ type: 'cwd_missing', cwd, dirs: await cwdChoices() });
    return true;
  }

  async function handle(cmd: Command): Promise<void> {
    switch (cmd.cmd) {
      case 'prompt': {
        let text = String(cmd.text ?? '');
        const imagePaths = Array.isArray(cmd.images) ? cmd.images.map(String) : [];
        if (!text.trim() && !imagePaths.length) return reply(cmd, false, undefined, 'prompt: empty text');
        await mergeInbox(); // a handoff that arrived while this session was open
        await receiveMail(); // …and any /send mail (the poll only runs while idle)
        // plan instruction rides the system prompt, not the stored user text
        agent.systemSuffix = perm.plan?.on
          ? '\n# Plan mode\n当前处于 plan 模式：只做研究和计划，不要尝试写入或执行修改；产出清晰执行计划，等用户批准后 /plan off 再执行。'
          : undefined;
        try {
          if (await missingCwd()) return reply(cmd, false, undefined, cwdMissingMessage(cwd));
          const images = imagePaths.length ? await loadImages(imagePaths, cwd) : undefined;
          if (images?.length && agent.model.vision !== true) {
            out({
              type: 'notice',
              text: uiText(
                `▣ 当前模型 ${agent.model.id} 未标注视觉能力，图片仍会随消息发送；若接口报错，请 /model 切换支持图片的模型`,
                `▣ The current model ${agent.model.id} is not marked vision-capable; images are still sent with the message. If the API errors, switch to a vision model with /model.`
              )
            });
          }
          // a preset prompt arrives with the short label its UI row should show; the model
          // gets the text either way, and the label replays with the history after a restart
          const display = typeof cmd.display === 'string' && cmd.display.trim() ? String(cmd.display).trim() : undefined;
          const msg = await agent.prompt(
            text,
            (ev) => {
              if (ev.type !== 'done') out({ type: 'stream', event: ev });
            },
            images,
            display
          );
          const blocked = msg.stopReason === 'content_filter';
          if (!(cmd as { auto?: boolean }).auto) reply(cmd, true, {
            stopReason: msg.stopReason ?? 'stop',
            // a refusal: the prompt left the context (the log keeps it); the UI preloads it
            ...(blocked ? { blocked: true, text } : {})
          });
        } catch (e: any) {
          if (!(cmd as { auto?: boolean }).auto) {
            if (e instanceof BlockedError) {
              reply(cmd, false, { blocked: true, text }, blockedReply(e));
            } else {
              reply(cmd, false, undefined, String(e?.message ?? e));
            }
          }
        } finally {
          // an auto-started turn reports its result back to the requester, then the next wake runs
          if (autoTurn) {
            const a = autoTurn;
            autoTurn = null;
            autoFeedback(a);
          }
          // promote the next queued prompt (the interrupt handler drains the queue itself)
          const next = queuedTexts.shift();
          if (next) runningText = next.text;
          else {
            runningText = null;
            promptInFlight = false;
          }
        }
        if (!promptInFlight) void checkSubtasks().catch(() => {});
        if (goal.text) void maybeContinueGoal();
        pumpAuto();
        return;
      }
      case 'usage':
      case 'stats':
      case 'insights': {
        // aggregate over every session log in TANGO_HOME (the log is the truth)
        const byModel = new Map<string, { model: string; requests: number; input: number; output: number; costUsd: number }>();
        const bySession: { id: string; name: string; costUsd: number; messages: number }[] = [];
        let totalCostUsd = 0;
        // cap the scan: huge session dirs must not freeze the event loop for minutes,
        // and a file that vanishes/corrupts between list and open is skipped, not fatal
        const allSessions = await SessionStore.list(sessionsDir());
        for (const summ of allSessions.slice(0, 500)) {
          const st = await SessionStore.open(sessionsDir(), summ.id).catch(() => null);
          if (!st) continue;
          let sessionCost = 0;
          for (const m of st.allMessages()) {
            if (m.role !== 'assistant' || !m.usage) continue;
            const model = pricedModels.find((p) => p.id === m.model) ?? agent.model;
            const cost = costUsd(model, m.usage);
            sessionCost += cost;
            totalCostUsd += cost;
            const row = byModel.get(m.model ?? model.id) ?? { model: m.model ?? model.id, requests: 0, input: 0, output: 0, costUsd: 0 };
            row.requests++;
            row.input += m.usage.input;
            row.output += m.usage.output;
            row.costUsd += cost;
            byModel.set(row.model, row);
          }
          bySession.push({ id: summ.id, name: summ.name ?? '', costUsd: sessionCost, messages: summ.messages });
        }
        const totalTokens = { input: 0, output: 0, cacheRead: 0 };
        for (const m of byModel.values()) {
          totalTokens.input += m.input;
          totalTokens.output += m.output;
        }
        const data = {
          totalCostUsd,
          totalTokens,
          byModel: [...byModel.values()].sort((a, b) => b.costUsd - a.costUsd),
          bySession: bySession.sort((a, b) => b.costUsd - a.costUsd),
          since: undefined as string | undefined
        };
        const esc = (t: string) => t.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        if (cmd.cmd === 'insights') {
          const maxCost = Math.max(...data.bySession.map((x) => x.costUsd), 1);
          const rows = (title: string, rowsHtml: string) => `<h2>${title}</h2><table>${rowsHtml}</table>`;
          const html = `<!doctype html><meta charset="utf-8"><title>tango insights</title><style>body{font-family:ui-sans-serif,system-ui;margin:2em auto;max-width:52em;padding:0 1em;line-height:1.5}h1,h2{color:#333}table{border-collapse:collapse;width:100%;margin-bottom:1.5em}td,th{border-bottom:1px solid #ddd;padding:6px 10px;text-align:left}td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}.bar{background:#6b8dd6;height:10px}</style>
<h1>tango 使用报告</h1><p>总花费 <b>$${totalCostUsd.toFixed(4)}</b> · 会话数 ${data.bySession.length}</p>
${rows('按模型', '<tr><th>模型</th><th class=num>请求</th><th class=num>输入 tok</th><th class=num>输出 tok</th><th class=num>花费</th></tr>' + data.byModel.map((m) => `<tr><td>${esc(m.model)}</td><td class=num>${m.requests}</td><td class=num>${m.input}</td><td class=num>${m.output}</td><td class=num>$${m.costUsd.toFixed(4)}</td></tr>`).join(''))}
${rows('按会话', '<tr><th>会话</th><th>名称</th><th class=num>消息</th><th class=num>花费</th><th></th></tr>' + data.bySession.map((x) => `<tr><td>${shortId(x.id)}</td><td>${x.name || ''}</td><td class=num>${x.messages}</td><td class=num>$${x.costUsd.toFixed(4)}</td><td><div class=bar style="width:${Math.round((x.costUsd / maxCost) * 100)}px"></div></td></tr>`).join(''))}`;
          const { writeFile: wf } = await import('node:fs/promises');
          const exportsDir = join(tangoDir(), 'exports');
          await (await import('node:fs/promises')).mkdir(exportsDir, { recursive: true });
          const path = join(exportsDir, `tango-insights-${new Date().toISOString().slice(0, 10)}.html`);
          await wf(path, html, 'utf8');
          reply(cmd, true, { path });
          return;
        }
        reply(cmd, true, data);
        return;
      }
      case 'set_autocompact': {
        // accepts a fraction (0.5), a percent (50), or 'off'; anything else is refused
        const raw = cmd.value;
        let value: number;
        if (raw === 'off' || raw === 0) value = 0;
        else if (typeof raw === 'number' && raw > 0 && raw < 1) value = raw;
        else if (typeof raw === 'number' && Number.isInteger(raw) && raw >= 1 && raw <= 100) value = raw / 100;
        else if (typeof raw === 'string' && /^\d+(\.\d+)?%?$/.test(raw)) {
          const n = parseFloat(raw.replace('%', ''));
          value = raw.endsWith('%') || n >= 1 ? n / 100 : n;
        } else return reply(cmd, false, undefined, 'autocompact: use a fraction (0.5), percent (50 / 50%) or "off"');
        agent.compactAt = value;
        await saveConfig({ ...(await loadConfig()), autocompact: value === 0 ? 'off' : value });
        reply(cmd, true, { autocompact: value });
        return;
      }
      case 'init': {
        const { readFile: rf3, writeFile: wf3, readdir: rd3 } = await import('node:fs/promises');
        const agentsPath = join(cwd, 'AGENTS.md');
        try {
          await rf3(agentsPath);
          if (cmd.force !== true) return reply(cmd, false, undefined, 'AGENTS.md already exists — /init --force to append a tango section');
        } catch {}
        // toolchain detection from marker files
        const markers: [string, string][] = [
          ['package.json', 'Node/TypeScript (npm)'],
          ['Cargo.toml', 'Rust (cargo)'],
          ['pyproject.toml', 'Python (uv/pip)'],
          ['go.mod', 'Go'],
          ['pom.xml', 'Java (Maven)'],
          ['requirements.txt', 'Python (pip)']
        ];
        const found: string[] = [];
        let pkgName = '';
        for (const [file, label] of markers) {
          try {
            await rf3(join(cwd, file));
            found.push(label);
            if (file === 'package.json') {
              try {
                pkgName = JSON.parse(await rf3(join(cwd, file), 'utf8')).name ?? '';
              } catch {}
            }
          } catch {}
        }
        // shallow directory tree (depth 2, max 40 entries)
        const tree: string[] = [];
        const walk = async (dir: string, depth: number) => {
          if (depth > 2 || tree.length > 40) return;
          let entries: string[] = [];
          try {
            entries = (await rd3(dir)).filter((e) => !e.startsWith('.') && e !== 'node_modules' && e !== 'target').sort();
          } catch { return; }
          for (const e of entries.slice(0, 20)) {
            tree.push(`${'  '.repeat(depth)}- ${e}`);
            await walk(join(dir, e), depth + 1);
          }
        };
        await walk(cwd, 0);
        const body = `# AGENTS.md${pkgName ? ` — ${pkgName}` : ''}\n\n> 由 /init 生成 — 请按项目实际情况补全。tango 每次请求自动读取本文件。\n\n## 项目结构\n\n${tree.join('\n') || '（空目录）'}\n\n## 工具链\n\n${found.map((f) => `- ${f}`).join('\n') || '- 未识别（手工补充）'}\n\n## 约定\n\n- （构建/测试命令，例如 npm test）\n- （代码风格、目录约定）\n- （禁区：不要改的文件/目录）\n`;
        if (cmd.force === true) {
          const prev = await rf3(agentsPath, 'utf8').catch(() => '');
          await wf3(agentsPath, prev + '\n' + body, 'utf8');
        } else {
          await wf3(agentsPath, body, 'utf8');
        }
        reply(cmd, true, { path: agentsPath });
        return;
      }
      case 'doctor': {
        const checks = await runDoctor({ cwd, model: agent.model, config });
        reply(cmd, true, { checks });
        return;
      }
      case 'snapshot': {
        // /snapshot [size|prune [7d | <N>d | all | <id>]]: the tar-snapshot dir per session, and its cleanup
        const action = String(cmd.action ?? 'size');
        if (action === 'prune') {
          const arg = String(cmd.arg ?? '').trim();
          const days = /^(\d+)d$/i.exec(arg);
          const opts = arg === 'all'
            ? { all: true }
            : days
              ? { minIdleMs: Number(days[1]) * 86_400_000 }
              : arg
                ? { session: arg }
                : {}; // bare prune: the automatic policy's line
          try {
            const { removed, freedBytes, kept } = await pruneSnapshots({ ...opts, keep: store.id });
            reply(cmd, true, {
              dir: snapshotsDir(),
              current: store.id,
              removed,
              freedBytes,
              kept,
              // the line that was drawn: 7 days for a bare prune, N for "<N>d, 0 for all or a named session
              staleDays: opts.session || opts.all ? 0 : (opts.minIdleMs ?? STALE_SESSION_MS) / 86_400_000,
            });
          } catch (e) {
            return reply(cmd, false, undefined, `snapshot prune: ${(e as Error).message}`);
          }
          return;
        }
        if (action !== 'size') return reply(cmd, false, undefined, `snapshot: unknown action "${action}" (size | prune)`);
        const inventory = snapshotInventory();
        const summaries = await SessionStore.list(sessionsDir(), { includeEmpty: true }).catch(() => []);
        const now = Date.now();
        const sessions = inventory.map((s) => {
          const meta = summaries.find((m) => m.id === s.id);
          return { ...s, idleMs: Math.max(0, now - s.mtimeMs), cwd: meta?.cwd, name: meta?.name, topic: meta?.topic };
        });
        reply(cmd, true, {
          dir: snapshotsDir(),
          sessions,
          totalBytes: sessions.reduce((a, s) => a + s.bytes, 0),
          staleDays: STALE_SESSION_MS / 86_400_000,
        });
        return;
      }
      case 'debug_zip': {
        // offline diagnostics bundle: doctor + sanitized config + session inventory (names only)
        const { mkdtemp: mk2, writeFile: wf4, readdir: rd4, rm: rm2 } = await import('node:fs/promises');
        const { tmpdir } = await import('node:os');
          const tmp = await mk2(join(tmpdir(), 'tango-debug-'));
        try {
          const cfg = await loadConfig();
          const doctor = {
            version: VERSION,
            protocol: PROTOCOL,
            node: process.version,
            platform: process.platform,
            cwd,
            sessionId: store.id,
            config: (() => {
              const c = { ...(cfg as Record<string, unknown>) };
              if (c.feishuWebhook) c.feishuWebhook = '[REDACTED]';
              return c;
            })(),
            sessions: (await SessionStore.list(sessionsDir())).map((x) => ({ id: x.id, createdAt: x.createdAt, messages: x.messages, cwd: x.cwd, name: x.name }))
          };
          await wf4(join(tmp, 'doctor.json'), JSON.stringify(doctor, null, 2), 'utf8');
          const stamp = new Date().toISOString().slice(0, 10);
          const zipPath = join(cwd, `tango-debug-${stamp}.zip`);
          const z = spawnSync('zip', ['-j', '-q', zipPath, join(tmp, 'doctor.json')], { encoding: 'utf8' });
          if (z.status !== 0) {
            // no zip: fall back to copying the report next to the project
            const fallback = join(cwd, `tango-debug-${stamp}.json`);
            await wf4(fallback, JSON.stringify(doctor, null, 2), 'utf8');
            reply(cmd, true, { path: fallback, format: 'json' });
            return;
          }
          reply(cmd, true, { path: zipPath, format: 'zip' });
          return;
        } finally {
          await rm2(tmp, { recursive: true, force: true });
        }
      }
      case 'subtask': {
        // a subagent: a bg task whose final summary is written back into the main session
        const prompt = String(cmd.prompt ?? '');
        if (!prompt.trim()) return reply(cmd, false, undefined, 'subtask: empty prompt');
        const veto = await agent.events.emit('subagent_start', { agentType: 'subtask', description: prompt });
        if (veto && veto.block) return reply(cmd, false, undefined, `subtask blocked by hook: ${veto.reason}`);
        try {
          const roles = (await effectiveConfig()).config.roles;
          const task = await startBgTask({
            prompt: `${prompt}\n\n（你是子代理：在当前目录独立完成这个小任务，最后一句话总结你做了什么。）`,
            name: String(cmd.name ?? ''),
            roleModel: roles?.subagent,
            mainCwd: cwd,
            currentModel: agent.model.id,
            parent: store.id
          });
          subagentPrompts.set(task.id, prompt);
          reply(cmd, true, { task });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'agents_show': {
        const cfg0 = (await effectiveConfig()).config;
        const custom = Array.isArray(cfg0.subAgents) ? cfg0.subAgents : [];
        reply(cmd, true, {
          roles: cfg0.roles ?? {},
          driver: agent.model.id,
          subAgents: allSubAgents(custom).map((d) => ({ name: d.name, readonly: !!d.readonly, model: d.model ?? '', description: d.description ?? '' }))
        });
        return;
      }
      case 'agents_set': {
        const role = String(cmd.role ?? '');
        const modelId = String(cmd.model ?? '');
        if (!['driver', 'subagent', 'longContext', 'plan'].includes(role)) {
          return reply(cmd, false, undefined, 'agents_set: role must be driver | subagent | longContext | plan');
        }
        const models = await loadModels();
        const found = models.find((m) => m.id === modelId);
        if (!found) return reply(cmd, false, undefined, `agents_set: unknown model "${modelId}"`);
        const cfg0 = await loadConfig();
        const roles = { ...(cfg0.roles ?? {}), [role]: modelId };
        await saveConfig({ ...cfg0, roles });
        if (role === 'driver') void agent.setModel(found); // the driver takes effect immediately
        reply(cmd, true, { roles });
        return;
      }
      case 'mcp_add': {
        // a catalog server goes into the global config (project files need trust; this is the user's own choice)
        const id = String(cmd.name ?? '').trim().toLowerCase();
        const entry = MCP_CATALOG.find((c) => c.id === id || c.name.toLowerCase() === id);
        if (!entry) return reply(cmd, false, undefined, `mcp_add: not in the catalog (${MCP_CATALOG.map((c) => c.id).join(', ')})`);
        const cfg = await loadConfig();
        const mcpServers = { ...(cfg.mcpServers ?? {}) };
        if (mcpServers[entry.id]) return reply(cmd, false, undefined, `mcp "${entry.id}" is already configured`);
        mcpServers[entry.id] = entry.spec;
        await saveConfig({ ...cfg, mcpServers });
        reply(cmd, true, { added: entry.id, auth: entry.auth });
        return;
      }
      case 'plugins_list': {
        reply(cmd, true, { plugins: loadPluginHooks().plugins });
        return;
      }
      case 'mcp_list': {
        reply(cmd, true, {
          servers: mcpServers.map((s) => ({ name: s.name, connected: s.connected, target: s.target, ...(s.lastError ? { error: s.lastError } : {}) })),
          catalog: MCP_CATALOG
        });
        return;
      }
      case 'bg': {
        const prompt = String(cmd.prompt ?? '');
        if (!prompt.trim()) return reply(cmd, false, undefined, 'bg: empty prompt');
        const veto = await agent.events.emit('task_created', { agentType: 'bg', description: prompt });
        if (veto && veto.block) return reply(cmd, false, undefined, `bg blocked by hook: ${veto.reason}`);
        try {
          const roles = (await effectiveConfig()).config.roles;
          const roleModel = cmd.long === true ? roles?.longContext : roles?.subagent;
          const task = await startBgTask({
            prompt,
            name: String(cmd.name ?? ''),
            roleModel,
            mainCwd: cwd,
            currentModel: agent.model.id
          });
          bgWatch.push({ taskId: task.id, prompt });
          reply(cmd, true, { task });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'tasks': {
        const tasks = await reconcileTasks();
        reply(cmd, true, {
          tasks: tasks.map((t) => ({
            id: t.id, name: t.name, status: t.status, model: t.model,
            prompt: t.prompt.length > 60 ? t.prompt.slice(0, 60) + '…' : t.prompt,
            worktree: t.worktree, sessionId: t.sessionId,
            startedAt: t.startedAt, endedAt: t.endedAt
          }))
        });
        return;
      }
      case 'stop_task': {
        try {
          // "task" names the task; "id" is the request's own (an older client sent it there instead)
          const t = await stopTask(String(cmd.task ?? cmd.id ?? ''), cwd);
          reply(cmd, true, { task: { id: t.id, status: t.status } });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'worktree_create': {
        try {
          const entry = await worktreeCreate(cwd, String(cmd.name ?? ''), cmd.base ? String(cmd.base) : undefined);
          reply(cmd, true, entry);
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'worktree_list':
        reply(cmd, true, { worktrees: await worktreeList() });
        return;
      case 'worktree_remove': {
        try {
          await worktreeRemove(cwd, String(cmd.name ?? ''), cmd.force === true);
          reply(cmd, true, { removed: cmd.name });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'worktree_merge': {
        try {
          const r = await worktreeMerge(cwd, String(cmd.name ?? ''));
          reply(cmd, true, r);
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'loop': {
        if (cmd.off === true) {
          stopLoop();
          reply(cmd, true, { loop: null });
          return;
        }
        const everySec = Number(cmd.everySec ?? 0);
        const prompt = String(cmd.prompt ?? '');
        const min = process.env.TANGO_TEST_LOOP_FLOOR ? Number(process.env.TANGO_TEST_LOOP_FLOOR) : 10;
        if (!prompt.trim()) return reply(cmd, false, undefined, 'loop: empty prompt');
        if (!Number.isFinite(everySec) || everySec < min) {
          return reply(cmd, false, undefined, `loop: interval must be ≥ ${min}s`);
        }
        stopLoop();
        loop.everySec = everySec;
        loop.prompt = prompt;
        // one tick at a time: the next timer arms only after this prompt settles,
        // so slow turns never overlap (C2) and interrupts stay effective
        const tick = () => {
          if (!loop.prompt) return;
          enqueue({ id: undefined, cmd: 'prompt', text: loop.prompt });
          // arm after the queue drains this tick (best-effort: watch the queue tail)
          const arm = () => {
            if (!loop.prompt) return;
            loop.timer = setTimeout(tick, loop.everySec * 1000);
            loop.timer.unref?.();
          };
          queue = queue.then(arm, arm);
        };
        loop.timer = setTimeout(tick, 10); // first run promptly
        loop.timer.unref?.();
        reply(cmd, true, { loop: prompt, everySec });
        return;
      }
      case 'goal': {
        const sub = String(cmd.text ?? cmd.op ?? '');
        if (sub === 'off' || sub === 'pause' || sub === 'resume') {
          if (sub === 'off') goal.text = null;
          persistGoal();
          if (sub === 'resume') {
            goal.paused = false;
            goal.rounds = 0;
          }
          if (sub === 'pause') goal.paused = true;
          reply(cmd, true, { goal: goal.text, paused: goal.paused, maxRounds: goal.maxRounds });
          return;
        }
        if (/^max \d+$/.test(sub)) {
          const n = parseInt(sub.slice(4), 10);
          if (!Number.isFinite(n) || n < 0 || n > 50) return reply(cmd, false, undefined, 'goal max: 0-50 (0 = unlimited)');
          goal.maxRounds = n;
          goal.rounds = 0;
          goal.paused = false;
          persistGoal();
          reply(cmd, true, { goal: goal.text, maxRounds: n });
          return;
        }
        if (!sub.trim()) {
          reply(cmd, true, { goal: goal.text, paused: goal.paused, rounds: goal.rounds, maxRounds: goal.maxRounds });
          return;
        }
        goal.text = sub.trim();
        goal.rounds = 0;
        goal.paused = false;
        persistGoal();
        reply(cmd, true, { goal: goal.text, maxRounds: goal.maxRounds });
        return;
      }
      case 'skills': {
        const { discoverSkills } = await import('./core/context.js');
        const found = await discoverSkills(cwd);
        reply(cmd, true, {
          skills: found.map((sk) => ({
            name: sk.name,
            description: sk.description,
            path: sk.path,
            scope: sk.path.startsWith(tangoDir()) ? 'global' : 'project'
          }))
        });
        return;
      }
      case 'memory': {
        const { readFile: rf5 } = await import('node:fs/promises');
        const path = join(tangoDir(), 'AGENTS.md');
        let text = '';
        try {
          text = await rf5(path, 'utf8');
        } catch {}
        reply(cmd, true, { text, path });
        return;
      }
      case 'remember': {
        const line = String(cmd.text ?? '').trim();
        if (!line) return reply(cmd, false, undefined, 'remember: empty text');
        const { appendFile: af, mkdir: mk3, writeFile: wf5, readFile: rf5 } = await import('node:fs/promises');
        const path = join(tangoDir(), 'AGENTS.md');
        await mk3(tangoDir(), { recursive: true });
        let prefix = '';
        try {
          const prev = await rf5(path, 'utf8');
          if (!prev.includes('# Tango memory') && !prev.endsWith('\n')) prefix = '\n';
        } catch {
          await wf5(path, '# Tango memory\n\n', 'utf8');
        }
        await af(path, `${prefix}- ${line}\n`, 'utf8');
        reply(cmd, true, { remembered: line, path });
        return;
      }
      case 'review':
      case 'security_review': {
        const paths = Array.isArray(cmd.paths) ? cmd.paths.map(String) : ['.'];
        const ctx0 = { cwd, signal: new AbortController().signal };
        const unstaged = resultText(await diffTool.execute({ paths, staged: false }, ctx0));
        const staged = resultText(await diffTool.execute({ paths, staged: true }, ctx0));
        const diffText = unstaged === '(no diff for those paths)' && staged === '(no diff for those paths)'
          ? unstaged
          : [staged === '(no diff for those paths)' ? '' : staged, unstaged === '(no diff for those paths)' ? '' : unstaged].filter(Boolean).join('\n');
        if (diffText === '(no diff for those paths)') {
          reply(cmd, true, { text: '工作区干净 — 没有可审查的改动', done: true, reviewed: false });
          return;
        }
        const instructions =
          cmd.cmd === 'review'
            ? '你是资深代码评审。审查以下工作区 diff：找出正确性问题（逻辑错误、边界、错误处理）、可读性问题与测试缺口。按 严重度 排序列出发现，每条给出文件:行 与修复建议；没有实质问题就明说。用中文。'
            : '你是安全评审专家。审查以下工作区 diff：找出注入、路径穿越、命令注入、密钥泄露、越权与不安全的依赖变更。按 严重度 排序列出，每条给出文件:行 与修复建议；没有风险就明说。用中文。';
        const text = `${instructions}\n\n<diff>\n${diffText.slice(0, 60_000)}\n</diff>`;
        if (await missingCwd()) return reply(cmd, false, undefined, cwdMissingMessage(cwd));
        try {
          const msg = await agent.prompt(text, (ev) => { if (ev.type !== 'done') out({ type: 'stream', event: ev }); });
          reply(cmd, true, { done: true, reviewed: true, stopReason: msg.stopReason ?? 'stop' });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'set_effort': {
        // the levels differ per model (reasoning.ts): offer what this one takes, refuse the rest
        const raw = String(cmd.level ?? 'off').trim().toLowerCase();
        const efforts = effortsFor(agent.model);
        if (raw !== 'off' && !efforts.includes(raw)) {
          return reply(
            cmd,
            false,
            undefined,
            efforts.length
              ? `effort "${raw}": ${agent.model.id} takes ${efforts.join(' | ')} | off`
              : `effort "${raw}": ${agent.model.id} has no effort levels (only off)`
          );
        }
        agent.effort = raw === 'off' ? undefined : raw;
        // remember per model so /restart (and new sessions) keep the level in force
        const cfgE = await loadConfig();
        const mapE = { ...cfgE.efforts };
        if (raw === 'off') delete mapE[agent.model.id];
        else mapE[agent.model.id] = raw;
        await saveConfig({ ...cfgE, efforts: mapE });
        reply(cmd, true, { effort: agent.effort ?? 'off', efforts });
        return;
      }
      case 'set_plan': {
        perm.plan = perm.plan ?? { on: false };
        const was = perm.plan.on;
        perm.plan.on = cmd.on === true;
        // roles.plan: plan mode thinks with its own model; leaving plan restores the one before it
        // (unless the user picked another model meanwhile). Not saved as the default.
        let note: string | undefined;
        if (perm.plan.on && !was) {
          const planId = (await effectiveConfig()).config.roles?.plan;
          if (planId && planId !== agent.model.id) {
            const found = (await loadModels()).find((m) => m.id === planId);
            if (found) {
              modelBeforePlan = { prev: agent.model.id, plan: found.id };
              agent.setModel(found);
            } else note = `roles.plan: unknown model "${planId}", staying on ${agent.model.id}`;
          }
        } else if (!perm.plan.on && was && modelBeforePlan) {
          const back = modelBeforePlan;
          modelBeforePlan = undefined;
          const found = agent.model.id === back.plan ? (await loadModels()).find((m) => m.id === back.prev) : undefined;
          if (found) agent.setModel(found);
        }
        reply(cmd, true, {
          plan: perm.plan.on,
          model: agent.model.id,
          contextWindow: agent.model.contextWindow ?? 128_000,
          ...(note ? { warning: note } : {})
        });
        return;
      }
      case 'cd': {
        const dir = expandHome(String(cmd.dir ?? '').trim());
        const target = resolve(cwd, dir);
        const { statSync } = await import('node:fs');
        let isDir = false;
        try {
          isDir = statSync(target).isDirectory();
        } catch {}
        if (!isDir) return reply(cmd, false, undefined, `cd: not a directory: ${target}`);
        cwd = target;
        rememberCwd(target);
        await agent.setCwd(target);
        // rules follow the directory: load the new one's now, and ask for trust if it wants it
        await refreshLiveRules();
        askTrust(await effectiveConfig());
        await store.append({ kind: 'meta', id: store.id, createdAt: store.meta()?.createdAt ?? new Date().toISOString(), cwd: target, name: store.meta()?.name });
        // the TUI footer shows `dir:branch`: report the branch of the new cwd ('' outside git)
        const branch = String(spawnSync('git', ['rev-parse', '--abbrev-ref', 'HEAD'], { cwd: target, encoding: 'utf8' }).stdout ?? '').trim();
        reply(cmd, true, { cwd: target, branch });
        return;
      }
      case 'version': {
        // /version: what is running. The install root is this package (dist/..); its git commit is
        // only there for a source checkout, release bundles have no .git
        const root = join(dirname(fileURLToPath(import.meta.url)), '..');
        const git = (...a: string[]) => {
          const r = spawnSync('git', ['-C', root, ...a], { encoding: 'utf8' });
          return r.status === 0 ? String(r.stdout).trim() : '';
        };
        const commit = existsSync(join(root, '.git')) ? git('log', '-1', '--format=%h %cs') : '';
        const dirty = commit ? git('status', '--porcelain', '--untracked-files=no') !== '' : false;
        reply(cmd, true, {
          version: VERSION,
          protocol: PROTOCOL,
          commit: commit || null,
          dirty,
          node: process.version,
          platform: `${process.platform}-${process.arch}`,
          root,
          model: agent.model.id
        });
        return;
      }
      case 'pwd': {
        reply(cmd, true, { cwd });
        return;
      }
      case 'git_state': {
        // the TUI idle rule's commit/push labels: cheap read-only git questions
        const g = (...a: string[]) => spawnSync('git', ['-C', cwd, ...a], { encoding: 'utf8' });
        if (g('rev-parse', '--is-inside-work-tree').status !== 0) {
          return reply(cmd, true, { inside: false, dirty: false, ahead: null, branch: '', sig: null });
        }
        const status = String(g('status', '--porcelain').stdout ?? '');
        const dirty = status.trim().length > 0;
        // sig fingerprints the working tree: the TUI compares it across a /commit turn, and
        // an unchanged tree means the model found nothing of this work to commit — the idle
        // rule's commit label then retires until the tree changes (other sessions' WIP alone
        // is not something the button should keep advertising)
        const sig = createHash('sha1').update(status).digest('hex').slice(0, 16);
        // ahead = commits on HEAD the upstream does not have; null when there is no upstream
        const aheadRun = g('rev-list', '--count', '@{upstream}..HEAD');
        const ahead = aheadRun.status === 0 ? Number(String(aheadRun.stdout ?? '').trim() || 0) : null;
        const branch = String(g('rev-parse', '--abbrev-ref', 'HEAD').stdout ?? '').trim();
        reply(cmd, true, { inside: true, dirty, ahead, branch, sig });
        return;
      }
      case 'git_commit': {
        // /commit <message>: everything in the working tree, new files included
        const message = String(cmd.message ?? '').trim();
        if (!message) return reply(cmd, false, undefined, 'commit: empty message — /commit <message>');
        const add = spawnSync('git', ['-C', cwd, 'add', '-A'], { encoding: 'utf8' });
        if (add.status !== 0) return reply(cmd, false, undefined, `commit: git add -A: ${String(add.stderr ?? '').trim().slice(0, 300)}`);
        const c = spawnSync('git', ['-C', cwd, 'commit', '-m', message], { encoding: 'utf8' });
        if (c.status !== 0) {
          return reply(cmd, false, undefined, `commit: ${String(c.stderr || c.stdout || '').trim().slice(0, 400)}`);
        }
        const short = String(spawnSync('git', ['-C', cwd, 'rev-parse', '--short', 'HEAD'], { encoding: 'utf8' }).stdout ?? '').trim();
        reply(cmd, true, { short, message });
        return;
      }
      case 'shell': {
        // !cmd: run a command in the local shell — user-initiated, no model turn, no permission
        // gate (they typed it themselves). Output and exit code come back for the chat to show.
        const command = String(cmd.command ?? '').trim();
        if (!command) return reply(cmd, false, undefined, 'shell: empty command');
        const shell = shellInvocation(command);
        const child = spawn(shell.file, shell.args, { cwd, env: childEnv(), stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
        let out = '';
        const push = (b: Buffer) => { out += b.toString(); };
        child.stdout?.on('data', push);
        child.stderr?.on('data', push);
        const timer = setTimeout(() => { try { child.kill('SIGKILL'); } catch {} out += '\n[killed after 120s]'; }, 120_000);
        child.on('error', (e) => { clearTimeout(timer); reply(cmd, false, undefined, `shell: ${e.message}`); });
        child.on('close', (code) => {
          clearTimeout(timer);
          if (out.length > 200_000) out = out.slice(0, 200_000) + '\n[output truncated]';
          reply(cmd, true, { output: out, code: code ?? -1 });
        });
        return;
      }
      case 'git_push': {
        // network work: async, so a slow push never freezes the stream
        const child = spawn('git', ['-C', cwd, 'push'], { stdio: ['ignore', 'pipe', 'pipe'] });
        let out = '';
        let err = '';
        child.stdout?.on('data', (d) => (out += String(d)));
        child.stderr?.on('data', (d) => (err += String(d)));
        child.on('error', (e) => reply(cmd, false, undefined, `push: ${e.message}`));
        child.on('close', (code) => {
          if (code === 0) reply(cmd, true, { pushed: true });
          else reply(cmd, false, undefined, `push: ${(err || out).trim().slice(0, 400)}`);
        });
        return;
      }
      case 'cwds': {
        reply(cmd, true, { dirs: await cwdChoices() });
        return;
      }
      case 'add_dir': {
        const dir = String(cmd.dir ?? '').trim();
        const target = resolve(cwd, dir);
        const { statSync } = await import('node:fs');
        let isDir = false;
        try {
          isDir = statSync(target).isDirectory();
        } catch {}
        if (!isDir) return reply(cmd, false, undefined, `add_dir: not a directory: ${target}`);
        // the project's personal file when there is one: an extra root is about this project
        try {
          const { path, config: c1 } = await editNearest((c) => ({ ...c, extraDirs: [...new Set([...(c.extraDirs ?? []), target])] }));
          reply(cmd, true, { extraDirs: c1.extraDirs ?? [], path });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'config_show': {
        // the merged view this session would load now, plus which files it came from
        const r = await effectiveConfig();
        reply(cmd, true, {
          config: r.config,
          path: join(sessionsDir(), '..', 'config.json'),
          sources: r.sources.map((x) => ({ scope: x.scope, path: x.path, exists: x.exists, ignored: x.ignored, error: x.error })),
          line: describeSources(r)
        });
        return;
      }
      case 'import': {
        // map other agents' allowed-tools into our rule grammar; unmappable → reported
        const source = String(cmd.source ?? '');
        const rawEntries: { raw: string }[] = [];
        const { readFile: rf2 } = await import('node:fs/promises');
        const { homedir } = await import('node:os');
        let rawJson = '';
        try {
          if (source === 'claude-code') rawJson = await rf2(join(cwd, '.claude', 'settings.json'), 'utf8');
          else if (source === 'grok') rawJson = await rf2(join(homedir(), '.grok', 'settings.json'), 'utf8');
          else if (source === 'codex') {
            // config.toml: no TOML parser dependency — a loose scan for trusted command entries
            const tomlPath = cmd.path ? resolve(cwd, String(cmd.path)) : join(homedir(), '.codex', 'config.toml');
            const toml = await rf2(tomlPath, 'utf8');
            // section-aware: only command entries under trusted-command sections — a bare
            // global scan would import [mcp_servers.x] launch commands as bash allow rules
            const cmds: string[] = [];
            let inTrusted = false;
            for (const line of toml.split('\n')) {
              const sec = /^\s*\[+([^\]]+)\]+/.exec(line);
              if (sec) {
                inTrusted = /trusted/i.test(sec[1]);
                continue;
              }
              const cmd = inTrusted ? /^\s*command\s*=\s*"([^"]+)"/.exec(line) : null;
              if (cmd) cmds.push(cmd[1]);
            }
            const imported0: string[] = [];
            const skipped0: { raw: string; reason: string }[] = [];
            for (const c of cmds) {
              const p = parseRule(`bash:${c}`);
              if (p.ok) imported0.push(`bash:${c}`);
              else skipped0.push({ raw: `command = "${c}"`, reason: p.error });
            }
            if (!cmds.length) skipped0.push({ raw: tomlPath, reason: 'no trusted command entries found' });
            const addedT = await addRules(imported0).catch((e: any) => String(e?.message ?? e));
            if (typeof addedT === 'string') return reply(cmd, false, undefined, addedT);
            reply(cmd, true, { imported: imported0, skipped: skipped0, path: addedT.path });
            return;
          }
          else return reply(cmd, false, undefined, `import: unknown source "${source}" (claude-code | grok | codex)`);
          const parsed = JSON.parse(rawJson);
          for (const e of parsed?.permissions?.allow ?? []) rawEntries.push({ raw: String(e) });
        } catch (e: any) {
          return reply(cmd, false, undefined, `import ${source}: ${e?.message ?? e}`);
        }
        const imported: string[] = [];
        const skipped: { raw: string; reason: string }[] = [];
        for (const { raw } of rawEntries) {
          // Tool(Args) and bare Tool forms
          const m = /^(\w+)\((.*)\)$/.exec(raw);
          const tool = m ? m[1] : raw;
          const arg = m ? m[2] : '';
          const snake = tool.replace(/(?<=[a-z0-9])([A-Z])/g, '_$1').toLowerCase();
          if (m && (tool === 'Bash' || tool === 'bash')) {
            const cmdPrefix = arg.replace(/:?\*$/, '').split(':')[0].trim();
            if (cmdPrefix) imported.push(`bash:${cmdPrefix}`);
            else skipped.push({ raw, reason: 'no command prefix' });
          } else if (m && ['Write', 'Edit', 'write', 'edit'].includes(tool)) {
            const raw0 = arg.replace(/[*]+$/, '').split('**')[0].replace(/[/]+$/, '');
            const p = raw0.startsWith('~/') ? join(homedir(), raw0.slice(2)) : raw0;
            if (p && !p.includes('*')) imported.push(`path:${p}`);
            else skipped.push({ raw, reason: 'wildcard path not representable' });
          } else if (!m || !arg) {
            // bare tool name → tool rule if we have that tool
            if (buildTools().get(snake)) imported.push(`tool:${snake}`);
            else skipped.push({ raw, reason: `no matching tool "${snake}"` });
          } else {
            skipped.push({ raw, reason: 'unsupported shape' });
          }
        }
        const addedI = await addRules(imported).catch((e: any) => String(e?.message ?? e));
        if (typeof addedI === 'string') return reply(cmd, false, undefined, addedI);
        reply(cmd, true, { imported, skipped, path: addedI.path });
        return;
      }
      case 'permissions_list':
      case 'permissions_add':
      case 'permissions_remove': {
        // rules live in three layers; the live list is their union (perm.rules mirrors it)
        const label: Record<string, string> = { global: '全局', project: '项目共享', local: '个人' };
        if (cmd.cmd === 'permissions_list') {
          const r = await effectiveConfig();
          const scopes = new Map<string, string>();
          for (const src of r.sources) {
            const { cfg } = await readLayerJson(src.path);
            const untrusted = src.ignored.some((i) => i.key === 'permissions' && i.why === 'untrusted');
            for (const rule of cfg?.permissions?.allow ?? []) if (!scopes.has(rule)) scopes.set(rule, untrusted ? `${label[src.scope]} · 未信任，未生效` : label[src.scope]);
          }
          reply(cmd, true, { allow: [...scopes].map(([rule, scope]) => ({ rule, note: `[${scope}] ${ruleNote(rule)}`, scope })) });
          return;
        }
        const raw = String(cmd.rule ?? '').trim();
        try {
          if (cmd.cmd === 'permissions_add') {
            const p = parseRule(raw);
            if (!p.ok) throw new Error(p.error);
            // personal to this project when there is one (Claude Code's settings.local.json)
            const { path, config: c1 } = await addRules([raw]);
            return reply(cmd, true, { allow: c1.permissions?.allow ?? [], path });
          }
          // remove from whichever writable layer holds it; the shared file is the repo's to edit
          const drop = (c: Config): Config => ({ ...c, permissions: { allow: (c.permissions?.allow ?? []).filter((x: string) => x !== raw) } });
          const path = await withConfig(async () => {
            const project = (await effectiveConfig()).project;
            if (project && (await readLayerJson(localFile(project.localRoot))).cfg?.permissions?.allow?.includes(raw)) return updateLocalConfig(project.localRoot, drop);
            const g = await loadConfig();
            if (g.permissions?.allow?.includes(raw)) {
              await saveConfig(drop(g));
              return join(tangoDir(), 'config.json');
            }
            if (project && (await readLayerJson(projectFile(project.root))).cfg?.permissions?.allow?.includes(raw)) {
              throw new Error(`该规则来自项目共享配置 ${projectFile(project.root)}，请直接编辑该文件（它随仓库提交）`);
            }
            throw new Error(`rule not found: ${raw}`);
          });
          const r = await effectiveConfig();
          if (perm.rules) perm.rules.allow = r.config.permissions?.allow ?? [];
          reply(cmd, true, { allow: r.config.permissions?.allow ?? [], path });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'preset_save':
      case 'preset_list':
      case 'preset_get': {
        // prompt templates live in TANGO_HOME/presets.json as {name: text}
        const { readFile: rf, writeFile: wf, rename: rn } = await import('node:fs/promises');
        const file = join(sessionsDir(), '..', 'presets.json');
        let presets: Record<string, string> = {};
        try {
          presets = JSON.parse(await rf(file, 'utf8'));
        } catch (e: any) {
          // a corrupt file is backed up once instead of silently vanishing
          if (e?.code !== 'ENOENT') {
            try {
              const { access } = await import('node:fs/promises');
              await access(file + '.corrupt'); // keep only the FIRST corrupt snapshot
            } catch {
              try {
                await wf(file + '.corrupt', await rf(file, 'utf8'), 'utf8');
                process.stderr.write('[presets] corrupt file backed up to presets.json.corrupt\n');
              } catch {}
            }
          }
        }
        if (cmd.cmd === 'preset_save') {
          const name = String(cmd.name ?? '').trim();
          const text = String(cmd.text ?? '');
          if (!name || !text.trim()) return reply(cmd, false, undefined, 'preset_save: need name and text');
          const overwritten = presets[name] !== undefined;
          presets[name] = text;
          await wf(file + '.tmp', JSON.stringify(presets, null, 2), 'utf8');
          await rn(file + '.tmp', file); // atomic: a crash mid-save cannot wipe all presets
          reply(cmd, true, { name, overwritten });
          return;
        }
        if (cmd.cmd === 'preset_list') {
          reply(cmd, true, {
            presets: Object.entries(presets)
              .sort((a, b) => a[0].localeCompare(b[0]))
              .map(([name, text]) => ({ name, preview: text.split('\n')[0].slice(0, 60) }))
          });
          return;
        }
        const text = presets[String(cmd.name ?? '')];
        if (text === undefined) return reply(cmd, false, undefined, `preset not found: ${cmd.name}`);
        reply(cmd, true, { text });
        return;
      }
      case 'set_statusline': {
        const template = cmd.template === null ? null : String(cmd.template ?? '');
        if (template !== null && !template.includes('{')) {
          return reply(cmd, false, undefined, 'statusline: template has no {placeholder}');
        }
        await saveConfig({ ...(await loadConfig()), statusline: template ?? undefined });
        reply(cmd, true, { template });
        return;
      }
      case 'queue': {
        reply(cmd, true, {
          running: runningText,
          queued: queuedTexts.map((q) => ({ text: q.text, waitedMs: Date.now() - q.enqueuedAt }))
        });
        return;
      }
      case 'btw': {
        const text = String(cmd.text ?? '');
        if (!text.trim()) return reply(cmd, false, undefined, 'btw: empty text');
        runningText = text; // /queue names the side question too
        try {
          const msg = await agent.ask(text, (ev) => {
            if (ev.type !== 'done') out({ type: 'btw_stream', id: cmd.id, event: ev });
          });
          reply(cmd, true, {
            text: msg.content
              .filter((b) => b.type === 'text')
              .map((b) => b.text)
              .join(''),
            stopReason: msg.stopReason ?? 'stop'
          });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        } finally {
          if (!promptInFlight) runningText = null; // no phantom running entry in /queue
        }
        return;
      }
      case 'session_preview': {
        // read-only digest of another session: first turns, no side effects
        try {
          const other = await SessionStore.open(sessionsDir(), await resolveSessionId(String(cmd.session ?? '')));
          const lines: string[] = [];
          for (const m of other.allVisibleMessages()) {
            const text = m.content.filter((b: any) => b.type === 'text').map((b: any) => b.text).join(' ');
            if (!text.trim()) continue;
            const snippet = text.trim().replace(/\s+/g, ' ').slice(0, 200);
            lines.push(m.role === 'user' ? `❯ ${snippet}` : `• ${snippet}`);
            if (lines.length >= 20) break;
          }
          reply(cmd, true, { preview: lines.join('\n') || '（无消息）' });
        } catch (e: any) {
          reply(cmd, false, { error: String(e?.message ?? e) });
        }
        return;
      }
      case 'session_resolve': {
        // /resume <id or prefix> checks here before the TUI tears down this serve: a bad
        // ref must stay an error line, not a respawned child that dies on startup
        try {
          reply(cmd, true, { id: await resolveSessionId(String(cmd.session ?? '').trim()) });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'session_rename': {
        try {
          const name = String(cmd.name ?? '').trim();
          const id = await resolveSessionId(String(cmd.session ?? ''));
          // the live session renames through the open store: mid-turn, a second handle on the
          // file a turn is writing is the one thing to avoid
          if (id === store.id) await store.rename(name);
          else await (await SessionStore.open(sessionsDir(), id)).rename(name);
          reply(cmd, true, {});
        } catch (e: any) {
          reply(cmd, false, { error: String(e?.message ?? e) });
        }
        return;
      }
      case 'sessions': {
        // task sub-agent sessions stay out of the picker (/resume <id> still opens them)
        let list = (await SessionStore.list(sessionsDir())).filter((x) => !x.parent);
        // /share, /send, /takeover pick among LIVE windows (the id each shows), not history
        if (cmd.live === true) {
          // liveSessionLocks includes this window; sessionHolder would exclude self
          const live = new Set((await liveSessionLocks()).map((l) => l.sessionId));
          list = list.filter((s) => live.has(s.id));
        }
        reply(cmd, true, {
          sessions: list.slice(0, 40).map((s) => ({
            id: s.id,
            createdAt: s.createdAt.slice(0, 16),
            ago: relativeTime(s.createdAt),
            branch: s.branch ?? '',
            messages: s.messages,
            cwd: s.cwd,
            name: s.name ?? '',
            topic: s.topic ?? '',
            current: s.id === store.id
          }))
        });
        return;
      }
      case 'history': {
        // the visible conversation (compaction ignored, rewind respected) flattened for
        // display: a resumed client redraws its transcript from this; tool calls are
        // paired with their results
        if (!promptInFlight) await mergeInbox(); // never splice a brief into a running tool loop
        const results = new Map<string, { isError: boolean; output: string }>();
        const all = store.allVisibleMessages();
        for (const m of all)
          for (const b of m.content)
            if (b.type === 'tool_result')
              results.set(b.toolCallId, {
                isError: !!b.isError,
                output: resultText({ content: b.content, isError: b.isError }).slice(0, 4_000)
              });
        const items: unknown[] = [];
        for (const e of store.visibleEntries()) {
          if (e.kind === 'handoff') {
            items.push({ kind: 'handoff', from: e.from, via: e.via, text: e.summary });
            continue;
          }
          if (e.kind === 'mail') {
            items.push({ kind: 'mail', from: e.from, text: e.text });
            continue;
          }
          if (e.kind !== 'message') continue;
          const m = e.message;
          for (const b of m.content) {
            if (b.type === 'text' && b.text.trim()) {
              const disp = (e as { display?: string }).display;
              items.push({
                kind: m.role,
                text: b.text,
                ...(m.role === 'user' && disp ? { display: disp } : {})
              });
            }
            else if (b.type === 'image')
              // a clickable chip in the UI: the path lets it reopen the original file
              items.push({ kind: m.role, text: b.path ? `[图片 ${b.path}]` : `[图片 ${b.mimeType}]` });
            else if (b.type === 'tool_call')
              items.push({ kind: 'tool', name: b.name, input: b.input, ...(results.get(b.id) ?? { isError: false, output: '' }) });
          }
        }
        const limit = Math.max(1, Number(cmd.limit) || 300);
        reply(cmd, true, { items: items.slice(-limit), total: items.length });
        return;
      }
      case 'models': {
        // the three gateway sources answer /models with the user's key (cache-first); the
        // picker merges those live catalogs with the built-in/user presets
        const gateways = await refreshCatalogs();
        // a tknet preset the gateway no longer lists is not offered (explicit ids still work)
        const models = groupModels((await loadModels()).filter((m) => !isGatewayAbsent(m))).flatMap(([, list]) => list);
        reply(cmd, true, {
          current: agent.model.id,
          gateways,
          models: models.map((m) => ({
            id: m.id,
            keyed: hasKey(m),
            contextWindow: m.contextWindow ?? 0,
            platform: displayPlatform(m),
            region: m.region ?? null,
            // what /effort may take on it: the model picker offers the level next to the model
            efforts: effortsFor(m)
          }))
        });
        return;
      }
      case 'set_model': {
        try {
          const model = pickModel(await loadModels(), {}, String(cmd.modelId ?? ''));
          const efforts = effortsFor(model);
          // an `effort` rides along (the model picker's ←→): it must be one this model takes, and
          // is refused before anything changes
          const wanted = cmd.effort === undefined ? undefined : String(cmd.effort).trim().toLowerCase();
          if (wanted !== undefined && wanted !== 'off' && !efforts.includes(wanted))
            return reply(cmd, false, undefined, `effort "${wanted}": ${model.id} takes ${efforts.join(' | ') || 'none'} | off`);
          // no effort given → the model's default (off); a level chosen for the previous model
          // that this one does not take is reported as dropped
          const cfgM = await loadConfig();
          const remembered = cfgM.efforts?.[model.id];
          const useEffort =
            wanted !== undefined
              ? wanted !== 'off' ? wanted : undefined
              : remembered && efforts.includes(remembered) ? remembered : undefined;
          const prevEffort = agent.effort;
          const effortDropped =
            wanted === undefined && prevEffort && !efforts.includes(prevEffort) && !useEffort ? prevEffort : undefined;
          agent.effort = useEffort;
          agent.setModel(model);
          // an explicit switch becomes the default for new sessions — unless it is session-only
          const save = cmd.save !== false;
          if (save) {
            const mapM = { ...cfgM.efforts };
            if (wanted !== undefined) {
              if (wanted === 'off') delete mapM[model.id];
              else mapM[model.id] = wanted;
            }
            await saveConfig({ ...cfgM, model: model.id, efforts: mapM });
          }
          reply(cmd, true, {
            model: model.id,
            warning: keyProblem(model),
            contextWindow: model.contextWindow ?? 128_000,
            effort: agent.effort ?? 'off',
            efforts,
            saved: save,
            ...(effortDropped ? { effortDropped } : {})
          });
        } catch (e: any) {
          reply(cmd, false, undefined, e.message);
        }
        return;
      }
      case 'set_theme': {
        const theme = String(cmd.theme ?? '');
        if (theme !== 'dark' && theme !== 'light' && theme !== 'auto')
          return reply(cmd, false, undefined, `bad theme "${cmd.theme}" (dark|light|auto)`);
        await saveConfig({ ...(await loadConfig()), theme });
        reply(cmd, true, { theme });
        return;
      }
      case 'set_language': {
        // the TUI's own text: stored as auto / zh / en, whatever was typed (zh-CN, en_US…)
        const language = parseLanguage(String(cmd.language ?? ''));
        if (!language) return reply(cmd, false, undefined, `bad language "${cmd.language}" (zh|en|auto)`);
        await saveConfig({ ...(await loadConfig()), language });
        langSetting = language; // serve's own notices follow the switch too
        reply(cmd, true, { language });
        return;
      }
      case 'set_bubble_fill': {
        if (typeof cmd.fill !== 'boolean')
          return reply(cmd, false, undefined, `bad bubbleFill value "${cmd.fill}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), bubbleFill: cmd.fill });
        reply(cmd, true, { fill: cmd.fill });
        return;
      }
      case 'set_bubble': {
        if (typeof cmd.bubble !== 'boolean')
          return reply(cmd, false, undefined, `bad bubble value "${cmd.bubble}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), bubble: cmd.bubble });
        reply(cmd, true, { bubble: cmd.bubble });
        return;
      }
      case 'set_animations': {
        if (typeof cmd.animations !== 'boolean')
          return reply(cmd, false, undefined, `bad animations value "${cmd.animations}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), animations: cmd.animations });
        reply(cmd, true, { animations: cmd.animations });
        return;
      }
      case 'set_clipboard': {
        const clipboard = String(cmd.clipboard ?? '');
        if (clipboard !== 'auto' && clipboard !== 'osc52' && clipboard !== 'native')
          return reply(cmd, false, undefined, `bad clipboard "${cmd.clipboard}" (auto|osc52|native)`);
        await saveConfig({ ...(await loadConfig()), clipboard });
        reply(cmd, true, { clipboard });
        return;
      }
      case 'set_ascii': {
        if (typeof cmd.ascii !== 'boolean')
          return reply(cmd, false, undefined, `bad ascii value "${cmd.ascii}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), ascii: cmd.ascii });
        reply(cmd, true, { ascii: cmd.ascii });
        return;
      }
      case 'trust_status': {
        const r = await effectiveConfig();
        if (!r.project) return reply(cmd, true, { root: null, line: describeSources(r) });
        reply(cmd, true, { root: r.project.localRoot, trusted: r.project.trusted ?? null, gated: r.project.gated, line: describeSources(r) });
        return;
      }
      case 'set_trust': {
        if (typeof cmd.trusted !== 'boolean') return reply(cmd, false, undefined, `bad trusted value "${cmd.trusted}" (true|false)`);
        const before = await effectiveConfig();
        if (!before.project) return reply(cmd, false, undefined, 'trust: 当前目录没有项目配置层（在主目录下运行？）');
        const prev = before.project.trusted === true;
        setTrust(before.project.localRoot, cmd.trusted);
        // hooks / MCP / rules are wired at startup: a change that matters needs a respawn
        const reload = prev !== cmd.trusted && before.project.gated.length > 0;
        reply(cmd, true, { trusted: cmd.trusted, root: before.project.localRoot, gated: before.project.gated, reload });
        return;
      }
      case 'set_mouse': {
        if (typeof cmd.mouse !== 'boolean')
          return reply(cmd, false, undefined, `bad mouse value "${cmd.mouse}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), mouse: cmd.mouse });
        reply(cmd, true, { mouse: cmd.mouse });
        return;
      }
      case 'set_snapshot_ask': {
        // the launch question's "不再询问" row: the switch lives in config.json
        if (typeof cmd.snapshotAsk !== 'boolean')
          return reply(cmd, false, undefined, `bad snapshotAsk value "${cmd.snapshotAsk}" (true|false)`);
        await saveConfig({ ...(await loadConfig()), snapshotAsk: cmd.snapshotAsk });
        reply(cmd, true, { snapshotAsk: cmd.snapshotAsk });
        return;
      }
      case 'set_nvim_viewer': {
        const mode = String(cmd.mode ?? '');
        if (mode !== 'ask' && mode !== 'readonly' && mode !== 'internal')
          return reply(cmd, false, undefined, `bad nvim viewer mode "${cmd.mode}" (ask|readonly|internal)`);
        await saveConfig({ ...(await loadConfig()), nvimViewer: mode });
        reply(cmd, true, { nvimViewer: mode });
        return;
      }
      case 'set_mode': {
        const mode = String(cmd.mode ?? '') as PermissionMode;
        if (mode !== 'confirm' && mode !== 'ask' && mode !== 'auto' && mode !== 'readonly')
          return reply(cmd, false, undefined, `bad mode "${cmd.mode}" (confirm|ask|auto|readonly)`);
        perm.mode = mode;
        reply(cmd, true, { mode });
        return;
      }
      case 'compact': {
        const compacted = await agent.compact();
        reply(cmd, true, {
          compacted,
          contextMessages: store.messageCount(),
          contextTokens: agent.contextTokenEstimate(),
          contextWindow: agent.model.contextWindow ?? 128_000
        });
        return;
      }
      case 'save_skill': {
        // arg "" → draft from this session; "finish <file>" → promote a draft into a project skill
        const arg = String(cmd.arg ?? '').trim();
        try {
          if (/^(finish|定稿)(\s|$)/.test(arg)) {
            const file = arg.replace(/^(finish|定稿)\s*/, '');
            if (!file) return reply(cmd, true, { drafts: await listDrafts() });
            const root = join(cwd, '.tango', 'skills');
            const s = await promoteDraft(file, root);
            return reply(cmd, true, { skill: s.file });
          }
          const firstUser = store.allMessages().find((m) => m.role === 'user');
          const firstText = firstUser?.content.find((b) => b.type === 'text') as { text: string } | undefined;
          const d = await saveDraft({
            title: arg || firstText?.text.slice(0, 60) || 'workflow',
            description: arg || undefined,
            messages: store.allMessages(),
            cwd
          });
          reply(cmd, true, { draft: d.file });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'diff': {
        const paths = Array.isArray(cmd.paths) ? cmd.paths.map(String) : ['.'];
        const staged = cmd.staged === true;
        const result = await diffTool.execute(
          { paths, staged },
          { cwd, signal: new AbortController().signal }
        );
        const output = resultText(result);
        reply(cmd, true, {
          diff: output === '(no diff for those paths)' ? 'clean — nothing changed' : output,
          isError: !!result.isError,
          staged
        });
        return;
      }
      case 'context': {
        // token breakdown of the next request's assembly (chars/3.5, same as Agent.estimateTokens)
        const { systemPrompt, skills } = await buildContext(cwd);
        const skillLines = skills.length
          ? '# Skills\n\nAvailable skills. When one matches the task, read its SKILL.md and follow it:\n\n' +
            skills.map((sk: { name: string; description: string; path: string }) => `- ${sk.name}: ${sk.description} (at ${sk.path}; read it before following it)`).join('\n')
          : '';
        const est = (t: string) => Math.round(t.length / 3.5);
        const skillTokens = est(skillLines);
        // systemPrompt already contains the skills block — subtract it so rows sum to total
        const system = Math.max(0, est(systemPrompt) - skillTokens);
        const tools = est(JSON.stringify(buildTools().schemas()));
        const history = agent.contextTokenEstimate();
        const total = system + tools + history;
        const window = agent.model.contextWindow ?? 128_000;
        reply(cmd, true, {
          system, skills: skillTokens, tools, history, total,
          window, pct: Math.round((total / window) * 100)
        });
        return;
      }
      case 'timeline':
      case 'rewind':
      case 'undo':
      case 'redo':
        return timeTravel(cmd);
      case 'find': {
        // full-text search across ALL sessions, including entries abandoned by
        // rewinds — the whole point is finding a discarded future again
        const needle = String(cmd.text ?? '').toLowerCase();
        if (!needle) return reply(cmd, false, undefined, 'find: empty query');
        const hits: { sessionId: string; entryIndex: number; ts: string; firstLine: string; snippet: string; orphaned: boolean }[] = [];
        for (const summ of await SessionStore.list(sessionsDir())) {
          if (hits.length >= 200) break;
          const st = await SessionStore.open(sessionsDir(), summ.id);
          const visible = new Set(st.visibleEntries());
          let perSession = 0;
          for (const { entry, index } of st.indexedEntries()) {
            if (perSession >= 20) break;
            if (entry.kind !== 'message') continue;
            for (const b of entry.message.content) {
              const text = b.type === 'text' ? b.text : b.type === 'tool_call' ? JSON.stringify(b.input ?? {}) : '';
              const at = text.toLowerCase().indexOf(needle);
              if (at < 0) continue;
              const from = Math.max(0, at - 40);
              hits.push({
                sessionId: summ.id,
                entryIndex: index,
                ts: entry.ts,
                firstLine: text.split('\n')[0].slice(0, 80),
                snippet: text.slice(from, from + 120),
                orphaned: !visible.has(entry)
              });
              perSession++;
              break;
            }
          }
        }
        reply(cmd, true, { hits });
        return;
      }
      case 'export': {
        const format = cmd.format === 'html' ? 'html' : 'md';
        const parts: string[] = [];
        let inOrphan = false;
        const indexed = store.indexedEntries();
        const visible = new Set(store.visibleEntries());
        for (const { entry, index } of indexed) {
          if (entry.kind !== 'message') continue;
          const orph = !visible.has(entry);
          if (orph !== inOrphan) {
            parts.push(orph ? '\n---\n**⟲ 以下为已回滚的未来（/redo 可找回）**\n' : '\n---\n**⟲ 回到当前时间线**\n');
            inOrphan = orph;
          }
          for (const b of entry.message.content) {
            if (b.type === 'text') parts.push(`**${entry.message.role}**: ${b.text}\n`);
            else if (b.type === 'tool_call') parts.push(`*tool ${b.name}* \`${JSON.stringify(b.input ?? {}).slice(0, 200)}\`\n`);
            else if (b.type === 'tool_result')
              parts.push(`*result* ${b.content.map((c) => (c.type === 'text' ? c.text : '[image]')).join('\n').slice(0, 500)}\n`);
          }
        }
        const body = parts.join('\n');
        const out = format === 'html'
          ? `<!doctype html><meta charset="utf-8"><title>tango export</title><style>body{font-family:ui-monospace,monospace;max-width:60em;margin:2em auto;line-height:1.5;padding:0 1em}hr{border:0;border-top:1px dashed #999}</style><pre>${body.replace(/&/g, '&amp;').replace(/</g, '&lt;')}</pre>`
          : `# tango 会话导出\n\n${body}`;
        const exportsDir = join(tangoDir(), 'exports');
        await (await import('node:fs/promises')).mkdir(exportsDir, { recursive: true });
        const path = join(exportsDir, `tango-export-${store.id.slice(0, 8)}.${format}`);
        const { writeFile: wf } = await import('node:fs/promises');
        await wf(path, out, 'utf8');
        reply(cmd, true, { path, format });
        return;
      }
      case 'transcript': {
        const lines: string[] = [];
        const visible = new Set(store.visibleEntries());
        for (const { entry, index } of store.indexedEntries()) {
          if (entry.kind !== 'message') continue;
          const orph = !visible.has(entry);
          const tag = orph ? '⟲' : ' ';
          for (const b of entry.message.content) {
            if (b.type === 'text') lines.push(`${tag} ${entry.message.role}: ${b.text}`);
            else if (b.type === 'tool_call') lines.push(`${tag} tool ${b.name}: ${JSON.stringify(b.input ?? {}).slice(0, 200)}`);
            else if (b.type === 'tool_result')
              lines.push(`${tag} result: ${b.content.map((c) => (c.type === 'text' ? c.text : '[image]')).join(' ').slice(0, 400)}`);
          }
        }
        reply(cmd, true, { text: lines.join('\n') });
        return;
      }
      case 'rename': {
        const name = String(cmd.name ?? '').trim();
        if (!name) return reply(cmd, false, undefined, 'rename: empty name');
        await store.append({ kind: 'meta', id: store.id, createdAt: store.meta()?.createdAt ?? new Date().toISOString(), cwd, name });
        reply(cmd, true, { name });
        return;
      }
      case 'recap': {
        runningText = '/recap'; // /queue names the recap too
        try {
          const msg = await agent.ask(
            '用一两句话总结当前对话到目前为止的要点，直接给出总结，不要任何前缀。',
            (ev) => { if (ev.type !== 'done') out({ type: 'btw_stream', id: cmd.id, event: ev }); }
          );
          const text = msg.content.filter((b) => b.type === 'text').map((b) => (b as { text: string }).text).join('');
          reply(cmd, true, { text });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        } finally {
          if (!promptInFlight) runningText = null; // no phantom running entry in /queue
        }
        return;
      }
      case 'fork': {
        if (promptInFlight) return reply(cmd, false, undefined, 'a turn is running — interrupt it first');
        const list = turns();
        const entryIndex = cmd.entryIndex === undefined
          ? lastVisibleEntry() // fork from the current (post-rewind) position
          : Number(cmd.entryIndex);
        const at = list.find((t) => t.entryIndex === entryIndex);
        const toIndex = at ? at.end : Math.max(0, Math.min(entryIndex, store.indexedEntries().length - 1));
        const forkId = randomUUID();
        await store.forkTo(sessionsDir(), forkId, toIndex, cmd.name ? String(cmd.name) : undefined);
        reply(cmd, true, { sessionId: forkId, name: cmd.name ?? null });
        return;
      }
      case 'send': {
        // /send <session> <text>: a short message to another session's user. Queued in
        // that session's inbox; its owner merges it while idle (see receiveMail).
        const ref = String(cmd.session ?? '').trim();
        const text = String(cmd.text ?? '').trim().slice(0, 4000);
        if (!ref || !text) return reply(cmd, false, undefined, 'send: which session, and what? (/send <session> <message>)');
        try {
          const otherId = await resolveSessionId(ref);
          if (otherId === store.id) return reply(cmd, false, undefined, 'send: that is the current session');
          await sendMail(otherId, { from: store.id, text, wake: cmd.run === true && !autoTurn, depth: 0 });
          // live target: shown there within ~2s (idle poll); closed: on its next open
          const holder = await sessionHolder(otherId);
          reply(cmd, true, { to: otherId, targetLive: holder ? { pid: holder.pid } : null });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'hygiene': {
        reply(cmd, true, { items: hygieneItems(), days: hygieneDays, snoozed: !!config.hygieneSnooze });
        return;
      }
      case 'hygiene_set': {
        const kind = String(cmd.kind ?? '');
        const name = String(cmd.name ?? '');
        const enabled = cmd.enabled === true;
        const cfgH = await loadConfig();
        if (kind === 'skill') {
          const set = new Set(cfgH.disabledSkills ?? []);
          if (enabled) set.delete(name);
          else set.add(name);
          await saveConfig({ ...cfgH, disabledSkills: [...set] });
          config.disabledSkills = [...set];
          if (enabled) hygieneDisabled.delete(name);
          else hygieneDisabled.add(name);
        } else if (kind === 'mcp') {
          const servers = { ...(cfgH.mcpServers ?? {}) };
          if (!servers[name]) return reply(cmd, false, undefined, `hygiene: no MCP server "${name}"`);
          servers[name] = { ...servers[name], enabled };
          await saveConfig({ ...cfgH, mcpServers: servers });
          config.mcpServers = servers;
        } else {
          return reply(cmd, false, undefined, `hygiene: bad kind "${kind}" (skill|mcp)`);
        }
        reply(cmd, true, { kind, name, enabled, restart: kind === 'mcp' });
        return;
      }
      case 'hygiene_close_all': {
        const idle = hygieneItems().filter((i) => i.stale);
        const cfgH = await loadConfig();
        const set = new Set(cfgH.disabledSkills ?? []);
        const servers = { ...(cfgH.mcpServers ?? {}) };
        let mcpTouched = false;
        for (const it of idle) {
          if (it.kind === 'skill') {
            set.add(it.name);
            hygieneDisabled.add(it.name);
          } else if (servers[it.name]) {
            servers[it.name] = { ...servers[it.name], enabled: false };
            mcpTouched = true;
          }
        }
        await saveConfig({ ...cfgH, disabledSkills: [...set], mcpServers: servers });
        config.disabledSkills = [...set];
        config.mcpServers = servers;
        reply(cmd, true, { closed: idle.length, restart: mcpTouched });
        return;
      }
      case 'hygiene_snooze': {
        await saveConfig({ ...(await loadConfig()), hygieneSnooze: true });
        config.hygieneSnooze = true;
        reply(cmd, true, { snoozed: true });
        return;
      }
      case 'autorun': {
        const want = String(cmd.policy ?? '').trim();
        if (want === 'auto' || want === 'ask' || want === 'off') autoPolicy = want;
        reply(cmd, true, { policy: autoPolicy, maxDepth: autoMaxDepth, perHour: autoPerHour, runsLastHour: autoRunsLastHour(), queued: autoQueue.length });
        return;
      }
      case 'handoff_list': {
        // every queued brief (any target); merged ones are gone from the inbox. Expired ones are
        // deleted here too, else briefs for sessions never reopened would stay on disk forever.
        const purged = await purgeExpiredHandoffs().catch(() => []);
        if (purged.length)
          out({
            type: 'notice',
            text: uiText(
              `⌛ 已删除 ${purged.length} 条过期摘要/记录（超过 7 天未并入）：${purged.map((h) => `${h.queueId} ⇢ ${shortId(h.target)}`).join('，')}`,
              `⌛ Removed ${purged.length} expired brief(s)/transcript(s) (unmerged for over 7 days): ${purged.map((h) => `${h.queueId} ⇢ ${shortId(h.target)}`).join(', ')}`
            )
          });
        const items = await listHandoffs();
        reply(cmd, true, {
          handoffs: items.map((h) => ({ queueId: h.queueId, from: h.from, target: h.target, queuedAt: h.queuedAt, expired: h.expired, via: h.via ?? 'handoff', preview: h.summary.slice(0, 200) }))
        });
        return;
      }
      case 'handoff_cancel': {
        const ref = String(cmd.queueId ?? '').trim();
        if (!ref) return reply(cmd, false, undefined, 'share cancel: which one? (queue id from /share list)');
        try {
          const h = await cancelHandoff(ref);
          reply(cmd, true, { queueId: h.queueId, target: h.target });
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        }
        return;
      }
      case 'share': // the TUI's new name for handoff; the wire command stays 'handoff'
      case 'handoff':
      case 'takeover': {
        // handoff/share: brief of THIS session → queued for an existing target (merged by its owner).
        // takeover: brief of an existing source → merged into this session. No switching.
        const what: 'handoff' | 'takeover' = cmd.cmd === 'takeover' ? 'takeover' : 'handoff';
        // --full copies the transcript without a model call: a snapshot is fine mid-turn
        const full = what === 'handoff' && cmd.full === true;
        if (promptInFlight && !full) return reply(cmd, false, undefined, 'a turn is running — interrupt it first');
        const ref = String(cmd.session ?? '').trim();
        if (!ref) return reply(cmd, false, undefined, `${what}: which session? (id or prefix)`);
        // (--full is instant and may run mid-turn: it must not overwrite the turn's runningText)
        if (!full) runningText = `/${what}`;
        try {
          const otherId = await resolveSessionId(ref);
          if (otherId === store.id) return reply(cmd, false, undefined, `${what}: that is the current session`);
          const note = cmd.note ? String(cmd.note) : undefined;
          if (full) {
            // the transcript as it stands; the note rides on top for the receiving side
            const body = fullTranscript(store.messages());
            if (!body) return reply(cmd, false, undefined, 'handoff: nothing to copy yet');
            const transcript = note ? `Note from the sender: ${note}\n\n${body}` : body;
            const queueId = await queueHandoff(otherId, { from: store.id, summary: transcript, via: 'copy', wake: cmd.run === true && !autoTurn, depth: 0 });
            const holder = await sessionHolder(otherId);
            reply(cmd, true, { target: otherId, full: true, chars: transcript.length, queueId, targetLive: holder ? { pid: holder.pid } : null });
          } else if (what === 'handoff') {
            const brief = await agent.handoffBrief(store.messages(), note);
            if (!brief) return reply(cmd, false, undefined, 'handoff: nothing to hand over yet');
            const queueId = await queueHandoff(otherId, { from: store.id, summary: brief, wake: cmd.run === true && !autoTurn, depth: 0 });
            // live target: merged on its idle poll within ~2s; closed: merged when reopened
            const holder = await sessionHolder(otherId);
            reply(cmd, true, { target: otherId, brief, queueId, targetLive: holder ? { pid: holder.pid } : null });
          } else {
            const source = await SessionStore.open(sessionsDir(), otherId);
            const brief = await agent.handoffBrief(source.messages(), note);
            if (!brief) return reply(cmd, false, undefined, 'takeover: that session has nothing to take over');
            await store.addHandoff(otherId, brief, 'takeover');
            // live source: the brief is a snapshot; that window keeps going
            const holder = await sessionHolder(otherId);
            reply(cmd, true, { from: otherId, brief, sourceLive: holder ? { pid: holder.pid } : null });
          }
        } catch (e: any) {
          reply(cmd, false, undefined, String(e?.message ?? e));
        } finally {
          if (!full) runningText = null;
        }
        return;
      }
      case 'branch': {
        if (promptInFlight) return reply(cmd, false, undefined, 'a turn is running — interrupt it first');
        const list = turns();
        const entryIndex = cmd.entryIndex === undefined ? undefined : Number(cmd.entryIndex);
        let k: number;
        if (entryIndex === undefined) {
          k = lastVisibleTurn(list);
        } else {
          k = list.findIndex((t) => t.entryIndex === entryIndex);
        }
        if (k < 0 || k >= list.length) return reply(cmd, false, undefined, 'branch: no such turn');
        // keep the named turn, drop everything after it (same slice fork would copy)
        const r = await rewindToTurn(k + 1);
        if (!r.ok) return reply(cmd, false, undefined, r.error);
        reply(cmd, true, { branch: true, branchedAt: list[k].entryIndex, ...r.data });
        return;
      }
      case 'tree': {
        const sessions = await SessionStore.list(sessionsDir());
        const metas = await Promise.all(
          sessions.map(async (summ) => {
            const st = await SessionStore.open(sessionsDir(), summ.id);
            return st.meta();
          })
        );
        reply(cmd, true, {
          nodes: metas.map((m) => ({
            sessionId: m?.id,
            name: m?.name,
            createdAt: m?.createdAt,
            forkOf: m?.forkOf,
            cwd: m?.cwd
          }))
        });
        return;
      }
      case 'status':
        reply(cmd, true, {
          sessionId: store.id,
          model: agent.model.id,
          mode: perm.mode,
          cwd,
          contextMessages: store.messageCount(),
          totalCostUsd: sessionCostUsd,
          contextTokens: agent.contextTokenEstimate(),
          contextWindow: agent.model.contextWindow ?? 128_000,
          autocompact: agent.compactAt,
          effort: agent.effort ?? 'off',
          efforts: effortsFor(agent.model),
          sessionTokens,
          goal: goal.text,
          goalPaused: goal.paused,
          goalRounds: goal.rounds,
          goalMax: goal.maxRounds,
          loop: loop.prompt || null,
          plan: perm.plan?.on === true,
          // what this process actually loaded (a trust change applies after restart)
          configSources: describeSources(resolvedAtStart)
        });
        return;
      default:
        reply(cmd, false, undefined, `unknown command "${cmd.cmd}"`);
    }
  }

  // prompts run one at a time; interrupt and permission answers jump the queue
  let queue: Promise<void> = Promise.resolve();
  /** run a synthetic prompt through the same serial queue as user prompts (goal/loop) */
  const enqueue = (cmd: Command): void => {
    queue = queue
      .then(() => handle(cmd))
      .catch((e) => out({ type: 'error', message: String(e?.message ?? e) }));
  };
  // bumped on interrupt: queued prompts captured under an older generation never run
  let interruptGen = 0;
  // the immediate lane (see the dispatch below): every command that does not touch the
  // running context. Keep in step with README "Serve protocol" and the TUI's WAITS_FOR_TURN.
  const IMMEDIATE = new Set([
    // mode flips, status reads, the timeline
    'set_mode', 'set_plan', 'set_effort', 'status', 'timeline', 'context', 'queue', 'goal', 'loop',
    // models and agents
    'models', 'set_model', 'agents_show', 'agents_set',
    // settings: all plain config writes
    'set_language', 'set_theme', 'set_mouse', 'set_bubble', 'set_animations', 'set_ascii', 'set_clipboard',
    'set_statusline', 'set_autocompact', 'set_nvim_viewer', 'set_snapshot_ask', 'autorun', 'set_bubble_fill',
    'hygiene', 'hygiene_set', 'hygiene_close_all', 'hygiene_snooze',
    // config and trust
    'config_show', 'trust_status', 'set_trust', 'permissions_list', 'permissions_add', 'permissions_remove', 'import',
    // directories
    'cd', 'pwd', 'cwds', 'add_dir',
    // background work and worktrees: their own sessions, never this turn
    'bg', 'subtask', 'tasks', 'stop_task',
    'worktree_create', 'worktree_list', 'worktree_merge', 'worktree_remove',
    // reads of other sessions and of the disk
    'sessions', 'session_preview', 'session_resolve', 'session_rename', 'find', 'transcript', 'export', 'rename',
    'handoff_list', 'handoff_cancel', 'send', 'diff', 'snapshot', 'history', 'version',
    // usage, diagnostics, memory, skills, presets, MCP, plugins
    'usage', 'stats', 'insights', 'doctor', 'debug_zip', 'init', 'memory', 'remember', 'skills',
    'preset_save', 'preset_list', 'preset_get', 'mcp_list', 'mcp_add', 'plugins_list',
    // git for the idle rule's labels: reads, and add/commit/push — none touch the running context
    'git_state', 'git_commit', 'git_push',
    // !cmd: a local shell run, independent of the model turn
    'shell'
  ]);
  const rl = createInterface({ input: process.stdin });
  const dispatch = (cmd: Command) => {
    if (cmd.cmd === 'supplement') {
      const text = String(cmd.text ?? '');
      const imagePaths = Array.isArray(cmd.images) ? cmd.images.map(String) : [];
      if (!text.trim() && !imagePaths.length) return out({ type: 'error', message: 'supplement: empty text' });
      if (!promptInFlight) return out({ type: 'error', message: '当前没有进行中的回合 — 直接发新提问即可' });
      if (imagePaths.length) {
        loadImages(imagePaths, cwd)
          .then((images) => agent.supplement(text, images))
          .catch((e) => out({ type: 'error', message: String(e?.message ?? e) }));
      } else {
        agent.supplement(text);
      }
      return;
    }
    if (cmd.cmd === 'editlast') {
      // one-key "edit my last prompt": interrupt the running turn (wait for the
      // abort to settle so the rewind lands clean), rewind to before it, and
      // return the original text verbatim for the client to preload
      return (async () => {
        if (promptInFlight) {
          denyPending();
          interruptGen++;
          agent.abort();
          for (let i = 0; i < 100 && promptInFlight; i++) {
            await new Promise((r) => setTimeout(r, 100));
          }
        }
        const list = turns();
        // default: the last visible turn; entryIndex targets any turn by its
        // timeline entry (the prompt menu's 编辑重发 for older messages)
        const last =
          cmd.entryIndex !== undefined
            ? list.findIndex((t) => t.entryIndex === Number(cmd.entryIndex))
            : lastVisibleTurn(list);
        if (last < 0) return reply(cmd, false, undefined, 'editlast: no turn to edit');
        const turn = list[last];
        const entry = store.indexedEntries().find((e) => e.index === turn.entryIndex)?.entry;
        const prompt =
          entry && entry.kind === 'message'
            ? (entry as any).message.content
                .filter((b: any) => b.type === 'text')
                .map((b: any) => b.text)
                .join('\n')
            : '';
        const r = await rewindToTurn(last);
        if (!r.ok) return reply(cmd, false, undefined, r.error);
        reply(cmd, true, { ...r.data, prompt });
      })();
    }
    if (cmd.cmd === 'shutdown') {
      // the UI is closing this session (quit, /restart, /new, /resume): run SessionEnd hooks,
      // answer, then leave. A running turn is aborted first; the UI kills us after a grace period.
      denyPending();
      queuedTexts.length = 0;
      interruptGen++;
      goal.text = null;
      stopLoop();
      stopWarming();
      agent.abort();
      void (async () => {
        await agent.end(String(cmd.reason ?? 'exit')).catch(() => {});
        if (cmd.id !== undefined) out({ type: 'result', id: cmd.id, ok: true, data: {} });
        process.exit(0);
      })();
      return;
    }
    if (cmd.cmd === 'interrupt') {
      // drop the queued prompts (they never run) and abort the running turn; the
      // running turn's own settle path clears runningText/promptInFlight, so time
      // travel stays guarded until the abort has fully landed
      denyPending();
      queuedTexts.length = 0;
      interruptGen++;
      goal.text = null; // interrupt stops /goal auto-continuation too
      persistGoal();
      stopLoop(); // and /loop timers
      agent.abort();
      return;
    }
    if (cmd.cmd === 'permission') {
      const resolve = pending.get(Number(cmd.request));
      if (resolve) {
        pending.delete(Number(cmd.request));
        resolve(!!cmd.allow);
      }
      return;
    }
    // Everything that does not touch the running context is an instant state op and must land
    // mid-turn ("always allow" from a permission dialog, /model, /theme, /diff, a session
    // listing, a background task). What waits in the prompt queue is the short list that asks
    // the model about the context or splices into it: compact, btw and recap (agent.ask shares
    // the turn's abort controller), review and security_review, save_skill (a draft of this
    // session), handoff and takeover (which refuse mid-turn anyway) — and prompts themselves.
    const guarded = (p: Promise<unknown>) =>
      void p.catch((e) => out({ type: 'error', message: String(e?.message ?? e) }));
    if (IMMEDIATE.has(String(cmd.cmd))) {
      guarded(handle(cmd));
      void checkSubtasks(); // immediate lane only: never between a prompt line and its turn start
      return;
    }
    if (cmd.cmd === 'rewind' || cmd.cmd === 'undo' || cmd.cmd === 'redo') {
      guarded(Promise.resolve(timeTravel(cmd)));
      return;
    }
    if (cmd.cmd === 'fork' || cmd.cmd === 'branch' || cmd.cmd === 'tree' || cmd.cmd === 'find' || cmd.cmd === 'export' || cmd.cmd === 'transcript' || cmd.cmd === 'rename') {
      guarded(handle(cmd));
      return;
    }
    // /queue bookkeeping lives at dispatch time: the serial queue means handle()
    // for a queued prompt only starts after its predecessor finished
    let wasQueued = false;
    if (cmd.cmd === 'prompt') {
      const text = String(cmd.text ?? '');
      const images = Array.isArray(cmd.images) ? cmd.images.map(String) : undefined;
      const hasContent = text.trim() || images?.length;
      if (promptInFlight && hasContent) {
        queuedTexts.push({ text, images, enqueuedAt: Date.now() });
        wasQueued = true;
      } else if (hasContent) {
        promptInFlight = true;
        runningText = text;
      }
    }
    const gen = interruptGen;
    queue = queue
      .then(() => {
        // an interrupt since this prompt was queued dropped it on purpose
        if (wasQueued && gen !== interruptGen && cmd.id !== undefined) {
          out({ type: 'result', id: cmd.id, ok: false, error: 'interrupted (dropped from queue)' });
          return;
        }
        // non-prompt queued commands are a safe write-back moment too (never mid-turn)
        if (cmd.cmd !== 'prompt') void checkSubtasks();
        return handle(cmd);
      })
      .catch((e) => out({ type: 'error', message: String(e?.message ?? e) }));
  };
  rl.on('line', (line) => {
    line = line.trim();
    if (!line) return;
    let cmd: Command;
    try {
      cmd = JSON.parse(line);
    } catch {
      return out({ type: 'error', message: `not JSON: ${line.slice(0, 120)}` });
    }
    dispatch(cmd);
  });
  rl.on('close', () => {
    // stdin EOF (a pipe, not a UI): finish queued work, then leave; never cut a running prompt short
    stopLoop(); // no orphan timers
    stopWarming();
    void queue.then(async () => {
      await agent.end('eof').catch(() => {});
      process.exit(0);
    });
  });
}
