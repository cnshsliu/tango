import { mkdir, readFile, readdir, rename, unlink, writeFile } from 'node:fs/promises';
import { renameRetry } from './fs-retry.js';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { tangoDir } from './config.js';
import type { SessionStore } from './session.js';
import type { Message } from './types.js';

/**
 * /handoff inbox. The sender never writes into another session's JSONL: that session may be
 * live in another window, whose in-memory entries (and rewind indices) would drift. Instead
 * each handoff is one file under <tango>/handoffs/<targetId>/, and whichever process owns the
 * target session merges it (on open, before each prompt, on history).
 */
export interface QueuedHandoff {
  from: string;
  /** the brief, or for `via: 'copy'` the flattened transcript */
  summary: string;
  queuedAt: string;
  /** 'copy' = /handoff --full (verbatim transcript, no model call); absent = a written brief */
  via?: 'handoff' | 'copy';
  /** /share --run: the receiver may auto-start a turn on this (policy autoRun, default auto) */
  wake?: boolean;
  depth?: number;
}

export const handoffInbox = (targetId: string) => join(tangoDir(), 'handoffs', targetId);

/** Queue a brief for `targetId`; returns its queue id (for /handoff cancel). */
export async function queueHandoff(targetId: string, h: Omit<QueuedHandoff, 'queuedAt'>): Promise<string> {
  const dir = handoffInbox(targetId);
  await mkdir(dir, { recursive: true });
  const queueId = randomUUID().slice(0, 8);
  const name = `${Date.now()}-${queueId}`;
  // write then rename: a draining reader never sees a half-written file
  await writeFile(join(dir, `${name}.tmp`), JSON.stringify({ ...h, queuedAt: new Date().toISOString() }), 'utf8');
  await renameRetry(join(dir, `${name}.tmp`), join(dir, `${name}.json`));
  return queueId;
}

/** A queued brief older than this is discarded (with a notice) instead of merged. */
export const HANDOFF_TTL_MS = 7 * 24 * 3600 * 1000;

const expired = (h: QueuedHandoff, now: number) => now - Date.parse(h.queuedAt) > HANDOFF_TTL_MS;

/** Queue id = the random part of the file name (`[ms]-[id].json`). */
const queueIdOf = (file: string) => file.replace(/\.json$/, '').split('-').slice(1).join('-');

export interface DrainResult {
  merged: QueuedHandoff[];
  expired: QueuedHandoff[];
}

/** Merge queued handoffs into `store` (oldest first); expired ones are deleted, not merged. */
export async function drainHandoffs(store: SessionStore, now = Date.now()): Promise<DrainResult> {
  const dir = handoffInbox(store.id);
  const res: DrainResult = { merged: [], expired: [] };
  if (!existsSync(dir)) return res;
  for (const f of (await readdir(dir)).filter((n) => n.endsWith('.json')).sort()) {
    const path = join(dir, f);
    // claim first: a concurrent /handoff cancel either wins (we skip) or loses (ENOENT for it)
    const claimed = path.replace(/\.json$/, '.claimed');
    try {
      await renameRetry(path, claimed);
    } catch {
      continue;
    }
    let h: QueuedHandoff;
    try {
      h = JSON.parse(await readFile(claimed, 'utf8'));
    } catch {
      await renameRetry(claimed, path).catch(() => {}); // unreadable: leave it for a human
      continue;
    }
    if (expired(h, now)) {
      res.expired.push(h);
    } else {
      await store.addHandoff(h.from, h.summary, h.via ?? 'handoff', h.wake, h.depth);
      res.merged.push(h);
    }
    await unlink(claimed).catch(() => {});
  }
  return res;
}

export interface PendingHandoff extends QueuedHandoff {
  queueId: string;
  target: string;
  expired: boolean;
}

/** Every brief still waiting in any inbox, oldest first. */
export async function listHandoffs(now = Date.now()): Promise<PendingHandoff[]> {
  const root = join(tangoDir(), 'handoffs');
  if (!existsSync(root)) return [];
  const out: PendingHandoff[] = [];
  for (const target of await readdir(root)) {
    const files = await readdir(join(root, target)).catch(() => [] as string[]);
    for (const f of files.filter((n) => n.endsWith('.json'))) {
      try {
        const h: QueuedHandoff = JSON.parse(await readFile(join(root, target, f), 'utf8'));
        out.push({ ...h, queueId: queueIdOf(f), target, expired: expired(h, now) });
      } catch {}
    }
  }
  return out.sort((a, b) => a.queuedAt.localeCompare(b.queuedAt));
}

/**
 * Delete every expired brief in any inbox; returns what was deleted. Without this, a brief for a
 * session that is never reopened would sit on disk forever (drain only runs in the owner).
 * Races: a concurrent drain claims by rename first, so our unlink of the .json just misses.
 */
export async function purgeExpiredHandoffs(now = Date.now()): Promise<PendingHandoff[]> {
  const root = join(tangoDir(), 'handoffs');
  const gone: PendingHandoff[] = [];
  for (const h of await listHandoffs(now)) {
    if (!h.expired) continue;
    const dir = handoffInbox(h.target);
    const file = (await readdir(dir).catch(() => [] as string[])).find((n) => n.endsWith(`-${h.queueId}.json`));
    if (!file) continue;
    try {
      await unlink(join(root, h.target, file));
      gone.push(h);
    } catch {}
  }
  return gone;
}

/** Delete one queued brief by queue id (or unique prefix); returns what was removed. */
export async function cancelHandoff(ref: string): Promise<PendingHandoff> {
  const hits = (await listHandoffs()).filter((h) => h.queueId.startsWith(ref));
  if (!hits.length) throw new Error(`no queued handoff matches "${ref}" (already merged or cancelled?)`);
  if (hits.length > 1) throw new Error(`ambiguous "${ref}": ${hits.map((h) => h.queueId).join(', ')}`);
  const h = hits[0];
  const dir = handoffInbox(h.target);
  const file = (await readdir(dir)).find((n) => n.endsWith(`-${h.queueId}.json`));
  try {
    await unlink(join(dir, file ?? ''));
  } catch {
    throw new Error(`handoff ${h.queueId} was merged just now`);
  }
  return h;
}

/** /handoff --full budget: the copied transcript is cut from the oldest turn down to this. */
export const FULL_COPY_TOKENS = 40_000;
const CHARS_PER_TOKEN = 3.5; // same estimate as messageTokens in agent.ts

/** The one argument that says what a tool call did ("bash: npm test", "edit: src/x.ts"). */
function callLine(name: string, input: unknown): string {
  const o = (input && typeof input === 'object' ? input : {}) as Record<string, unknown>;
  const key = ['command', 'path', 'file_path', 'pattern', 'url', 'query', 'description', 'name', 'prompt']
    .map((k) => o[k])
    .find((v) => typeof v === 'string' && v.trim()) as string | undefined;
  const arg = (key ?? JSON.stringify(input ?? {})).replace(/\s+/g, ' ').trim();
  return `  → ${name}: ${arg.length > 160 ? arg.slice(0, 159) + '…' : arg}`;
}

/** A user message with typed text, not only tool results: where a turn begins. */
const startsTurn = (m: Message) => m.role === 'user' && m.content.some((b) => b.type === 'text');

/**
 * /handoff --full: the conversation as plain text for another session — user and assistant
 * text in full, each tool call as one line (tool output left out), images as a placeholder,
 * thinking dropped. A compaction summary at the head is kept; past `maxTokens` the oldest
 * turns go first and a line says how many. Returns '' when there is nothing to copy.
 */
export function fullTranscript(messages: Message[], maxTokens = FULL_COPY_TOKENS): string {
  const render = (m: Message): string[] => {
    const out: string[] = [];
    for (const b of m.content) {
      if (b.type === 'text' && b.text.trim()) out.push(`${m.role === 'user' ? 'user' : 'assistant'}: ${b.text.trim()}`);
      else if (b.type === 'image') out.push(`${m.role}: [image]`);
      else if (b.type === 'tool_call') out.push(callLine(b.name, b.input));
    }
    return out;
  };
  let head: string[] = [];
  let rest = messages;
  const first = messages[0];
  if (first && first.content.some((b) => b.type === 'text' && b.text.startsWith('<summary of earlier conversation>'))) {
    head = [first.content.map((b) => (b.type === 'text' ? b.text : '')).join('').trim()];
    rest = messages.slice(1);
  }
  // group into turns, each starting at a typed user message
  const turns: string[] = [];
  let cur: string[] = [];
  for (const m of rest) {
    if (startsTurn(m) && cur.length) {
      turns.push(cur.join('\n'));
      cur = [];
    }
    cur.push(...render(m));
  }
  if (cur.length) turns.push(cur.join('\n'));
  const kept = turns.filter((t) => t.trim());
  if (!kept.length && !head.length) return '';
  const budget = maxTokens * CHARS_PER_TOKEN;
  const size = (xs: string[]) => xs.reduce((n, x) => n + x.length + 2, 0);
  let dropped = 0;
  // the newest turn always stays, even alone over budget (then it is cut from its start)
  while (kept.length > 1 && size(head) + size(kept) > budget) {
    kept.shift();
    dropped++;
  }
  if (kept.length === 1 && size(head) + size(kept) > budget) {
    const room = Math.max(0, budget - size(head));
    kept[0] = '…' + kept[0].slice(kept[0].length - room);
  }
  const note = dropped ? [`[… ${dropped} earlier turn${dropped === 1 ? '' : 's'} omitted to stay under ~${Math.round(maxTokens / 1000)}k tokens]`] : [];
  return [...head, ...note, ...kept].join('\n\n');
}
