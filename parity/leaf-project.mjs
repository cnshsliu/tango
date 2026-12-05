// M5 parity: project-config merge/strip/trust/roots/describe + redact collect/redact.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const P = await import('../src/core/project-config.ts');
const R = await import('../src/core/redact.ts');
const dir = mkdtempSync(join(tmpdir(), 'tango-parity-proj-'));
const cases = [];
const add = (tool, input, ts) => cases.push({ tool, input, ts });
const base = { permissions: { allow: ['a'] }, extraDirs: ['/x'], hooks: { Stop: [{ command: 'a' }] }, roles: { main: 'm' }, model: 'b', keys: { k1: 1 } };
const layer = { permissions: { allow: ['a', 'b'] }, extraDirs: ['rel', '/abs'], hooks: { Stop: [{ command: 'b' }], PreToolUse: [{ command: 'c' }] }, roles: { sub: 's' }, model: 'l', keys: { k2: 2 } };
add('merge_layer', { base, layer, layerRoot: '/proj' }, P.mergeLayer(base, layer, '/proj'));
add('merge_layer', { base, layer }, P.mergeLayer(base, layer));
add('merge_layer', { base: {}, layer: { extraDirs: ['d'], permissions: { allow: [1, 'x'] } }, layerRoot: '/p' }, P.mergeLayer({}, { extraDirs: ['d'], permissions: { allow: [1, 'x'] } }, '/p'));
const cfg = { feishuWebhook: 'x', hooks: { beforeTool: [], afterTool: [], Stop: [] }, permissions: { allow: [] }, mcpServers: { s: {} }, extraDirs: [], model: 'm' };
mkdirSync(join(dir, '.tango'), { recursive: true });
writeFileSync(join(dir, '.tango', 'config.json'), JSON.stringify(cfg));
writeFileSync(join(dir, '.tango', 'config.local.json'), '{bad json');
writeFileSync(join(dir, 'plain.json'), '[]');
add('read_layer', { path: join(dir, '.tango', 'config.json') }, await P.readLayerJson(join(dir, '.tango', 'config.json')));
const bad = await P.readLayerJson(join(dir, '.tango', 'config.local.json'));
add('read_layer', { path: join(dir, '.tango', 'config.local.json') }, { error: !!bad.error });
const arr = await P.readLayerJson(join(dir, 'plain.json'));
add('read_layer', { path: join(dir, 'plain.json') }, arr);
add('read_layer', { path: join(dir, 'missing.json') }, await P.readLayerJson(join(dir, 'missing.json')));
add('describe_sources', { sources: [{ scope: 'global', exists: true, ignored: [] }, { scope: 'project', exists: true, ignored: [{ key: 'hooks' }] }, { scope: 'local', exists: false, error: 'invalid JSON — x', ignored: [] }], project: { trusted: undefined, gated: ['hooks'] } }, P.describeSources({ sources: [{ scope: 'global', exists: true, ignored: [] }, { scope: 'project', exists: true, ignored: [{ key: 'hooks' }] }, { scope: 'local', exists: false, error: 'invalid JSON — x', ignored: [] }], project: { trusted: undefined, gated: ['hooks'] } }));
add('describe_sources', { sources: [{ scope: 'global', exists: true, ignored: [] }], project: { trusted: true, gated: [] } }, P.describeSources({ sources: [{ scope: 'global', exists: true, ignored: [] }], project: { trusted: true, gated: [] } }));
const src = {
  envFile: 'A=short\nB=aaaaaaaaaaaaaaaaaaaa\nC=bbbbbbbbbbbbbbbbbbbbbbbb\nD=${PLACEHOLDER}\nE=/path/aaaaaaaaaaaaaaaa\n',
  config: { feishuWebhook: 'https://open.feishu.cn/open-apis/bot/v2/hook/cccccccc', mcpServers: { s1: { env: { K: 'dddddddddddddddddddd' }, headers: { H: 'Bearer eeeeeeeeeeeeeeeeeeee' } } } },
  models: [{ id: 'm', apiKey: 'ENV_VAR_NAME' }, { id: 'n', apiKey: 'ffffffffffffffffffff' }],
  env: { MY_TOKEN: 'gggggggggggggggggggg', SSH_KEY_PATH: '/home/x/.ssh/id_rsa', APIKEY: 'hhhhhhhhhhhhhhhhhhhh' },
};
const secrets = R.collectSecrets(src);
add('collect_secrets', src, secrets);
add('redact_text', { text: `see ${secrets[0].value} and json ${JSON.stringify(secrets[0].value)} end`, secrets }, R.redactText(`see ${secrets[0].value} and json ${JSON.stringify(secrets[0].value)} end`, secrets));
add('redact_text', { text: 'nothing here', secrets }, R.redactText('nothing here', secrets));
const repo = join(dir, 'repo');
mkdirSync(join(repo, 'sub'), { recursive: true });
spawnSync('git', ['init', '-q'], { cwd: repo });
add('project_roots', {}, P.projectRoots(join(repo, 'sub')) ?? null);
const rust = spawnSync(join(ROOT, 'target/debug/tools'), [], { input: cases.map((c) => JSON.stringify({ tool: c.tool, input: c.input, cwd: c.tool === 'project_roots' ? join(repo, 'sub') : dir })).join('\n'), encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
if (rust.status !== 0) { console.error(rust.stderr); process.exit(1); }
const got = rust.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
let bad2 = 0;
cases.forEach((c, i) => {
  let a = JSON.stringify(c.ts ?? null), b = JSON.stringify(got[i] ?? null);
  if (c.tool === 'read_layer' && c.ts && typeof c.ts.error === 'boolean') b = JSON.stringify({ error: !!got[i].error });
  if (a !== b) { bad2++; console.log(`MISMATCH ${c.tool} #${i}\n TS: ${a.slice(0, 250)}\n RS: ${b.slice(0, 250)}`); }
});
console.log(`project parity: ${cases.length - bad2} pass, ${bad2} fail`);
rmSync(dir, { recursive: true, force: true });
process.exit(bad2 ? 1 : 0);
