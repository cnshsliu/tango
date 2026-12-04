import { existsSync, readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tangoDir } from './config.js';
import { resolveApiKey } from './models/util.js';
import type { ModelSpec } from './types.js';

/**
 * The three gateway sources tango knows out of the box. They are separate services with separate
 * keys; their catalogs are NOT baked in — `/models` on each source is asked with the user's key
 * and cached, so a new model shows up without a tango release. Built-in presets stay the offline,
 * price-checked recommendation layer on top.
 */
export interface Gateway {
  id: string;
  label: string;
  baseUrl: string;
  keyEnv: string;
}

export const GATEWAYS: Gateway[] = [
  { id: 'tknet', label: 'Tknet', baseUrl: 'https://tknet.ai/api/v1', keyEnv: 'TKNET_API_KEY' },
  { id: 'tkhub', label: 'TokenHub', baseUrl: 'https://hub.tknet.ai/v1', keyEnv: 'HUB_TKNET_API_KEY' },
  { id: 'ruaara', label: 'Ruaara', baseUrl: 'https://hub.ruaara.com/v1', keyEnv: 'HUB_RUAARA_API_KEY' }
];

/** Test/advanced override: a JSON array of Gateway objects replaces the built-in three. */
export function gateways(): Gateway[] {
  const raw = process.env.TANGO_GATEWAYS_JSON;
  if (raw) {
    try {
      const v = JSON.parse(raw);
      if (Array.isArray(v) && v.length) return v as Gateway[];
    } catch {}
  }
  return GATEWAYS;
}

export interface GatewayCache {
  fetchedAt: string;
  ids: string[];
  error?: string;
}

const cacheFile = () => join(tangoDir(), 'gateway-catalog.json');
const TTL_MS = 10 * 60_000;
const FETCH_MS = 3000;

export function readCatalogCache(): Record<string, GatewayCache> {
  try {
    const raw = JSON.parse(readFileSync(cacheFile(), 'utf8')) as Record<string, GatewayCache>;
    // source ids were renamed once; carry the cached catalogs over instead of refetching
    for (const [old, now] of [['hub-tknet', 'tkhub'], ['hub-ruaara', 'ruaara']] as const) {
      if (raw[old] && !raw[now]) {
        raw[now] = raw[old];
        delete raw[old];
      }
    }
    return raw;
  } catch {
    return {};
  }
}

/** The cached dynamic catalog as model specs: usable offline, prices unknown (cost shows 0). */
export function catalogSpecs(): ModelSpec[] {
  const cache = readCatalogCache();
  const out: ModelSpec[] = [];
  for (const g of gateways()) {
    const c = cache[g.id];
    if (!c) continue;
    for (const id of c.ids) {
      out.push({
        id: `${g.id}/${id}`,
        provider: g.id,
        platform: g.label,
        model: id,
        api: 'openai-completions',
        baseUrl: g.baseUrl,
        apiKey: g.keyEnv,
        contextWindow: 128_000,
        region: 'gateway'
      });
    }
  }
  return out;
}

export interface GatewayStatus {
  id: string;
  label: string;
  keyEnv: string;
  hasKey: boolean;
  count: number;
  fetchedAt?: string;
  error?: string;
}

/** Ask each keyed source for /models (cache-first); a failure keeps the last good catalog. */
export async function refreshCatalogs(now = Date.now()): Promise<GatewayStatus[]> {
  const cache = readCatalogCache();
  const statuses: GatewayStatus[] = [];
  await Promise.all(
    gateways().map(async (g) => {
      let hasKey = false;
      try {
        resolveApiKey({ id: g.id, apiKey: g.keyEnv } as ModelSpec);
        hasKey = true;
      } catch {}
      const c = cache[g.id];
      const fresh = c && now - Date.parse(c.fetchedAt) < TTL_MS;
      let error = c?.error;
      if (hasKey && !fresh) {
        try {
          const res = await fetch(g.baseUrl.replace(/\/$/, '') + '/models', {
            signal: AbortSignal.timeout(FETCH_MS),
            headers: { Authorization: `Bearer ${resolveApiKey({ id: g.id, apiKey: g.keyEnv } as ModelSpec)}` }
          });
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const body = (await res.json()) as { data?: { id?: string }[] };
          const ids = (body.data ?? []).map((m) => m.id ?? '').filter(Boolean);
          cache[g.id] = { fetchedAt: new Date(now).toISOString(), ids };
          error = undefined;
        } catch (e: any) {
          error = String(e?.message ?? e);
          cache[g.id] = { ...(c ?? { fetchedAt: new Date(0).toISOString(), ids: [] }), error };
        }
      }
      statuses.push({
        id: g.id,
        label: g.label,
        keyEnv: g.keyEnv,
        hasKey,
        count: cache[g.id]?.ids.length ?? 0,
        fetchedAt: cache[g.id]?.fetchedAt,
        error
      });
    })
  );
  try {
    await mkdir(tangoDir(), { recursive: true });
    await writeFile(cacheFile(), JSON.stringify(cache, null, 1) + '\n', 'utf8');
  } catch {}
  return statuses;
}
