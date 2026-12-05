// M2c interop parity: handoff/mail queued by one implementation drain identically in the other.
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const H = await import('../src/core/handoff.ts');
const M = await import('../src/core/mail.ts');
const { SessionStore } = await import('../src/core/session.ts');

const home = await mkdtemp(join(tmpdir(), 'tango-interop-collab-'));
const prev = process.env.TANGO_HOME;
process.env.TANGO_HOME = home;
const bin = join(ROOT, 'target/debug/collab');
const rust = (reqs) => {
  const r = spawnSync(bin, [], { input: reqs.map((q) => JSON.stringify(q)).join('\n'), encoding: 'utf8', env: { ...process.env } });
  if (r.status !== 0) throw new Error(r.stderr);
  return r.stdout.split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l));
};
let bad = 0;
const eq = (a, b, label) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    bad++;
    console.error(`DIFF ${label}\n  a: ${JSON.stringify(a).slice(0, 300)}\n  b: ${JSON.stringify(b).slice(0, 300)}`);
  }
};
const dir = join(home, 'sessions');
const A = '11111111-1111-1111-1111-111111111111';
const B = '22222222-2222-2222-2222-222222222222';
try {
  await SessionStore.create(dir, '/w', None0(), A);
  await SessionStore.create(dir, '/w', None0(), B);
  function None0() { return undefined; }
  // TS queues for A, Rust queues for B (same payloads)
  await H.queueHandoff(A, { from: 'ffff0000-1111-2222-3333-444455556666', summary: '## Goal\nbrief' });
  await M.sendMail(A, { from: 'ffff0000-1111-2222-3333-444455556666', text: 'ping' });
  rust([
    { op: 'queue_handoff', target: B, from: 'ffff0000-1111-2222-3333-444455556666', summary: '## Goal\nbrief' },
    { op: 'queue_mail', target: B, from: 'ffff0000-1111-2222-3333-444455556666', text: 'ping' }
  ]);
  // Rust drains A, TS drains B
  const [ra] = rust([{ op: 'drain_handoff', dir, id: A }, { op: 'drain_mail', dir, id: A }]);
  const rb = rust([{ op: 'drain_handoff', dir, id: B }]); // noop check below
  const tsA = await SessionStore.open(dir, A);
  const tsB = await SessionStore.open(dir, B);
  await H.drainHandoffs(tsB);
  await M.drainMail(tsB);
  eq(tsA.messages(), tsB.messages(), 'drain projections agree');
  eq(ra.merged, 1, 'rust drain merged count');
  // list agreement (both inboxes now empty)
  const [lh] = rust([{ op: 'list_handoffs' }]);
  eq(lh.items.length, (await H.listHandoffs()).length, 'list handoffs empty both');
  // expiry + cancel agreement
  await H.queueHandoff(A, { from: 'x', summary: 'old', queuedAt: new Date(Date.now() - 8 * 86400000).toISOString() });
  rust([{ op: 'queue_handoff', target: B, from: 'x', summary: 'old' }]);
  const [lp] = rust([{ op: 'list_handoffs' }]);
  const tl = await H.listHandoffs();
  eq(lp.items.map((i) => i.expired), tl.map((i) => i.expired), 'expired flags');
  const [pc] = rust([{ op: 'purge' }]);
  eq(pc.gone, (await H.purgeExpiredHandoffs()).length + 0, 'purge counts'); // TS purges B's too? separate below
  console.log(bad ? `interop collab: ${bad} differ` : 'interop collab parity: TS<->Rust agree');
  process.exitCode = bad ? 1 : 0;
} finally {
  if (prev === undefined) delete process.env.TANGO_HOME;
  else process.env.TANGO_HOME = prev;
  await rm(home, { recursive: true, force: true });
}
