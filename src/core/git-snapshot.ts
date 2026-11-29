/**
 * Workspace snapshots for time travel. Git repos: a commit built on a TEMP index
 * (GIT_INDEX_FILE), so the user's branch, index and status are never touched.
 * Non-git dirs: a tar.gz under TANGO_HOME/snapshots, addressed as "tar:<abs path>".
 *
 * The tar fallback is bounded: the home directory is never tarred, dependency and
 * OS trees are excluded, a workspace past TAR_LIMITS is skipped rather than left as
 * a half-written archive, a failed tar is deleted, and session dirs idle for more
 * than STALE_SESSION_MS are pruned. Unbounded, a session opened in ~ wrote ~1 GB of
 * truncated miniconda3 archives per turn and nothing ever deleted them.
 */
import { spawnSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { existsSync, readdirSync, statSync } from 'node:fs';

/**
 * Every file under `root`, relative to it, without `.git` — what `find root -type f` listed
 * before (Windows' find is a different program: there the list came back empty).
 */
function listFiles(root: string, dir: string = root, out: string[] = []): string[] {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const e of entries) {
    const abs = join(dir, e.name);
    if (e.isDirectory()) {
      if (e.name === '.git' || e.name === 'node_modules') continue;
      listFiles(root, abs, out);
    } else if (e.isFile()) {
      out.push(relative(root, abs));
    }
  }
  return out;
}
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';
import { homedir } from 'node:os';

function git(cwd: string, args: string[], env: NodeJS.ProcessEnv = {}): string {
  const r = spawnSync('git', args, { cwd, encoding: 'utf8', env: { ...process.env, ...env }, timeout: 10_000 });
  if (r.status !== 0) throw new Error(`git ${args[0]}: ${(r.stderr || r.stdout).trim()}`);
  return r.stdout;
}

function gitOk(cwd: string, args: string[], env: NodeJS.ProcessEnv = {}): string | null {
  const r = spawnSync('git', args, { cwd, encoding: 'utf8', env: { ...process.env, ...env }, timeout: 10_000 });
  return r.status === 0 ? r.stdout : null;
}

/** Repo root for cwd, or null when not inside a git repository. */
function repoRoot(cwd: string): string | null {
  return gitOk(cwd, ['rev-parse', '--show-toplevel'])?.trim() ?? null;
}

function tarDir(): string {
  return join(process.env.TANGO_HOME ?? join(homedir(), '.tango'), 'snapshots');
}

let tarSeq = 0;

/**
 * Never tarred at any depth: reproducible dependency/cache trees and OS-managed
 * state (macOS `Library`, Windows `AppData`) — not workspace files. bsdtar and GNU tar
 * both match a bare name against every path component.
 */
const TAR_EXCLUDES = [
  '.git', 'node_modules', '__pycache__', '.venv', 'venv', 'venvs',
  '.cache', '.npm', '.pnpm-store', '.yarn', '.gradle', '.m2',
  'miniconda3', 'anaconda3', '.conda',
  'Library', 'AppData',
];

/** A workspace bigger than this is skipped: tar would hit its 60 s timeout mid-write. */
export const TAR_LIMITS = { files: 20_000, bytes: 512 * 1024 * 1024 };

/** Session snapshot dirs with no activity for this long are removed. */
const STALE_SESSION_MS = 7 * 24 * 3600_000;

/**
 * What tar would walk from `root`: file count and total bytes, TAR_EXCLUDES applied
 * and symlinks skipped (tar stores them as links). Stops once either limit is passed.
 */
function measureTree(root: string, limits: { files: number; bytes: number }): { files: number; bytes: number } {
  const out = { files: 0, bytes: 0 };
  const walk = (dir: string): void => {
    if (out.files > limits.files || out.bytes > limits.bytes) return;
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      const abs = join(dir, e.name);
      if (e.isDirectory()) {
        if (!TAR_EXCLUDES.includes(e.name)) walk(abs);
      } else if (e.isFile()) {
        out.files++;
        try {
          out.bytes += statSync(abs).size;
        } catch {
          // unreadable: tar will fail on it and the archive is deleted anyway
        }
      }
    }
  };
  walk(root);
  return out;
}

/** Remove session snapshot dirs idle for over STALE_SESSION_MS — nothing else ever deletes them. */
async function pruneStaleSessionDirs(base: string): Promise<void> {
  let sessions: string[];
  try {
    sessions = readdirSync(base);
  } catch {
    return;
  }
  const cutoff = Date.now() - STALE_SESSION_MS;
  for (const s of sessions) {
    const dir = join(base, s);
    try {
      if (statSync(dir).mtimeMs < cutoff) await rm(dir, { recursive: true, force: true });
    } catch {
      // best effort
    }
  }
}

/**
 * Snapshot the workspace at cwd. Returns a commit hash (git repos) or
 * "tar:<path>" (plain directories); null when the tar fallback is skipped (home
 * directory, past `limits`) or fails.
 */
export async function takeSnapshot(
  cwd: string,
  sessionId = 'adhoc',
  limits: { files: number; bytes: number } = TAR_LIMITS
): Promise<string | null> {
  const root = repoRoot(cwd);
  if (root) {
    try {
      const tmpIndex = await mkdtemp(join(tmpdir(), 'tango-idx-'));
      try {
        const env = { GIT_INDEX_FILE: join(tmpIndex, 'index') };
        git(root, ['add', '-A', '--'], env); // populates the temp index only
        const tree = git(root, ['write-tree'], env).trim();
        // chain onto the session's ref so every snapshot stays reachable —
        // unreachable commits would be pruned by a routine `git gc`
        const ref = `refs/tango/checkpoints/${sessionId}`;
        const prev = gitOk(root, ['rev-parse', '--verify', ref]);
        const hash = git(
          root,
          prev
            ? ['commit-tree', tree, '-p', prev.trim(), '-m', 'tango checkpoint']
            : ['commit-tree', tree, '-m', 'tango checkpoint'],
          env
        ).trim();
        git(root, ['update-ref', ref, hash]);
        return hash;
      } finally {
        await rm(tmpIndex, { recursive: true, force: true });
      }
    } catch {
      return null;
    }
  }
  // tar fallback for non-git directories
  if (resolve(cwd) === resolve(homedir())) return null; // every project at once is not a workspace
  const size = measureTree(cwd, limits);
  if (size.files > limits.files || size.bytes > limits.bytes) return null;
  try {
    const base = tarDir();
    await pruneStaleSessionDirs(base);
    const dir = join(base, sessionId);
    await mkdir(dir, { recursive: true });
    const path = join(dir, `${Date.now()}-${tarSeq++}.tar.gz`);
    // built-in excludes, then a .gitignore when one exists (best-effort: globs, no negation support)
    const args = ['-czf', path, ...TAR_EXCLUDES.map((x) => `--exclude=${x}`)];
    const ignoreFile = join(cwd, '.gitignore');
    if (existsSync(ignoreFile)) {
      for (const line of (await readFile(ignoreFile, 'utf8')).split('\n')) {
        const pat = line.trim().replace(/\/$/, '');
        if (pat && !pat.startsWith('#') && !pat.startsWith('!')) args.push(`--exclude=${pat}`);
      }
    }
    args.push('-C', cwd, '.');
    const r = spawnSync('tar', args, { encoding: 'utf8', timeout: 60_000 });
    if (r.status !== 0) {
      // a timed-out or errored tar leaves a truncated archive: unusable, referenced by nothing
      await rm(path, { force: true });
      return null;
    }
    // cleanup policy: keep the newest 50 snapshots per session
    const tars = readdirSync(dir)
      .filter((f) => f.endsWith('.tar.gz'))
      .map((f) => ({ f, m: statSync(join(dir, f)).mtimeMs }))
      .sort((a, b) => b.m - a.m);
    for (const old of tars.slice(50)) await rm(join(dir, old.f), { force: true });
    return `tar:${path}`;
  } catch {
    return null;
  }
}

/** Files inside a snapshot, repo/workspace-relative posix paths. */
export async function snapshotFileList(cwd: string, snap: string): Promise<Set<string>> {
  if (snap.startsWith('tar:')) {
    const r = spawnSync('tar', ['-tzf', snap.slice(4)], { encoding: 'utf8', timeout: 10_000 });
    if (r.status !== 0) return new Set();
    return new Set(
      r.stdout
        .split('\n')
        .map((l) => l.trim().replace(/^\.\//, ''))
        .filter((l) => l && !l.endsWith('/'))
    );
  }
  const root = repoRoot(cwd) ?? cwd;
  const out = gitOk(root, ['ls-tree', '-r', '--name-only', snap]) ?? '';
  return new Set(out.split('\n').filter(Boolean));
}

export interface RestoreReport {
  restored: number;
  deleted: string[];
  kept: string[];
  /** tracked files whose on-disk (user-edited) content is being replaced by the snapshot */
  overwritten: string[];
  /** gitlink (submodule) entries in the snapshot — restored as pointers, contents not snapshotted */
  submodules: number;
}

/** Restore a snapshot with smart-delete semantics (design spec §3.3).
 * `protect`: files never deleted even if a later snapshot knows them (e.g. user files
 * created between two dropped turns — detected by checkpoint pair-diffs in serve). */
export async function restoreSnapshot(cwd: string, target: string, later: string[], protect: Set<string> = new Set()): Promise<RestoreReport> {
  const root = repoRoot(cwd) ?? cwd;
  let overwritten: string[] = [];
  const targetFiles = await snapshotFileList(cwd, target);
  // union of files present in any LATER snapshot — the candidates for deletion
  const laterFiles = new Set<string>();
  for (const h of later) for (const f of await snapshotFileList(cwd, h)) laterFiles.add(f);

  // 1. put every target-tree file back on disk
  if (target.startsWith('tar:')) {
    const tmp = await mkdtemp(join(tmpdir(), 'tango-restore-'));
    try {
      const ex = spawnSync('tar', ['-xzf', target.slice(4), '-C', tmp], { encoding: 'utf8', timeout: 60_000 });
      if (ex.status !== 0) throw new Error(`tar extract failed: ${(ex.stderr || '').trim()}`);
      // cp -p keeps executable bits and mtimes
      for (const f of targetFiles) {
        const src = join(tmp, f);
        if (!existsSync(src)) continue;
        const dest = join(root, f);
        await mkdir(dirname(dest), { recursive: true });
        const cp = spawnSync('cp', ['-p', src, dest], { encoding: 'utf8', timeout: 10_000 });
        if (cp.status !== 0) throw new Error(`cp failed for ${f}: ${(cp.stderr || '').trim()}`);
      }
    } finally {
      await rm(tmp, { recursive: true, force: true });
    }
  } else {
    const tmpIndex = await mkdtemp(join(tmpdir(), 'tango-idx-'));
    try {
      const env = { GIT_INDEX_FILE: join(tmpIndex, 'index') };
      git(root, ['read-tree', target], env); // throws when the snapshot was pruned
      // report user edits about to be clobbered: worktree files differing from the target
      const diff = gitOk(root, ['diff', '--name-only', '--'], env);
      overwritten = (diff ?? '')
        .split('\n')
        .map((l) => l.trim())
        .filter(Boolean);
      git(root, ['checkout-index', '-a', '-f', '--'], env); // writes worktree files
    } finally {
      await rm(tmpIndex, { recursive: true, force: true });
    }
  }

  // 2. smart delete: on disk, not in the target tree, but in a later snapshot → agent leftover
  const deleted: string[] = [];
  for (const f of laterFiles) {
    if (targetFiles.has(f)) continue;
    if (protect.has(f)) continue; // user-created between dropped turns — never delete
    const abs = join(root, f);
    if (!existsSync(abs)) continue;
    await rm(abs, { force: true });
    deleted.push(f);
  }

  // 3. report files on disk that no snapshot knows about (the user's own work) — untouched
  const kept: string[] = [];
  const known = new Set([...targetFiles, ...laterFiles]);
  for (const rel of listFiles(root)) {
    if (!known.has(rel)) kept.push(rel);
    if (kept.length >= 200) break; // big repos would flood the result frame
  }

  // 4. gitlink (submodule) entries snapshot as pointers only — surface that
  let submodules = 0;
  if (!target.startsWith('tar:')) {
    const full = gitOk(root, ['ls-tree', '-r', target], { }) ?? '';
    for (const line of full.split('\n')) if (line.startsWith('160000')) submodules++;
  }

  return { restored: targetFiles.size, deleted, kept, overwritten, submodules };
}
