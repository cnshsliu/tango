// M2 interop parity: TS writes a session, Rust reads/appends/compacts/rewinds, TS reads back.
// Projections (messages(), visible kinds, meta, lastModel, list) must agree both directions.
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const { SessionStore } = await import('../src/core/session.ts');

const dir = await mkdtemp(join(tmpdir(), 'tango-interop-'));
const bin = join(ROOT, 'target/debug/session');
const rust = (reqs) => {
  const r = spawnSync(bin, [], { input: reqs.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8' });
  if (r.status !== 0) throw new Error(r.stderr);
  return r.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
};
const eq = (a, b, label) => {
  const x = JSON.stringify(a);
  const y = JSON.stringify(b);
  if (x !== y) {
    console.error(`DIFF ${label}\n  ts:   ${x.slice(0, 400)}\n  rust: ${y.slice(0, 400)}`);
    process.exitCode = 1;
  }
};
const ID = 'abcd1234-5678-9abc-def0-123456789abc';
try {
  // TS writes
  const ts = await SessionStore.create(dir, '/w', 'named', ID, undefined, 'main');
  await ts.appendMessage({ role: 'user', content: [{ type: 'text', text: 'one' }] });
  await ts.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'two' }], model: 'm/x' });
  await ts.addMail('ffff0000-1111-2222-3333-444455556666', 'ping');
  await ts.addHandoff('ffff0000-1111-2222-3333-444455556666', '## Goal\nbrief', 'handoff');
  await ts.appendMessage({ role: 'user', content: [{ type: 'text', text: 'three' }] });
  const tsRead = { messages: ts.messages(), meta: ts.meta(), lastModel: ts.lastModel(), count: ts.messageCount(), visibleKinds: ts.visibleEntries().map((e) => e.kind), allVisible: ts.allVisibleMessages() };
  const [r1] = rust([{ op: 'read', dir, id: ID }]);
  eq(r1.messages, tsRead.messages, 'rust reads TS messages');
  eq(r1.visibleKinds, tsRead.visibleKinds, 'visible kinds');
  eq(r1.lastModel, tsRead.lastModel, 'lastModel');
  eq(r1.count, tsRead.count, 'count');
  // Rust writes: rewind + new message + compaction with keep
  rust([
    { op: 'rewind', dir, id: ID, to: 2 },
    { op: 'append', dir, id: ID, entry: { kind: 'message', ts: '2026-12-04T00:00:00.000Z', message: { role: 'user', content: [{ type: 'text', text: 'rust-new' }] } } },
    { op: 'compact', dir, id: ID, summary: 'sum', keep: 1 }
  ]);
  const ts2 = await SessionStore.open(dir, ID);
  const [r2] = rust([{ op: 'read', dir, id: ID }]);
  eq(ts2.messages(), r2.messages, 'TS reads Rust writes');
  eq(ts2.visibleEntries().map((e) => e.kind), r2.visibleKinds, 'visible kinds after rust writes');
  eq(ts2.lastSummary(), 'sum', 'lastSummary');
  // list agreement
  const [r3] = rust([{ op: 'list', dir, includeEmpty: false }]);
  const tl = await SessionStore.list(dir);
  eq(r3.sessions.map((s) => [s.id, s.messages, s.topic, s.name]), tl.map((s) => [s.id, s.messages, s.topic, s.name]), 'list');
  console.log(process.exitCode ? 'interop: DIFFER' : 'interop session parity: TS<->Rust agree');
} finally {
  await rm(dir, { recursive: true, force: true });
}
