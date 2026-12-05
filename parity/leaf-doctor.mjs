// M5 parity: doctor checks, presetsStatus, loadModels (remote cache + gateway catalog), knownSecrets.
// The "node" and "proxy" lines are runtime-specific by design (native binary, ureq proxy) and skipped.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const root = mkdtempSync(join(tmpdir(), 'tango-doc-'));
const home = join(root, '.tango');
mkdirSync(home, { recursive: true });
process.env.TANGO_HOME = home;
for (const k of Object.keys(process.env)) if (/_API_KEY$|^TANGO_PRESETS/.test(k)) delete process.env[k];
const D = await import('../src/core/doctor.ts');
const P = await import('../src/core/remote-presets.ts');
const C = await import('../src/core/config.ts');
const R = await import('../src/core/redact.ts');
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input, cwd) => { const r = spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd }), encoding: 'utf8', env: process.env, maxBuffer: 1 << 26 }); try { return JSON.parse(r.stdout.trim()); } catch { return { crash: tool, stderr: r.stderr.slice(0, 300) }; } };
let pass = 0, fail = 0;
const eq = (label, a, b) => {
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  if (sa === sb) pass++;
  else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 600)}\n RS: ${sb.slice(0, 600)}`); }
};
const skip = (cs) => cs.filter((c) => c.name !== 'node' && c.name !== 'runtime' && c.name !== 'proxy');
const now = Date.now();
const scenario = async (label, { cfg = {}, model, cwd = root }) => {
  R.resetSecretCache();
  const ts = skip(await D.runDoctor({ cwd, model, config: cfg }));
  const rs = rust('doctor', { model, config: cfg }, cwd);
  eq('doctor ' + label, ts, skip(rs.checks ?? [rs]));
  eq('status ' + label, P.presetsStatus(now, cfg), rust('presets_status', { now, config: cfg }, cwd));
};
try {
  const repo = join(root, 'repo');
  mkdirSync(join(repo, '.git'), { recursive: true });
  const spec = (await C.loadModels())[0];
  await scenario('fresh', { model: spec });
  await scenario('problem', { model: { id: 'x/y', problem: 'unknown model' }, cfg: { redactSecrets: false, lspDiagnostics: false, remotePresets: false } });
  await scenario('repo', { model: { ...spec, apiKey: 'sk-literal-0123456789abcdef' }, cwd: repo });
  process.env.TANGO_PRESETS = 'off';
  await scenario('presets off', { model: spec });
  delete process.env.TANGO_PRESETS;
  // snapshots on disk; a remote presets cache, then one that failed
  mkdirSync(join(home, 'snapshots', 'sess-1'), { recursive: true });
  writeFileSync(join(home, 'snapshots', 'sess-1', '1.tar.gz'), 'x'.repeat(3000));
  const remote = { schema: 1, presets: [{ id: 'remote/m1', provider: 'tknet', platform: 'R', model: 'm1', api: 'openai-completions', baseUrl: 'https://r.example/v1', apiKey: 'R_KEY', contextWindow: 1000 }] };
  writeFileSync(join(home, 'presets.cache.json'), JSON.stringify({ url: P.presetsUrl(), fetchedAt: new Date(now - 5.26 * 3600e3).toISOString(), data: remote, sha256: 'x' }));
  await scenario('remote cache', { model: spec });
  writeFileSync(join(home, 'presets.cache.json'), JSON.stringify({ url: 'u', fetchedAt: new Date(now - 2 * 3600e3).toISOString(), data: remote, sha256: 'x', lastError: 'HTTP 500' }));
  await scenario('remote failed', { model: spec });
  writeFileSync(join(home, 'presets.cache.json'), JSON.stringify({ url: 'u', fetchedAt: '', data: remote, sha256: 'x', lastError: 'ENOTFOUND' }));
  await scenario('never fetched', { model: spec });
  // loadModels: models.json overrides, gateway catalog adds, remote merges
  writeFileSync(join(home, 'models.json'), JSON.stringify([{ id: 'mine/a', provider: 'openai', model: 'a', api: 'openai-completions', baseUrl: 'https://a', apiKey: 'sk-user-literal-key-123456' }]));
  writeFileSync(join(home, 'presets.cache.json'), JSON.stringify({ url: 'u', fetchedAt: new Date(now).toISOString(), data: remote, sha256: 'x' }));
  const cat = rust('load_models', {}, root);
  eq('loadModels', await C.loadModels(), cat);
  writeFileSync(join(home, 'config.json'), JSON.stringify({ remotePresets: false, feishuWebhook: 'https://open.feishu.cn/hook/abcdefghijklmnop', mcpServers: { s: { env: { T: 'tok-0123456789abcdef' } } } }));
  eq('loadModels no remote', await C.loadModels(), rust('load_models', {}, root));
  writeFileSync(join(home, 'models.json'), '{broken');
  eq('loadModels broken user', await C.loadModels().then(() => 'ok', (e) => e.message.split(' — ')[0]), (({ error }) => error?.split(' — ')[0])(rust('load_models', {}, root)));
  writeFileSync(join(home, 'env'), 'OPENAI_API_KEY=sk-env-file-0123456789\nSHORT=abc\n');
  process.env.MY_SERVICE_TOKEN = 'tok-env-abcdefghijklmnop';
  R.resetSecretCache();
  eq('knownSecrets', await R.knownSecrets(), rust('known_secrets', {}, root));
  await scenario('with secrets', { model: spec });
} finally {
  rmSync(root, { recursive: true, force: true });
}
console.log(`doctor parity: ${pass}/${pass + fail} match`);
process.exit(fail ? 1 : 0);
