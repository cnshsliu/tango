import { createHash, verify } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import type { ModelSpec } from './types.js';
import { loadEnvFile, tangoDir } from './config.js';
import { presets as builtinPresets } from './models/registry.js';
import { resolveApiKey } from './models/util.js';

/**
 * Presets that live outside the binary. The built-in list in registry.ts is a snapshot that
 * works offline; the remote file — published by tknet, the user's own gateway — is the living
 * one: a model the gateway retired, a model it added, which one is the default. Every start
 * applies the last copy that was fetched (the cache) and, in the background, fetches a new one
 * when the cache is stale. The user's ~/.tango/models.json still wins over both.
 *
 * The file is signed (Ed25519, public key below): a preset names a baseUrl and an API key by
 * environment variable, so a tampered file could send keys somewhere else. A file whose
 * signature does not verify is treated as never fetched.
 */

export const REMOTE_PRESETS_URL = 'https://tknet.ai/tango/presets.json';
/** tknet's signing key for presets.json (SPKI PEM); `TANGO_PRESETS_PUBKEY` replaces it for a key rotation or a test. */
export const REMOTE_PRESETS_PUBKEY =
  '-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA1VaxIhksYGyiOqQpF6Iq2zjkxKJJRQB0o3RmRwZ1LWY=\n-----END PUBLIC KEY-----\n';

/** The schemas this build reads. A file with a larger one is ignored whole — it may mean something else. */
const SUPPORTED_SCHEMA = 1;
const DEFAULT_EXPIRES_HOURS = 12;
const FETCH_TIMEOUT_MS = 4000;
const GATEWAY_TIMEOUT_MS = 3000;
/** after a failed attempt (network, 404 excepted? no — any failure) wait this long before trying again */
const RETRY_AFTER_FAILURE_MS = 60 * 60_000;

export interface RemotePresets {
  schema: number;
  updatedAt?: string;
  /** how long a client may use this copy before fetching again; default 12 */
  expiresHours?: number;
  /** the default model's id (when its key is set); absent → the first preset with a key */
  default?: string;
  /** built-in presets to drop: models the gateway retired */
  remove?: string[];
  /** added, or merged over a built-in preset with the same id — the rule ~/.tango/models.json follows */
  presets?: ModelSpec[];
}

/** What the last successful fetch left on disk, plus when it was last tried. */
export interface PresetsCache {
  url: string;
  fetchedAt: string;
  data: RemotePresets;
  /** sha256 of the body as fetched: an identical body is "unchanged", not "updated" */
  sha256: string;
  lastAttemptAt?: string;
  lastError?: string;
}

export function presetsUrl(): string {
  return (process.env.TANGO_PRESETS_URL || REMOTE_PRESETS_URL).trim();
}

/** Off by config (`remotePresets: false`) or by env (`TANGO_PRESETS=off`): built-ins and models.json only. */
export function remotePresetsEnabled(cfg?: { remotePresets?: boolean }): boolean {
  if (process.env.TANGO_PRESETS === 'off') return false;
  return cfg?.remotePresets !== false;
}

const CACHE = () => join(tangoDir(), 'presets.cache.json');

// ---------- parsing ----------

function isStringArray(v: unknown): v is string[] {
  return Array.isArray(v) && v.every((x) => typeof x === 'string');
}

/**
 * The remote file, checked. Throws on anything a client must not half-apply: a schema it does
 * not know, a non-object, a preset without the fields a request needs.
 */
export function parseRemotePresets(text: string): RemotePresets {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch (e: any) {
    throw new Error(`presets: invalid JSON — ${e.message}`);
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new Error('presets: not an object');
  const r = raw as Record<string, unknown>;
  if (!Number.isInteger(r.schema) || (r.schema as number) < 1) throw new Error('presets: schema must be a positive integer');
  if ((r.schema as number) > SUPPORTED_SCHEMA) throw new Error(`presets: schema ${r.schema} is newer than this tango reads (${SUPPORTED_SCHEMA})`);
  const out: RemotePresets = { schema: r.schema as number };
  if (typeof r.updatedAt === 'string') out.updatedAt = r.updatedAt;
  if (r.expiresHours !== undefined) {
    if (typeof r.expiresHours !== 'number' || !(r.expiresHours >= 1 && r.expiresHours <= 24 * 14)) throw new Error('presets: expiresHours must be 1..336');
    out.expiresHours = r.expiresHours;
  }
  if (r.default !== undefined) {
    if (typeof r.default !== 'string' || !r.default) throw new Error('presets: default must be a non-empty id');
    out.default = r.default;
  }
  if (r.remove !== undefined) {
    if (!isStringArray(r.remove)) throw new Error('presets: remove must be an array of ids');
    out.remove = r.remove;
  }
  if (r.presets !== undefined) {
    if (!Array.isArray(r.presets)) throw new Error('presets: presets must be an array');
    // an entry is complete on its own, or a patch over a built-in preset with the same id
    // (`{ "id": "…", "cost": { … } }`): what is missing is filled in at merge time, and a
    // merged spec without model, api and baseUrl is refused before it is cached
    out.presets = (r.presets as unknown[]).map((p, i) => {
      if (!p || typeof p !== 'object') throw new Error(`presets: presets[${i}] is not an object`);
      const m = p as Record<string, unknown>;
      if (typeof m.id !== 'string' || !m.id.trim()) throw new Error(`presets: presets[${i}] has no id`);
      for (const k of ['model', 'baseUrl'] as const) {
        if (m[k] !== undefined && (typeof m[k] !== 'string' || !(m[k] as string).trim())) throw new Error(`presets: ${m.id} has a bad ${k}`);
      }
      if (m.api !== undefined && m.api !== 'openai-completions' && m.api !== 'anthropic-messages') throw new Error(`presets: ${m.id} has an unknown api ${String(m.api)}`);
      return m as unknown as ModelSpec;
    });
  }
  return out;
}

// ---------- signature ----------

/** Ed25519 over the exact bytes of the file; the `.sig` beside it is the signature, base64. */
export function verifyPresetsSignature(body: Buffer, signatureBase64: string, publicKeyPem = REMOTE_PRESETS_PUBKEY): boolean {
  try {
    const sig = Buffer.from(signatureBase64.trim(), 'base64');
    if (sig.length !== 64) return false;
    return verify(null, body, publicKeyPem, sig);
  } catch {
    return false;
  }
}

export function presetsPublicKey(): string {
  return (process.env.TANGO_PRESETS_PUBKEY || REMOTE_PRESETS_PUBKEY).trim() + '\n';
}

// ---------- merging ----------

/**
 * A remote preset may be short — the gateway knows the id and the price, not the context
 * window. What is missing is taken from a built-in preset for the same model (any provider):
 * the built-ins are the knowledge table.
 */
export function enrichFromKnown(spec: ModelSpec, known: ModelSpec[] = builtinPresets): ModelSpec {
  if (!spec.model) return spec; // a patch for an id that is not built in: nothing to fill in from
  const same = known.find((k) => k.model.toLowerCase() === spec.model.toLowerCase());
  if (!same) return spec;
  const out: ModelSpec = { ...spec };
  for (const f of ['contextWindow', 'maxTokens', 'reasoning', 'efforts', 'vision'] as const) {
    if (out[f] === undefined && same[f] !== undefined) (out as any)[f] = same[f];
  }
  return out;
}

/** built-ins → remote (remove, then merge/add) → the user's models.json. Order: built-ins first, new ids in file order. */
export function mergePresets(builtin: ModelSpec[], remote: RemotePresets | undefined, user: ModelSpec[]): ModelSpec[] {
  const byId = new Map<string, ModelSpec>(builtin.map((p) => [p.id, p] as const));
  if (remote) {
    for (const id of remote.remove ?? []) byId.delete(id);
    for (const m of remote.presets ?? []) {
      const base = byId.get(m.id) ?? enrichFromKnown(m, builtin);
      byId.set(m.id, { ...base, ...m });
    }
  }
  for (const m of user) byId.set(m.id, { ...byId.get(m.id), ...m });
  return [...byId.values()];
}

/** The diff between two merged lists, for the notice: `+2 ~1 −3`. */
export function diffPresets(before: ModelSpec[], after: ModelSpec[]): { added: string[]; changed: string[]; removed: string[]; summary: string } {
  const key = (m: ModelSpec) => JSON.stringify(m);
  const b = new Map(before.map((m) => [m.id, key(m)]));
  const a = new Map(after.map((m) => [m.id, key(m)]));
  const added = after.filter((m) => !b.has(m.id)).map((m) => m.id);
  const removed = before.filter((m) => !a.has(m.id)).map((m) => m.id);
  const changed = after.filter((m) => b.has(m.id) && b.get(m.id) !== a.get(m.id)).map((m) => m.id);
  const summary = [`+${added.length}`, `~${changed.length}`, `−${removed.length}`].join(' ');
  return { added, changed, removed, summary };
}

// ---------- cache ----------

export function readPresetsCacheSync(): PresetsCache | undefined {
  const file = CACHE();
  if (!existsSync(file)) return;
  try {
    const c = JSON.parse(readFileSync(file, 'utf8')) as PresetsCache;
    return c && typeof c === 'object' && c.data ? c : undefined;
  } catch {
    return undefined; // torn or hand-edited: no cache, as if never fetched
  }
}

export async function writePresetsCache(cache: PresetsCache): Promise<void> {
  await mkdir(tangoDir(), { recursive: true });
  await writeFile(CACHE(), JSON.stringify(cache, null, 2) + '\n');
}

export function cacheIsFresh(cache: PresetsCache, now = Date.now()): boolean {
  const hours = cache.data.expiresHours ?? DEFAULT_EXPIRES_HOURS;
  return now - Date.parse(cache.fetchedAt) < hours * 3_600_000;
}

/** The `default` of the copy loadModels() applied (undefined when remote presets are off or name none). */
let appliedDefault: string | undefined;
export function noteRemoteApplied(id: string | undefined): void {
  appliedDefault = id;
}
export function remoteDefault(): string | undefined {
  return appliedDefault;
}

// ---------- fetching ----------

export type RefreshOutcome = 'disabled' | 'fresh' | 'updated' | 'unchanged' | 'absent' | 'failed';

export interface RefreshResult {
  outcome: RefreshOutcome;
  /** why a fetch was not made or did not land */
  reason?: string;
  diff?: ReturnType<typeof diffPresets>;
}

async function fetchWithTimeout(url: string, ms: number): Promise<Response> {
  // no redirects: the file is read from the one host it is published on
  return fetch(url, { signal: AbortSignal.timeout(ms), redirect: 'error' });
}

/**
 * Fetch the remote presets when the cache is stale, verify and cache them. Never throws: a
 * failure keeps the cache and is reported, so a start never waits on the network for more than
 * the timeout, and never breaks on a bad file. `force` fetches even when the cache is fresh.
 */
export async function refreshRemotePresets(opts: { force?: boolean; now?: number; cfg?: { remotePresets?: boolean } } = {}): Promise<RefreshResult> {
  const now = opts.now ?? Date.now();
  if (!remotePresetsEnabled(opts.cfg)) return { outcome: 'disabled' };
  const url = presetsUrl();
  const cache = readPresetsCacheSync();
  if (!opts.force) {
    if (cache?.lastAttemptAt && now - Date.parse(cache.lastAttemptAt) < RETRY_AFTER_FAILURE_MS && cache.lastError) {
      return { outcome: 'failed', reason: `last attempt ${Math.round((now - Date.parse(cache.lastAttemptAt)) / 60_000)} min ago: ${cache.lastError}` };
    }
    if (cache && cache.url === url && cacheIsFresh(cache, now)) return { outcome: 'fresh' };
  }
  const record = async (patch: Partial<PresetsCache>) => {
    try {
      await writePresetsCache({ ...(cache ?? { url, fetchedAt: '', data: { schema: 1 }, sha256: '' }), url, lastAttemptAt: new Date(now).toISOString(), ...patch });
    } catch {
      // an unwritable home is the doctor's finding, not this function's
    }
  };
  try {
    await loadEnvFile();
    const res = await fetchWithTimeout(url, FETCH_TIMEOUT_MS);
    // not published yet: a 404, or — on a site whose every path serves its single page — a 200
    // that is not a JSON document. Nothing to apply, and not an error to retry in a minute.
    const unpublished = (why: string): RefreshResult => {
      if (cache) void record({ lastError: undefined });
      return { outcome: 'absent', reason: `${url}: ${why}` };
    };
    if (res.status === 404 || res.status === 410) return unpublished(String(res.status));
    if (!res.ok) throw new Error(`HTTP ${res.status} from ${url}`);
    const body = Buffer.from(await res.arrayBuffer());
    if (!body.toString('utf8').trimStart().startsWith('{')) {
      return unpublished(`not a JSON document (${res.headers.get('content-type') ?? 'no content-type'})`);
    }
    const sigRes = await fetchWithTimeout(url + '.sig', FETCH_TIMEOUT_MS);
    if (!sigRes.ok) throw new Error(`no signature (HTTP ${sigRes.status} for ${url}.sig)`);
    const sig = await sigRes.text();
    if (!verifyPresetsSignature(body, sig, presetsPublicKey())) throw new Error('bad signature');
    const data = parseRemotePresets(body.toString('utf8'));
    const before = mergePresets(builtinPresets, cache?.data, []);
    const after = mergePresets(builtinPresets, data, []);
    for (const m of after) {
      if (!m.model || !m.api || !m.baseUrl) throw new Error(`presets: ${m.id} is incomplete (needs model, api and baseUrl, its own or a built-in's)`);
    }
    const sha256 = createHash('sha256').update(body).digest('hex');
    await writePresetsCache({ url, fetchedAt: new Date(now).toISOString(), data, sha256 });
    return cache?.sha256 === sha256 ? { outcome: 'unchanged' } : { outcome: 'updated', diff: diffPresets(before, after) };
  } catch (e: any) {
    const reason = e?.name === 'TimeoutError' || e?.name === 'AbortError' ? `timeout after ${FETCH_TIMEOUT_MS / 1000}s` : String(e?.message ?? e);
    await record({ lastError: reason });
    return { outcome: 'failed', reason };
  }
}

/** For `tango doctor`: where the presets in use come from, and how old that copy is. */
export function presetsStatus(now = Date.now(), cfg?: { remotePresets?: boolean }): { enabled: boolean; url: string; source: 'remote' | 'builtin'; fetchedAt?: string; ageHours?: number; error?: string } {
  const url = presetsUrl();
  const enabled = remotePresetsEnabled(cfg);
  const cache = readPresetsCacheSync();
  if (!cache?.fetchedAt) return { enabled, url, source: 'builtin', error: cache?.lastError };
  return {
    enabled,
    url,
    source: 'remote',
    fetchedAt: cache.fetchedAt,
    ageHours: Math.round((now - Date.parse(cache.fetchedAt)) / 3_600_000 * 10) / 10,
    error: cache.lastError
  };
}

// ---------- gateway liveness ----------

/**
 * Which models the gateway serves right now, as `/models` on a preset's baseUrl says. A tknet
 * preset the gateway no longer lists is hidden from the picker (not deleted: the listing
 * itself may fail, and then nothing is hidden).
 */
let gateway: { baseUrl: string; listed: Set<string>; at: number } | undefined;

export function isGatewayAbsent(spec: ModelSpec): boolean {
  return !!gateway && spec.provider === 'tknet' && spec.baseUrl === gateway.baseUrl && !gateway.listed.has(spec.model);
}

/** One `/models` call per distinct baseUrl among the tknet presets that have a key. */
export async function checkGatewayModels(models: ModelSpec[], now = Date.now()): Promise<void> {
  await loadEnvFile();
  const targets = new Map<string, ModelSpec[]>();
  for (const m of models) {
    if (m.provider !== 'tknet') continue;
    try {
      resolveApiKey(m);
    } catch {
      continue; // no key: nothing to ask the gateway with
    }
    targets.set(m.baseUrl, [...(targets.get(m.baseUrl) ?? []), m]);
  }
  if (targets.size === 0) return;
  await Promise.all(
    [...targets].map(async ([baseUrl, specs]) => {
      try {
        const res = await fetch(baseUrl.replace(/\/$/, '') + '/models', {
          signal: AbortSignal.timeout(GATEWAY_TIMEOUT_MS),
          headers: { Authorization: `Bearer ${resolveApiKey(specs[0])}` }
        });
        if (!res.ok) return; // keep whatever was known; hide nothing on a bad answer
        const body = (await res.json()) as { data?: { id?: string }[] };
        const listed = new Set((body.data ?? []).map((m) => m.id ?? '').filter(Boolean));
        gateway = { baseUrl, listed, at: now };
      } catch {
        // unreachable: hide nothing
      }
    })
  );
}

export function gatewayCheckedAt(): number | undefined {
  return gateway?.at;
}
