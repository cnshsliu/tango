import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import type { AddressInfo } from 'node:net';

/**
 * The idle rule's git commands end to end: git_state (labels), git_commit (/commit), git_push.
 * A real temp repo with a bare "remote", so ahead counts and pushes are real.
 */

const git = (cwd: string, ...a: string[]) => spawnSync('git', ['-C', cwd, ...a], { encoding: 'utf8' });
const chunk = (delta: object, finish: string | null = null) =>
  `data: ${JSON.stringify({ choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;

test('serve: git_state → git_commit → git_push over a real temp repo', async () => {
  const model = createServer((req, res) => {
    req.on('data', () => {});
    req.on('end', () => {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(chunk({ content: '好的' }));
      res.write(chunk({}, 'stop'));
      res.write(`data: ${JSON.stringify({ choices: [], usage: { prompt_tokens: 5, completion_tokens: 1 } })}\n\n`);
      res.end('data: [DONE]\n\n');
    });
  });
  await new Promise<void>((r) => model.listen(0, '127.0.0.1', r));
  const port = (model.address() as AddressInfo).port;

  const home = await mkdtemp(join(tmpdir(), 'tango-git-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-git-work-'));
  const remote = await mkdtemp(join(tmpdir(), 'tango-git-remote-'));
  const other = await mkdtemp(join(tmpdir(), 'tango-git-other-'));
  const norepo = await mkdtemp(join(tmpdir(), 'tango-git-norepo-'));
  await mkdir(join(home, 'sessions'), { recursive: true });
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'k' }
    ])
  );
  // a repo with one pushed commit, then a bare clone as its remote
  git(work, 'init', '-q', '-b', 'main');
  git(work, 'config', 'user.email', 't@t');
  git(work, 'config', 'user.name', 't');
  await writeFile(join(work, 'a.txt'), 'one\n');
  git(work, 'add', '-A');
  git(work, 'commit', '-qm', 'init');
  git(remote, 'init', '-q', '--bare', '-b', 'main');
  git(work, 'remote', 'add', 'origin', remote);
  git(work, 'push', '-q', '-u', 'origin', 'main');
  // a second clone of the same remote, to see the push land
  spawnSync('git', ['clone', '-q', remote, other], { encoding: 'utf8' });

  const env: NodeJS.ProcessEnv = { ...process.env, TANGO_HOME: home, TANGO_PRESETS: 'off' };
  for (const k of ['HTTP_PROXY', 'http_proxy', 'HTTPS_PROXY', 'https_proxy', 'TANGO_RESUME', 'TANGO_MODE', 'TANGO_MODEL']) delete env[k];
  const child = spawn(process.execPath, ['--import', 'tsx', 'src/cli.ts', 'serve', '-m', 'mock/mock', '--cwd', work], {
    cwd: join(import.meta.dirname, '..'),
    env
  }) as ChildProcessWithoutNullStreams;
  const frames: any[] = [];
  const waiters: ((f: any) => void)[] = [];
  createInterface({ input: child.stdout }).on('line', (line) => {
    const f = JSON.parse(line);
    const w = waiters.shift();
    if (w) w(f);
    else frames.push(f);
  });
  const next = () =>
    new Promise<any>((resolve) => {
      if (frames.length) return resolve(frames.shift());
      waiters.push(resolve);
    });
  const send = (id: number, cmd: string, extra: object = {}) => child.stdin.write(JSON.stringify({ id, cmd, ...extra }) + '\n');
  const result = async (id: number) => {
    for (let i = 0; i < 200; i++) {
      const f = await next();
      if (f.type === 'result' && f.id === id) return f;
    }
    throw new Error(`no result for ${id}`);
  };
  try {
    await new Promise<void>((resolve, reject) => {
      const t = setTimeout(() => reject(new Error('no hello')), 15_000);
      const on = (f: any) => {
        if (f.type === 'hello') {
          clearTimeout(t);
          resolve();
        }
      };
      waiters.push(on);
      setTimeout(() => waiters.splice(waiters.indexOf(on), 1), 15_000);
    });

    // clean tree on the pushed branch: neither label
    send(1, 'git_state');
    let r = await result(1);
    assert.equal(r.ok, true);
    assert.deepEqual([r.data.inside, r.data.dirty, r.data.ahead, r.data.branch], [true, false, 0, 'main']);
    // sig fingerprints the working tree for the TUI's "nothing to commit" verdict
    const cleanSig = r.data.sig;
    assert.match(cleanSig, /^[0-9a-f]{16}$/);

    // a change plus a commit ahead of the remote: both labels
    await writeFile(join(work, 'b.txt'), 'two\n');
    send(2, 'git_state');
    r = await result(2);
    assert.equal(r.data.dirty, true, 'the new file counts as uncommitted');
    assert.notEqual(r.data.sig, cleanSig, 'the fingerprint moves with the tree');

    send(3, 'git_commit', { message: 'add b' });
    r = await result(3);
    assert.equal(r.ok, true, r.error);
    assert.match(r.data.short, /^[0-9a-f]+$/);
    assert.equal(git(work, 'status', '--porcelain').stdout.trim(), '', 'everything committed, the new file included');

    send(4, 'git_state');
    r = await result(4);
    assert.deepEqual([r.data.dirty, r.data.ahead], [false, 1], 'one unpushed commit now');
    assert.equal(r.data.sig, cleanSig, 'committed back to clean: the fingerprint returns');

    // push: the remote's tip moves to it
    send(5, 'git_push');
    r = await result(5);
    assert.equal(r.ok, true, r.error);
    const log = git(remote, 'log', '--oneline', '-1').stdout.trim();
    assert.match(log, /add b/);

    send(6, 'git_state');
    r = await result(6);
    assert.equal(r.data.ahead, 0);

    // outside a repo: inside false, labels off (cd to a plain directory)
    send(8, 'cd', { dir: norepo });
    await result(8);
    send(9, 'git_state');
    r = await result(9);
    assert.deepEqual([r.data.inside, r.data.dirty, r.data.ahead], [false, false, null]);
    assert.equal(r.data.sig, null, 'no tree outside a repo: no fingerprint');

    // a bare /commit refuses instead of committing junk
    send(7, 'git_commit', { message: '  ' });
    r = await result(7);
    assert.equal(r.ok, false);
    assert.match(r.error, /empty message/);

  } finally {
    child.kill();
    model.close();
    await rm(norepo, { recursive: true, force: true }).catch(() => {});
    await Promise.all([rm(home, { recursive: true, force: true }), rm(work, { recursive: true, force: true }), rm(remote, { recursive: true, force: true }), rm(other, { recursive: true, force: true })]).catch(() => {});
  }
});
