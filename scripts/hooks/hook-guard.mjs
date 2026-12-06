#!/usr/bin/env node
/**
 * Repo-local guard for tango's own hook code (Rust: crates/tango-core/src/hooks.rs and the
 * host bus that fires events), itself run as a tango hook.
 *
 *   PostToolUse (edit|write) on hook code: every HOOK_EVENTS entry must be named by a
 *     `#[test]` in crates/tango-core/src; one without → exit 2.
 *   Stop: hook code changed (uncommitted, or committed but not pushed) → the coverage check
 *     plus the hook tests must pass; any failure → exit 2 so the model goes back and fixes it.
 *     Verified once per content of the hook files (a stamp under .git).
 *
 * Coverage: a `#[test]` in crates/tango-core/src whose body names the event covers it. The
 * per-event tests live in crates/tango-core/src/host_hook_tests.rs (one per event, through the
 * real bus with a hook that really runs); the TS suite had the same rule
 * (tests/hooks-e2e.test.ts, deleted with the TS on 2026-12-06 — tag `ts-final`).
 *
 * Outside the tango repo (no crates/tango-core/src/hooks.rs in the cwd) it does nothing.
 * Usage: node scripts/hooks/hook-guard.mjs [--check]   (--check: run everything, no stdin)
 */
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
// Run directly? `import.meta.url === file://…argv[1]` never holds on Windows (backslashes, drive
// letter case), so real paths are compared.
const isMain = (() => {
  try {
    return realpathSync.native(fileURLToPath(import.meta.url)) === realpathSync.native(process.argv[1]);
  } catch {
    return false;
  }
})();

const ROOT = realpathSync(process.cwd());
/** Resolve symlinks (macOS /var → /private/var) so paths compare; a new file → its dir's real path. */
const real = (p) => {
  try {
    return realpathSync(p);
  } catch {
    return join(real(dirname(p)), p.slice(dirname(p).length + 1));
  }
};
const CORE = join(ROOT, 'crates/tango-core/src');
const HOOKS_SRC = join(CORE, 'hooks.rs');
/** files whose change means "hook code changed" */
export const HOOK_PATHS = ['crates/tango-core/src/hooks.rs', 'crates/tango-core/src/host.rs', 'scripts/hooks'];

/** The events HOOK_EVENTS declares. */
export function hookEvents(hooksSrc) {
  const m = /HOOK_EVENTS: &\[&str\] = &\[([^\]]*)\]/.exec(hooksSrc);
  if (!m) return ['(HOOK_EVENTS not found in crates/tango-core/src/hooks.rs)'];
  return [...m[1].matchAll(/"([A-Za-z]+)"/g)].map((x) => x[1]);
}

/** `[name, body]` of every `#[test] fn` in a Rust file (brace matched). */
export function testBodies(src) {
  const out = [];
  const re = /#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn ([A-Za-z0-9_]+)\s*\(/g;
  let m;
  while ((m = re.exec(src))) {
    const i = src.indexOf('{', m.index + m[0].length - 1);
    let depth = 0;
    let j = i;
    for (; j < src.length; j++) {
      const c = src[j];
      if (c === '{') depth++;
      else if (c === '}') {
        depth--;
        if (!depth) break;
      }
    }
    out.push([m[1], src.slice(i, j + 1)]);
  }
  return out;
}

/** Events HOOK_EVENTS declares that no `#[test]` of the core names. */
export function uncoveredEvents(hooksSrc, coreDir) {
  const tests = readdirSync(coreDir)
    .filter((f) => f.endsWith('.rs'))
    .sort()
    .flatMap((f) => testBodies(readFileSync(join(coreDir, f), 'utf8')));
  const names = (ev) => body => body.includes(`"${ev}"`) || body.includes(`'${ev}'`);
  return hookEvents(hooksSrc).filter((ev) => !tests.some(([, body]) => names(ev)(body)));
}

/** The message for events without a test: null when every event is covered. */
export function coverageProblem(missing) {
  if (!missing.length) return null;
  return (
    `hook events without a Rust test (${missing.length}): ${missing.join(', ')}.\n` +
    `Add a #[test] in crates/tango-core/src that names the event (crates/tango-core/src/host_hook_tests.rs has one per event: ` +
    `the hook is fired through the bus and its payload and verdict are checked), update README "Hooks", then run: npm run test:hooks`
  );
}

const coverage = () => coverageProblem(uncoveredEvents(readFileSync(HOOKS_SRC, 'utf8'), CORE));

function runHookTests() {
  const r = spawnSync('cargo', ['test', '-q', '-p', 'tango-core', 'hooks'], { cwd: ROOT, encoding: 'utf8', timeout: 110_000 });
  if (r.status === 0) return null;
  if (r.error && r.error.code === 'ETIMEDOUT') return 'hook tests did not finish in 110s (run `cargo test -p tango-core hooks` yourself)';
  const out = `${r.stdout}\n${r.stderr}`;
  const fails = out.split('\n').filter((l) => /FAILED|^error|panicked at|assertion/.test(l)).slice(0, 30).join('\n');
  return `hook tests failed (cargo test -p tango-core hooks):\n${fails || out.slice(-2000)}`;
}

const git = (...args) => spawnSync('git', args, { cwd: ROOT, encoding: 'utf8' }).stdout ?? '';

/** Hook files changed in the working tree, or in commits not yet on the upstream. */
function changedHookFiles() {
  const dirty = git('status', '--porcelain', '--', ...HOOK_PATHS).split('\n').filter(Boolean).map((l) => l.slice(3));
  const hasUpstream = spawnSync('git', ['rev-parse', '@{u}'], { cwd: ROOT }).status === 0;
  const ahead = hasUpstream ? git('diff', '--name-only', '@{u}', 'HEAD', '--', ...HOOK_PATHS).split('\n').filter(Boolean) : [];
  return [...new Set([...dirty, ...ahead])];
}

/** Content hash of every hook file: the cache key for "already verified". */
function hookHash() {
  const h = createHash('sha256');
  const walk = (p) => {
    const abs = join(ROOT, p);
    if (!existsSync(abs)) return;
    if (statSync(abs).isDirectory()) for (const f of readdirSync(abs).sort()) walk(join(p, f));
    else h.update(p + '\0').update(readFileSync(abs));
  };
  HOOK_PATHS.forEach(walk);
  return h.digest('hex');
}
/**
 * Where git keeps this checkout's metadata: `.git` in a plain clone, the `.git/worktrees/<name>`
 * directory `git worktree` made (its `.git` is a file, so nothing can be written under it), or
 * null outside a repository.
 */
export function gitDir(cwd = process.cwd()) {
  const r = spawnSync('git', ['rev-parse', '--git-dir'], { cwd, encoding: 'utf8' });
  if (r.status !== 0) return null;
  const dir = resolve(cwd, r.stdout.trim());
  return existsSync(dir) && statSync(dir).isDirectory() ? dir : null;
}
const STAMP = gitDir() && join(gitDir(), 'hook-guard-ok');
const verified = () => !!STAMP && existsSync(STAMP) && readFileSync(STAMP, 'utf8') === hookHash();
const markVerified = () => !!STAMP && writeFileSync(STAMP, hookHash());

const isHookPath = (p) => HOOK_PATHS.some((h) => p === h || p.startsWith(h + '/'));

function block(reason) {
  process.stderr.write(reason + '\n');
  process.exit(2);
}

function main() {
  if (!existsSync(HOOKS_SRC)) return; // not the tango repo
  if (process.argv.includes('--check')) {
    const problem = coverage() ?? runHookTests();
    if (problem) block(problem);
    markVerified();
    process.stdout.write('hook coverage ok, hook tests pass\n');
    return;
  }
  let ev = {};
  try {
    ev = JSON.parse(readFileSync(0, 'utf8') || '{}');
  } catch {
    return;
  }
  if (ev.hook_event_name === 'PostToolUse') {
    const p = ev.tool_input?.path;
    if (typeof p !== 'string') return;
    const rel = relative(ROOT, real(resolve(ev.cwd ?? ROOT, p)));
    if (!isHookPath(rel)) return;
    const problem = coverage();
    if (problem) block(problem);
    return;
  }
  if (ev.hook_event_name === 'Stop') {
    if (!changedHookFiles().length || verified()) return;
    const problem = coverage() ?? runHookTests();
    if (!problem) return markVerified();
    // keeps blocking while it fails; tango stops honoring a Stop hook after 3 sends
    block(problem);
  }
}

if (isMain) main();
