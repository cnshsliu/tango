import { existsSync, readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tangoDir } from './config.js';

/**
 * Context hygiene: skills and MCP servers inject instructions/tool definitions into every
 * request even when nobody uses them. Track last use (and first sight) per item so idle ones
 * can be surfaced with their estimated context cost and closed reversibly.
 */
export interface Usage {
  skills: Record<string, number>;
  mcp: Record<string, number>;
  seen: { skills: Record<string, number>; mcp: Record<string, number> };
}

export const usageFile = () => join(tangoDir(), 'usage.json');

export function loadUsage(): Usage {
  try {
    const u = JSON.parse(readFileSync(usageFile(), 'utf8'));
    return { skills: u.skills ?? {}, mcp: u.mcp ?? {}, seen: { skills: u.seen?.skills ?? {}, mcp: u.seen?.mcp ?? {} } };
  } catch {
    return { skills: {}, mcp: {}, seen: { skills: {}, mcp: {} } };
  }
}

async function saveUsage(u: Usage): Promise<void> {
  await mkdir(tangoDir(), { recursive: true });
  await writeFile(usageFile(), JSON.stringify(u, null, 1) + '\n', 'utf8');
}

/** Record a real use (a tool call touched the item). */
export async function markUsed(kind: 'skills' | 'mcp', name: string): Promise<void> {
  const u = loadUsage();
  u[kind][name] = Date.now();
  u.seen[kind][name] ??= Date.now();
  await saveUsage(u);
}

/** Record first sight so "never used" still has an age; does not count as a use. */
export async function markSeen(kind: 'skills' | 'mcp', names: string[]): Promise<void> {
  const u = loadUsage();
  let changed = false;
  for (const n of names) {
    if (u.seen[kind][n] === undefined) {
      u.seen[kind][n] = Date.now();
      changed = true;
    }
  }
  if (changed) await saveUsage(u);
}

export interface HygieneItem {
  kind: 'skill' | 'mcp';
  name: string;
  enabled: boolean;
  /** whole days since last use (or first sight when never used) */
  days: number;
  /** estimated tokens the item adds to every request */
  tokens: number;
  stale: boolean;
}

/** Cheap char-based estimate, same ratio as messageTokens. */
export const estTokens = (chars: number) => Math.round(chars / 3.5);

export function itemAgeDays(u: Usage, kind: 'skills' | 'mcp', name: string, now = Date.now()): number {
  const at = u[kind][name] ?? u.seen[kind][name] ?? now;
  return Math.floor((now - at) / 86_400_000);
}
