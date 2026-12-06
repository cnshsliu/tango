import type { ApiKind, ModelAdapter, ModelSpec, Prices, Usage } from '../types.js';
import { anthropicAdapter } from './anthropic.js';
import { openaiAdapter } from './openai.js';

const adapters: Record<ApiKind, ModelAdapter> = {
  'anthropic-messages': anthropicAdapter,
  'openai-completions': openaiAdapter
};

export function adapterFor(spec: ModelSpec): ModelAdapter {
  const a = adapters[spec.api];
  if (!a) throw new Error(`unknown api kind: ${spec.api}`);
  return a;
}

/**
 * Built-in presets: what ships with tango, i.e. what its authors recommend and stand behind —
 * the tknet gateway only. Everything else is the user's own: other services are added in
 * ~/.tango/models.json (see README "Model presets"), and TokenHub / Ruaara list their models
 * live from their /v1/models once their key is set (gateways.ts). Array order decides the
 * default (first preset with a key).
 */

export const presets: ModelSpec[] = [
  // tknet, the user's own gateway. Checked live on 2026-11-28 against its /v1/models (51 entries,
  // 17 models): the Claude Sonnet, Opus and Fable lines answer through the OpenAI-compatible
  // endpoint, tool calls included; every GPT and Haiku model on it answered 500 that day, on
  // the chat-completions, responses and anthropic routes alike, so none of them is listed here.
  // The first one is the default: the cheapest model that works. Prices are the gateway's list
  // prices as /v1/models reports them (USD per million tokens; it reports no cache price, and
  // has no long-input tiers).
  {
    id: 'tknet/claude-sonnet-5-5',
    region: 'gateway',
    provider: 'tknet',
    platform: 'Tknet',
    model: 'claude-sonnet-5-5',
    api: 'openai-completions',
    baseUrl: 'https://tknet.ai/api/v1',
    apiKey: 'TKNET_API_KEY',
    contextWindow: 1000000,
    maxTokens: 32768,
    reasoning: true,
    cost: { input: 1.73, output: 8.65 }
  },
  {
    id: 'tknet/claude-opus-5-5',
    region: 'gateway',
    provider: 'tknet',
    platform: 'Tknet',
    model: 'claude-opus-5-5',
    api: 'openai-completions',
    baseUrl: 'https://tknet.ai/api/v1',
    apiKey: 'TKNET_API_KEY',
    contextWindow: 1000000,
    maxTokens: 32768,
    reasoning: true,
    cost: { input: 3.46, output: 17.3 }
  },
  {
    id: 'tknet/claude-fable-5-1',
    region: 'gateway',
    provider: 'tknet',
    platform: 'Tknet',
    model: 'claude-fable-5-1',
    api: 'openai-completions',
    baseUrl: 'https://tknet.ai/api/v1',
    apiKey: 'TKNET_API_KEY',
    contextWindow: 1000000,
    maxTokens: 32768,
    reasoning: true,
    cost: { input: 8.65, output: 43.24 }
  },
];

// Vision-capable families: the flagship multimodal lines (Claude, Gemini, GPT consumer
// flagships, Grok-4.7, qwen4-max). Coding-specialized variants (codex) and text-only
// families (deepseek, etc.) stay unmarked. Unmarked ≠ blocked: images still send with a
// heads-up notice; users can override per-model via ~/.tango/models.json (`"vision": true`).
const VISION_MODEL = /^(claude-|gemini-|grok-4\.7$|gpt-(?!.*codex)|qwen4-max$)/;
for (const p of presets) if (VISION_MODEL.test(p.model)) p.vision = true;

/**
 * Effort levels each preset's endpoint accepts, in models.dev's words, read provider by provider:
 * the same model behind another provider can take other levels (GLM-5.3: `low high max` on
 * bigmodel.cn, `none low high max` elsewhere). Checked against the live endpoint where a key was at
 * hand — Claude Opus 5.5 on api.anthropic.com; GLM-5.4 and GLM-5.3-Flash on bigmodel.cn, from the
 * docs and by measuring the thinking tokens; gemini-4-carbon on Google's OpenAI-compatible endpoint.
 * An empty list is a model with no level to choose (a switch, or always thinking). A preset that is
 * not listed here falls back to its model's name (`effortsFor` in reasoning.ts).
 */
const PRESET_EFFORTS: { id: string; efforts: string[] }[] = [];for (const p of presets) {
  const e = PRESET_EFFORTS.find((x) => x.id === p.id);
  if (e) p.efforts = e.efforts;
}

/** Source platform (tokenhub) a model is reached through; falls back to provider. */
export function platformOf(m: ModelSpec): string {
  return m.platform ?? m.provider;
}

/** A zero-cost model (input AND output priced 0). Unknown cost is NOT free. */
export function isFreeModel(m: ModelSpec): boolean {
  return !!m.cost && m.cost.input === 0 && m.cost.output === 0;
}

/**
 * Display platform: an explicit platform keeps its models together (OpenRouter lists free and
 * paid side by side). Models without one collect into the virtual "free" platform when they cost
 * nothing, whatever their source.
 */
export function displayPlatform(m: ModelSpec): string {
  if (m.platform) return m.platform;
  return isFreeModel(m) ? 'free' : m.provider;
}

/** Group models for display: virtual "free" first, then source platforms in first-appearance order. */
export function groupModels(models: ModelSpec[]): [string, ModelSpec[]][] {
  const groups = new Map<string, ModelSpec[]>();
  for (const m of models) {
    const p = displayPlatform(m);
    let list = groups.get(p);
    if (!list) groups.set(p, (list = []));
    list.push(m);
  }
  const out: [string, ModelSpec[]][] = [];
  const free = groups.get('free');
  if (free?.length) out.push(['free', free]);
  for (const [p, list] of groups) if (p !== 'free') out.push([p, list]);
  return out;
}

/** Pick the tier from total prompt tokens (u.input), then bill every token in the request at it. */
export function costUsd(spec: ModelSpec, u: Usage): number {
  if (!spec.cost) return 0;
  let p: Prices = spec.cost;
  for (const t of spec.cost.tiers ?? []) if (u.input > t.above) p = t;
  const read = u.cacheRead ?? 0;
  const write = u.cacheWrite ?? 0;
  const fresh = Math.max(0, u.input - read - write);
  return (
    (fresh * p.input + read * (p.cacheRead ?? p.input) + write * (p.cacheWrite ?? p.input) + u.output * p.output) /
    1_000_000
  );
}
