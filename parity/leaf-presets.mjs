// M5 parity: remote-presets parse/verify/enrich/merge/diff (Ed25519 with a test keypair).
import { spawnSync } from 'node:child_process';
import { generateKeyPairSync, sign, createPublicKey } from 'node:crypto';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const P = await import('../src/core/remote-presets.ts');
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input) => JSON.parse(spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd: ROOT }), encoding: 'utf8', maxBuffer: 1 << 26 }).stdout.trim());
let pass = 0, fail = 0;
const eq = (label, a, b) => { const sa = JSON.stringify(a), sb = JSON.stringify(b); if (sa === sb) pass++; else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 260)}\n RS: ${sb.slice(0, 260)}`); } };
const texts = [
  '{"schema":1,"presets":[{"id":"a","model":"m","api":"openai-completions","baseUrl":"https://x/v1"}]}',
  '{"schema":1,"updatedAt":"2026-01-01","expiresHours":12,"default":"a","remove":["b"],"presets":[{"id":"a","cost":{"input":1,"output":2}}]}',
  '{"schema":2}', '{"schema":0}', '{"schema":1.5}', '[]', 'null', '{bad',
  '{"schema":1,"expiresHours":0}', '{"schema":1,"expiresHours":400}', '{"schema":1,"default":""}',
  '{"schema":1,"remove":"x"}', '{"schema":1,"presets":{}}', '{"schema":1,"presets":[3]}',
  '{"schema":1,"presets":[{"id":"  "}]}', '{"schema":1,"presets":[{"id":"a","model":""}]}',
  '{"schema":1,"presets":[{"id":"a","api":"bogus"}]}', '{"schema":1,"presets":[{"id":"a","baseUrl":5}]}',
];
for (const text of texts) {
  let ts;
  try { ts = { ok: P.parseRemotePresets(text) }; } catch (e) { ts = { error: e.message }; }
  const rs = rust('parse_presets', { text });
  // JSON syntax error wording is parser-specific; compare structure only for that case
  if (ts.error && ts.error.startsWith('presets: invalid JSON')) eq('parse ' + text.slice(0, 30), { error: true }, { error: !!rs.error });
  else eq('parse ' + text.slice(0, 30), ts, rs);
}
const { publicKey, privateKey } = generateKeyPairSync('ed25519');
const pem = publicKey.export({ type: 'spki', format: 'pem' }).toString();
const body = Buffer.from('{"schema":1,"presets":[]}');
const sig = sign(null, body, privateKey).toString('base64');
eq('verify good', P.verifyPresetsSignature(body, sig, pem), rust('verify_presets', { body: [...body], sig, pem }));
eq('verify tampered', P.verifyPresetsSignature(Buffer.concat([body, Buffer.from('x')]), sig, pem), rust('verify_presets', { body: [...body, 120], sig, pem }));
eq('verify bad sig', P.verifyPresetsSignature(body, 'AAAA', pem), rust('verify_presets', { body: [...body], sig: 'AAAA', pem }));
eq('verify default key', P.verifyPresetsSignature(body, sig), rust('verify_presets', { body: [...body], sig, pem: P.REMOTE_PRESETS_PUBKEY }));
const known = [{ id: 'k', model: 'M-X', contextWindow: 1000, maxTokens: 8, reasoning: true, efforts: ['low'], vision: true }];
for (const spec of [{ id: 'a', model: 'm-x' }, { id: 'a', model: 'M-X', contextWindow: 5 }, { id: 'a' }, { id: 'a', model: 'other' }])
  eq('enrich ' + JSON.stringify(spec), P.enrichFromKnown(spec, known), rust('enrich_preset', { spec, known }));
const builtin = [{ id: 'b1', model: 'm1', contextWindow: 10 }, { id: 'b2', model: 'm2' }];
const remote = { schema: 1, remove: ['b2'], presets: [{ id: 'b1', cost: { input: 1, output: 1 } }, { id: 'new', model: 'm1', baseUrl: 'https://n/v1', api: 'openai-completions' }] };
const user = [{ id: 'b1', model: 'override' }, { id: 'u', model: 'mu' }];
eq('merge', P.mergePresets(builtin, remote, user), rust('merge_presets', { builtin, remote, user }));
eq('merge no remote', P.mergePresets(builtin, undefined, user), rust('merge_presets', { builtin, user }));
const before = P.mergePresets(builtin, undefined, []);
const after = P.mergePresets(builtin, remote, user);
eq('diff', P.diffPresets(before, after), rust('diff_presets', { before, after }));
console.log(`presets parity: ${pass} pass, ${fail} fail`);
process.exit(fail ? 1 : 0);
