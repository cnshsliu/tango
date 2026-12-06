import { existsSync, readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tangoDir } from './paths.js';
import { GATEWAY_CONTEXT_WINDOW, gateways } from './gateway-defs.js';
import { resolveApiKey } from './models/util.js';
import type { ModelSpec } from './types.js';

export {
  GATEWAY_CONTEXT_WINDOW,
  GATEWAYS,
  gatewayById,
  gatewayByKeyEnv,
  gateways,
  keyHelp,
  noKeyHelp
} from './gateway-defs.js';
export type { Gateway } from './gateway-defs.js';

/**
 * Live gateway catalogs. The three sources are separate services with separate keys; `/models` on
 * each keyed source is cached so a new model shows up without a tango release. Static metadata and
 * missing-key help live in gateway-defs.ts so model-key resolution does not import network code.
 */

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
        contextWindow: GATEWAY_CONTEXT_WINDOW,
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
