import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, rm, writeFile, readFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { takeSnapshot, snapshotFileList, restoreSnapshot, snapshotInventory, pruneSnapshots } from '../src/core/git-snapshot.js';

/** Fresh git repo helper: init, identity, one commit, returns repo path. */
async function freshRepo(): Promise<string> {
  const repo = await mkdtemp(join(tmpdir(), 'tango-snap-'));
  const git = (args: string[]) => spawnSync('git', args, { cwd: repo, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']);
  git(['config', 'user.email', 't@tango.dev']);
  git(['config', 'user.name', 'tango test']);
  await writeFile(join(repo, 'tracked.txt'), 'v1\n');
  await writeFile(join(repo, '.gitignore'), 'ignored.txt\n');
  git(['add', '.']);
  git(['commit', '-q', '-m', 'init']);
  return repo;
}

test('takeSnapshot captures untracked files, skips ignored, never touches user branch or index', async () => {
  const repo = await freshRepo();
  try {
    const headBefore = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: repo, encoding: 'utf8' }).stdout.trim();
    await writeFile(join(repo, 'untracked.txt'), 'new\n');
    await writeFile(join(repo, 'ignored.txt'), 'secret\n');

    const hash = await takeSnapshot(repo);
    assert.ok(hash && !hash.startsWith('tar:'), 'git repo must produce a commit hash');

    // user branch and index untouched
    assert.equal(
      spawnSync('git', ['rev-parse', 'HEAD'], { cwd: repo, encoding: 'utf8' }).stdout.trim(),
      headBefore
    );
    const status = spawnSync('git', ['status', '--porcelain'], { cwd: repo, encoding: 'utf8' }).stdout;
    assert.ok(status.includes('untracked.txt'), 'untracked file stays untracked for the user');

    // snapshot content: tracked + untracked, no ignored
    const files = await snapshotFileList(repo, hash);
    assert.ok(files.has('tracked.txt'));
    assert.ok(files.has('untracked.txt'));
    assert.ok(!files.has('ignored.txt'));

    // the hash is a real commit object
    const type = spawnSync('git', ['cat-file', '-t', hash], { cwd: repo, encoding: 'utf8' }).stdout.trim();
    assert.equal(type, 'commit');
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('snapshot taken from a subdirectory still covers the whole repository', async () => {
  const repo = await freshRepo();
  try {
    await mkdir(join(repo, 'sub'));
    await writeFile(join(repo, 'sub', 'nested.txt'), 'nested\n');
    const hash = await takeSnapshot(join(repo, 'sub'));
    assert.ok(hash && !hash.startsWith('tar:'));
    const files = await snapshotFileList(repo, hash);
    assert.ok(files.has('tracked.txt'), 'repo-root file present in a snapshot taken from a subdir');
    assert.ok(files.has('sub/nested.txt'));
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('non-git directories fall back to a tar snapshot', async () => {
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar-'));
  try {
    await writeFile(join(dir, 'plain.txt'), 'hello\n');
    const snap = await takeSnapshot(dir);
    assert.ok(snap?.startsWith('tar:'), `expected tar: id, got ${snap}`);
    const files = await snapshotFileList(dir, snap!);
    assert.ok(files.has('plain.txt'));
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('restoreSnapshot: smart delete — agent leftovers removed, user files kept, target content restored', async () => {
  const repo = await freshRepo();
  try {
    await writeFile(join(repo, '.gitignore'), 'ignored.txt\n.env\n');
    const t1 = await takeSnapshot(repo); // v1 world
    assert.ok(t1);

    // the "agent turn": modify tracked file, create a leftover, snapshot after
    await writeFile(join(repo, 'tracked.txt'), 'v2-mutated\n');
    await writeFile(join(repo, 'leftover.txt'), 'agent made this\n');
    const t2 = await takeSnapshot(repo);
    assert.ok(t2);

    // the user's own hand-made file, never snapshotted
    await writeFile(join(repo, 'handmade.txt'), 'user made this\n');
    await writeFile(join(repo, '.env'), 'SECRET=1\n');

    const report = await restoreSnapshot(repo, t1!, [t2!]);

    // target content restored
    assert.equal(await readFile(join(repo, 'tracked.txt'), 'utf8'), 'v1\n');
    // agent leftover deleted
    assert.ok(!existsSync(join(repo, 'leftover.txt')));
    assert.ok(report.deleted.includes('leftover.txt'));
    // user's hand-made file kept on disk and reported
    assert.equal(await readFile(join(repo, 'handmade.txt'), 'utf8'), 'user made this\n');
    assert.ok(report.kept.includes('handmade.txt'), JSON.stringify(report));
    // ignored file untouched
    assert.equal(await readFile(join(repo, '.env'), 'utf8'), 'SECRET=1\n');
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('restoreSnapshot: tar snapshots get the same smart-delete semantics', async () => {
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar2-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar2-'));
  try {
    await writeFile(join(dir, 'a.txt'), 'one\n');
    const t1 = await takeSnapshot(dir);
    await writeFile(join(dir, 'a.txt'), 'one-changed\n');
    await writeFile(join(dir, 'b.txt'), 'agent\n');
    const t2 = await takeSnapshot(dir);
    await writeFile(join(dir, 'mine.txt'), 'user\n');

    const report = await restoreSnapshot(dir, t1!, [t2!]);
    assert.equal(await readFile(join(dir, 'a.txt'), 'utf8'), 'one\n');
    assert.ok(!existsSync(join(dir, 'b.txt')));
    assert.ok(report.kept.includes('mine.txt'), JSON.stringify(report));
    assert.equal(await readFile(join(dir, 'mine.txt'), 'utf8'), 'user\n');
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('snapshots hang off a per-session ref chain so gc cannot prune them', async () => {
  const repo = await freshRepo();
  try {
    const h1 = await takeSnapshot(repo, 'sess-a');
    const h2 = await takeSnapshot(repo, 'sess-a');
    assert.ok(h1 && h2 && h1 !== h2);
    const ref = spawnSync('git', ['rev-parse', '--verify', 'refs/tango/checkpoints/sess-a'], { cwd: repo, encoding: 'utf8' });
    assert.equal(ref.status, 0, 'ref exists');
    assert.equal(ref.stdout.trim(), h2, 'ref points at the newest snapshot');
    const parent = spawnSync('git', ['rev-parse', `${h2}^`], { cwd: repo, encoding: 'utf8' });
    assert.equal(parent.status, 0);
    assert.equal(parent.stdout.trim(), h1, 'snapshots chain: h1 is h2 parent');
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('restoreSnapshot throws on a missing snapshot hash instead of silent no-op', async () => {
  const repo = await freshRepo();
  try {
    await assert.rejects(() => restoreSnapshot(repo, '0'.repeat(40), []));
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('M4: tar fallback honors .gitignore, keeps exec bits, prunes old snapshots', { skip: process.platform === 'win32' && 'an executable bit is a POSIX thing' }, async () => {
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar3-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar3-'));
  try {
    await writeFile(join(dir, 'keep.txt'), 'a\n');
    await writeFile(join(dir, '.gitignore'), 'ignored.txt\n');
    await writeFile(join(dir, 'ignored.txt'), 'x\n');
    await writeFile(join(dir, 'run.sh'), '#!/bin/sh\necho hi\n');
    spawnSync('chmod', ['+x', join(dir, 'run.sh')]);

    const t1 = await takeSnapshot(dir, 'sess-tar');
    assert.ok(t1?.startsWith('tar:'));
    const files = await snapshotFileList(dir, t1!);
    assert.ok(files.has('keep.txt'));
    assert.ok(files.has('run.sh'));
    assert.ok(!files.has('ignored.txt'), 'M4: tar respects .gitignore when present');

    // cleanup policy: only the newest snapshots survive (keep-last-N)
    for (let i = 0; i < 60; i++) await takeSnapshot(dir, 'sess-tar');
    const snapDir = join(tangoHome, 'snapshots', 'sess-tar');
    const { readdirSync, statSync } = await import('node:fs');
    const remaining = readdirSync(snapDir).filter((f) => f.endsWith('.tar.gz'));
    assert.ok(remaining.length <= 50, `M4: snapshot cleanup keeps ≤50, got ${remaining.length}`);

    // restore preserves the executable bit
    await spawnSync('rm', [join(dir, 'run.sh')]);
    const latest = remaining.sort().at(-1)!;
    await restoreSnapshot(dir, `tar:${join(snapDir, latest)}`, []);
    assert.ok(existsSync(join(dir, 'run.sh')));
    const mode = (statSync(join(dir, 'run.sh')).mode & 0o111) !== 0;
    assert.ok(mode, 'M4: restored script keeps its exec bit');
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('M5+M6: kept list is bounded; gitlink submodules are reported', async () => {
  const repo = await freshRepo();
  try {
    // a fake submodule: gitlink entry pointing at a commit that exists in a child repo
    const sub = join(repo, 'sub');
    const g = (args: string[], cwd = repo) => spawnSync('git', args, { cwd, encoding: 'utf8' });
    g(['init', '-q', sub]); g(['config', 'user.email', 't@t'], sub); g(['config', 'user.name', 't'], sub);
    await writeFile(join(sub, 'x.txt'), 'x\n');
    g(['add', '.'], sub); g(['commit', '-q', '-m', 's'], sub);
    const subHead = g(['rev-parse', 'HEAD'], sub).stdout.trim();
    g(['add', 'sub']); // stages a gitlink
    // fake an agent change on top
    await writeFile(join(repo, 'top.txt'), 't\n');
    const h1 = await takeSnapshot(repo, 'sess-m56');
    assert.ok(h1);
    const report = await restoreSnapshot(repo, h1!, []);
    assert.ok((report.submodules ?? 0) >= 1, 'M6: gitlink count reported');
    assert.ok(report.kept.length <= 200, 'M5: kept list bounded');
  } finally {
    await rm(repo, { recursive: true, force: true });
  }
});

test('tar fallback: built-in excludes drop dependency and OS trees at any depth', async () => {
  const { dirname } = await import('node:path');
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar5-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar5-'));
  try {
    await writeFile(join(dir, 'src.txt'), 'mine\n');
    const skipped = ['node_modules/m.js', 'sub/node_modules/s.js', 'miniconda3/pkgs/p', 'Library/prefs/x', 'venv/bin/py', 'AppData/Local/x'];
    for (const p of skipped) {
      await mkdir(dirname(join(dir, p)), { recursive: true });
      await writeFile(join(dir, p), 'x\n');
    }
    const snap = await takeSnapshot(dir);
    assert.ok(snap?.startsWith('tar:'));
    const files = await snapshotFileList(dir, snap!);
    assert.ok(files.has('src.txt'));
    for (const p of skipped) assert.ok(!files.has(p), `excluded: ${p}`);
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('tar fallback: the home directory is never tarred', async (t) => {
  const { homedir } = await import('node:os');
  const home = homedir();
  // where ~ itself is a git repo the git path snapshots it instead
  if (spawnSync('git', ['rev-parse', '--show-toplevel'], { cwd: home }).status === 0) t.skip('home is a git repo here');
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar6-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  try {
    assert.equal(await takeSnapshot(home, 'sess-home'), null);
    assert.ok(!existsSync(join(tangoHome, 'snapshots')), 'nothing written for ~');
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('tar fallback: a workspace past the limits is skipped, not half-written', async () => {
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar7-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar7-'));
  try {
    for (const n of ['a', 'b', 'c', 'd', 'e']) await writeFile(join(dir, `${n}.txt`), 'x\n');
    assert.equal(await takeSnapshot(dir, 'sess-big', { files: 4, bytes: 1 << 20 }), null, 'file count over the limit');
    assert.equal(await takeSnapshot(dir, 'sess-big', { files: 100, bytes: 4 }), null, 'bytes over the limit');
    assert.ok(!existsSync(join(tangoHome, 'snapshots', 'sess-big')), 'no session dir for a skipped workspace');
    assert.ok((await takeSnapshot(dir, 'sess-big', { files: 100, bytes: 1 << 20 }))?.startsWith('tar:'), 'under the limits it snapshots');
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

const notRoot = process.platform === 'win32' ? 'a POSIX permission thing' : process.getuid?.() === 0 ? 'root reads mode-000 dirs anyway' : false;

test('tar fallback: a failed tar leaves no archive behind', { skip: notRoot }, async () => {
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar8-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar8-'));
  const locked = join(dir, 'locked');
  try {
    await writeFile(join(dir, 'keep.txt'), 'a\n');
    await mkdir(locked);
    await writeFile(join(locked, 'f'), 'x\n');
    spawnSync('chmod', ['000', locked]);
    assert.equal(await takeSnapshot(dir, 'sess-fail'), null, 'tar exits non-zero on a directory it cannot read');
    const { readdirSync } = await import('node:fs');
    const snapDir = join(tangoHome, 'snapshots', 'sess-fail');
    const left = existsSync(snapDir) ? readdirSync(snapDir).filter((f) => f.endsWith('.tar.gz')) : [];
    assert.deepEqual(left, [], 'the truncated archive is deleted, not left on disk');
  } finally {
    spawnSync('chmod', ['755', locked]);
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

test('tar fallback: session dirs idle for over STALE_SESSION_MS are pruned', async () => {
  const { utimesSync } = await import('node:fs');
  const tangoHome = await mkdtemp(join(tmpdir(), 'tango-tar9-home-'));
  const prevHome = process.env.TANGO_HOME;
  process.env.TANGO_HOME = tangoHome;
  const dir = await mkdtemp(join(tmpdir(), 'tango-tar9-'));
  try {
    await writeFile(join(dir, 'a.txt'), 'a\n');
    const old = join(tangoHome, 'snapshots', 'old-session');
    const fresh = join(tangoHome, 'snapshots', 'fresh-session');
    for (const s of [old, fresh]) {
      await mkdir(s, { recursive: true });
      await writeFile(join(s, '1-0.tar.gz'), 'x');
    }
    const past = new Date(Date.now() - 30 * 24 * 3600_000);
    utimesSync(join(old, '1-0.tar.gz'), past, past);
    utimesSync(old, past, past);

    assert.ok((await takeSnapshot(dir, 'sess-now'))?.startsWith('tar:'));
    assert.ok(!existsSync(old), 'a month-idle session dir is removed');
    assert.ok(existsSync(join(fresh, '1-0.tar.gz')), 'a recent session dir stays');
  } finally {
    process.env.TANGO_HOME = prevHome;
    await rm(dir, { recursive: true, force: true });
    await rm(tangoHome, { recursive: true, force: true });
  }
});

/** A snapshots dir with the given sessions: name → file sizes (bytes); mtimes set per test. */
async function fakeSnapshots(base: string, layout: Record<string, number[]>): Promise<string[]> {
  const { utimesSync } = await import('node:fs');
  const made: string[] = [];
  for (const [id, sizes] of Object.entries(layout)) {
    await mkdir(join(base, id), { recursive: true });
    for (const [i, bytes] of sizes.entries()) {
      const f = join(base, id, `${i}-0.tar.gz`);
      await writeFile(f, Buffer.alloc(bytes));
      made.push(f);
    }
  }
  return made;
}

test('snapshotInventory: bytes, files and newest mtime per session, biggest first', async () => {
  const { utimesSync } = await import('node:fs');
  const base = await mkdtemp(join(tmpdir(), 'tango-inv-'));
  try {
    const files = await fakeSnapshots(base, { 'sess-a': [1000, 500], 'sess-b': [2048], 'sess-empty': [] });
    const older = new Date(Date.now() - 3600_000);
    utimesSync(files[0], older, older); // sess-a's first file: the newest (second) file wins
    const inv = snapshotInventory(base);
    assert.deepEqual(inv.map((s) => s.id), ['sess-b', 'sess-a', 'sess-empty'], 'sorted by bytes, biggest first');
    const a = inv.find((s) => s.id === 'sess-a')!;
    assert.equal(a.bytes, 1500);
    assert.equal(a.files, 2);
    assert.ok(Date.now() - a.mtimeMs < 60_000, 'mtime is the newest file in the dir');
    assert.equal(inv.find((s) => s.id === 'sess-empty')!.bytes, 0);
    assert.deepEqual(snapshotInventory(join(base, 'missing')), [], 'no snapshots dir yet: empty, not a throw');
  } finally {
    await rm(base, { recursive: true, force: true });
  }
});

test('pruneSnapshots: the automatic line — week-idle dirs go, recent ones and the live session stay', async () => {
  const { utimesSync } = await import('node:fs');
  const base = await mkdtemp(join(tmpdir(), 'tango-prune-'));
  try {
    const [oldFile] = await fakeSnapshots(base, { old: [1000], recent: [500], live: [700] });
    const past = new Date(Date.now() - 30 * 24 * 3600_000);
    utimesSync(oldFile, past, past);
    utimesSync(join(base, 'live', '0-0.tar.gz'), past, past); // idle for a month, but it is the live session
    const r = await pruneSnapshots({ keep: 'live' }, base);
    assert.deepEqual(r.removed.map((s) => s.id), ['old']);
    assert.equal(r.freedBytes, 1000);
    assert.deepEqual(r.kept, [
      { id: 'live', bytes: 700, reason: 'current' },
      { id: 'recent', bytes: 500, reason: 'recent' },
    ]); // biggest first, like the inventory
    assert.ok(!existsSync(join(base, 'old')) && existsSync(join(base, 'recent')) && existsSync(join(base, 'live')));
    // an explicit day count: everything idle for 2+ days goes
    const [recentFile] = [join(base, 'recent', '0-0.tar.gz')];
    const twoDays = new Date(Date.now() - 2 * 86_400_000);
    utimesSync(recentFile, twoDays, twoDays);
    const r2 = await pruneSnapshots({ minIdleMs: 2 * 86_400_000, keep: 'live' }, base);
    assert.deepEqual(r2.removed.map((s) => s.id), ['recent']);
    assert.deepEqual(r2.kept.map((k) => k.id), ['live']);
  } finally {
    await rm(base, { recursive: true, force: true });
  }
});

test('pruneSnapshots: all keeps only the live session; naming the live session removes it too', async () => {
  const base = await mkdtemp(join(tmpdir(), 'tango-prune2-'));
  try {
    await fakeSnapshots(base, { a: [10], b: [20], live: [30] });
    const r = await pruneSnapshots({ all: true, keep: 'live' }, base);
    assert.deepEqual(r.removed.map((s) => s.id), ['b', 'a']);
    assert.equal(r.freedBytes, 30);
    assert.deepEqual(r.kept, [{ id: 'live', bytes: 30, reason: 'current' }]);
    const r2 = await pruneSnapshots({ session: 'live', keep: 'live' }, base); // named: informed
    assert.deepEqual(r2.removed.map((s) => s.id), ['live']);
    assert.deepEqual(snapshotInventory(base), []);
  } finally {
    await rm(base, { recursive: true, force: true });
  }
});

test('pruneSnapshots: a session id resolves by prefix or last part; misses and ambiguity throw', async () => {
  const base = await mkdtemp(join(tmpdir(), 'tango-prune3-'));
  try {
    const a = '11111111-2222-3333-4444-aaaaaaaaaaaa';
    const b = '11111111-2222-3333-4444-bbbbbbbbbbbb';
    await fakeSnapshots(base, { [a]: [1], [b]: [2], other: [3] });
    // a prefix both share is refused before anything goes (the error names the candidates by their tails)
    await assert.rejects(() => pruneSnapshots({ session: '11111111', keep: 'none' }, base), /ambiguous "11111111": aaaaaaaaaaaa, bbbbbbbbbbbb/);
    await assert.rejects(() => pruneSnapshots({ session: 'zzzz', keep: 'none' }, base), /no snapshot session matches "zzzz"/);
    assert.equal(snapshotInventory(base).length, 3, 'a throw removes nothing');
    const r = await pruneSnapshots({ session: 'bbbbbbbbbbbb', keep: 'none' }, base); // the 12-hex tail
    assert.deepEqual(r.removed.map((s) => s.id), [b]);
    const r2 = await pruneSnapshots({ session: 'other', keep: 'none' }, base);
    assert.deepEqual(r2.removed.map((s) => s.id), ['other']);
    assert.deepEqual(snapshotInventory(base).map((s) => s.id), [a]);
  } finally {
    await rm(base, { recursive: true, force: true });
  }
});
