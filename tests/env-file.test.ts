import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ENV_FROM_FILE, childEnv, envFileStamp, envFileValues, envValue, parseEnvFile } from '../src/core/env-file.js';
import { resolveApiKey } from '../src/core/models/util.js';
import type { ModelSpec } from '../src/core/types.js';

/**
 * `~/.tango/env`: a key is looked up when it is used — the user's environment first, the file
 * second — and the file is read again whenever it changed, in the same process.
 */

const NAME = 'TANGO_ENV_FILE_TEST_KEY';
const spec = { id: 'x/m', provider: 'x', model: 'm', api: 'openai-completions', baseUrl: 'http://127.0.0.1:1/v1', apiKey: NAME } as ModelSpec;

/** A throwaway TANGO_HOME, with the test's variables cleared from the environment and restored after. */
async function withHome(fn: (home: string) => Promise<void>) {
  const vars = ['TANGO_HOME', NAME, 'TKNET_API_KEY', ENV_FROM_FILE];
  const prev = vars.map((k) => process.env[k]);
  const home = await mkdtemp(join(tmpdir(), 'tango-env-file-'));
  process.env.TANGO_HOME = home;
  for (const k of vars.slice(1)) delete process.env[k];
  try {
    await fn(home);
  } finally {
    vars.forEach((k, i) => (prev[i] === undefined ? delete process.env[k] : (process.env[k] = prev[i])));
    await rm(home, { recursive: true, force: true });
  }
}

test('env file: parseEnvFile reads KEY=VALUE lines — comments, export, quotes, an empty value', () => {
  assert.deepEqual(parseEnvFile('# comment\nA=1\n\nexport B = "two words"\nC=\nnot a line\n'), [
    ['A', '1'],
    ['B', 'two words'],
    ['C', '']
  ]);
});

test('env file: a key comes from the file when the variable is not exported, and the export wins when it is', async () =>
  withHome(async (home) => {
    await writeFile(join(home, 'env'), `# keys\n${NAME}=from-the-file-0123456789\n`);
    assert.equal(envValue(NAME), 'from-the-file-0123456789');
    assert.equal(resolveApiKey(spec), 'from-the-file-0123456789');
    process.env[NAME] = 'from-the-shell-0123456789';
    assert.equal(resolveApiKey(spec), 'from-the-shell-0123456789');
  }));

test('env file: an edited key is seen by the next lookup in the same process; a removed line is an error that names the file', async () =>
  withHome(async (home) => {
    const file = join(home, 'env');
    await writeFile(file, `${NAME}=sk-old-0000000000000000\n`);
    assert.equal(resolveApiKey(spec), 'sk-old-0000000000000000');
    const before = envFileStamp();
    await writeFile(file, `${NAME}=sk-new-1111111111111111111\n`);
    assert.notEqual(envFileStamp(), before, 'a write changes the stamp');
    assert.equal(resolveApiKey(spec), 'sk-new-1111111111111111111', 'no restart, no cache to reset');
    await writeFile(file, `# the line is gone\n${NAME}_X=sk-other-2222222222222222\n`);
    assert.throws(() => resolveApiKey(spec), /environment variable TANGO_ENV_FILE_TEST_KEY is not set \(export it, or add a TANGO_ENV_FILE_TEST_KEY=… line to \S+[\\/]env\)/);
  }));

test('env file: no file is empty, not an error; the first line with a name wins', async () =>
  withHome(async (home) => {
    assert.equal(envValue(NAME), undefined);
    assert.equal(envFileValues().size, 0);
    assert.equal(envFileStamp(), '');
    await writeFile(join(home, 'env'), `A_TOKEN=first-000000000000\nA_TOKEN=second-00000000000\n`);
    assert.equal(envValue('A_TOKEN'), 'first-000000000000');
  }));

test('childEnv: children get the file’s current values, the user’s environment wins, TANGO_ENV_FROM_FILE names what came from the file', async () =>
  withHome(async (home) => {
    await writeFile(join(home, 'env'), `TKNET_API_KEY=sk-file-3333333333333333\nOTHER_TOKEN=sk-file-4444444444444444\n`);
    process.env.TKNET_API_KEY = 'sk-shell-5555555555555555';
    const env = childEnv({ TANGO_PROJECT_DIR: '/p' });
    assert.equal(env.TKNET_API_KEY, 'sk-shell-5555555555555555', 'exported: the user’s value');
    assert.equal(env.OTHER_TOKEN, 'sk-file-4444444444444444', 'not exported: the file’s');
    assert.equal(env.TANGO_ENV_FROM_FILE, 'OTHER_TOKEN');
    assert.equal(env.TANGO_PROJECT_DIR, '/p');
    // Windows keeps PATH as `Path`: the copy is a plain object (case-sensitive), the child is not
    const pathKey = Object.keys(env).find((k) => k.toUpperCase() === 'PATH') ?? 'PATH';
    assert.equal(env[pathKey], process.env.PATH, 'the rest of the environment is passed on');
  }));

test('child tango: a key a parent tango passed down is the file’s, so the file is asked again and a stale copy never wins', async () =>
  withHome(async (home) => {
    const file = join(home, 'env');
    await writeFile(file, `${NAME}=sk-first-666666666666666666\n`);
    const passed = childEnv();
    assert.equal(passed[NAME], 'sk-first-666666666666666666');
    assert.equal(passed[ENV_FROM_FILE], NAME);
    // the child tango starts with the parent's copy in its environment, marked as the file's
    process.env[NAME] = String(passed[NAME]);
    process.env[ENV_FROM_FILE] = NAME;
    await writeFile(file, `${NAME}=sk-second-77777777777777777777\n`);
    assert.equal(resolveApiKey(spec), 'sk-second-77777777777777777777', 'the file, not the inherited copy');
    await rm(file);
    assert.throws(() => resolveApiKey(spec), /is not set/, 'removed from the file: gone, not the stale copy');
    const grandchild = childEnv();
    assert.equal(grandchild[NAME], undefined, 'and not passed on');
    assert.equal(grandchild[ENV_FROM_FILE], undefined);
  }));
