import type { ModelSpec } from './types.js';
import { resolveApiKey } from './models/util.js';

/**
 * Builtin models overlaid by ~/.tango/models.json, plus whether tknet's own
 * `/models` still lists a builtin row.
 *
 * https://tknet.ai/tango/presets.json answers with the site's HTML ("Supply not
 * found"). Tango does not fetch, verify, or cache that URL.
 */

const GATEWAY_TIMEOUT_MS = 3000;

/** Builtins first; a models.json row with the same id replaces that row. */
export function mergePresets(builtin: ModelSpec[], user: ModelSpec[]): ModelSpec[] {
  const byId = new Map<string, ModelSpec>(builtin.map((p) => [p.id, p]));
  for (const m of user) byId.set(m.id, { ...byId.get(m.id), ...m });
  return [...byId.values()];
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
