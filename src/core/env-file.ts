/**
 * `~/.tango/env` — `KEY=VALUE` lines (quoted or not, `# comments`, optional `export`), chmod 600.
 *
 * A key is looked up when it is used, never copied into this process's environment at start:
 * `envValue(name)` is the user's own environment first and the file second, and the file is read
 * again whenever it changed on disk. An edited key therefore reaches a running tango, the task
 * daemon and every run they start without a restart; a variable the user exported keeps winning.
 *
 * Children (the bash tool, hooks, MCP servers) get the file's current values at spawn time
 * through `childEnv()`, so a command can still use `$TKNET_API_KEY`. What a tango put there is
 * not the user's own environment: the names are listed in `TANGO_ENV_FROM_FILE`, and a child
 * tango goes back to the file for those instead of trusting the copy it inherited — a stale key
 * is never mistaken for one the user set.
 */
import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { tangoDir } from './paths.js';

/** Environment variable listing (comma-separated) the names a parent tango passed down from its env file. */
export const ENV_FROM_FILE = 'TANGO_ENV_FROM_FILE';

export const envFilePath = (): string => join(tangoDir(), 'env');

/** `KEY=VALUE` lines of an env file, quoted or not, `# comments` skipped. */
export function parseEnvFile(text: string): [string, string][] {
  const out: [string, string][] = [];
  for (const line of text.split('\n')) {
    if (line.trim().startsWith('#')) continue;
    const m = /^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$/.exec(line);
    if (!m) continue;
    let v = m[2];
    if ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'"))) v = v.slice(1, -1);
    out.push([m[1], v]);
  }
  return out;
}

let cache: { path: string; stamp: string; values: Map<string, string> } | undefined;

/** mtime, ctime, size and inode: whatever an edit touches, even on a filesystem with coarse timestamps. */
function stampOf(path: string): string | undefined {
  try {
    const s = statSync(path);
    return `${s.mtimeMs}:${s.ctimeMs}:${s.size}:${s.ino}`;
  } catch {
    return undefined; // no file
  }
}

/**
 * The file as it is on disk right now, re-read only when it changed since the last call (one
 * stat per call; the first line with a name wins). No file, or an unreadable one, is empty.
 */
export function envFileValues(): Map<string, string> {
  const path = envFilePath();
  const stamp = stampOf(path);
  if (cache && cache.path === path && cache.stamp === stamp) return cache.values;
  const values = new Map<string, string>();
  if (stamp !== undefined) {
    let text: string;
    try {
      text = readFileSync(path, 'utf8');
    } catch {
      return values; // not cached: the next call tries again
    }
    for (const [name, value] of parseEnvFile(text)) if (!values.has(name)) values.set(name, value);
  }
  cache = { path, stamp: stamp ?? '', values };
  return values;
}

/** Changes whenever `~/.tango/env` was written, replaced or removed (empty when there is none): for caches that depend on it. */
export function envFileStamp(): string {
  return stampOf(envFilePath()) ?? '';
}

let marked: { raw: string; names: Set<string> } | undefined;

/** The names a parent tango passed down from its env file (`TANGO_ENV_FROM_FILE`). */
function fromFile(): Set<string> {
  const raw = process.env[ENV_FROM_FILE] ?? '';
  if (!marked || marked.raw !== raw) marked = { raw, names: new Set(raw.split(',').filter(Boolean)) };
  return marked.names;
}

/**
 * A variable's value: the user's own environment first, then `~/.tango/env` as it is now. A value
 * some tango passed down counts as the file's, not the user's, so the file is asked again.
 */
export function envValue(name: string): string | undefined {
  if (process.env[name] !== undefined && !fromFile().has(name)) return process.env[name];
  return envFileValues().get(name);
}

/**
 * The environment for a child process: this process's own, with the file's current values added
 * (the user's environment still wins) and `TANGO_ENV_FROM_FILE` naming what came from the file.
 * A name a parent tango passed down that the file no longer has is dropped: the user removed it.
 * `extra` (a server's `env`, `TANGO_PROJECT_DIR`) wins over both and is never marked.
 */
export function childEnv(extra: Record<string, string> = {}): NodeJS.ProcessEnv {
  const values = envFileValues();
  const inherited = fromFile();
  const env: NodeJS.ProcessEnv = { ...process.env };
  const names = new Set<string>();
  for (const [name, value] of values) {
    if (process.env[name] !== undefined && !inherited.has(name)) continue; // the user exported it: theirs, not the file's
    env[name] = value;
    names.add(name);
  }
  for (const name of inherited) if (!values.has(name)) delete env[name];
  for (const [name, value] of Object.entries(extra)) {
    env[name] = value;
    names.delete(name);
  }
  if (names.size) env[ENV_FROM_FILE] = [...names].sort().join(',');
  else delete env[ENV_FROM_FILE];
  return env;
}
