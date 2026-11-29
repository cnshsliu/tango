import { homedir } from 'node:os';
import { join } from 'node:path';

/**
 * Everything user-specific lives here (override with TANGO_HOME). A leaf module, on purpose:
 * config, the model adapters and env-file all need it, and none of them may import config for it.
 */
export function tangoDir(): string {
  return process.env.TANGO_HOME ?? join(homedir(), '.tango');
}
