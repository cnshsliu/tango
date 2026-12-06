import { envFilePath } from './env-file.js';

/** Static gateway metadata and missing-key help, kept separate from live-catalog network code. */
export interface Gateway {
  id: string;
  label: string;
  baseUrl: string;
  keyEnv: string;
  /** where an account and its API key are created */
  site?: string;
}

export const GATEWAYS: Gateway[] = [
  { id: 'tknet', label: 'Tknet', baseUrl: 'https://tknet.ai/api/v1', keyEnv: 'TKNET_API_KEY', site: 'https://tknet.ai' },
  { id: 'tkhub', label: 'TokenHub', baseUrl: 'https://hub.tknet.ai/v1', keyEnv: 'HUB_TKNET_API_KEY', site: 'https://hub.tknet.ai' },
  { id: 'ruaara', label: 'Ruaara', baseUrl: 'https://hub.ruaara.com/v1', keyEnv: 'HUB_RUAARA_API_KEY', site: 'https://hub.ruaara.com' }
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

/** Which of the known sources a key variable belongs to. */
export function gatewayByKeyEnv(env: string): Gateway | undefined {
  return gateways().find((g) => g.keyEnv === env);
}

export function gatewayById(id: string | undefined): Gateway | undefined {
  return gateways().find((g) => g.id === id);
}

/** How to get a key for a known source and hand it to tango (both places it is read from). */
export function keyHelp(env: string): string | undefined {
  const g = gatewayByKeyEnv(env);
  if (!g) return undefined;
  const file = envFilePath();
  if (!g.site) return `set it as an environment variable (export ${env}=...) or add a line ${env}=... to ${file}`;
  return `create a key at ${g.site} and set it as an environment variable (export ${env}=...) or add a line ${env}=... to ${file}`;
}

/** The message for "no key anywhere": the sources tango ships with, and how to set a key. */
export function noKeyHelp(): string {
  const file = envFilePath();
  const first = gateways()[0]?.keyEnv ?? 'TKNET_API_KEY';
  const rows = gateways().map((g) => `  ${g.label.padEnd(9)} ${(g.site ?? '').padEnd(24)} ${g.keyEnv}`).join('\n');
  return (
    'no model configured and no API key found in the environment.\n' +
    'tango ships with these sources; create a key on its site and set the variable:\n' +
    rows +
    '\n' +
    `Set the variable in your system environment (export ${first}=..., e.g. in ~/.zshrc)\n` +
    `or in tango's own env file (a line ${first}=... in ${file}).\n` +
    'Any other service: add it yourself in ~/.tango/models.json (README, "Model presets").\n' +
    'Run `tango --models` to see what is available.'
  );
}

/** The context window models of a gateway's live catalog are listed with. */
export const GATEWAY_CONTEXT_WINDOW = 128_000;
