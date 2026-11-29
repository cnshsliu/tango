/**
 * The /doctor checks, shared by serve (`/doctor`, `/debug-zip`) and `tango doctor`. Read-only
 * apart from a scratch directory created and removed under the sessions dir. Never prints or
 * returns a secret: key checks say whether one resolves, redaction says how many values are
 * watched, the proxy line never carries the credentials of a proxy URL.
 */
import { accessSync, constants, existsSync, readdirSync, statSync } from 'node:fs';
import { mkdir, mkdtemp, rm } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { keyProblem, sessionsDir, tangoDir } from './config.js';
import { proxyStatus } from './env-proxy.js';
import { installCommand, resolveCommand, SERVERS } from './lsp.js';
import type { ModelSpec } from './types.js';
import { presetsStatus } from './remote-presets.js';

/** Bytes on disk under the tar-snapshot dir (snapshots/<session>/<file>) and how many sessions it holds. */
function snapshotUsage(dir: string): { bytes: number; sessions: number } {
  const out = { bytes: 0, sessions: 0 };
  let sessionDirs: string[];
  try {
    sessionDirs = readdirSync(dir, { withFileTypes: true })
      .filter((e) => e.isDirectory())
      .map((e) => e.name);
  } catch {
    return out;
  }
  out.sessions = sessionDirs.length;
  for (const s of sessionDirs) {
    let files: string[];
    try {
      files = readdirSync(join(dir, s));
    } catch {
      continue;
    }
    for (const f of files) {
      try {
        out.bytes += statSync(join(dir, s, f)).size;
      } catch {}
    }
  }
  return out;
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${n}B`;
  if (n < 1024 ** 2) return `${Math.round(n / 1024)}K`;
  if (n < 1024 ** 3) return `${Math.round(n / 1024 ** 2)}M`;
  return `${(n / 1024 ** 3).toFixed(1)}G`;
}

/** Past this the tar fallback is piling up faster than any workspace justifies (it reached 31 GB once). */
const SNAPSHOTS_OVER = 5 * 1024 ** 3;

export interface DoctorCheck {
  name: string;
  ok: boolean;
  detail: string;
}

export interface DoctorInput {
  /** the directory the session runs (or would run) in */
  cwd: string;
  /** the resolved model (its key is what gets checked), or a model that could not be chosen —
   *  no key anywhere, an unknown id — with the reason, which doctor reports as the finding */
  model: ModelSpec | { id: string; problem: string };
  /** the merged config, project layers included */
  config: { redactSecrets?: boolean; lspDiagnostics?: boolean; remotePresets?: boolean };
}

export async function runDoctor({ cwd, model, config }: DoctorInput): Promise<DoctorCheck[]> {
  const checks: DoctorCheck[] = [];
  const add = (name: string, ok: boolean, detail = '') => checks.push({ name, ok, detail });

  const gitOk = (() => {
    try {
      accessSync(join(cwd, '.git'), constants.F_OK);
      return true;
    } catch {
      return false;
    }
  })();
  add(
    'git',
    gitOk,
    gitOk
      ? 'repo detected — time travel checkpoints active'
      : resolve(cwd) === resolve(homedir())
        ? 'home directory, not a git repo — tar snapshots skipped (every project at once is not a workspace)'
        : 'not a git repo — tar fallback snapshots (deps and caches excluded)'
  );

  let homeWritable = false;
  try {
    // the sessions dir exists once a session was opened; `tango doctor` on a fresh install
    // has not, and must not report that as unwritable
    await mkdir(sessionsDir(), { recursive: true });
    const d = await mkdtemp(join(sessionsDir(), 'doctor-'));
    await rm(d, { recursive: true, force: true });
    homeWritable = true;
  } catch {}
  add('TANGO_HOME writable', homeWritable);
  add('sessions dir', homeWritable, sessionsDir());
  // what the tar fallback has on disk — the number that grew to 31 GB unnoticed
  const snapDir = join(tangoDir(), 'snapshots');
  const usage = snapshotUsage(snapDir);
  add(
    'snapshots',
    usage.bytes <= SNAPSHOTS_OVER,
    !existsSync(snapDir)
      ? 'none yet'
      : `${fmtBytes(usage.bytes)} · ${usage.sessions} session${usage.sessions === 1 ? '' : 's'}${usage.bytes > SNAPSHOTS_OVER ? ' · over 5G, old session dirs can go' : ''} · ${snapDir}`
  );

  if ('problem' in model) {
    add('model key', false, `${model.id}: ${model.problem}`);
  } else {
    // keyProblem's text starts with the id; the line has it already
    const issue = keyProblem(model);
    const why = issue?.startsWith(`${model.id}: `) ? issue.slice(model.id.length + 2) : issue;
    add('model key', !issue, issue ? `${model.id}: no api key configured (${why})` : `${model.id} ready`);
  }

  // how http(s)_proxy is being handled in this process
  add('proxy', true, proxyStatus());
  add('node', true, process.version);

  // tool-output secret redaction: whether it is on, and how many values it watches
  const { knownSecrets } = await import('./redact.js');
  const watched = config.redactSecrets === false ? [] : await knownSecrets().catch(() => []);
  add(
    'secret redaction',
    config.redactSecrets !== false,
    config.redactSecrets === false ? 'off (redactSecrets: false)' : `${watched.length} value${watched.length === 1 ? '' : 's'} watched`
  );
  add(
    'lsp diagnostics',
    config.lspDiagnostics !== false,
    config.lspDiagnostics === false ? 'off (lspDiagnostics: false)' : 'on · after each edit of a file whose server is installed'
  );
  // the remote presets file: where the presets in use come from, and whether the last fetch landed
  const ps = presetsStatus(Date.now(), config);
  add(
    'remote presets',
    !ps.error,
    !ps.enabled
      ? 'off (remotePresets: false or TANGO_PRESETS=off) — built-ins and models.json only'
      : ps.source === 'remote'
        ? `${ps.url} · fetched ${ps.ageHours}h ago${ps.error ? ` · last fetch failed: ${ps.error}` : ''}`
        : ps.error
          ? `fetch failed: ${ps.error} — built-ins only (${ps.url})`
          : `not fetched yet — built-ins only (${ps.url})`
  );
  // language servers for the lsp tool: what runs, and how to get what doesn't
  for (const def of SERVERS) {
    const found = resolveCommand(def, cwd);
    const how = installCommand(def);
    add(
      `lsp ${def.language}`,
      !!found,
      found ? found[0] : how ? `not installed · ${how}` : `not installed · needs ${def.install.map((r) => r.needs).join(' or ')}`
    );
  }
  return checks;
}

/** `tango doctor`: one line per check, ✓ or ✗, then the detail. */
export function formatDoctor(checks: DoctorCheck[]): string {
  return checks.map((c) => `${c.ok ? '✓' : '✗'} ${c.name}${c.detail ? `  ${c.detail}` : ''}`).join('\n');
}
