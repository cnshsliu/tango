// M5 parity: worktrees (create/list/merge/remove, in-use refusal), session locks, bgtask registry.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, mkdirSync, readFileSync, existsSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ROOT } from './lib.mjs';
const root = mkdtempSync(join(tmpdir(), 'tango-wt-'));
process.env.TANGO_HOME = join(root, 'home-ts');
const W = await import('../src/core/worktrees.ts');
const L = await import('../src/core/session-lock.ts');
const B = await import('../src/core/bgtask.ts');
const bin = join(ROOT, 'target/debug/tools');
const rust = (tool, input, cwd) => { const r = spawnSync(bin, [], { input: JSON.stringify({ tool, input, cwd }), encoding: 'utf8', env: process.env, maxBuffer: 1 << 26 }); try { return JSON.parse(r.stdout.trim()); } catch { return { crash: tool, stderr: r.stderr.slice(0, 300) }; } };
let pass = 0, fail = 0;
const eq = (label, a, b) => {
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  if (sa === sb) pass++;
  else { fail++; console.log(`MISMATCH ${label}\n TS: ${sa.slice(0, 400)}\n RS: ${sb.slice(0, 400)}`); }
};
const git = (cwd, ...args) => spawnSync('git', args, { cwd, encoding: 'utf8' });
const mkRepo = (d) => {
  mkdirSync(d, { recursive: true });
  git(d, 'init', '-q', '-b', 'main');
  git(d, 'config', 'user.email', 't@t');
  git(d, 'config', 'user.name', 't');
  writeFileSync(join(d, 'a.txt'), 'one\n');
  git(d, 'add', '-A');
  git(d, 'commit', '-qm', 'init');
};
const tryTs = async (fn) => { try { const v = await fn(); return v === undefined ? { ok: true } : v; } catch (e) { return { error: e.message }; } };
// strip per-run values: the home dir, timestamps
const pids = [];
const norm = (v, home) => JSON.parse(pids.reduce((t, p) => t.split(p).join('0'), JSON.stringify(v ?? null).split(home).join('<home>')).replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g, '<t>').replace(/Updating [0-9a-f]+\.\.[0-9a-f]+/g, 'Updating <h>'));
try {
  const out = {};
  for (const k of ['ts', 'rs']) {
    const home = join(root, 'home-' + k);
    mkdirSync(home, { recursive: true });
    process.env.TANGO_HOME = home;
    const repo = join(root, 'repo-' + k);
    mkRepo(repo);
    const call = (tool, input, tsFn, cwd = repo) => (k === 'ts' ? tryTs(tsFn) : rust(tool, input, cwd));
    const o = (out[k] = []);
    const push = async (p) => o.push(norm(await p, home));
    await push(call('is_git_repo', {}, () => W.isGitRepo(repo)));
    await push(call('is_git_repo', {}, () => W.isGitRepo(root), root));
    for (const name of ['bad name', '', 'x'.repeat(41), 'feat-1', 'feat-1', 'w2']) await push(call('wt_create', { name }, () => W.worktreeCreate(repo, name)));
    await push(call('wt_list', {}, () => W.worktreeList()));
    // dirty worktree: list counts, remove refuses without force
    writeFileSync(join(home, 'worktrees', 'feat-1', 'new.txt'), 'x');
    await push(call('wt_list', {}, () => W.worktreeList()));
    await push(call('wt_remove', { name: 'feat-1' }, () => W.worktreeRemove(repo, 'feat-1')));
    // commit in the worktree, merge it back
    git(join(home, 'worktrees', 'feat-1'), 'add', '-A');
    git(join(home, 'worktrees', 'feat-1'), 'commit', '-qm', 'wt change');
    await push(call('wt_merge', { name: 'feat-1' }, () => W.worktreeMerge(repo, 'feat-1')));
    await push(call('wt_merge', { name: 'nope' }, () => W.worktreeMerge(repo, 'nope')));
    o.push(existsSync(join(repo, 'new.txt')));
    // conflicting merge aborts
    writeFileSync(join(home, 'worktrees', 'w2', 'a.txt'), 'wt side\n');
    git(join(home, 'worktrees', 'w2'), 'commit', '-qam', 'w2');
    writeFileSync(join(repo, 'a.txt'), 'main side\n');
    git(repo, 'commit', '-qam', 'main');
    const m = await call('wt_merge', { name: 'w2' }, () => W.worktreeMerge(repo, 'w2'));
    o.push({ merged: m.merged, aborted: String(m.output).includes('merge --abort'), clean: git(repo, 'status', '--porcelain').stdout });
    // dirty main refuses
    writeFileSync(join(repo, 'dirty.txt'), 'd');
    await push(call('wt_merge', { name: 'w2' }, () => W.worktreeMerge(repo, 'w2')));
    rmSync(join(repo, 'dirty.txt'));
    // session locks: a live holder working inside the worktree blocks remove even with force
    const sleeper = spawnSync('sh', ['-c', 'sleep 60 >/dev/null 2>&1 & echo $!'], { encoding: 'utf8' }).stdout.trim();
    pids.push(sleeper);
    await new Promise((r) => setTimeout(r, 1500));
    const at = new Date().toISOString();
    mkdirSync(join(home, 'locks', 'sessions'), { recursive: true });
    writeFileSync(join(home, 'locks', 'sessions', 'aaaaaaaa-1111.json'), JSON.stringify({ pid: Number(sleeper), cwd: join(home, 'worktrees', 'w2', 'sub'), at }));
    mkdirSync(join(home, 'worktrees', 'w2', 'sub'), { recursive: true });
    writeFileSync(join(home, 'locks', 'sessions', 'dead-2222.json'), JSON.stringify({ pid: 999999, cwd: repo, at }));
    writeFileSync(join(home, 'locks', 'sessions', 'junk.json'), '{oops');
    writeFileSync(join(home, 'locks', 'cwd-lock.json'), JSON.stringify({ pid: 999998, at }));
    await push(call('live_locks', {}, () => L.liveSessionLocks()));
    await push(call('session_holder', { id: 'aaaaaaaa-1111' }, async () => (await L.sessionHolder('aaaaaaaa-1111')) ?? null));
    await push(call('session_holder', { id: 'dead-2222' }, async () => (await L.sessionHolder('dead-2222')) ?? null));
    await push(call('wt_sessions_in', { path: join(home, 'worktrees', 'w2') }, () => W.sessionsInDir(join(home, 'worktrees', 'w2'))));
    await push(call('wt_sessions_in', { path: join(home, 'nowhere') }, () => W.sessionsInDir(join(home, 'nowhere'))));
    await push(call('wt_remove', { name: 'w2', force: true }, () => W.worktreeRemove(repo, 'w2', true)));
    await push(call('clean_stale_locks', {}, () => L.cleanStaleLocks()));
    spawnSync('kill', [sleeper]);
    await new Promise((r) => setTimeout(r, 300));
    await push(call('wt_remove', { name: 'w2', force: true }, () => W.worktreeRemove(repo, 'w2', true)));
    await push(call('wt_remove', { name: 'feat-1' }, () => W.worktreeRemove(repo, 'feat-1')));
    await push(call('wt_remove', { name: 'feat-1' }, () => W.worktreeRemove(repo, 'feat-1')));
    await push(call('wt_list', {}, () => W.worktreeList()));
    o.push(git(repo, 'branch', '--list', 'tango/*').stdout);
    o.push(readFileSync(join(home, 'worktrees.json'), 'utf8'));
    // bgtask registry
    const logs = join(home, 'bg-logs');
    mkdirSync(logs, { recursive: true });
    writeFileSync(join(logs, 'ok.jsonl'), 'noise\n{"type":"hello","sessionId":"sess-1"}\n{"type":"result","id":2,"ok":false}\n{"type":"result","id":1,"ok":true}\n');
    writeFileSync(join(logs, 'bad.jsonl'), '{"type":"hello","sessionId":""}\n{"type":"result","id":1,"ok":"yes"}\n');
    const live = spawnSync('sh', ['-c', 'sleep 60 >/dev/null 2>&1 & echo $!'], { encoding: 'utf8' }).stdout.trim();
    pids.push(live);
    const tasks = [
      { id: 'abc111', name: 'one', prompt: 'p', worktree: '/w/1', worktreeName: 'bg-1', pid: 999997, logFile: join(logs, 'ok.jsonl'), status: 'running', startedAt: at },
      { id: 'abc222', name: 'two', prompt: 'p', worktree: '/w/2', worktreeName: 'bg-2', pid: 999996, logFile: join(logs, 'bad.jsonl'), status: 'running', startedAt: at },
      { id: 'def333', name: 'three', prompt: 'p', worktree: '/w/3', worktreeName: 'bg-3', pid: -1, logFile: join(logs, 'none.jsonl'), status: 'running', startedAt: at },
      { id: 'ghi444', name: 'four', prompt: 'p', worktree: '/w/4', worktreeName: 'bg-4', pid: Number(live), command: 'x serve --cwd /w/4', logFile: '', status: 'running', startedAt: at },
      { id: 'jkl555', name: 'five', prompt: 'p', worktree: '/w/5', worktreeName: 'bg-5', pid: 1, logFile: '', status: 'done', startedAt: at, endedAt: at }
    ];
    writeFileSync(join(home, 'tasks-bg.json'), JSON.stringify(tasks, null, 2));
    await push(call('bg_reconcile', {}, () => B.reconcileTasks()));
    for (const id of ['abc', 'two', 'def333', 'zzz', 'jkl']) await push(call('bg_find', { id }, async () => (await B.findTask(id)) ?? null));
    await push(call('bg_update', { id: 'ghi444', patch: { reported: true, parent: 'p1' } }, () => B.updateTask('ghi444', { reported: true, parent: 'p1' })));
    await push(call('bg_update', { id: 'none', patch: { x: 1 } }, () => B.updateTask('none', { x: 1 })));
    // a live pid whose command line is not ours must survive stop
    await push(call('bg_stop', { id: 'ghi' }, () => B.stopTask('ghi', repo)));
    o.push(spawnSync('kill', ['-0', live]).status);
    spawnSync('kill', [live]);
    await push(call('bg_stop', { id: 'five' }, () => B.stopTask('five', repo)));
    await push(call('bg_stop', { id: 'nope' }, () => B.stopTask('nope', repo)));
    o.push(norm(readFileSync(join(home, 'tasks-bg.json'), 'utf8'), home));
  }
  out.ts.forEach((v, i) => eq('step#' + i, v, out.rs[i]));
  // bg_start (Rust only: TS spawns its own node entry): a fake serve that answers like the real one
  {
    const home = join(root, 'home-rs');
    process.env.TANGO_HOME = home;
    const repo = join(root, 'repo-rs');
    const fake = join(root, 'fake-serve.sh');
    writeFileSync(fake, '#!/bin/sh\nread -r line\necho "{\\"type\\":\\"hello\\",\\"sessionId\\":\\"bg-sess\\",\\"args\\":\\"$*\\",\\"mode\\":\\"$TANGO_MODE\\",\\"resume\\":\\"${TANGO_RESUME:-none}\\"}"\necho "$line" >&2\necho \'{"type":"result","id":1,"ok":true}\'\n');
    chmodSync(fake, 0o755);
    process.env.TANGO_RESUME = 'parent-session';
    const t = rust('bg_start', { program: fake, prompt: 'do "it"', name: '', currentModel: 'm1', roleModel: 'm2', parent: 'par' }, repo);
    delete process.env.TANGO_RESUME;
    eq('bg_start shape', Object.keys(t), ['id', 'name', 'prompt', 'worktree', 'worktreeName', 'pid', 'logFile', 'status', 'startedAt', 'model', 'command', 'parent']);
    eq('bg_start fields', [t.name === t.worktreeName, t.worktreeName === 'bg-' + t.id, t.model, t.status, t.command === `${fake} serve --cwd ${t.worktree}`, existsSync(t.worktree)], [true, true, 'm2', 'running', true, true]);
    await new Promise((r) => setTimeout(r, 800));
    const rec = rust('bg_reconcile', {}, repo).find((x) => x.id === t.id);
    eq('bg_start reconciled', [rec.status, rec.sessionId], ['done', 'bg-sess']);
    const log = readFileSync(t.logFile, 'utf8');
    eq('bg_start log', [log.includes(`"args":"serve -m m2 --cwd ${t.worktree}"`), log.includes('"mode":"auto"'), log.includes('"resume":"none"'), log.includes('{"id":1,"cmd":"prompt","text":"do \\"it\\""}')], [true, true, true, true]);
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}
console.log(`worktrees parity: ${pass}/${pass + fail} match`);
process.exit(fail ? 1 : 0);
