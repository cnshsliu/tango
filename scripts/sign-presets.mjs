#!/usr/bin/env node
// Sign a remote presets file for tango: writes `<file>.sig` — the Ed25519 signature over the
// file's exact bytes, base64. tango fetches both and refuses a file whose signature does not
// verify against the public key pinned in src/core/remote-presets.ts.
//
//   node scripts/sign-presets.mjs path/to/presets.json [signing-key.pem]
//
// The key defaults to ~/.tango/keys/presets-ed25519.pem (PKCS8 PEM; keep it out of every
// repository). Publish the two files together; a file is never served without its signature.
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { sign } from 'node:crypto';
import { homedir } from 'node:os';
import { join } from 'node:path';

const [file, keyArg] = process.argv.slice(2);
if (!file) {
  console.error('usage: node scripts/sign-presets.mjs <presets.json> [signing-key.pem]');
  process.exit(2);
}
const key = keyArg ?? join(homedir(), '.tango', 'keys', 'presets-ed25519.pem');
if (!existsSync(file)) {
  console.error(`no such file: ${file}`);
  process.exit(1);
}
if (!existsSync(key)) {
  console.error(`no signing key at ${key}`);
  process.exit(1);
}
const body = readFileSync(file);
// a file tango would refuse helps nobody: the shape is checked before it is signed
try {
  const doc = JSON.parse(body.toString('utf8'));
  if (!doc || typeof doc !== 'object' || !Number.isInteger(doc.schema) || doc.schema < 1) throw new Error('schema must be a positive integer');
  for (const p of doc.presets ?? []) {
    for (const k of ['id', 'model', 'baseUrl']) if (typeof p?.[k] !== 'string' || !p[k].trim()) throw new Error(`preset ${p?.id ?? '?'} has no ${k}`);
  }
} catch (e) {
  console.error(`not signed — ${e.message}`);
  process.exit(1);
}
const signature = sign(null, body, readFileSync(key, 'utf8')).toString('base64');
writeFileSync(`${file}.sig`, signature + '\n');
console.log(`wrote ${file}.sig (${body.length} bytes signed with ${key})`);
