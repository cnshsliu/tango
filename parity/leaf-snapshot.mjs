// M5 parity: git-snapshot — temp-index checkpoints, tar fallback, smart-delete restore, prune.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const G = await import('../src/core/git-snapshot.ts');
const home = mkdtempSync(join(tmpdir(), 'tango-snap-home-'));
process.env.TANGO_HOME = home;
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input, cwd) => JSON.parse(spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd }), encoding: 'utf8', env: process.env, maxBuffer: 1 << 26 }).stdout.trim());
let pass = 0, fail = 0;
const eq = (label, a, b) => {
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  if (sa === sb) pass++;
  else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 300)}\n RS: ${sb.slice(0, 300)}`); }
};
const git = (cwd, ...args) => spawnSync('git', args, { cwd, encoding: 'utf8' });
const mkRepo = (name) => {
  const d = join(home, name);
  mkdirSync(d, { recursive: true });
  git(d, 'init', '-q');
  git(d, 'config', 'user.email', 't@t');
  git(d, 'config', 'user.name', 't');
  writeFileSync(join(d, 'a.txt'), 'one\n');
  writeFileSync(join(d, 'b.txt'), 'two\n');
  git(d, 'add', '-A');
  git(d, 'commit', '-qm', 'init');
  return d;
};
try {
  // fmtBytes + inventory + prune on a fake base
  for (const n of [0, 999, 1024, 1536, 1048576, 966367641, 1181116006]) eq('fmtBytes ' + n, G.fmtBytes(n), rust('fmt_bytes', { n }, home));
  const base = join(home, 'snapshots');
  mkdirSync(join(base, 'sess-aaaa'), { recursive: true });
  mkdirSync(join(base, 'sess-bbbb'), { recursive: true });
  writeFileSync(join(base, 'sess-aaaa', '1.tar.gz'), 'x'.repeat(100));
  writeFileSync(join(base, 'sess-bbbb', '1.tar.gz'), 'x'.repeat(50));
  const base2 = join(home, 'snapshots2');
  mkdirSync(join(base2, 'sess-aaaa'), { recursive: true });
  mkdirSync(join(base2, 'sess-bbbb'), { recursive: true });
  writeFileSync(join(base2, 'sess-aaaa', '1.tar.gz'), 'x'.repeat(100));
  writeFileSync(join(base2, 'sess-bbbb', '1.tar.gz'), 'x'.repeat(50));
  const normMt = (x) => JSON.parse(JSON.stringify(x), (k, v) => (k === 'mtimeMs' ? 0 : v));
  eq('inventory', normMt(G.snapshotInventory(base)), normMt(rust('snap_inventory', { base: base2 }, home)));
  const now = Date.now();
  eq('prune idle', normMt(await G.pruneSnapshots({ minIdleMs: 0, keep: 'sess-aaaa' }, base)), normMt(rust('snap_prune', { base: base2, minIdleMs: 0, keep: 'sess-aaaa', now }, home)));
  // git checkpoints: same file list, restore semantics on identical copies
  const r1 = mkRepo('r1');
  const r2 = mkRepo('r2');
  const h1 = await G.takeSnapshot(r1, 's1');
  const h2 = rust('take_snapshot', { sessionId: 's1' }, r2);
  if (!/^[0-9a-f]{40}$/.test(h1 || '') || !/^[0-9a-f]{40}$/.test(h2 || '')) { fail++; console.log('MISMATCH hash shape', h1, h2); } else pass++;
  eq('git file list', [...await G.snapshotFileList(r1, h1)].sort(), rust('snap_files', { snap: h2 }, r2).sort());
  for (const d of [r1, r2]) {
    writeFileSync(join(d, 'c.txt'), 'agent leftover\n');
    writeFileSync(join(d, 'a.txt'), 'user edit\n');
    writeFileSync(join(d, 'd.txt'), 'user own\n');
  }
  const l1 = await G.takeSnapshot(r1, 's1');
  const l2 = rust('take_snapshot', { sessionId: 's1' }, r2);
  const rep1 = await G.restoreSnapshot(r1, h1, [l1]);
  const rep2 = rust('restore_snapshot', { target: h2, later: [l2] }, r2);
  eq('git restore report', rep1, rep2);
  eq('git restored content', readFileSync(join(r1, 'a.txt'), 'utf8'), readFileSync(join(r2, 'a.txt'), 'utf8'));
  // tar fallback on identical plain dirs
  const mkPlain = (name) => {
    const d = join(home, name);
    mkdirSync(join(d, 'node_modules'), { recursive: true });
    writeFileSync(join(d, 'node_modules', 'dep.js'), 'dep\n');
    writeFileSync(join(d, '.gitignore'), 'ignored.txt\n');
    writeFileSync(join(d, 'ignored.txt'), 'ign\n');
    writeFileSync(join(d, 'keep.txt'), 'keep\n');
    mkdirSync(join(d, 'sub'), { recursive: true });
    writeFileSync(join(d, 'sub', 'x.txt'), 'x\n');
    return d;
  };
  const p1 = mkPlain('p1');
  const p2 = mkPlain('p2');
  const t1 = await G.takeSnapshot(p1, 's2');
  const t2 = rust('take_snapshot', { sessionId: 's2' }, p2);
  if (!t1?.startsWith('tar:') || !t2?.startsWith('tar:')) { fail++; console.log('MISMATCH tar shape', t1, t2); } else pass++;
  eq('tar file list', [...await G.snapshotFileList(p1, t1)].sort(), rust('snap_files', { snap: t2 }, p2).sort());
  for (const d of [p1, p2]) writeFileSync(join(d, 'later.txt'), 'later\n');
  const u1 = await G.takeSnapshot(p1, 's2');
  const u2 = rust('take_snapshot', { sessionId: 's2' }, p2);
  eq('tar restore report', await G.restoreSnapshot(p1, t1, [u1]), rust('restore_snapshot', { target: t2, later: [u2] }, p2));
  // limits: a tree past the file limit is skipped
  eq('tar limit skip', await G.takeSnapshot(p1, 's3', { files: 1, bytes: 1 }), rust('take_snapshot', { sessionId: 's3', files: 1, bytes: 1 }, p1));
  console.log(`snapshot parity: ${pass} pass, ${fail} fail`);
  process.exit(fail ? 1 : 0);
} finally {
  rmSync(home, { recursive: true, force: true });
}
