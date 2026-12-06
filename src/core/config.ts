import { existsSync } from 'node:fs';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { renameRetry } from './fs-retry.js';
import { join } from 'node:path';
import type { ModelSpec } from './types.js';
import { tangoDir } from './paths.js';
import { presets } from './models/registry.js';
import { mergePresets } from './remote-presets.js';
import { catalogSpecs, gateways, noKeyHelp, refreshCatalogs } from './gateways.js';
import { resolveApiKey } from './models/util.js';

export { tangoDir };

export const sessionsDir = () => join(tangoDir(), 'sessions');

/** tar fallback snapshots, one dir per session: snapshots/<session>/<ts>-<n>.tar.gz (git-snapshot.ts) */
export const snapshotsDir = () => join(tangoDir(), 'snapshots');

export interface Config {
  /** default model id, e.g. "deepseek/deepseek-flash" */
  model?: string;
  /** reasoning level remembered per model id, so a restart keeps the level in force */
  efforts?: Record<string, string>;
  /** Feishu/Lark custom-bot webhook; used by the notify tool and scheduled tasks */
  feishuWebhook?: string;
  /** false turns off secret redaction in tool output (default on); see redact.ts */
  redactSecrets?: boolean;
  /** false turns off language-server diagnostics in the TUI (status-bar count, /problems); default on */
  lspDiagnostics?: boolean;
  /** TUI palette: fixed dark/light or auto (OSC 11 background query, then COLORFGBG) */
  theme?: 'dark' | 'light' | 'auto';
  /**
   * Language of the TUI's own text: `zh`, `en`, or `auto` (the first of LC_ALL, LC_MESSAGES,
   * LANG that names a locale — `zh*` is Chinese, anything else English). `/language` writes it;
   * `tango --language` covers one run without touching it. Missing means auto.
   */
  language?: 'auto' | 'zh' | 'en';
  /** Mouse capture; false keeps native terminal selection. Missing means true. */
  mouse?: boolean;
  /** TUI motion (pulse, rule sweep, thinking wave). Missing means true. */
  animations?: boolean;
  /** TUI ASCII mode: emoji and the thinking icon drawn as plain ASCII. Missing means false. */
  ascii?: boolean;
  /** TUI copy path: auto (OSC 52 over SSH, else native, then OSC 52), osc52 or native. Missing means auto. */
  clipboard?: 'auto' | 'osc52' | 'native';
  /** User-message style: true = right-positioned bubble (default), false = full-width left. */
  bubble?: boolean;
  /** Tint the user bubble's background; missing/false = rounded border only (default). */
  bubbleFill?: boolean;
  /** Context hygiene: days without use before a skill/MCP is flagged (default 14). */
  hygieneDays?: number;
  /** Context hygiene: stop the idle reminder (the /hygiene list still works). */
  hygieneSnooze?: boolean;
  /** Skills kept out of the system prompt by /hygiene (reversible). */
  disabledSkills?: string[];
  /** Input editing mode; missing/unknown values use the default Emacs-like editing */
  editor?: 'default' | 'vim';
  /** TUI action → key binding, e.g. { "expandTools": "ctrl+u" } */
  keys?: Record<string, string>;
  /** Neovim viewer preference; standard Vim is never used */
  nvimViewer?: 'ask' | 'readonly' | 'internal';
  /** Per-turn workspace snapshots for time travel; missing means on */
  checkpoint?: 'on' | 'off';
  /**
   * false: the TUI never asks at launch whether to prune other sessions' tar snapshots idle
   * for 7+ days (`/snapshot prune` and the automatic policy still work). Missing means true.
   */
  snapshotAsk?: boolean;
  /** Auto-compact threshold as a window share; 'off'/0 disables. Missing means 0.75. */
  autocompact?: number | 'off';
  /** Max model round-trips per prompt (runaway tool-loop fuse). 1-500, default 64. */
  maxTurns?: number;
  /** Retries for a model request that fails before any output (network error, 429, 5xx). 0-10, default 10. */
  retries?: number;
  /** Keep provider prompt caches warm between prompts. Off unless set. */
  warming?: boolean | {
    /** seconds between warming requests; "auto" = 240s (no per-model TTL data yet) */
    interval?: number | 'auto';
    /** seconds of inactivity after the last real request during which warming runs */
    duration?: number;
  };
  /** Custom status bar template with {model} {mode} {cost} {ctx} {pct} {session} {tokens}; missing = default bar */
  statusline?: string;
  /** Persistent allow rules: tool:<name> | path:<prefix> | bash:<prefix> */
  permissions?: { allow: string[] };
  /** Extra write roots outside cwd (/add_dir) */
  extraDirs?: string[];
  /**
   * Hooks. Legacy beforeTool/afterTool: sh -c, call JSON on stdin, never block.
   * Lifecycle (see core/hooks.ts): PreToolUse / PostToolUse / UserPromptSubmit / Stop,
   * arrays of { matcher?, command, timeout? }; exit 2 blocks.
   */
  hooks?: { beforeTool?: string; afterTool?: string } & Record<string, unknown>;
  /** Role-based model routing (/agents): driver / subagent / longContext */
  /** plan: the model plan mode switches to (and back from) */
  roles?: { driver?: string; subagent?: string; longContext?: string; plan?: string };
  /** Named sub-agents for the `task` tool: { name, description?, instruction?, model?, readonly? } */
  subAgents?: { name: string; description?: string; instruction?: string; model?: string; readonly?: boolean }[];
  /** MCP servers (stdio JSON-RPC); tools bridge in as mcp_<server>_<tool> */
  mcpServers?: Record<string, import('./mcp.js').McpServerSpec>;
}

async function readJson<T>(path: string): Promise<T | undefined> {
  if (!existsSync(path)) return;
  try {
    return JSON.parse(await readFile(path, 'utf8')) as T;
  } catch (e: any) {
    throw new Error(`${path}: invalid JSON — ${e.message}`);
  }
}

/**
 * What `language` may hold — the setting, `--language`, `/language`: `auto`, `zh` or `en`. A
 * locale such as `zh-CN` or `en_US` counts as its language; anything else is null.
 */
export function parseLanguage(value: string): 'auto' | 'zh' | 'en' | null {
  const v = value.trim().toLowerCase();
  if (v === 'auto') return 'auto';
  // the codeset (".UTF-8") and the modifier ("@euro") say nothing about the language
  const base = v.split(/[.@]/)[0].replace(/_/g, '-');
  if (base === 'zh' || base.startsWith('zh-')) return 'zh';
  if (base === 'en' || base.startsWith('en-')) return 'en';
  return null;
}

/**
 * The interface language actually shown, resolved the way the TUI resolves it: an explicit
 * `zh`/`en` wins; `auto` (or unset) reads the first of LC_ALL / LC_MESSAGES / LANG that names a
 * locale other than C/POSIX — a zh* locale is Chinese, any other named locale English; nothing
 * set falls back to English. Serve uses it so its own notices match the TUI's text.
 */
export function interfaceLanguage(setting: 'auto' | 'zh' | 'en' | undefined): 'zh' | 'en' {
  if (setting === 'zh' || setting === 'en') return setting;
  for (const name of ['LC_ALL', 'LC_MESSAGES', 'LANG']) {
    const v = (process.env[name] ?? '').trim();
    if (!v || v.toUpperCase() === 'C' || v.toUpperCase() === 'POSIX') continue;
    const base = v.split('.')[0].split('@')[0].trim().toLowerCase().replace(/_/g, '-');
    return base === 'zh' || base.startsWith('zh-') ? 'zh' : 'en';
  }
  return 'en';
}

export async function loadConfig(): Promise<Config> {
  return (await readJson<Config>(join(tangoDir(), 'config.json'))) ?? {};
}

/**
 * `~/.tango/config.json` is created readable by its owner only (mode 600): it can hold a webhook
 * URL. The mode applies when the file is first written; one that already exists keeps whatever
 * mode its owner gave it.
 *
 * Settings changes arrive concurrently — serve's immediate lane lands a /theme and an
 * /autocompact typed in the same moment mid-turn — and every caller is a read-modify-write:
 * load, change a key, save the whole object. So the writes run one at a time, what is saved is
 * merged onto what is on disk at that moment (a key another writer set in between is kept, not
 * lost), and the file is replaced by a rename, so a reader never sees it half written.
 */
let configWrite: Promise<void> = Promise.resolve();
export function saveConfig(cfg: Config): Promise<void> {
  const run = configWrite.then(async () => {
    const dir = tangoDir();
    const path = join(dir, 'config.json');
    let mode = 0o600;
    try {
      mode = (await stat(path)).mode & 0o777;
    } catch {
      // not there yet: the owner-only mode below applies
    }
    await mkdir(dir, { recursive: true });
    const disk = (await readJson<Config>(path)) ?? {};
    const tmp = `${path}.${process.pid}.tmp`;
    await writeFile(tmp, JSON.stringify({ ...disk, ...cfg }, null, 2) + '\n', { encoding: 'utf8', mode });
    await renameRetry(tmp, path);
  });
  // keep the chain alive regardless of failures
  configWrite = run.then(() => undefined, () => undefined);
  return run;
}

/**
 * Built-in model table → ~/.tango/models.json; a later layer wins on id collision.
 * Keys are not loaded here: resolveApiKey reads `~/.tango/env` whenever it is asked.
 */
export async function loadModels(): Promise<ModelSpec[]> {
  const user = (await readJson<ModelSpec[]>(join(tangoDir(), 'models.json'))) ?? [];
  const builtin = presets.map((m) => {
    const g = gateways().find((g) => g.id === m.provider);
    return g ? { ...m, baseUrl: g.baseUrl, apiKey: g.keyEnv, platform: g.label } : m;
  });
  const base = mergePresets(builtin, user);
  return foldLiveCatalog(base, new Set(user.map((m) => m.id)), catalogSpecs());
}

const OVERLAY = ['contextWindow', 'maxTokens', 'cost', 'reasoning', 'vision', 'efforts'] as const;

/**
 * A gateway with a cached `/models` list is listed from that cache. A preset with
 * the same id only fills price, context and reasoning. No cache: presets stay.
 * models.json entries are never replaced.
 */
export function foldLiveCatalog(base: ModelSpec[], userIds: Set<string>, catalog: ModelSpec[]): ModelSpec[] {
  const by = new Map<string, ModelSpec[]>();
  for (const spec of catalog) {
    if (!spec.provider || !spec.id) continue;
    const list = by.get(spec.provider) ?? [];
    list.push(spec);
    by.set(spec.provider, list);
  }
  if (by.size === 0) return base;
  const prior = new Map(base.map((m) => [m.id, m]));
  const emitted = new Set<string>();
  const out: ModelSpec[] = [];
  const emit = (provider: string) => {
    if (emitted.has(provider)) return;
    emitted.add(provider);
    for (const spec of by.get(provider) ?? []) {
      if (userIds.has(spec.id)) continue;
      const prev = prior.get(spec.id);
      if (!prev) {
        out.push(spec);
        continue;
      }
      const row: ModelSpec = { ...spec };
      for (const key of OVERLAY) {
        if (prev[key] != null) (row as ModelSpec)[key] = prev[key] as never;
      }
      out.push(row);
    }
  };
  for (const m of base) {
    if (m.provider && by.has(m.provider)) {
      emit(m.provider);
      if (userIds.has(m.id)) out.push(m);
      continue;
    }
    out.push(m);
  }
  for (const provider of by.keys()) emit(provider);
  return out;
}

export function hasKey(spec: ModelSpec): boolean {
  try {
    resolveApiKey(spec);
    return true;
  } catch {
    return false;
  }
}

/** Why a model can't be used right now, or undefined when it can. */
export function keyProblem(spec: ModelSpec): string | undefined {
  try {
    resolveApiKey(spec);
  } catch (e: any) {
    return e.message;
  }
}

/**
 * Do the characters of `needle` appear in `haystack` in order (case-insensitive,
 * separators skipped nowhere — a plain subsequence)? "glm54" matches
 * "zhipu-plan/glm-5.4"; "opusfan" matches "apikeyfan/claude-opus-5-5".
 */
export function fuzzyMatch(haystack: string, needle: string): boolean {
  if (!needle) return true;
  let i = 0;
  for (const c of haystack.toLowerCase()) {
    if (c === needle[i]) {
      i++;
      if (i === needle.length) return true;
    }
  }
  return false;
}

/**
 * Resolve a model: exact id, then a fuzzy match on the search string — every
 * whitespace-separated word must appear in the id as a subsequence (so
 * "glm54" finds zhipu-plan/glm-5.4, "zp glm5.4" too) — else config default,
 * else first model whose API key exists.
 */
export function pickModel(models: ModelSpec[], cfg: Config, wanted?: string): ModelSpec {
  // source ids were renamed once (hub-tknet -> tkhub, hub-ruaara -> ruaara); old configs still work
  const q = (wanted ?? cfg.model)?.replace(/^hub-tknet\//, 'tkhub/').replace(/^hub-ruaara\//, 'ruaara/');
  if (q) {
    const exact = models.find((m) => m.id === q);
    if (exact) return exact;
    const words = q.toLowerCase().split(/\s+/).filter(Boolean);
    const hit = (id: string) => words.every((w) => fuzzyMatch(id, w.toLowerCase()));
    const hits = models.filter((m) => hit(m.id));
    if (hits.length === 1) return hits[0];
    // rank what matched best (an id that contains the whole query verbatim beats
    // a scattered subsequence) so a short query still lands on the obvious one
    const ranked = [...hits].sort((a, b) => Number(b.id.toLowerCase().includes(q.toLowerCase())) - Number(a.id.toLowerCase().includes(q.toLowerCase())));
    if (ranked.length > 1) throw new Error(`ambiguous model "${q}": ${ranked.slice(0, 6).map((m) => m.id).join(', ')}${ranked.length > 6 ? ' …' : ''}`);
    const near = models.filter((m) => hit(m.id.split('/').pop() ?? m.id)).map((m) => m.id).slice(0, 6);
    throw new Error(`unknown model "${q}"${near.length ? `. Did you mean: ${near.join(', ')}?` : ''}. Run \`tango --models\` to list what is available.`);
  }
  const usable = models.find(hasKey);
  if (usable) return usable;
  throw new Error(noKeyHelp());
}

/**
 * Select from the offline list first. A keyed gateway with no cached catalog is the one reason to
 * go to the network here: without this, a fresh TokenHub/Ruaara-only install can never reach the
 * model picker that would populate its cache. Normal cached selection makes no request.
 */
export async function pickModelWithCatalogs(cfg: Config, wanted?: string): Promise<{ models: ModelSpec[]; model: ModelSpec }> {
  let models = await loadModels();
  try {
    return { models, model: pickModel(models, cfg, wanted) };
  } catch (firstError) {
    const keyed = gateways().some((g) => {
      try {
        resolveApiKey({ id: g.id, apiKey: g.keyEnv } as ModelSpec);
        return true;
      } catch {
        return false;
      }
    });
    if (!keyed) throw firstError;
    await refreshCatalogs();
    models = await loadModels();
    return { models, model: pickModel(models, cfg, wanted) };
  }
}
