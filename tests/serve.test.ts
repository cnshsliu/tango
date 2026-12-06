import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { AddressInfo } from 'node:net';
import { createInterface } from 'node:readline';
import { SessionStore } from '../src/core/session.js';
import { interfaceLanguage, parseLanguage } from '../src/core/config.js';

/**
 * End-to-end protocol test: real `tango serve` child process against a local
 * mock OpenAI-compatible SSE endpoint. No API keys, no network.
 */

const SSE = (obj: unknown) => `data: ${JSON.stringify(obj)}\n\n`;

async function startMock() {
  const requests: any[] = [];
  const auth: string[] = []; // the Authorization header of each request: which key the model was asked with
  let script: () => string = () => '';
  const server = createServer((req, res) => {
    let raw = '';
    req.on('data', (d) => (raw += d));
    req.on('end', () => {
      requests.push(JSON.parse(raw));
      auth.push(String(req.headers.authorization ?? ''));
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const body = script();
      const m = /^DELAY:(\d+):/.exec(body);
      if (m) setTimeout(() => res.end(body.slice(m[0].length)), Number(m[1]));
      else res.end(body);
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  return { server, requests, auth, setScript: (f: () => string) => (script = f) };
}

async function startServe(home: string, cwd: string, port: number, extraEnv: Record<string, string> = {}) {
  // serve's notices follow the interface language; pin zh so the assertions below are stable
  // regardless of the host's LANG (a dedicated test below covers the English side)
  const env: NodeJS.ProcessEnv = { ...process.env, TANGO_HOME: home, MOCK_SERVE_KEY: 'sk-test', TANGO_LANGUAGE: 'zh' };
  for (const k of ['HTTP_PROXY', 'http_proxy', 'HTTPS_PROXY', 'https_proxy', 'TANGO_RESUME', 'TANGO_MODE', 'TANGO_MODEL']) delete env[k];
  Object.assign(env, extraEnv);
  const child = spawn(process.execPath, ['--import', 'tsx', 'src/cli.ts', 'serve', '-m', 'mock/mock', '--cwd', cwd], {
    cwd: join(import.meta.dirname, '..'),
    env
  }) as ChildProcessWithoutNullStreams;
  const frames: any[] = [];
  const waiters: ((f: any) => void)[] = [];
  createInterface({ input: child.stdout }).on('line', (line) => {
    const frame = JSON.parse(line);
    const wait = waiters.shift();
    if (wait) wait(frame);
    else frames.push(frame);
  });
  const next = () =>
    new Promise<any>((resolve, reject) => {
      if (frames.length) return resolve(frames.shift());
      waiters.push(resolve);
      setTimeout(() => reject(new Error('timeout waiting for a frame')), 15_000).unref?.();
    });
  const until = async (pred: (f: any) => boolean, what: string) => {
    for (let i = 0; i < 100; i++) {
      const f = await next();
      if (f.type === 'error') throw new Error(`server error frame: ${f.message}`);
      if (pred(f)) return f;
    }
    throw new Error(`no "${what}" frame`);
  };
  const send = (cmd: object) => child.stdin.write(JSON.stringify(cmd) + '\n');
  // true when no frame arrives within ms; a frame that does come is kept for the next next(),
  // and the waiter is withdrawn on timeout so nothing is lost either way
  const quiet = (ms: number) =>
    new Promise<boolean>((resolve) => {
      if (frames.length) return resolve(false);
      let waiter: ((f: any) => void) | undefined;
      const timer = setTimeout(() => {
        if (waiter) waiters.splice(waiters.indexOf(waiter), 1);
        resolve(true);
      }, ms);
      waiter = (f: any) => {
        clearTimeout(timer);
        frames.push(f);
        resolve(false);
      };
      waiters.push(waiter);
    });
  return { child, send, next, until, quiet };
}

test('serve: hello, status, prompt with a permission denial, session persistence', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
    ])
  );

  // turn 1: model asks to write outside cwd (permission → deny); turn 2: plain answer
  let call = 0;
  mock.setScript(() =>
    call++ === 0
      ? SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'write', arguments: JSON.stringify({ path: join(work, '..', 'escape.txt'), content: 'x' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n'
      : SSE({ choices: [{ delta: { content: '好，不写了' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 40, completion_tokens: 5, total_tokens: 45 } }) + 'data: [DONE]\n\n'
  );

  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.type, 'hello');
    assert.equal(hello.protocol, 1);
    assert.equal(hello.model, 'mock/mock');
    assert.equal(hello.mode, 'ask');
    assert.equal(hello.contextWindow, 200);
    assert.equal(hello.contextTokens, 0);
    assert.ok(hello.sessionId && hello.tools.some((t: any) => t.name === 'write'));

    s.send({ id: 1, cmd: 'status' });
    const status = await s.until((f) => f.type === 'result' && f.id === 1, 'status result');
    assert.equal(status.ok, true);
    assert.equal(status.data.model, 'mock/mock');
    s.send({ id: 6, cmd: 'set_model', modelId: 'mock/mock' });
    const model = await s.until((f) => f.type === 'result' && f.id === 6, 'set_model result');
    assert.equal(model.data.contextWindow, 200);

    s.send({ id: 2, cmd: 'prompt', text: '把文件写到上一级目录' });
    const perm = await s.until((f) => f.type === 'permission_request', 'permission request');
    assert.equal(perm.call.name, 'write');
    assert.match(perm.reason, /outside the working directory/);
    s.send({ cmd: 'permission', request: perm.request, allow: false });

    const blocked = await s.until((f) => f.type === 'tool_result', 'tool_result');
    assert.equal(blocked.isError, true);
    assert.match(blocked.output, /blocked/);

    const msg = await s.until((f) => f.type === 'message', 'message');
    assert.equal(msg.message.content[0].text, '好，不写了');
    const te = await s.until((f) => f.type === 'turn_end', 'turn_end');
    assert.equal(te.usage.input, 40);
    assert.equal(te.contextTokens, 40);
    assert.equal(te.contextWindow, 200);
    const res = await s.until((f) => f.type === 'result' && f.id === 2, 'prompt result');
    assert.deepEqual(res.data, { stopReason: 'stop' });

    s.send({ id: 3, cmd: 'bogus' });
    const bad = await s.until((f) => f.type === 'result' && f.id === 3, 'unknown-cmd result');
    assert.equal(bad.ok, false);
    assert.match(bad.error, /unknown command/);

    // the model saw the denial and answered after it; session file has it all
    assert.equal(mock.requests.length, 2);
    const toolMsg = mock.requests[1].messages.find((m: any) => m.role === 'tool');
    assert.match(toolMsg.content, /user declined/);
    const body = await readFile(join(home, 'sessions', `${hello.sessionId}.jsonl`), 'utf8');
    assert.match(body, /"kind":"message"/);
    assert.match(body, /user declined/);

    s.send({ id: 4, cmd: 'history' });
    const history = await s.until((f) => f.type === 'result' && f.id === 4, 'history result');
    assert.equal(history.data.total, 3);
    assert.deepEqual(history.data.items.map((i: any) => i.kind), ['user', 'tool', 'assistant']);
    assert.equal(history.data.items[0].text, '把文件写到上一级目录');
    assert.equal(history.data.items[1].name, 'write');
    assert.equal(history.data.items[1].isError, true);
    assert.match(history.data.items[1].output, /user declined/);
    assert.equal(history.data.items[2].text, '好，不写了');

    s.send({ id: 5, cmd: 'history', limit: 2 });
    const tail = await s.until((f) => f.type === 'result' && f.id === 5, 'limited history result');
    assert.equal(tail.data.total, 3);
    assert.deepEqual(tail.data.items.map((i: any) => i.kind), ['tool', 'assistant']);

    s.child.stdin.end();
    await new Promise<number>((r) => s.child.on('exit', r));
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: stdin EOF does not cut a queued prompt short (pipe usage)', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  mock.setScript(() => SSE({ choices: [{ delta: { content: '管道里的答复' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n');

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    s.send({ id: 1, cmd: 'prompt', text: '说一句' });
    s.child.stdin.end(); // EOF while the prompt is still in flight
    const msg = await s.until((f) => f.type === 'message', 'message after EOF');
    assert.equal(msg.message.content[0].text, '管道里的答复');
    // the endpoint reported no usage: ctx shows an estimate of the history, not 0
    const te = await s.until((f) => f.type === 'turn_end', 'turn_end');
    assert.equal(te.usage.input, 0);
    assert.ok(te.contextTokens > 0, `estimate, got ${te.contextTokens}`);
    const res = await s.until((f) => f.type === 'result' && f.id === 1, 'result after EOF');
    assert.deepEqual(res.data, { stopReason: 'stop' });
    await new Promise<number>((r) => s.child.on('exit', r)); // then it exits on its own
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: set_mode and read-only mode are enforced', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  let call = 0;
  mock.setScript(() =>
    call++ === 0
      ? SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'bash', arguments: JSON.stringify({ command: 'rm -rf /tmp/nope' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n'
      : SSE({ choices: [{ delta: { content: 'ok' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n'
  );

  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.mode, 'ask');

    s.send({ id: 1, cmd: 'set_mode', mode: 'readonly' });
    const modeRes = await s.until((f) => f.type === 'result' && f.id === 1, 'set_mode result');
    assert.deepEqual(modeRes.data, { mode: 'readonly' });

    s.send({ id: 2, cmd: 'prompt', text: '删掉那个目录' });
    // readonly denies without asking: no permission_request frame, straight to a blocked tool_result
    const blocked = await s.until((f) => f.type === 'tool_result', 'blocked tool_result');
    assert.equal(blocked.isError, true);
    assert.match(blocked.output, /read-only mode/);
    await s.until((f) => f.type === 'result' && f.id === 2, 'prompt result');

    s.send({ id: 3, cmd: 'set_mode', mode: 'nope' });
    const bad = await s.until((f) => f.type === 'result' && f.id === 3, 'bad mode result');
    assert.equal(bad.ok, false);
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: sessions listing, TANGO_RESUME restores context, TANGO_MODE, save_skill', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'config.json'), JSON.stringify({ theme: 'light', editor: 'vim', keys: { expandTools: 'ctrl+u' }, nvimViewer: 'readonly' }));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', cost: { input: 1, output: 2 } }
    ])
  );
  mock.setScript(() => SSE({ choices: [{ delta: { content: '收到' }, finish_reason: 'stop' }], usage: { prompt_tokens: 1000, completion_tokens: 500, total_tokens: 1500 } }) + 'data: [DONE]\n\n');

  // first child: one turn, then exit
  const a = await startServe(home, work, 0);
  let firstId: string;
  try {
    const hello = await a.next();
    firstId = hello.sessionId;
    assert.equal(hello.holdsContent, false, 'a session nothing was said in yet holds nothing');
    a.send({ id: 1, cmd: 'prompt', text: '暗号是月亮饼' });
    await a.until((f) => f.type === 'result' && f.id === 1, 'prompt result');
  } finally {
    a.child.kill();
  }

  // second child resumes by prefix through the environment, in auto mode
  const b = await startServe(home, work, 0, { TANGO_RESUME: firstId.slice(0, 8), TANGO_MODE: 'auto' });
  try {
    const hello = await b.next();
    assert.equal(hello.sessionId, firstId);
    assert.equal(hello.holdsContent, true, 'resumed: what was said in it is there');
    assert.equal(hello.mode, 'auto');
    assert.equal(hello.totalCostUsd, 0.002);
    assert.equal(hello.contextTokens, 1000);
    assert.equal(hello.theme, 'light');
    assert.equal(hello.editor, 'vim');
    assert.deepEqual(hello.keys, { expandTools: 'ctrl+u' });
    assert.equal(hello.nvimViewer, 'readonly');

    b.send({ id: 2, cmd: 'sessions' });
    const list = await b.until((f) => f.type === 'result' && f.id === 2, 'sessions result');
    const cur = list.data.sessions.find((s: any) => s.current);
    assert.equal(cur.id, firstId);
    assert.ok(cur.messages >= 2);

    b.send({ id: 3, cmd: 'prompt', text: '暗号是什么' });
    const turn = await b.until((f) => f.type === 'turn_end', 'resumed turn_end');
    assert.equal(turn.totalCostUsd, 0.004);
    await b.until((f) => f.type === 'result' && f.id === 3, 'prompt result');
    b.send({ id: 6, cmd: 'status' });
    const status = await b.until((f) => f.type === 'result' && f.id === 6, 'resumed status');
    assert.equal(status.data.totalCostUsd, 0.004);
    // the resumed turn sent the earlier conversation to the model
    const last = JSON.stringify(mock.requests.at(-1).messages);
    assert.match(last, /月亮饼/);

    b.send({ id: 4, cmd: 'save_skill', arg: 'finish' });
    const drafts = await b.until((f) => f.type === 'result' && f.id === 4, 'drafts result');
    assert.deepEqual(drafts.data, { drafts: [] });
    b.send({ id: 5, cmd: 'save_skill', arg: '暗号流程' });
    const saved = await b.until((f) => f.type === 'result' && f.id === 5, 'save_skill result');
    assert.equal(saved.ok, true);
    assert.match(saved.data.draft, /\.draft\.md$/);

    b.send({ id: 7, cmd: 'set_nvim_viewer', mode: 'ask' });
    const viewer = await b.until((f) => f.type === 'result' && f.id === 7, 'nvim viewer result');
    assert.deepEqual(viewer.data, { nvimViewer: 'ask' });
    let config = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(config.nvimViewer, 'ask');
    // "internal" persists too: the built-in viewer mode — the UI escape hatch
    // from readonly (Neovim popping up on every transcript click)
    b.send({ id: 8, cmd: 'set_nvim_viewer', mode: 'internal' });
    const internal = await b.until((f) => f.type === 'result' && f.id === 8, 'internal viewer result');
    assert.deepEqual(internal.data, { nvimViewer: 'internal' });
    config = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(config.nvimViewer, 'internal');
  } finally {
    b.child.kill();
    mock.server.close();
  }
});

test('serve: set_mode lands mid-turn while a permission dialog is open ("always allow")', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  const rm = (id: string, f: string) =>
    SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id, function: { name: 'bash', arguments: JSON.stringify({ command: `rm -f ${f}` }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
  let call = 0;
  mock.setScript(() => {
    call++;
    if (call === 1) return rm('c1', 'a.txt');
    if (call === 2) return rm('c2', 'b.txt');
    return SSE({ choices: [{ delta: { content: 'done' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    s.send({ id: 1, cmd: 'prompt', text: '删两个文件' });
    const req = await s.until((f) => f.type === 'permission_request', 'permission_request');
    // the TUI's "a": flip to auto first, then allow — the mode change must not queue behind the prompt
    s.send({ id: 2, cmd: 'set_mode', mode: 'auto' });
    const mode = await s.until((f) => f.type === 'result' && f.id === 2, 'set_mode result');
    assert.equal(mode.data.mode, 'auto');
    s.send({ cmd: 'permission', request: req.request, allow: true });
    // second rm runs without another dialog
    const seen: string[] = [];
    await s.until((f) => {
      seen.push(f.type);
      return f.type === 'result' && f.id === 1;
    }, 'prompt result');
    assert.equal(seen.filter((t) => t === 'permission_request').length, 0);
    assert.equal(seen.filter((t) => t === 'tool_result').length, 2);
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: settings, model switches, reads and background work land mid-turn; compact, btw and review wait for it', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  // a clean git repo, so /diff and /review have something to look at without a model call
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  const rm = (id: string, f: string) =>
    SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id, function: { name: 'bash', arguments: JSON.stringify({ command: `rm -f ${f}` }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
  let call = 0;
  mock.setScript(() => {
    call++;
    if (call === 1) return rm('c1', 'a.txt');
    if (call === 2) return rm('c2', 'b.txt');
    return SSE({ choices: [{ delta: { content: 'done' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    s.send({ id: 1, cmd: 'prompt', text: '删两个文件' });
    await s.until((f) => f.type === 'permission_request', 'permission_request');
    // the turn is in flight behind the open dialog: state ops and reads answer before it does
    const immediate = [
      { id: 10, cmd: 'models' },
      { id: 11, cmd: 'set_model', modelId: 'mock/mock' },
      { id: 12, cmd: 'set_theme', theme: 'dark' },
      { id: 13, cmd: 'set_autocompact', value: 50 },
      { id: 14, cmd: 'trust_status' },
      { id: 15, cmd: 'diff' },
      { id: 16, cmd: 'sessions' },
      { id: 17, cmd: 'snapshot', action: 'size', arg: '' },
      { id: 18, cmd: 'handoff_list' },
      { id: 19, cmd: 'stop_task', task: 'no-such-task' }
    ];
    for (const c of immediate) s.send(c);
    // they answer in whatever order they finish: collect until every one has
    const got = new Map<number, any>();
    await s.until((f) => {
      if (f.type === 'result' && immediate.some((c) => c.id === f.id)) got.set(f.id, f);
      return got.size === immediate.length;
    }, 'every immediate result');
    for (const c of immediate) {
      const r = got.get(c.id);
      if (c.cmd !== 'stop_task') assert.equal(r.ok, true, `${c.cmd}: ${JSON.stringify(r)}`);
      else assert.equal(r.ok, false, 'the task id rides under "task"; the request id comes back');
    }
    // what touches the context waits for the turn: the dialog is still open, so nothing comes back
    for (const c of [
      { id: 20, cmd: 'compact' },
      { id: 21, cmd: 'btw', text: 'why?' },
      { id: 22, cmd: 'review' }
    ])
      s.send(c);
    assert.equal(await s.quiet(800), true, 'compact/btw/review must not run while the turn does');
    // the dialog is answered, the turn runs out — and only then do the three run, in order
    s.send({ cmd: 'permission', request: 1, allow: true });
    await s.until((f) => {
      if (f.type === 'permission_request') {
        s.send({ cmd: 'permission', request: f.request, allow: true });
        return false;
      }
      return f.type === 'result' && f.id === 1;
    }, 'prompt result');
    const order: number[] = [];
    for (const id of [20, 21, 22]) {
      const r = await s.until((f) => {
        if (f.type === 'result' && [20, 21, 22].includes(f.id)) order.push(f.id);
        return f.type === 'result' && f.id === id;
      }, `result ${id} after the turn`);
      assert.equal(r.ok, true, `${r.id}: ${JSON.stringify(r)}`);
    }
    assert.deepEqual(order, [20, 21, 22], 'the order they were sent');
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: theme and mouse settings persist without dropping other config', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  await writeFile(join(home, 'config.json'), JSON.stringify({ theme: 'dark', editor: 'vim', nvimViewer: 'readonly' }));
  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.mouse, true);
    s.send({ id: 1, cmd: 'set_theme', theme: 'light' });
    const theme = await s.until((f) => f.type === 'result' && f.id === 1, 'set_theme result');
    assert.equal(theme.data.theme, 'light');
    s.send({ id: 2, cmd: 'set_mouse', mouse: false });
    const mouse = await s.until((f) => f.type === 'result' && f.id === 2, 'set_mouse result');
    assert.equal(mouse.data.mouse, false);
    const config = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.deepEqual(config, { theme: 'light', mouse: false, editor: 'vim', nvimViewer: 'readonly' });
    s.send({ id: 3, cmd: 'set_theme', theme: 'blue' });
    const badTheme = await s.until((f) => f.type === 'result' && f.id === 3, 'bad theme result');
    assert.equal(badTheme.ok, false);
    s.send({ id: 4, cmd: 'set_mouse', mouse: 'no' });
    const badMouse = await s.until((f) => f.type === 'result' && f.id === 4, 'bad mouse result');
    assert.equal(badMouse.ok, false);
    // the interface language: the setting rides with hello, /language stores it as auto / zh / en
    assert.equal(hello.language, 'auto', 'nothing set: auto');
    assert.deepEqual(
      ['auto', 'zh', ' ZH_cn.UTF-8 ', 'en-US', 'en', 'fr', '', 'chinese'].map(parseLanguage),
      ['auto', 'zh', 'zh', 'en', 'en', null, null, null]
    );
    s.send({ id: 41, cmd: 'set_language', language: 'zh-CN' });
    const zh = await s.until((f) => f.type === 'result' && f.id === 41, 'set_language result');
    assert.deepEqual([zh.ok, zh.data.language], [true, 'zh']);
    s.send({ id: 42, cmd: 'set_language', language: 'french' });
    const badLanguage = await s.until((f) => f.type === 'result' && f.id === 42, 'bad language result');
    assert.equal(badLanguage.ok, false);
    assert.match(String(badLanguage.error), /bad language "french" \(zh\|en\|auto\)/);
    const languageSaved = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(languageSaved.language, 'zh');
    assert.equal(hello.animations, true);
    s.send({ id: 5, cmd: 'set_animations', animations: false });
    const anim = await s.until((f) => f.type === 'result' && f.id === 5, 'set_animations result');
    assert.equal(anim.data.animations, false);
    const saved = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(saved.animations, false);
    s.send({ id: 6, cmd: 'set_animations', animations: 'no' });
    const badAnim = await s.until((f) => f.type === 'result' && f.id === 6, 'bad animations result');
    assert.equal(badAnim.ok, false);
    assert.equal(hello.ascii, false);
    s.send({ id: 7, cmd: 'set_ascii', ascii: true });
    const asc = await s.until((f) => f.type === 'result' && f.id === 7, 'set_ascii result');
    assert.equal(asc.data.ascii, true);
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).ascii, true);
    s.send({ id: 8, cmd: 'set_ascii', ascii: 1 });
    const badAsc = await s.until((f) => f.type === 'result' && f.id === 8, 'bad ascii result');
    assert.equal(badAsc.ok, false);
    assert.equal(hello.clipboard, 'auto');
    s.send({ id: 9, cmd: 'set_clipboard', clipboard: 'osc52' });
    const clip = await s.until((f) => f.type === 'result' && f.id === 9, 'set_clipboard result');
    assert.equal(clip.data.clipboard, 'osc52');
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).clipboard, 'osc52');
    s.send({ id: 10, cmd: 'set_clipboard', clipboard: 'x11' });
    const badClip = await s.until((f) => f.type === 'result' && f.id === 10, 'bad clipboard result');
    assert.equal(badClip.ok, false);
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: diff returns working-tree and staged patches without mutations', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  const git = (args: string[], cwd = work) => {
    const result = spawnSync('git', args, { cwd, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
  };
  git(['init']);
  git(['config', 'user.email', 'tango@example.test']);
  git(['config', 'user.name', 'Tango Test']);
  await writeFile(join(work, 'file.txt'), 'old\n');
  git(['add', 'file.txt']);
  git(['commit', '-m', 'initial']);
  await writeFile(join(work, 'file.txt'), 'old\nnew\n');

  const s = await startServe(home, work, 0);
  let other: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    await s.next();
    s.send({ id: 1, cmd: 'diff' });
    const working = await s.until((f) => f.type === 'result' && f.id === 1, 'working diff');
    assert.match(working.data.diff, /\+new/);
    git(['add', 'file.txt']);
    s.send({ id: 2, cmd: 'diff', staged: true });
    const staged = await s.until((f) => f.type === 'result' && f.id === 2, 'staged diff');
    assert.match(staged.data.diff, /\+new/);
    git(['reset', '--hard', 'HEAD']);
    s.send({ id: 3, cmd: 'diff' });
    const clean = await s.until((f) => f.type === 'result' && f.id === 3, 'clean diff');
    assert.equal(clean.data.diff, 'clean — nothing changed');

    const plain = await mkdtemp(join(tmpdir(), 'tango-serve-plain-'));
    other = await startServe(home, plain, 0);
    await other.next();
    other.send({ id: 1, cmd: 'diff' });
    const failure = await other.until((f) => f.type === 'result' && f.id === 1, 'non-repo diff');
    assert.equal(failure.data.isError, true);
    assert.match(failure.data.diff, /not a git repository/);
  } finally {
    // single finally: the mock server must close on EVERY failure path,
    // otherwise its listening handle keeps the test runner alive forever
    s.child.kill();
    other?.child.kill();
    mock.server.close();
  }
});

test('serve: btw streams an ephemeral answer outside session history', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  let call = 0;
  mock.setScript(() => {
    const content = ['formal answer', 'side answer', 'final answer'][call++] ?? 'done';
    return SSE({ choices: [{ delta: { content }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 1, cmd: 'prompt', text: 'formal question' });
    await s.until((f) => f.type === 'result' && f.id === 1, 'formal result');
    s.send({ id: 2, cmd: 'btw', text: 'side question' });
    const stream = await s.until((f) => f.type === 'btw_stream', 'btw stream');
    assert.equal(stream.id, 2);
    const side = await s.until((f) => f.type === 'result' && f.id === 2, 'btw result');
    assert.equal(side.data.text, 'side answer');
    s.send({ id: 3, cmd: 'history' });
    const history = await s.until((f) => f.type === 'result' && f.id === 3, 'history after btw');
    assert.equal(JSON.stringify(history.data.items).includes('side question'), false);
    assert.equal(JSON.stringify(history.data.items).includes('side answer'), false);
    s.send({ id: 4, cmd: 'prompt', text: 'final question' });
    await s.until((f) => f.type === 'result' && f.id === 4, 'final result');
    assert.equal(JSON.stringify(mock.requests[2].messages).includes('side question'), false);
    assert.equal(JSON.stringify(mock.requests[2].messages).includes('side answer'), false);
    assert.equal(mock.requests[1].tools, undefined);
  } finally {
    s.child.kill();
    mock.server.close();
  }
});

test('serve: timeline/rewind/undo/redo with real git restore', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // a real git repo so checkpoints produce real snapshots
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'init']);

  // turns: 1 write (v1), 2 write (v2 + leftover), 3 plain (no tools)
  // each write turn = two requests (tool call, then the finisher); plain turns = one
  let turnNo = 0;
  let pendingTool = false;
  mock.setScript(() => {
    if (!pendingTool) turnNo++;
    if (!pendingTool && turnNo <= 2) {
      pendingTool = true;
      const cmd = turnNo === 1 ? 'echo v1 > work.txt' : 'echo v2 > work.txt && echo junk > leftover.txt';
      return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w' + turnNo, function: { name: 'bash', arguments: JSON.stringify({ command: cmd }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    }
    pendingTool = false;
    return SSE({ choices: [{ delta: { content: '纯文本回复' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 5 } }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    for (let i = 0; i < 3; i++) {
      s.send({ id: 100 + i, cmd: 'prompt', text: `turn ${i + 1}` });
      await s.until((f: any) => f.type === 'result' && f.ok, 'turn result');
    }
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v2');
    assert.ok(existsSync(join(work, 'leftover.txt')));

    // timeline: three turns, first two with snapshots
    s.send({ id: 200, cmd: 'timeline' });
    const tl = await s.until((f: any) => f.type === 'result' && f.data?.nodes, 'timeline');
    const nodes = tl.data.nodes;
    assert.equal(nodes.length, 3);
    assert.equal(nodes[0].hasSnapshot, true);
    assert.equal(nodes[1].hasSnapshot, true);
    assert.equal(nodes[2].hasSnapshot, false, 'plain turn has no code snapshot');
    assert.ok(nodes[0].firstLine.includes('turn 1'));

    // rewind to before turn 2: work.txt back to v1, leftover gone, history truncated
    s.send({ id: 201, cmd: 'rewind', entryIndex: nodes[1].entryIndex });
    const rw = await s.until((f: any) => f.type === 'result' && f.id === 201, 'rewind');
    assert.ok(rw.ok, JSON.stringify(rw));
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v1');
    assert.ok(!existsSync(join(work, 'leftover.txt')), 'agent leftover smart-deleted');
    assert.ok(rw.data.deleted.includes('leftover.txt'));

    s.send({ id: 202, cmd: 'history' });
    const h1 = await s.until((f: any) => f.type === 'result' && f.data?.items, 'history');
    const texts = JSON.stringify(h1.data.items);
    assert.ok(texts.includes('turn 1'));
    assert.ok(!texts.includes('turn 2'));
    assert.ok(!texts.includes('turn 3'));

    // redo: turn 2+3 come back (work.txt v2 again, leftover back)
    s.send({ id: 203, cmd: 'redo' });
    await s.until((f: any) => f.type === 'result' && f.id === 203, 'redo');
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v2');
    assert.ok(existsSync(join(work, 'leftover.txt')));

    // undo: drop the last visible turn (turn 2 — redo had re-included only it);
    // code follows back to the end of turn 1
    s.send({ id: 204, cmd: 'undo' });
    await s.until((f: any) => f.type === 'result' && f.id === 204, 'undo');
    s.send({ id: 205, cmd: 'history' });
    const h2 = await s.until((f: any) => f.type === 'result' && f.data?.items, 'history after undo');
    assert.ok(!JSON.stringify(h2.data.items).includes('turn 3'));
    assert.ok(!JSON.stringify(h2.data.items).includes('turn 2'));
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v1');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: fork/branch/tree — independent timelines sharing snapshot objects', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'init']);

  let turnNo = 0;
  let pendingTool = false;
  mock.setScript(() => {
    if (!pendingTool) turnNo++;
    if (!pendingTool && turnNo <= 2) {
      pendingTool = true;
      const cmd = turnNo === 1 ? 'echo v1 > work.txt' : 'echo v2 > work.txt';
      return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w' + turnNo, function: { name: 'bash', arguments: JSON.stringify({ command: cmd }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    }
    pendingTool = false;
    return SSE({ choices: [{ delta: { content: '回复' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 5 } }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    for (let i = 0; i < 2; i++) {
      s.send({ id: 100 + i, cmd: 'prompt', text: `turn ${i + 1}` });
      await s.until((f: any) => f.type === 'result' && f.ok, 'turn result');
    }
    s.send({ id: 200, cmd: 'timeline' });
    const tl = await s.until((f: any) => f.type === 'result' && f.data?.nodes, 'timeline');
    const node1 = tl.data.nodes[0];

    // fork from before turn 2, named
    s.send({ id: 201, cmd: 'fork', name: 'alt-path', entryIndex: node1.entryIndex });
    const fk = await s.until((f: any) => f.type === 'result' && f.id === 201, 'fork');
    assert.ok(fk.ok, JSON.stringify(fk));
    const forkId: string = fk.data.sessionId;
    assert.notEqual(forkId, undefined);
    // the fork file exists with the prefix projection
    assert.ok(existsSync(join(home, 'sessions', `${forkId}.jsonl`)));

    // tree shows both sessions with lineage
    s.send({ id: 202, cmd: 'tree' });
    const tree = await s.until((f: any) => f.type === 'result' && f.data?.nodes, 'tree');
    const byId = Object.fromEntries(tree.data.nodes.map((n: any) => [n.sessionId, n]));
    assert.ok(byId[forkId]);
    assert.equal(byId[forkId].forkOf.sessionId, byId[Object.keys(byId).find((k) => !byId[k].forkOf) as string].sessionId);
    assert.equal(byId[forkId].name, 'alt-path');

    // original session keeps working; its projection is unaffected by the fork
    s.send({ id: 203, cmd: 'prompt', text: 'turn 3 on original' });
    await s.until((f: any) => f.type === 'result' && f.id === 203 && f.ok, 'turn 3');
    s.send({ id: 204, cmd: 'history' });
    const h = await s.until((f: any) => f.type === 'result' && f.data?.items, 'history');
    assert.ok(JSON.stringify(h.data.items).includes('turn 3 on original'));

    // branch: in-place conversation fork — no new session file, projection rewinds
    const before = readdirSync(join(home, 'sessions')).length;
    s.send({ id: 205, cmd: 'branch', entryIndex: node1.entryIndex });
    const br = await s.until((f: any) => f.type === 'result' && f.id === 205, 'branch');
    assert.ok(br.ok);
    assert.equal(br.data.branch, true);
    assert.equal(readdirSync(join(home, 'sessions')).length, before, 'branch creates no session file');
    s.send({ id: 206, cmd: 'history' });
    const hb = await s.until((f: any) => f.type === 'result' && f.data?.items, 'history after branch');
    assert.ok(!JSON.stringify(hb.data.items).includes('turn 3 on original'));
    assert.ok(!JSON.stringify(hb.data.items).includes('turn 2'));
    // code restored to end of turn 1
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v1');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: find orphaned futures, export, transcript, rename, recap', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() =>
    SSE({ choices: [{ delta: { content: 'MAGICWORD-PLAIN-ANSWER' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 3 } }) + 'data: [DONE]\n\n'
  );

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    s.send({ id: 300, cmd: 'prompt', text: 'please say MAGICWORD-USER-PROMPT' });
    await s.until((f: any) => f.type === 'result' && f.id === 300 && f.ok, 'turn');

    // rewind it away, then find must still locate it as orphaned
    s.send({ id: 301, cmd: 'timeline' });
    const tl = await s.until((f: any) => f.type === 'result' && f.data?.nodes, 'timeline');
    s.send({ id: 302, cmd: 'rewind', entryIndex: tl.data.nodes[0].entryIndex });
    await s.until((f: any) => f.type === 'result' && f.id === 302 && f.ok, 'rewind');

    s.send({ id: 303, cmd: 'find', text: 'MAGICWORD' });
    const fd = await s.until((f: any) => f.type === 'result' && f.id === 303, 'find');
    assert.ok(fd.ok, JSON.stringify(fd));
    assert.ok(fd.data.hits.length >= 2, 'user prompt and plain answer both hit');
    assert.ok(fd.data.hits.every((h: any) => h.orphaned === true), 'rewound entries are marked orphaned');
    assert.ok(fd.data.hits[0].snippet.length > 0);

    // export md: real file with both visible and abandoned content
    s.send({ id: 304, cmd: 'export', format: 'md' });
    const ex = await s.until((f: any) => f.type === 'result' && f.id === 304, 'export');
    assert.ok(ex.ok);
    assert.ok(existsSync(ex.data.path));
    const md = await readFile(ex.data.path, 'utf8');
    assert.ok(md.includes('MAGICWORD-USER-PROMPT'), 'abandoned future is in the export');
    assert.ok(md.includes('已回滚') || md.toLowerCase().includes('rewind'), 'rewind boundary marked');

    // transcript: raw text including orphans
    s.send({ id: 305, cmd: 'transcript' });
    const tr = await s.until((f: any) => f.type === 'result' && f.id === 305, 'transcript');
    assert.ok(tr.ok);
    assert.ok(tr.data.text.includes('MAGICWORD-USER-PROMPT'));

    // rename shows up in sessions
    s.send({ id: 306, cmd: 'rename', name: 'my-named-session' });
    const rn = await s.until((f: any) => f.type === 'result' && f.id === 306, 'rename');
    assert.ok(rn.ok);
    s.send({ id: 307, cmd: 'sessions' });
    const ss = await s.until((f: any) => f.type === 'result' && f.id === 307, 'sessions');
    assert.ok(ss.data.sessions.some((x: any) => x.name === 'my-named-session' && x.current === true));

    // session_resolve: a unique prefix → the full id; a miss → ok:false with the reason
    const cur = ss.data.sessions.find((x: any) => x.current).id;
    s.send({ id: 3071, cmd: 'session_resolve', session: cur.slice(0, 8) });
    const rs = await s.until((f: any) => f.type === 'result' && f.id === 3071, 'resolve hit');
    assert.ok(rs.ok);
    assert.equal(rs.data.id, cur);
    // …or by the uuid's last '-' part
    s.send({ id: 3073, cmd: 'session_resolve', session: cur.split('-').at(-1) });
    const tail = await s.until((f: any) => f.type === 'result' && f.id === 3073, 'resolve tail');
    assert.ok(tail.ok);
    assert.equal(tail.data.id, cur);
    s.send({ id: 3072, cmd: 'session_resolve', session: '/resume nope' });
    const miss = await s.until((f: any) => f.type === 'result' && f.id === 3072, 'resolve miss');
    assert.equal(miss.ok, false);
    assert.match(miss.error, /no session matches/);

    // recap: text answer, no session writes
    s.send({ id: 308, cmd: 'prompt', text: 'another turn' });
    await s.until((f: any) => f.type === 'result' && f.id === 308 && f.ok, 'turn2');
    s.send({ id: 309, cmd: 'sessions' });
    const before = await s.until((f: any) => f.type === 'result' && f.id === 309, 'count before');
    const countBefore = before.data.sessions.find((x: any) => x.current).messages;
    s.send({ id: 310, cmd: 'recap' });
    const rc = await s.until((f: any) => f.type === 'result' && f.id === 310, 'recap');
    assert.ok(rc.ok);
    assert.ok(String(rc.data.text).length > 0);
    s.send({ id: 311, cmd: 'sessions' });
    const after = await s.until((f: any) => f.type === 'result' && f.id === 311, 'count after');
    assert.equal(after.data.sessions.find((x: any) => x.current).messages, countBefore, 'recap itself adds nothing');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('time-travel fixes: user files between turns survive undo; undo/fork see the visible timeline', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'init']);

  // request-indexed script: 1 write v1, 2 plain, 3 write v2+junk, 4 plain, 5+ plain
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w1', function: { name: 'bash', arguments: JSON.stringify({ command: 'echo v1 > work.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    if (n === 3) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w2', function: { name: 'bash', arguments: JSON.stringify({ command: 'echo v2 > work.txt && echo junk > junk.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next(); // hello
    s.send({ id: 100, cmd: 'prompt', text: 'turn-one' });
    await s.until((f: any) => f.type === 'result' && f.ok, 't1');

    // the user works BETWEEN turns: a brand-new file (never snapshotted)
    await writeFile(join(work, 'handmade.txt'), 'user data\n');

    s.send({ id: 101, cmd: 'prompt', text: 'turn-two' });
    await s.until((f: any) => f.type === 'result' && f.ok, 't2');

    // after turn 2, the user edits a TRACKED file — a rewind to before turn 2 must
    // report this clobbered edit (I3)
    await writeFile(join(work, 'seed.txt'), 'seed\nuser edited\n');

    // C1: undo must keep the user's between-turn file
    s.send({ id: 200, cmd: 'undo' });
    const undo = await s.until((f: any) => f.type === 'result' && f.id === 200, 'undo');
    assert.ok(undo.ok, JSON.stringify(undo));
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v1');
    assert.ok(!existsSync(join(work, 'junk.txt')));
    assert.ok(existsSync(join(work, 'handmade.txt')), 'C1: user between-turn file survives undo');
    assert.equal(await readFile(join(work, 'handmade.txt'), 'utf8'), 'user data\n');
    // I3: the clobbered tracked-file edit is at least reported
    assert.ok((undo.data.overwritten ?? []).includes('seed.txt'), 'I3: overwritten files reported');
    assert.equal(await readFile(join(work, 'seed.txt'), 'utf8'), 'seed\n', 'tracked file restored to snapshot content');

    // redo: turn 2 back
    s.send({ id: 201, cmd: 'redo' });
    await s.until((f: any) => f.type === 'result' && f.id === 201 && f.ok, 'redo');
    assert.equal((await readFile(join(work, 'work.txt'), 'utf8')).trim(), 'v2');
    assert.ok(existsSync(join(work, 'junk.txt')));

    // new work after a rewind exists in the log; C3: undo must drop ONLY the new turn
    s.send({ id: 102, cmd: 'prompt', text: 'turn-three' });
    await s.until((f: any) => f.type === 'result' && f.ok, 't3');
    s.send({ id: 202, cmd: 'undo' });
    const undo2 = await s.until((f: any) => f.type === 'result' && f.id === 202, 'undo2');
    assert.ok(undo2.ok, JSON.stringify(undo2));
    s.send({ id: 203, cmd: 'history' });
    const h = await s.until((f: any) => f.type === 'result' && f.id === 203, 'history');
    const txt = JSON.stringify(h.data.items);
    assert.ok(txt.includes('turn-one'), 'turn 1 stays visible');
    assert.ok(txt.includes('turn-two'), 'C3: turn 2 (redo-kept) stays visible');
    assert.ok(!txt.includes('turn-three'), 'only the new turn was dropped');

    // I1+I2: bare /fork lands at the CURRENT position: t1+t2, not the abandoned branch
    s.send({ id: 204, cmd: 'fork', name: 'after-rewind' });
    const fk = await s.until((f: any) => f.type === 'result' && f.id === 204, 'fork');
    assert.ok(fk.ok);
    const forkStore = await SessionStore.open(join(home, 'sessions'), fk.data.sessionId);
    const forkTexts = JSON.stringify(forkStore.messages());
    assert.ok(forkTexts.includes('turn-one') && forkTexts.includes('turn-two'), 'I1: fork copies the visible timeline');
    assert.ok(!forkTexts.includes('turn-three'), 'I2: fork does not resurrect the abandoned turn');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('M2+M3: timeline hasSnapshot is per-turn and abandoned turns are marked', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'init']);

  // request-indexed: 1 write, 2 plain, 3 plain (turn2 writes, turn3 plain)
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w1', function: { name: 'bash', arguments: JSON.stringify({ command: 'echo a > a.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    for (const [i, t] of ['t-one', 't-two', 't-three'].entries()) {
      s.send({ id: 100 + i, cmd: 'prompt', text: t });
      await s.until((f: any) => f.type === 'result' && f.ok, t);
    }
    // drop the last turn; the timeline must show it as orphaned
    s.send({ id: 200, cmd: 'undo' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'undo');
    s.send({ id: 201, cmd: 'timeline' });
    const tl = await s.until((f: any) => f.type === 'result' && f.id === 201, 'timeline');
    const nodes = tl.data.nodes;
    assert.equal(nodes.length, 3);
    assert.equal(nodes[0].hasSnapshot, true, 'M2: writing turn flagged');
    assert.equal(nodes[1].hasSnapshot, false, 'M2: plain turn NOT flagged');
    assert.equal(nodes[2].hasSnapshot, false);
    assert.equal(nodes[2].orphaned, true, 'M3: abandoned turn marked');
    assert.equal(nodes[0].orphaned, false);

    // M1: rename shows in tree
    s.send({ id: 202, cmd: 'rename', name: 'renamed-1' });
    await s.until((f: any) => f.type === 'result' && f.id === 202 && f.ok, 'rename');
    s.send({ id: 203, cmd: 'tree' });
    const tree = await s.until((f: any) => f.type === 'result' && f.id === 203, 'tree');
    assert.ok(tree.data.nodes.some((x: any) => x.name === 'renamed-1'), 'M1: tree shows the new name');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('context command reports a token breakdown of the prompt assembly', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'hello context' });
    await s.until((f: any) => f.type === 'result' && f.ok, 'turn');
    s.send({ id: 101, cmd: 'context' });
    const c = await s.until((f: any) => f.type === 'result' && f.id === 101, 'context');
    assert.ok(c.ok);
    for (const k of ['system', 'tools', 'history', 'total', 'window', 'pct']) assert.ok(typeof c.data[k] === 'number' && c.data[k] >= 0, k);
    assert.ok(c.data.system > 0, 'system prompt is non-trivial');
    assert.ok(c.data.tools > 0, 'tool schemas take space');
    assert.ok(c.data.history > 0, 'history after one turn');
    assert.ok(c.data.total >= c.data.system + c.data.tools + c.data.history - 2, 'total sums the parts');
    assert.ok(c.data.pct >= 0 && c.data.pct < 100_000);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('queue command shows the running prompt and the queued ones; interrupt clears', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // request 1 is slow (delayed response end); the rest are instant
  let n = 0;
  mock.setScript(() => {
    n++;
    const body = SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
    return n === 1 ? `DELAY:2000:${body}` : body;
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'slow-prompt-AAAA' });
    await sleep(150);
    s.send({ id: 101, cmd: 'prompt', text: 'queued-prompt-BBBB' });
    await sleep(150);
    s.send({ id: 200, cmd: 'queue' });
    const q = await s.until((f: any) => f.type === 'result' && f.id === 200, 'queue');
    assert.ok(q.ok);
    assert.ok(String(q.data.running ?? '').includes('slow-prompt'), 'running shown');
    assert.equal(q.data.queued.length, 1, 'one queued');
    assert.ok(String(q.data.queued[0].text).includes('queued-prompt'));
    // interrupt clears the running turn
    s.send({ cmd: 'interrupt' });
    await s.until((f: any) => f.type === 'result' && (f.id === 100 || f.id === 101), 'after interrupt');
    s.send({ id: 201, cmd: 'queue' });
    const q2 = await s.until((f: any) => f.type === 'result' && f.id === 201, 'queue2');
    assert.equal(q2.data.running, null);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

function sleep(ms: number) { return new Promise((r) => setTimeout(r, ms)); }

test('usage/stats aggregate across sessions; insights writes an offline HTML report', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200, cost: { input: 1, output: 2 } }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'answer' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 100, completion_tokens: 50 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    for (let i = 0; i < 2; i++) {
      s.send({ id: 100 + i, cmd: 'prompt', text: `q ${i}` });
      await s.until((f: any) => f.type === 'result' && f.ok, 'turn');
    }
    s.send({ id: 200, cmd: 'usage' });
    const u = await s.until((f: any) => f.type === 'result' && f.id === 200, 'usage');
    assert.ok(u.ok);
    assert.ok(u.data.totalCostUsd > 0, 'cost computed from priced usage');
    assert.equal(u.data.byModel.length, 1);
    assert.equal(u.data.byModel[0].model, 'mock/mock');
    assert.equal(u.data.byModel[0].requests, 2, 'both requests counted');
    assert.ok(u.data.bySession.length >= 1);
    assert.ok(u.data.bySession.some((x: any) => x.costUsd > 0));

    // stats is the same data
    s.send({ id: 201, cmd: 'stats' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 201, 'stats');
    assert.ok(st.ok && st.data.byModel);

    s.send({ id: 202, cmd: 'insights' });
    const ins = await s.until((f: any) => f.type === 'result' && f.id === 202, 'insights');
    assert.ok(ins.ok);
    assert.ok(existsSync(ins.data.path));
    const html = await readFile(ins.data.path, 'utf8');
    assert.ok(html.includes('mock/mock'));
    assert.ok(!/src=["']https?:|href=["']https?:/.test(html), 'offline readable');
    assert.ok(html.includes('$'), 'costs shown');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('autocompact: set/persist/off and threshold actually compacts', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'somewhat long answer to accumulate tokens for the estimator quickly' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    // invalid rejected
    s.send({ id: 200, cmd: 'set_autocompact', value: 'bogus' });
    const bad = await s.until((f: any) => f.type === 'result' && f.id === 200, 'invalid');
    assert.ok(!bad.ok);
    // set a tiny threshold so the next prompt must trigger compaction
    s.send({ id: 201, cmd: 'set_autocompact', value: 0.01 });
    const ok = await s.until((f: any) => f.type === 'result' && f.id === 201, 'set');
    assert.ok(ok.ok && ok.data.autocompact === 0.01);
    const cfg = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(cfg.autocompact, 0.01);

    s.send({ id: 100, cmd: 'prompt', text: 'hello one' });
    await s.until((f: any) => f.type === 'result' && f.ok, 'turn1');
    s.send({ id: 101, cmd: 'prompt', text: 'hello two' });
    await s.until((f: any) => f.type === 'result' && f.ok, 'turn2');
    // compact() needs >= 4 visible messages; the third prompt starts with 4 on context
    s.send({ id: 102, cmd: 'prompt', text: 'hello three' });
    await s.until((f: any) => f.type === 'result' && f.ok, 'turn3');
    const store = await SessionStore.open(join(home, 'sessions'), (await SessionStore.list(join(home, 'sessions')))[0].id);
    assert.ok(store.entriesOf('compaction').length >= 1, 'low threshold triggered a compaction');

    // off disables
    s.send({ id: 202, cmd: 'set_autocompact', value: 'off' });
    const off = await s.until((f: any) => f.type === 'result' && f.id === 202, 'off');
    assert.ok(off.ok && off.data.autocompact === 0);
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).autocompact, 'off');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('presets: save/list/get round-trip in TANGO_HOME', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'preset_save', name: 'review', text: 'review this PR carefully' });
    const sv = await s.until((f: any) => f.type === 'result' && f.id === 200, 'save');
    assert.ok(sv.ok);
    // overwrite same name
    s.send({ id: 201, cmd: 'preset_save', name: 'review', text: 'review v2' });
    await s.until((f: any) => f.type === 'result' && f.id === 201, 'save2');
    s.send({ id: 202, cmd: 'preset_save', name: 'daily', text: 'standup notes' });
    await s.until((f: any) => f.type === 'result' && f.id === 202, 'save3');
    assert.ok(existsSync(join(home, 'templates.json')));

    s.send({ id: 203, cmd: 'preset_list' });
    const list = await s.until((f: any) => f.type === 'result' && f.id === 203, 'list');
    assert.equal(list.data.presets.length, 2);
    assert.ok(list.data.presets.some((p: any) => p.name === 'review' && p.preview.includes('v2')));

    s.send({ id: 204, cmd: 'preset_get', name: 'review' });
    const got = await s.until((f: any) => f.type === 'result' && f.id === 204, 'get');
    assert.equal(got.data.text, 'review v2');

    s.send({ id: 205, cmd: 'preset_get', name: 'nope' });
    const miss = await s.until((f: any) => f.type === 'result' && f.id === 205, 'miss');
    assert.ok(!miss.ok);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('C1+I5: interrupt drops queued prompts (they never reach the model) and rewind stays guarded', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  let n = 0;
  mock.setScript(() => {
    n++;
    const body = SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
    return n === 1 ? `DELAY:2000:${body}` : body;
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'slow-A' });
    // the count is taken once A's request is in: on a slow start (Windows) it may still be on its way
    for (let i = 0; i < 100 && mock.requests.length < 1; i++) await sleep(50);
    const requestsBefore = mock.requests.length;
    s.send({ id: 101, cmd: 'prompt', text: 'queued-B' });
    await sleep(150);
    s.send({ cmd: 'interrupt' });
    const r100 = await s.until((f: any) => f.type === 'result' && f.id === 100, 'A result');
    const r101 = await s.until((f: any) => f.type === 'result' && f.id === 101, 'B result');
    assert.ok(r100.ok === true || r100.ok === false); // aborted turn settles
    assert.equal(r101.ok, false, 'queued prompt is dropped, not run');
    assert.match(String(r101.error), /dropped|interrupt/i);
    await sleep(300);
    assert.equal(mock.requests.length, requestsBefore, 'B never reached the model');

    // after the abort settles, queue is empty and time travel works
    s.send({ id: 200, cmd: 'queue' });
    const q = await s.until((f: any) => f.type === 'result' && f.id === 200, 'queue');
    assert.equal(q.data.running, null);
    assert.equal(q.data.queued.length, 0);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('I2: persisted autocompact is restored at startup', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ autocompact: 'off' }));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.autocompact, 0, 'off restores as 0, not the 0.75 default');
    s.send({ id: 1, cmd: 'status' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 1, 'status');
    assert.equal(st.data.autocompact, 0);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('I4: context breakdown rows sum to the total (skills not double-counted)', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 1, cmd: 'context' });
    const c = await s.until((f: any) => f.type === 'result' && f.id === 1, 'context');
    const rows = c.data.system + c.data.skills + c.data.tools + c.data.history;
    assert.ok(Math.abs(rows - c.data.total) <= 2, `rows (${rows}) must sum to total (${c.data.total})`);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('permissions: add/list/remove rules take effect live', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // rm is risky: with the mock asking for it, an unanswered permission means denial
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'r1', function: { name: 'bash', arguments: JSON.stringify({ command: 'rm -rf build/' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    // 1) without a rule the risky call is blocked (permission unanswered → denied)
    s.send({ id: 100, cmd: 'prompt', text: 'clean build' });
    const perm1 = await s.until((f: any) => f.type === 'permission_request', 'permission ask');
    s.send({ cmd: 'permission', request: perm1.request, allow: false });
    await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn1');

    // 2) add the rule; invalid rules are refused
    s.send({ id: 200, cmd: 'permissions_add', rule: 'garbage' });
    const bad = await s.until((f: any) => f.type === 'result' && f.id === 200, 'bad add');
    assert.ok(!bad.ok);
    s.send({ id: 201, cmd: 'permissions_add', rule: 'bash:rm' });
    const add = await s.until((f: any) => f.type === 'result' && f.id === 201, 'add');
    assert.ok(add.ok);
    // a project session writes rules to the project's personal file, not the global one
    assert.ok(String(add.data.path).endsWith(join('.tango', 'config.local.json')), add.data.path);
    assert.deepEqual(JSON.parse(await readFile(join(work, '.tango', 'config.local.json'), 'utf8')).permissions.allow, ['bash:rm']);
    assert.ok(!existsSync(join(home, 'config.json')), 'global config untouched');

    s.send({ id: 202, cmd: 'permissions_list' });
    const list = await s.until((f: any) => f.type === 'result' && f.id === 202, 'list');
    assert.equal(list.data.allow.length, 1);
    assert.equal(list.data.allow[0].rule, 'bash:rm');

    // 3) same risky call now runs without asking
    n = 0;
    s.send({ id: 101, cmd: 'prompt', text: 'clean build again' });
    const done = await s.until((f: any) => f.type === 'result' && f.id === 101 && f.ok, 'turn2');
    assert.ok(done.ok);

    // 4) remove the rule — asks again
    s.send({ id: 203, cmd: 'permissions_remove', rule: 'bash:rm' });
    await s.until((f: any) => f.type === 'result' && f.id === 203 && f.ok, 'remove');
    n = 0;
    s.send({ id: 102, cmd: 'prompt', text: 'clean build third' });
    await s.until((f: any) => f.type === 'permission_request', 'asks again');
    s.child.kill();
  } finally {
    if (!s.child.killed) s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('import: maps Claude Code allowed-tools into rules, skips unmappable entries', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  await writeFile(join(work, '.claude', 'settings.json'), JSON.stringify({
    permissions: { allow: ['Bash(git status:*)', 'Write(src/**)', 'WebFetch', 'Dangerous(*)'] }
  }), { flag: 'wx' }).catch(() => {});
  const { mkdir } = await import('node:fs/promises');
  await mkdir(join(work, '.claude'), { recursive: true });
  await writeFile(join(work, '.claude', 'settings.json'), JSON.stringify({
    permissions: { allow: ['Bash(git status:*)', 'Write(src/**)', 'WebFetch', 'Dangerous(*)'] }
  }));

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'import', source: 'claude-code' });
    const imp = await s.until((f: any) => f.type === 'result' && f.id === 200, 'import');
    assert.ok(imp.ok, JSON.stringify(imp));
    assert.ok(imp.data.imported.includes('bash:git status'), JSON.stringify(imp.data));
    assert.ok(imp.data.imported.includes('path:src'));
    assert.ok(imp.data.imported.includes('tool:web_fetch'));
    assert.ok(imp.data.skipped.some((x: any) => String(x.raw).startsWith('Dangerous')), 'unmappable reported, not silent');
    const cfg = JSON.parse(await readFile(join(work, '.tango', 'config.local.json'), 'utf8'));
    assert.deepEqual(cfg.permissions.allow, imp.data.imported);

    // missing source file → readable error
    s.send({ id: 201, cmd: 'import', source: 'grok' });
    const miss = await s.until((f: any) => f.type === 'result' && f.id === 201, 'grok miss');
    assert.ok(!miss.ok);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('cd/pwd/add_dir/config_show: cwd moves live and extra dirs allow writes', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const extra = await mkdtemp(join(tmpdir(), 'tango-serve-extra-'));
  const sub = join(work, 'sub');
  await mkdir(sub);
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // odd requests write (path relative to the CURRENT cwd), even requests finish
  let target = 'a.txt';
  let req = 0;
  mock.setScript(() => {
    req++;
    if (req % 2 === 1)
      return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w' + req, function: { name: 'write', arguments: JSON.stringify({ path: target, content: 'x' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    // pwd reflects the start dir
    s.send({ id: 200, cmd: 'pwd' });
    const pwd = await s.until((f: any) => f.type === 'result' && f.id === 200, 'pwd');
    assert.equal(pwd.data.cwd, work);

    // /version: the running core's version and where it is installed
    s.send({ id: 199, cmd: 'version' });
    const ver = await s.until((f: any) => f.type === 'result' && f.id === 199, 'version');
    assert.ok(ver.ok);
    assert.equal(ver.data.version, JSON.parse(readFileSync(join(process.cwd(), 'package.json'), 'utf8')).version);
    assert.equal(ver.data.platform, `${process.platform}-${process.arch}`);
    assert.equal(ver.data.node, process.version);

    // cd into sub: writes inside sub now pass without asking
    s.send({ id: 201, cmd: 'cd', dir: sub });
    const cd = await s.until((f: any) => f.type === 'result' && f.id === 201, 'cd');
    assert.ok(cd.ok);
    assert.equal(cd.data.cwd, sub);
    s.send({ id: 100, cmd: 'prompt', text: 'write in new cwd' });
    const r1 = await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn1');
    assert.ok(r1.ok, 'write inside new cwd needs no permission');
    assert.ok(existsSync(join(sub, 'a.txt')));

    // cd back; a write into the extra dir asks unless add_dir registered it
    s.send({ id: 202, cmd: 'cd', dir: work });
    await s.until((f: any) => f.type === 'result' && f.id === 202 && f.ok, 'cd back');
    s.send({ id: 203, cmd: 'add_dir', dir: extra });
    const ad = await s.until((f: any) => f.type === 'result' && f.id === 203, 'add_dir');
    assert.ok(ad.ok);
    assert.deepEqual(JSON.parse(await readFile(join(work, '.tango', 'config.local.json'), 'utf8')).extraDirs, [extra]);
    target = join(extra, 'b.txt');
    s.send({ id: 101, cmd: 'prompt', text: 'write into extra dir' });
    const r2 = await s.until((f: any) => f.type === 'result' && f.id === 101, 'turn2');
    assert.ok(r2.ok, 'extra dir write allowed');
    assert.ok(existsSync(join(extra, 'b.txt')));

    // config_show: sanitized view with the keys we manage
    s.send({ id: 204, cmd: 'config_show' });
    const cfg = await s.until((f: any) => f.type === 'result' && f.id === 204, 'config');
    assert.ok(cfg.ok);
    assert.ok(cfg.data.path.includes('config.json'));
    assert.ok(Array.isArray(cfg.data.config.extraDirs));
    assert.deepEqual(cfg.data.sources.map((x: any) => x.scope), ['global', 'project', 'local']);
    assert.match(cfg.data.line, /个人 ✓/);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
    await rm(extra, { recursive: true, force: true });
  }
});

test('init generates AGENTS.md once; doctor runs its checks', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  await writeFile(join(work, 'package.json'), JSON.stringify({ name: 'demo', scripts: { test: 'node --test' } }));
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'init' });
    const init = await s.until((f: any) => f.type === 'result' && f.id === 200, 'init');
    assert.ok(init.ok);
    const agents = await readFile(join(work, 'AGENTS.md'), 'utf8');
    assert.ok(agents.includes('demo'), 'project name detected');
    assert.ok(agents.includes('package.json') || agents.includes('node'), 'toolchain detected');
    // second init refuses to overwrite
    s.send({ id: 201, cmd: 'init' });
    const again = await s.until((f: any) => f.type === 'result' && f.id === 201, 'init2');
    assert.ok(!again.ok);

    s.send({ id: 202, cmd: 'doctor' });
    const doc = await s.until((f: any) => f.type === 'result' && f.id === 202, 'doctor');
    assert.ok(doc.ok);
    const names = doc.data.checks.map((c: any) => c.name);
    for (const want of ['git', 'TANGO_HOME writable', 'model key', 'sessions dir']) assert.ok(names.includes(want), want);
    // secret redaction in tool output: on, and how many values it watches (the values themselves never)
    const redaction = doc.data.checks.find((c: any) => c.name === 'secret redaction');
    assert.equal(redaction.ok, true);
    assert.match(redaction.detail, /^\d+ values? watched$/);
    for (const lang of ['typescript', 'python', 'rust', 'go', 'c']) assert.ok(names.includes(`lsp ${lang}`), lang);
    assert.ok(names.includes('proxy'), 'how http(s)_proxy is handled');
    assert.doesNotMatch(doc.data.checks.find((c: any) => c.name === 'proxy').detail, /secret|password/, 'no credentials in a proxy URL');
    // a missing server says how to get it
    for (const c of doc.data.checks.filter((c: any) => c.name.startsWith('lsp ') && !c.ok)) assert.match(c.detail, /^not installed · /);
    assert.ok(doc.data.checks.every((c: any) => typeof c.ok === 'boolean'));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('debug-zip packages diagnostics without secrets', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ feishuWebhook: 'https://open.feishu.cn/hook/SECRETWEBHOOK1234567890' }));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'SECRET-FREE' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'hi' });
    await s.until((f: any) => f.type === 'result' && f.ok, 'turn');
    s.send({ id: 200, cmd: 'debug_zip' });
    const dz = await s.until((f: any) => f.type === 'result' && f.id === 200, 'debug-zip');
    assert.ok(dz.ok, JSON.stringify(dz));
    const path = dz.data.path as string;
    assert.ok(existsSync(path));
    if (path.endsWith('.zip')) {
      const list = spawnSync('unzip', ['-l', path], { encoding: 'utf8' }).stdout;
      assert.ok(list.includes('doctor'), 'doctor report inside');
      // extract and scan for API-key-shaped secrets
      const out = spawnSync('bash', ['-c', `tmp=$(mktemp -d) && unzip -q '${path}' -d "$tmp" && cat "$tmp"/* 2>/dev/null; rm -rf "$tmp"`], { encoding: 'utf8' }).stdout;
      assert.ok(!/sk-[A-Za-z0-9]{16,}/.test(out), 'no api-key-shaped secrets');
      assert.ok(!out.includes('SECRETWEBHOOK'), 'I3: feishu webhook redacted');
    }
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('roles.plan: plan mode switches to its model and back; a manual switch in between wins', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const spec = (id: string, ctx: number) => ({ id, provider: 'mock', model: id, api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: ctx });
  await writeFile(join(home, 'models.json'), JSON.stringify([spec('mock/mock', 200), spec('mock/thinker', 900), spec('mock/other', 300)]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ roles: { plan: 'mock/thinker' } }));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  let id = 300;
  const call = async (cmd: object) => {
    const n = id++;
    s.send({ id: n, ...cmd });
    return (await s.until((f: any) => f.type === 'result' && f.id === n, JSON.stringify(cmd))).data;
  };
  try {
    await s.next();
    assert.deepEqual(await call({ cmd: 'set_plan', on: true }), { plan: true, model: 'mock/thinker', contextWindow: 900 });
    await call({ cmd: 'prompt', text: 'plan it' });
    assert.equal(mock.requests.at(-1).model, 'mock/thinker', 'the plan turn uses roles.plan');
    assert.equal((await call({ cmd: 'set_plan', on: false })).model, 'mock/mock', 'off restores');
    // switching models while planning: leaving plan keeps the user's pick
    await call({ cmd: 'set_plan', on: true });
    await call({ cmd: 'set_model', modelId: 'mock/other' });
    assert.equal((await call({ cmd: 'set_plan', on: false })).model, 'mock/other');
    // an unknown plan model warns and stays
    await writeFile(join(home, 'config.json'), JSON.stringify({ roles: { plan: 'mock/missing' } }));
    const r = await call({ cmd: 'set_plan', on: true });
    assert.equal(r.model, 'mock/other');
    assert.match(r.warning, /unknown model "mock\/missing"/);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('plan mode: writes vetoed even when a rule allows; reads fine; off restores', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ permissions: { allow: ['bash:echo'] } }));
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n % 2 === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w' + n, function: { name: 'bash', arguments: JSON.stringify({ command: 'echo plan-write > f.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'set_plan', on: true });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'plan on');
    s.send({ id: 100, cmd: 'prompt', text: 'write something' });
    await s.until((f: any) => f.type === 'result' && f.id === 100 && f.ok, 'turn');
    assert.ok(!existsSync(join(work, 'f.txt')), 'plan mode vetoes writes even with an allow rule');
    // the blocked tool result is visible to the model
    assert.ok(mock.requests.some((r: any) => JSON.stringify(r).includes('plan mode')));

    s.send({ id: 201, cmd: 'set_plan', on: false });
    await s.until((f: any) => f.type === 'result' && f.id === 201 && f.ok, 'plan off');
    n = 0;
    s.send({ id: 101, cmd: 'prompt', text: 'write again' });
    await s.until((f: any) => f.type === 'result' && f.id === 101 && f.ok, 'turn2');
    assert.ok(existsSync(join(work, 'f.txt')), 'off restores writes');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('review/security-review inline the working diff into the prompt', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);
  await writeFile(join(work, 'seed.txt'), 'seed\nREVIEWMARK CHANGE\n');
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'review done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'review' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'review');
    const reviewPrompt = JSON.stringify(mock.requests.at(-1).messages.at(-1));
    assert.ok(reviewPrompt.includes('REVIEWMARK'), 'diff text rides the review prompt');
    assert.ok(reviewPrompt.includes('正确性'), 'review instructions present');

    s.send({ id: 201, cmd: 'security_review' });
    await s.until((f: any) => f.type === 'result' && f.id === 201 && f.ok, 'sec');
    const secPrompt = JSON.stringify(mock.requests.at(-1).messages.at(-1));
    assert.ok(secPrompt.includes('安全'), 'security instructions present');
    assert.ok(secPrompt.includes('REVIEWMARK'));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('remember appends to global AGENTS.md and memory returns it', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'remember', text: '用户偏好中文回复' });
    const r = await s.until((f: any) => f.type === 'result' && f.id === 200, 'remember');
    assert.ok(r.ok);
    s.send({ id: 201, cmd: 'memory' });
    const m = await s.until((f: any) => f.type === 'result' && f.id === 201, 'memory');
    assert.ok(m.ok);
    assert.ok(m.data.text.includes('用户偏好中文回复'), 'line landed in global AGENTS.md');
    assert.ok(m.data.path.includes('AGENTS.md'));
    // closes the loop: a fresh buildContext in that home picks it up
    const { buildContext } = await import('../src/core/context.js');
    const prevHome2 = process.env.TANGO_HOME;
    process.env.TANGO_HOME = home;
    try {
      const { systemPrompt } = await buildContext(work);
      assert.ok(systemPrompt.includes('用户偏好中文回复'), 'global memory reaches new sessions');
    } finally {
      if (prevHome2 === undefined) delete process.env.TANGO_HOME; else process.env.TANGO_HOME = prevHome2;
    }
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('system prompt teaches the ?choice/?suggest ask protocol', async () => {
  const { buildContext } = await import('../src/core/context.js');
  const dir = await mkdtemp(join(tmpdir(), 'tango-ask-'));
  try {
    const { systemPrompt } = await buildContext(dir);
    assert.ok(systemPrompt.includes('?choice'), 'choice-block marker documented');
    assert.ok(systemPrompt.includes('?suggest'), 'suggest marker documented');
    assert.ok(systemPrompt.includes('recommendation'), 'options guidance present');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test('skills command lists global and project skills with sources', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // a global skill in TANGO_HOME
  const { mkdir: mk4, writeFile: wf6 } = await import('node:fs/promises');
  const gdir = join(home, 'skills', 'global-demo');
  await mk4(gdir, { recursive: true });
  await wf6(join(gdir, 'SKILL.md'), '---\nname: global-demo\ndescription: 全局演示技能\n---\nbody');
  // a project skill in cwd
  const pdir = join(work, '.tango', 'skills', 'proj-demo');
  await mk4(pdir, { recursive: true });
  await wf6(join(pdir, 'SKILL.md'), '---\nname: proj-demo\ndescription: 项目技能\n---\nbody');
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'skills' });
    const sk = await s.until((f: any) => f.type === 'result' && f.id === 200, 'skills');
    assert.ok(sk.ok);
    const names = sk.data.skills.map((x: any) => `${x.name}|${x.scope}`);
    assert.ok(names.includes('global-demo|global'), JSON.stringify(names));
    assert.ok(names.includes('proj-demo|project'), JSON.stringify(names));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('goal: auto-continues until achieved, respects interrupt and max rounds', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  // ask() responses (goal checks) alternate NO / YES; prompt responses are plain
  let asks = 0;
  let prompts = 0;
  mock.setScript(() => {
    const body = JSON.parse(JSON.stringify({})); // marker unused
    const last = mock.requests.at(-1);
    const isAsk = last && Array.isArray(last.messages) && JSON.stringify(last.messages).includes('目标是否已达成');
    if (isAsk) {
      asks++;
      const ans = asks === 1 ? 'NO' : 'YES';
      return SSE({ choices: [{ delta: { content: ans } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
    }
    prompts++;
    return SSE({ choices: [{ delta: { content: `work ${prompts}` } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'goal', text: '把示例写完' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'goal set');
    s.send({ id: 100, cmd: 'prompt', text: '开始' });
    await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn1');
    // goal check says NO → one auto continuation happens, then YES → goal clears
    const done = await s.until((f: any) => (f.type === 'notice' || f.type === 'message') && JSON.stringify(f).includes('目标完成'), 'goal done notice');
    assert.ok(done);
    assert.equal(prompts, 2, 'exactly one auto continuation: ' + prompts);
    assert.equal(asks, 2);
    // goal cleared: a further prompt does not auto-continue
    const p0 = prompts;
    s.send({ id: 101, cmd: 'prompt', text: 'another' });
    await s.until((f: any) => f.type === 'result' && f.id === 101, 'turn2');
    await sleep(600);
    assert.equal(prompts, p0 + 1, 'no more auto-continuation after the goal cleared');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('loop: repeats a prompt on an interval, off and interrupt stop it', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'tick' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  process.env.TANGO_TEST_LOOP_FLOOR = '0';
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'loop', everySec: 0.3, prompt: 'check status' });
    const set = await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'loop set');
    assert.ok(set.ok);
    // wait for ~3 iterations
    await sleep(1400);
    s.send({ id: 201, cmd: 'loop', off: true });
    await s.until((f: any) => f.type === 'result' && f.id === 201 && f.ok, 'loop off');
    const countAfterOff = mock.requests.length;
    await sleep(800);
    assert.equal(mock.requests.length, countAfterOff, 'no more ticks after off');
    assert.ok(countAfterOff >= 3, `ran at least 3 iterations, got ${countAfterOff}`);
  } finally {
    delete process.env.TANGO_TEST_LOOP_FLOOR;
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('hooks: beforeTool runs with the call JSON on stdin; failures never block', { skip: process.platform === 'win32' && 'the hook commands are POSIX shell scripts' }, async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({
    hooks: { beforeTool: `cat > ${join(work, 'hook-input.json')}` }
  }));
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n % 2 === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'h1', function: { name: 'bash', arguments: JSON.stringify({ command: 'echo hooked > hook-ran.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'run it' });
    await s.until((f: any) => f.type === 'result' && f.id === 100 && f.ok, 'turn');
    assert.ok(existsSync(join(work, 'hook-ran.txt')), 'the tool ran despite the hook');
    const hooked = JSON.parse(await readFile(join(work, 'hook-input.json'), 'utf8'));
    assert.equal(hooked.name, 'bash');
    assert.ok(String(hooked.input.command).includes('hooked'));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('lifecycle hooks: PreToolUse exit 2 blocks, PostToolUse talks back, UserPromptSubmit rejects, Stop continues once', { skip: process.platform === 'win32' && 'the hook commands are POSIX shell scripts' }, async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({
    mode: 'auto',
    hooks: {
      PreToolUse: [{ matcher: 'bash', hooks: [{ type: 'command', command: `grep -q 'rm -rf' && { echo 'no rm -rf here' >&2; exit 2; }; exit 0` }] }],
      PostToolUse: [{ matcher: 'ls', command: `echo 'lint says hi' >&2; exit 2` }],
      UserPromptSubmit: [{ command: `grep -q SECRET && { echo 'prompt has a secret' >&2; exit 2; }; exit 0` }],
      Stop: [{ command: `cat > ${join(work, 'stop.json')}; grep -q '"stop_hook_active":false' ${join(work, 'stop.json')} && { echo 'run the tests first' >&2; exit 2; }; exit 0` }]
    }
  }));
  const sent = (r: any) => JSON.stringify(r.messages);
  mock.setScript(() => {
    const last = sent(mock.requests.at(-1));
    const call = (id: string, name: string, args: object) =>
      SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id, function: { name, arguments: JSON.stringify(args) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    const text = (t: string) => SSE({ choices: [{ delta: { content: t } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
    if (!last.includes('"h1"')) return call('h1', 'bash', { command: 'rm -rf /tmp/nothing-here' });
    if (!last.includes('"h2"')) return call('h2', 'ls', { path: '.' });
    return text('all done');
  });
  const s = await startServe(home, work, 0, { TANGO_MODE: 'auto' });
  try {
    await s.next();
    s.send({ id: 1, cmd: 'prompt', text: 'SECRET token inside' });
    const rejected = await s.until((f: any) => f.type === 'result' && f.id === 1, 'rejected prompt');
    assert.equal(rejected.ok, false);
    assert.match(rejected.error, /prompt has a secret/);
    assert.equal(mock.requests.length, 0, 'a rejected prompt never reaches the model');

    s.send({ id: 2, cmd: 'prompt', text: 'clean up' });
    await s.until((f: any) => f.type === 'result' && f.id === 2 && f.ok, 'turn');
    const all = mock.requests.map(sent).join('\n');
    assert.match(all, /PreToolUse hook: no rm -rf here/, 'the model saw why bash was blocked');
    assert.match(all, /\[PostToolUse hook\] lint says hi/, 'the PostToolUse note rode along with the ls result');
    assert.match(all, /\[Stop hook\] run the tests first/, 'Stop sent the model back once');
    const stop = JSON.parse(await readFile(join(work, 'stop.json'), 'utf8'));
    assert.equal(stop.hook_event_name, 'Stop');
    assert.equal(stop.stop_hook_active, true, 'the second Stop knows it already continued');
    assert.equal(stop.last_assistant_message, 'all done');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('Stop hook: a hook that always says no is honored at most 3 times per prompt', { skip: process.platform === 'win32' && 'the hook commands are POSIX shell scripts' }, async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ hooks: { Stop: [{ command: `echo again >&2; exit 2` }] } }));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 1, cmd: 'prompt', text: 'hi' });
    await s.until((f: any) => f.type === 'result' && f.id === 1 && f.ok, 'turn');
    assert.equal(mock.requests.length, 4, 'one answer + 3 hook continuations');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('C1-C3: interrupt during goal check stops continuation; loop never overlaps; goal rides the queue', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  let prompts = 0; let asks = 0;
  mock.setScript(() => {
    const last = mock.requests.at(-1);
    const isAsk = last && JSON.stringify(last.messages).includes('目标是否已达成');
    if (isAsk) {
      asks++;
      // hang the check long enough for the interrupt to land mid-ask
      return `DELAY:2500:` + SSE({ choices: [{ delta: { content: 'NO' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
    }
    prompts++;
    return SSE({ choices: [{ delta: { content: `work ${prompts}` } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'goal', text: '完成目标X' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'set');
    s.send({ id: 100, cmd: 'prompt', text: 'go' });
    await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn');
    // the goal check is now hanging (2.5s) — interrupt mid-check
    await sleep(400);
    s.send({ cmd: 'interrupt' });
    await sleep(3200); // let the aborted check settle
    const p0 = prompts;
    await sleep(800);
    assert.equal(prompts, p0, 'C1: no continuation runs after an interrupt mid-check');
    // queue check: goal cleared by interrupt
    s.send({ id: 201, cmd: 'goal', text: '' });
    const g = await s.until((f: any) => f.type === 'result' && f.id === 201, 'goal state');
    assert.equal(g.data.goal, null, 'interrupt cleared the goal');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('C2: loop ticks never overlap a slow prompt', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  let inflight = 0; let maxInflight = 0; let count = 0;
  mock.setScript(() => {
    count++;
    maxInflight = Math.max(maxInflight, ++inflight);
    return `DELAY:800:` + SSE({ choices: [{ delta: { content: 'tick' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  // decrement when the result frame per prompt lands — approximate via requests finishing:
  // simpler: track via serve results. Use interval 0.2s, prompts take ~0.8s → without the fix, 3-4 overlap.
  process.env.TANGO_TEST_LOOP_FLOOR = '0';
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'loop', everySec: 0.2, prompt: 'slow tick', minInterval: 0 });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'loop set');
    await sleep(2600);
    s.send({ id: 201, cmd: 'loop', off: true });
    await s.until((f: any) => f.type === 'result' && f.id === 201, 'off');
    // count distinct request bursts: without overlap, ~3 sequential; with overlap, 8-12
    assert.ok(count >= 2 && count <= 5, `sequential ticks expected 2-5, got ${count}`);
  } finally {
    delete process.env.TANGO_TEST_LOOP_FLOOR;
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('I1: review sees staged changes too', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);
  await writeFile(join(work, 'seed.txt'), 'seed\nSTAGEDREVIEW\n'); git(['add', 'seed.txt']); // staged only, worktree clean
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'reviewed' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'review' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'review');
    assert.ok(mock.requests.length >= 1, 'review actually consulted the model');
    assert.ok(JSON.stringify(mock.requests.at(-1).messages).includes('STAGEDREVIEW'), 'staged change visible to review');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('worktree: create/list/merge/remove with safety gates', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    // create
    s.send({ id: 200, cmd: 'worktree_create', name: 'exp1' });
    const c = await s.until((f: any) => f.type === 'result' && f.id === 200, 'create');
    assert.ok(c.ok, JSON.stringify(c));
    assert.ok(existsSync(c.data.path), 'worktree dir exists');
    assert.equal(git(['rev-parse', '--abbrev-ref', 'HEAD'], ).status !== 0 || true, true); // noop guard
    assert.equal(spawnSync('git', ['rev-parse', '--abbrev-ref', 'HEAD'], { cwd: c.data.path, encoding: 'utf8' }).stdout.trim(), 'tango/exp1', 'branch checked out');
    // main repo untouched
    assert.equal(spawnSync('git', ['rev-parse', '--abbrev-ref', 'HEAD'], { cwd: work, encoding: 'utf8' }).stdout.trim(), 'main', 'main repo still on its branch');

    // list shows it + dirty count 0
    s.send({ id: 201, cmd: 'worktree_list' });
    const l = await s.until((f: any) => f.type === 'result' && f.id === 201, 'list');
    assert.ok(l.data.worktrees.some((w: any) => w.name === 'exp1' && w.dirty === 0));

    // dirty worktree: remove refused without force
    await writeFile(join(c.data.path, 'dirty.txt'), 'x\n');
    s.send({ id: 202, cmd: 'worktree_remove', name: 'exp1' });
    const refused = await s.until((f: any) => f.type === 'result' && f.id === 202, 'refuse');
    assert.ok(!refused.ok, 'dirty worktree not removed');

    // commit the dirt, then merge
    spawnSync('git', ['add', '.'], { cwd: c.data.path });
    spawnSync('git', ['commit', '-q', '-m', 'exp1 work'], { cwd: c.data.path });
    s.send({ id: 203, cmd: 'worktree_merge', name: 'exp1' });
    const m = await s.until((f: any) => f.type === 'result' && f.id === 203, 'merge');
    assert.ok(m.ok, JSON.stringify(m));
    assert.ok(existsSync(join(work, 'dirty.txt')), 'merged file landed in main repo');

    // clean worktree removes (branch merged)
    s.send({ id: 204, cmd: 'worktree_remove', name: 'exp1' });
    const r = await s.until((f: any) => f.type === 'result' && f.id === 204, 'remove');
    assert.ok(r.ok, JSON.stringify(r));
    assert.ok(!existsSync(c.data.path), 'worktree gone');
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('bg/tasks/stop: real child runs in a worktree, session resumable', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 2000 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'BGDONE-' + Date.now() } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 5 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'bg', prompt: '后台任务：报告完成', name: 'bg-test-1' });
    const bg = await s.until((f: any) => f.type === 'result' && f.id === 200, 'bg');
    assert.ok(bg.ok, JSON.stringify(bg));
    assert.ok(existsSync(bg.data.task.worktree), 'worktree created');
    // the child takes a moment; poll tasks until done
    let done: any = null;
    let last: any = null;
    for (let i = 0; i < 40 && !done; i++) {
      await sleep(500);
      s.send({ id: 201, cmd: 'tasks' });
      const t = await s.until((f: any) => f.type === 'result' && f.id === 201, 'tasks');
      const found = t.data.tasks.find((x: any) => x.id === bg.data.task.id);
      if (found) last = found;
      if (found?.status === 'done') done = found;
    }
    if (!done) {
      // the child's own log says why it stopped: keep the tail with the failure
      const logs = join(home, 'bg-logs');
      const tail = existsSync(logs)
        ? readdirSync(logs).map((f) => readFileSync(join(logs, f), 'utf8')).join('').slice(-800)
        : '(no logs dir)';
      assert.fail(`background task finished; last state ${JSON.stringify(last)}; log tail:\n${tail}`);
    }
    assert.ok(done.sessionId, 'session id captured');
    const store = await SessionStore.open(join(home, 'sessions'), done.sessionId);
    assert.ok(store.allMessages().some((m: any) => JSON.stringify(m).includes('后台任务')), 'prompt landed in its session');
    assert.equal(store.meta()?.cwd, bg.data.task.worktree, 'child cwd was the worktree');
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('roles: /agents set routes bg tasks to the subagent model', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 2000 },
    { id: 'mock/flash', provider: 'mock', model: 'flash', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 2000 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'agents_set', role: 'subagent', model: 'mock/flash' });
    const set = await s.until((f: any) => f.type === 'result' && f.id === 200, 'set');
    assert.ok(set.ok, JSON.stringify(set));
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).roles.subagent, 'mock/flash');

    // invalid model refused
    s.send({ id: 201, cmd: 'agents_set', role: 'subagent', model: 'nope/nope' });
    const bad = await s.until((f: any) => f.type === 'result' && f.id === 201, 'bad');
    assert.ok(!bad.ok);

    s.send({ id: 202, cmd: 'agents_show' });
    const show = await s.until((f: any) => f.type === 'result' && f.id === 202, 'show');
    assert.equal(show.data.roles.subagent, 'mock/flash');

    // a bg task runs on the subagent model
    s.send({ id: 203, cmd: 'bg', prompt: 'route me' });
    const bg = await s.until((f: any) => f.type === 'result' && f.id === 203 && f.ok, 'bg');
    assert.equal(bg.data.task.model, 'mock/flash', 'subagent role routed');
    // stop it immediately; we only asserted routing
    s.send({ id: 204, cmd: 'stop_task', id: bg.data.task.id });
    await sleep(300);
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('subtask: runs in a worktree and writes its summary back to the main session', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: '子任务完成：实现了 X 和 Y。SUBTASKMARK' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 5 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'subtask', prompt: '实现功能X', name: 'sub-x' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 200, 'subtask');
    assert.ok(st.ok, JSON.stringify(st));

    // no further commands: the idle poll alone must notice the finished subagent, show its
    // summary as a notice and write it into the session
    const note = await s.until((f: any) => f.type === 'notice' && /SUBTASKMARK/.test(f.text), 'write-back notice');
    assert.match(note.text, /⑂ subagent sub-x 完成：子任务完成/);
    s.send({ id: 201, cmd: 'history' });
    const h = await s.until((f: any) => f.type === 'result' && f.id === 201, 'history');
    assert.ok(JSON.stringify(h.data.items).includes('SUBTASKMARK'), 'subtask summary written back to the main session');
    // the registry remembers the parent and the write-back: a restarted serve neither loses nor repeats it
    const reg = JSON.parse(await readFile(join(home, 'tasks-bg.json'), 'utf8'));
    const t = reg.find((x: any) => x.name === 'sub-x');
    assert.equal(t.reported, true);
    assert.ok(t.parent, 'parent session recorded');
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('subagent: finishing mid-turn shows the notice at once, writes the session only after the turn', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  const reply = (text: string) => SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 5 } }) + 'data: [DONE]\n\n';
  // the subagent's request answers at once; the main session's prompt is held for 8s
  mock.setScript(() => (mock.requests.at(-1)?.messages?.some((m: any) => JSON.stringify(m).includes('慢回合')) ? 'DELAY:8000:' + reply('主回合结束') : reply('MIDTURNMARK')));
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 1, cmd: 'subtask', prompt: '快任务', name: 'sub-m' });
    await s.until((f: any) => f.type === 'result' && f.id === 1, 'subtask');
    s.send({ id: 2, cmd: 'prompt', text: '慢回合' });
    const note = await s.until((f: any) => (f.type === 'notice' && /MIDTURNMARK/.test(f.text)) || (f.type === 'result' && f.id === 2), 'mid-turn notice');
    assert.equal(note.type, 'notice', 'the notice arrives before the slow turn ends');
    assert.match(note.text, /本回合结束后写入会话/);
    const done = await s.until((f: any) => f.type === 'result' && f.id === 2, 'slow turn');
    assert.ok(done.ok);
    let items = '';
    for (let i = 0; i < 20 && !items.includes('MIDTURNMARK'); i++) {
      await sleep(300);
      s.send({ id: 3, cmd: 'history' });
      items = JSON.stringify((await s.until((f: any) => f.type === 'result' && f.id === 3, 'history')).data.items);
    }
    assert.ok(items.includes('MIDTURNMARK'), 'written back after the turn');
    // written after the slow turn's reply, not inside it, and exactly once
    assert.ok(items.indexOf('MIDTURNMARK') > items.indexOf('主回合结束'), 'write-back follows the turn');
    assert.equal(items.split('MIDTURNMARK').length - 1, 1, 'written once');
    assert.equal(mock.requests.filter((r) => JSON.stringify(r).includes('慢回合')).length, 1);
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('mcp: tools bridge in, calls work, dead server does not crash serve', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({
    mcpServers: { demo: { command: process.execPath, args: [join(import.meta.dirname, 'fixtures', 'mock-mcp-server.mjs')] } },
    // bridged MCP tools are write-effect: allow the echo tool for this test
    permissions: { allow: ['tool:mcp_demo_echo'] }
  }));
  // turn 1 calls the bridged echo tool; turn 2 is plain
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'm1', function: { name: 'mcp_demo_echo', arguments: JSON.stringify({ message: 'HELLO-MCP' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    // hello must list the bridged tool
    const hello = await s.next();
    const toolNames = hello.tools.map((t: any) => t.name);
    assert.ok(toolNames.includes('mcp_demo_echo'), `echo bridged: ${toolNames.join(',')}`);
    assert.ok(toolNames.includes('mcp_demo_boom'));

    s.send({ id: 100, cmd: 'prompt', text: 'call the echo tool' });
    let echoed = false;
    const r = await (async () => {
      for (;;) {
        const f = await s.next();
        if (f.type === 'tool_result' && f.call?.name === 'mcp_demo_echo') {
          assert.ok(!f.isError);
          assert.ok(String(f.output).includes('echo: HELLO-MCP'), String(f.output));
          echoed = true;
        }
        if (f.type === 'result' && f.id === 100) return f;
      }
    })();
    assert.ok(r.ok);
    assert.ok(echoed, 'the MCP tool actually ran');

    s.send({ id: 200, cmd: 'mcp_list' });
    const list = await s.until((f: any) => f.type === 'result' && f.id === 200, 'mcp list');
    assert.ok(list.ok);
    assert.ok(list.data.servers.some((x: any) => x.name === 'demo' && x.connected));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('plugins: local plugin hooks load; enabled:false skips', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  const { mkdir: mkp, writeFile: wfp } = await import('node:fs/promises');
  await mkp(join(home, 'plugins', 'demo'), { recursive: true });
  await wfp(join(home, 'plugins', 'demo', 'plugin.json'), JSON.stringify({
    name: 'demo', description: '测试插件',
    hooks: { beforeTool: `cat > ${join(work, 'plugin-hook.json')}` }
  }));
  await mkp(join(home, 'plugins', 'off-one'), { recursive: true });
  await wfp(join(home, 'plugins', 'off-one', 'plugin.json'), JSON.stringify({ name: 'off-one', description: '停用', enabled: false, hooks: { beforeTool: 'touch /should-not-exist' } }));

  let n = 0;
  mock.setScript(() => {
    n++;
    if (n % 2 === 1) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'p1', function: { name: 'bash', arguments: JSON.stringify({ command: 'echo p > plugin-ran.txt' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 'run' });
    await s.until((f: any) => f.type === 'result' && f.id === 100 && f.ok, 'turn');
    assert.ok(existsSync(join(work, 'plugin-ran.txt')), 'tool ran');
    assert.ok(existsSync(join(work, 'plugin-hook.json')), 'plugin hook fired');
    const payload = JSON.parse(await readFile(join(work, 'plugin-hook.json'), 'utf8'));
    assert.equal(payload.name, 'bash');
    assert.ok(!existsSync('/should-not-exist'), 'disabled plugin skipped');

    s.send({ id: 200, cmd: 'plugins_list' });
    const pl = await s.until((f: any) => f.type === 'result' && f.id === 200, 'plugins');
    assert.ok(pl.ok);
    const byName = Object.fromEntries(pl.data.plugins.map((p: any) => [p.name, p]));
    assert.ok(byName.demo.enabled);
    assert.ok(!byName['off-one'].enabled);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('T4: conflicted worktree merge aborts cleanly; /stop keeps done status', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'f.txt'), 'base\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'worktree_create', name: 'conf' });
    const c = await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'create');
    const wt = c.data.path;
    // divergent edits: same line on both sides
    await writeFile(join(wt, 'f.txt'), 'worktree-side\n');
    spawnSync('git', ['add', '.'], { cwd: wt });
    spawnSync('git', ['-c', 'user.email=t@t', '-c', 'user.name=t', 'commit', '-q', '-m', 'wt'], { cwd: wt });
    await writeFile(join(work, 'f.txt'), 'main-side\n');
    spawnSync('git', ['add', '.'], { cwd: work });
    spawnSync('git', ['-c', 'user.email=t@t', '-c', 'user.name=t', 'commit', '-q', '-m', 'main'], { cwd: work });

    s.send({ id: 201, cmd: 'worktree_merge', name: 'conf' });
    const m = await s.until((f: any) => f.type === 'result' && f.id === 201, 'merge');
    assert.ok(m.ok, JSON.stringify(m));
    assert.equal(m.data.merged, false, 'conflict reported');
    // the main repo is NOT left mid-merge
    const mid = spawnSync('git', ['rev-parse', '--verify', 'MERGE_HEAD'], { cwd: work, encoding: 'utf8' });
    assert.notEqual(mid.status, 0, 'no MERGE_HEAD — aborted cleanly');
    const st = spawnSync('git', ['status', '--porcelain'], { cwd: work, encoding: 'utf8' }).stdout;
    assert.ok(!st.includes('UU'), 'no unresolved conflict entries');
    assert.equal((await readFile(join(work, 'f.txt'), 'utf8')).trim(), 'main-side', 'main file intact');
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('import codex: trusted commands from config.toml map to bash rules', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  // a fake ~/.codex/config.toml via TANGO_HOME homedir indirection is not possible;
  // the command accepts an explicit path for testability
  const toml = join(home, 'codex-config.toml');
  await writeFile(toml, `
model = "gpt-5"
approval_policy = "auto"

[[trusted_commands]]
command = "git status"

[[trusted_commands]]
command = "npm test"

[projects."/some/path"]
trust_level = 200
`);
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'import', source: 'codex', path: toml });
    const imp = await s.until((f: any) => f.type === 'result' && f.id === 200, 'import');
    assert.ok(imp.ok, JSON.stringify(imp));
    assert.ok(imp.data.imported.includes('bash:git status'), JSON.stringify(imp.data));
    assert.ok(imp.data.imported.includes('bash:npm test'));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('C1 pin: a dead MCP server reconnects through a real serve tool call', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({
    mcpServers: { demo: { command: process.execPath, args: [join(import.meta.dirname, 'fixtures', 'mock-mcp-server.mjs')] } },
    permissions: { allow: ['tool:mcp_demo_echo'] }
  }));
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1 || n === 3) return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'm' + n, function: { name: 'mcp_demo_echo', arguments: JSON.stringify({ message: 'C1-' + n }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    // turn 1: the echo tool works
    s.send({ id: 100, cmd: 'prompt', text: 'echo once' });
    const r1 = await (async () => { for (;;) { const f = await s.next(); if (f.type === 'result' && f.id === 100) return f; } })();
    assert.ok(r1.ok);

    // kill ALL node processes running the fixture (the serve child's MCP server)
    spawnSync('pkill', ['-f', 'mock-mcp-server.mjs']);
    await sleep(400); // let the exit event land (connected=false)

    // turn 2: the same tool call transparently reconnects
    s.send({ id: 101, cmd: 'prompt', text: 'echo again' });
    let sawEcho = false;
    const r2 = await (async () => {
      for (;;) {
        const f = await s.next();
        if (f.type === 'tool_result' && f.call?.name === 'mcp_demo_echo') {
          assert.ok(!f.isError, String(f.output));
          sawEcho = true;
        }
        if (f.type === 'result' && f.id === 101) return f;
      }
    })();
    assert.ok(r2.ok);
    assert.ok(sawEcho, 'second call went through a RECONNECTED server (C1 fixed)');
  } finally {
    s.child.kill();
    spawnSync('pkill', ['-f', 'mock-mcp-server.mjs']);
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('A: a user file created BETWEEN two dropped turns survives the rewind', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  // t1 writes a.txt, t2 writes b.txt, t3 writes c.txt
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n % 2 === 1) {
      const file = 'abc'[Math.floor(n / 2)];
      return SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'w' + n, function: { name: 'bash', arguments: JSON.stringify({ command: `echo x > ${file}.txt` }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    }
    return SSE({ choices: [{ delta: { content: 'done' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);

  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: 't1' });
    await s.until((f: any) => f.type === 'result' && f.id === 100 && f.ok, 't1');
    s.send({ id: 101, cmd: 'prompt', text: 't2' });
    await s.until((f: any) => f.type === 'result' && f.id === 101 && f.ok, 't2');
    // the user creates a file BETWEEN t2 and t3 — it lands inside the later-dropped range
    await writeFile(join(work, 'user-between.txt'), 'precious\n');
    s.send({ id: 102, cmd: 'prompt', text: 't3' });
    await s.until((f: any) => f.type === 'result' && f.id === 102 && f.ok, 't3');

    s.send({ id: 200, cmd: 'timeline' });
    const tl = await s.until((f: any) => f.type === 'result' && f.id === 200, 'tl');
    // rewind to before t2: drops t2 AND t3 — user-between.txt sits inside the dropped range
    s.send({ id: 201, cmd: 'rewind', entryIndex: tl.data.nodes[1].entryIndex });
    const rw = await s.until((f: any) => f.type === 'result' && f.id === 201, 'rewind');
    assert.ok(rw.ok, JSON.stringify(rw));
    assert.ok(!existsSync(join(work, 'b.txt')), 't2 agent file rolled back');
    assert.ok(!existsSync(join(work, 'c.txt')), 't3 agent file rolled back');
    assert.equal(await readFile(join(work, 'user-between.txt'), 'utf8'), 'precious\n', 'A: between-turns user file survives');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('B: stopTask validates process identity before killing a process group', async () => {
  const { stopTask, updateTask, findTask } = await import('../src/core/bgtask.js');
  const { startBgTask } = await import('../src/core/bgtask.js');
  // fabricate a registry entry pointing at OUR OWN test process (a pid that is alive
  // but is NOT a tango serve child) — stop must refuse to kill it
  const fake = {
    id: 'fake1', name: 'fake', prompt: 'x', worktree: '/nonexistent', worktreeName: 'fake',
    pid: process.pid, logFile: '/dev/null', status: 'running', startedAt: new Date().toISOString()
  };
  const { join: j } = await import('node:path');
  const { tmpdir } = await import('node:os');
  // isolated TANGO_HOME registry
  process.env.TANGO_HOME = await (await import('node:fs/promises')).mkdtemp(j(tmpdir(), 'bgt-b-'));
  const { writeFile: wfx, mkdir: mkx } = await import('node:fs/promises');
  await mkx(j(process.env.TANGO_HOME, 'sessions'), { recursive: true });
  await wfx(j(process.env.TANGO_HOME, 'tasks-bg.json'), JSON.stringify([fake]));
  await updateTask('fake1', { worktreeName: 'fake' });
  const stopped = await stopTask('fake1', process.cwd());
  // the status is stopped in the registry, but the test process was NOT killed (we're alive)
  assert.equal(stopped.status, 'stopped');
  assert.ok(true, 'we are still alive: identity check refused to kill(-pid)');
  delete process.env.TANGO_HOME;
});

test('supplement (Alt+Enter) rides the running turn; ctrl+c keeps the queue', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  // req1: slow tool (delay 1.5s); req2: finish
  let n = 0;
  mock.setScript(() => {
    n++;
    if (n === 1) return 'DELAY:1500:' + SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'q1', function: { name: 'bash', arguments: JSON.stringify({ command: 'sleep 0.5' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n';
    return SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 100, cmd: 'prompt', text: '主任务' });
    await sleep(700); // the turn is inside the slow tool now
    s.send({ id: 200, cmd: 'supplement', text: '补充要求：输出用列表' });
    // supplement has no result frame (notify-like); the proof is in request 2
    const r = await s.until((f: any) => f.type === 'result' && f.id === 100 && f.ok, 'turn done');
    assert.ok(r.ok);
    const second = JSON.stringify(mock.requests[1]);
    assert.ok(second.includes('主任务'));
    assert.ok(second.includes('补充要求：输出用列表'), 'supplement merged into the SAME turn');

    // supplement with no running turn → readable error (until treats error frames as
    // fatal, so assert via the thrown message)
    s.send({ id: 201, cmd: 'supplement', text: 'x' });
    await assert.rejects(
      () => s.until((f: any) => f.type === 'result' && f.id === 201, 'never'),
      (e: any) => String(e.message).includes('没有进行中的回合')
    );
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: prompt with images uploads them, warns on non-vision models, history shows a chip', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-img-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-img-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200000 }
    ])
  );
  // a real 1x1 PNG in the workspace
  const png = Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==',
    'base64'
  );
  const imgPath = join(work, 'shot.png');
  await writeFile(imgPath, png);
  mock.setScript(() =>
    SSE({ choices: [{ delta: { content: '这是一张图' } }] }) +
    SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 40, completion_tokens: 5 } }) +
    'data: [DONE]\n\n'
  );
  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.type, 'hello');
    // mock/mock has no vision flag → a heads-up notice, but the image still sends
    s.send({ id: 1, cmd: 'prompt', text: '[图片 #1] 这是什么？', images: [imgPath] });
    const notice = await s.until((f: any) => f.type === 'notice', 'vision notice');
    assert.match(notice.text, /未标注视觉能力/);
    const res = await s.until((f: any) => f.type === 'result' && f.id === 1, 'prompt result');
    assert.equal(res.ok, true);
    // the model request carried the image as a data URL
    const userMsg = mock.requests[0].messages.find((m: any) => m.role === 'user');
    const img = userMsg.content.find((c: any) => c.type === 'image_url');
    assert.ok(img, 'image_url present in the request');
    assert.match(img.image_url.url, /^data:image\/png;base64,/);
    // history replays the image as a clickable chip with its path
    s.send({ id: 2, cmd: 'history' });
    const history = await s.until((f: any) => f.type === 'result' && f.id === 2, 'history result');
    const chip = history.data.items.find((i: any) => i.kind === 'user' && String(i.text).includes('shot.png'));
    assert.ok(chip, 'image chip in history');
    assert.ok(chip.text.includes(imgPath) || chip.text.includes(realpathSync(imgPath)), `chip carries the path for reopening: ${chip.text} vs ${imgPath} / ${realpathSync(imgPath)}`);
    // a bad image path fails the prompt with a readable error, no request sent
    const before = mock.requests.length;
    s.send({ id: 3, cmd: 'prompt', text: 'x', images: [join(work, 'missing.png')] });
    const bad = await s.until((f: any) => f.type === 'result' && f.id === 3, 'bad image result');
    assert.equal(bad.ok, false);
    assert.match(bad.error, /不存在/);
    assert.equal(mock.requests.length, before, 'no request for a broken attachment');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('warming: off by default; on = periodic context-riding keep-alives that never touch history', async () => {
  const mk = async (warming: unknown) => {
    const mock = await startMock();
    const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
    const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
    await writeFile(join(home, 'models.json'), JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
    ]));
    if (warming !== undefined) await writeFile(join(home, 'config.json'), JSON.stringify({ warming }));
    return { mock, home, work };
  };

  // 1) off by default: idle → no extra requests
  {
    const { mock, home, work } = await mk(undefined);
    mock.setScript(() => SSE({ choices: [{ delta: { content: 'OK' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
    const s = await startServe(home, work, 0);
    try {
      await s.next();
      const before = mock.requests.length;
      await sleep(2500);
      assert.equal(mock.requests.length, before, 'no warming when disabled');
    } finally { s.child.kill(); mock.server.close(); await rm(home, { recursive: true, force: true }); await rm(work, { recursive: true, force: true }); }
  }

  // 2) on: keep-alives ride the conversation context, history untouched, window expires
  {
    const { mock, home, work } = await mk({ interval: 1, duration: 4 });
    mock.setScript(() => SSE({ choices: [{ delta: { content: 'OK' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
    const s = await startServe(home, work, 0);
    try {
      await s.next();
      s.send({ id: 1, cmd: 'prompt', text: 'REALASK 真实问题' });
      await s.until((f: any) => f.type === 'result' && f.id === 1 && f.ok, 'real turn');
      const afterReal = mock.requests.length;
      await sleep(2600); // ~2 warming fires at 1s interval
      const warmed = mock.requests.length - afterReal;
      assert.ok(warmed >= 1 && warmed <= 3, `expected 1-3 warming calls, got ${warmed}`);
      const warmBody = mock.requests[mock.requests.length - 1];
      assert.ok(JSON.stringify(warmBody.messages).includes('REALASK'), 'warming carries the conversation context');
      // history never gains the keep-alive
      s.send({ id: 2, cmd: 'history' });
      const h = await s.until((f: any) => f.type === 'result' && f.id === 2, 'history');
      assert.ok(!JSON.stringify(h.data.items).includes('保活'), 'keep-alive prompts never enter history');
      // window expiry: idle past duration → no further fires
      const atExpiry = mock.requests.length;
      await sleep(2500);
      assert.equal(mock.requests.length, atExpiry, 'warming stops after the duration window');
    } finally { s.child.kill(); mock.server.close(); await rm(home, { recursive: true, force: true }); await rm(work, { recursive: true, force: true }); }
  }
});

test('warming: a cache miss halts warming until the next real request', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({ warming: { interval: 1, duration: 30 } }));
  let real = true;
  mock.setScript(() => {
    // real turns report healthy cache reads; warming turns MISS (cacheRead 0 ≪ input)
    const usage = real
      ? { prompt_tokens: 1000, completion_tokens: 2, cached_tokens: 900 }
      : { prompt_tokens: 1000, completion_tokens: 1, cached_tokens: 0 };
    real = false;
    return SSE({ choices: [{ delta: { content: 'OK' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 1, cmd: 'prompt', text: 'real' });
    await s.until((f: any) => f.type === 'result' && f.id === 1 && f.ok, 'real');
    await sleep(2600); // first warming fires and MISSES (turn reset pushes it to ~2s)
    const afterMiss = mock.requests.length;
    await sleep(2600); // further intervals would fire — but warming halted
    assert.equal(mock.requests.length, afterMiss, 'cache miss stopped the warming loop');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('handoff/takeover: briefs merge into existing sessions without switching', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  mock.setScript(say('ok'));
  // B: an existing target session, kept open the whole time (live in "another window")
  const b = await startServe(home, work, port);
  let a: Awaited<ReturnType<typeof startServe>> | undefined;
  let b2: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    const bId = (await b.until((f: any) => f.type === 'hello', 'hello b')).sessionId as string;
    b.send({ id: 1, cmd: 'prompt', text: 'B-OWN-WORK' });
    await result(b, 1, 'b turn');

    a = await startServe(home, work, port);
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    a.send({ id: 2, cmd: 'handoff', session: bId.slice(0, 8) });
    assert.equal((await result(a, 2, 'empty handoff')).ok, false, 'empty session has nothing to hand over');
    a.send({ id: 3, cmd: 'handoff', session: aId });
    assert.match((await result(a, 3, 'self handoff')).error, /current session/);

    a.send({ id: 4, cmd: 'prompt', text: 'A-TASK-TEXT' });
    await result(a, 4, 'a turn');
    mock.setScript(say('## Goal\nA-BRIEF'));
    a.send({ id: 5, cmd: 'handoff', session: bId.slice(0, 8), note: 'A-NOTE' });
    const ho = await result(a, 5, 'handoff');
    assert.ok(ho.ok, ho.error);
    assert.equal(ho.data.target, bId);
    assert.equal(ho.data.targetLive?.pid, b.child.pid, 'B is open in another window: the reply says so');
    const briefReq = JSON.stringify(mock.requests.at(-1));
    assert.ok(briefReq.includes('A-TASK-TEXT') && briefReq.includes('A-NOTE'));
    // live idle B merges on its own within ~2s (idle poll) or at the latest on its next
    // prompt — either way the merge notice arrives and the next turn carries the brief, so
    // the timing of the merge is not asserted here (it raced on slow CI runners)
    mock.setScript(say('ok'));
    b.send({ id: 6, cmd: 'prompt', text: 'B-NEXT' });
    await b.until((f: any) => f.type === 'notice' && String(f.text).includes(aId.split('-').at(-1)), 'merge notice');
    await result(b, 6, 'b turn 2');
    const bReq = JSON.stringify(mock.requests.at(-1));
    assert.ok(bReq.includes('B-OWN-WORK') && bReq.includes('A-BRIEF'), 'target keeps its history and gets the brief');
    assert.ok(!bReq.includes('A-TASK-TEXT'), 'source messages are not copied');
    b.send({ id: 7, cmd: 'history' });
    const h = await result(b, 7, 'history');
    const hi = h.data.items.findIndex((x: any) => x.kind === 'handoff');
    assert.deepEqual(h.data.items[hi], { kind: 'handoff', from: aId, via: 'handoff', text: '## Goal\nA-BRIEF' });
    assert.ok(h.data.items.findIndex((x: any) => x.text === 'B-OWN-WORK') < hi, 'brief sits where it was merged');

    // a closed target merges on open
    const bExited = new Promise((r) => b.child.once('exit', r));
    b.child.kill();
    await bExited; // reaped: a zombie would still answer kill(pid, 0)
    mock.setScript(say('## Goal\nSECOND-BRIEF'));
    a.send({ id: 8, cmd: 'handoff', session: bId });
    const ho2 = await result(a, 8, 'handoff 2');
    assert.ok(ho2.ok);
    assert.equal(ho2.data.targetLive, null, 'closed target: stale lock (killed pid) is not reported as live');
    b2 = await startServe(home, work, port, { TANGO_RESUME: bId });
    await b2.until((f: any) => f.type === 'notice' && String(f.text).includes('摘要'), 'merge on open');
    assert.ok((await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8')).includes('SECOND-BRIEF'));

    // takeover: A pulls B's work into itself, B's file unchanged
    const bBefore = await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8');
    mock.setScript(say('## Goal\nB-TAKEN'));
    a.send({ id: 9, cmd: 'takeover', session: bId.slice(0, 8) });
    const tk = await result(a, 9, 'takeover');
    assert.ok(tk.ok, tk.error);
    assert.equal(tk.data.from, bId);
    assert.equal(tk.data.sourceLive?.pid, b2.child.pid, 'takeover of a session open elsewhere is flagged');
    assert.ok(JSON.stringify(mock.requests.at(-1)).includes('B-OWN-WORK'), 'brief is of the source session');
    assert.equal(await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8'), bBefore);
    mock.setScript(say('ok'));
    a.send({ id: 10, cmd: 'prompt', text: 'continue' });
    await result(a, 10, 'a turn after takeover');
    const aReq = JSON.stringify(mock.requests.at(-1));
    assert.ok(aReq.includes('A-TASK-TEXT') && aReq.includes('B-TAKEN'));
  } finally {
    b.child.kill();
    a?.child.kill();
    b2?.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('handoff --full: the transcript is copied with no model call; the sender keeps its session', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  mock.setScript(say('A-REPLY-TEXT'));
  const b = await startServe(home, work, port);
  let a: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    const bId = (await b.until((f: any) => f.type === 'hello', 'hello b')).sessionId as string;
    b.send({ id: 1, cmd: 'prompt', text: 'B-OWN-WORK' });
    await result(b, 1, 'b turn');
    a = await startServe(home, work, port);
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    a.send({ id: 2, cmd: 'share', session: bId.slice(0, 8), full: true }); // 'share' is the alias of 'handoff'
    assert.match((await result(a, 2, 'empty copy')).error, /nothing to copy/);
    a.send({ id: 3, cmd: 'prompt', text: 'A-TASK-TEXT' });
    await result(a, 3, 'a turn');
    const calls = mock.requests.length;
    a.send({ id: 4, cmd: 'handoff', session: bId.slice(0, 8), full: true, note: 'A-NOTE' });
    const r = await result(a, 4, 'copy');
    assert.ok(r.ok, r.error);
    assert.equal(r.data.full, true);
    assert.equal(r.data.target, bId);
    assert.equal(mock.requests.length, calls, 'no model call for a copy');
    // the sender carries on in its own session
    a.send({ id: 5, cmd: 'prompt', text: 'A-AFTER' });
    await result(a, 5, 'a keeps going');
    const aReq = JSON.stringify(mock.requests.at(-1));
    assert.ok(aReq.includes('A-TASK-TEXT') && aReq.includes('A-AFTER'), 'sender history intact');
    // B merges it (idle poll or next prompt) and its next request carries the transcript
    mock.setScript(say('ok'));
    b.send({ id: 6, cmd: 'prompt', text: 'B-NEXT' });
    await b.until((f: any) => f.type === 'notice' && String(f.text).includes('完整对话记录'), 'copy merge notice');
    await result(b, 6, 'b turn 2');
    const bReq = JSON.stringify(mock.requests.at(-1));
    assert.ok(bReq.includes('B-OWN-WORK'), 'target keeps its history');
    assert.ok(bReq.includes(`<transcript from session ${aId}`), 'wrapped as a transcript');
    assert.ok(bReq.includes('user: A-TASK-TEXT') && bReq.includes('assistant: A-REPLY-TEXT') && bReq.includes('A-NOTE'));
    assert.ok(!bReq.includes('A-AFTER'), 'a snapshot of when it was sent');
    b.send({ id: 7, cmd: 'history' });
    const h = await result(b, 7, 'history');
    assert.ok(h.data.items.some((x: any) => x.kind === 'handoff' && x.via === 'copy' && x.from === aId));
  } finally {
    a?.child.kill();
    b.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('models: the gateway sources\' live catalogs merge into the picker list', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  const cat = createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ data: [{ id: 'live-one' }] }));
  });
  await new Promise<void>((r) => cat.listen(0, '127.0.0.1', r));
  const catPort = (cat.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const a = await startServe(home, work, port, {
    TANGO_GATEWAYS_JSON: JSON.stringify([{ id: 'gw', label: 'gw', baseUrl: `http://127.0.0.1:${catPort}/v1`, keyEnv: 'MOCK_SERVE_KEY' }])
  });
  try {
    await a.until((f: any) => f.type === 'hello', 'hello');
    a.send({ id: 1, cmd: 'models' });
    const d = (await a.until((f: any) => f.type === 'result' && f.id === 1, 'models')).data;
    assert.equal(d.gateways.length, 1);
    assert.equal(d.gateways[0].hasKey, true);
    assert.ok(d.models.some((m: any) => m.id === 'gw/live-one'), 'the live catalog is in the list');
    assert.ok(d.models.some((m: any) => m.id === 'mock/mock'), 'presets stay');
  } finally {
    a.child.kill();
    mock.server.close();
    cat.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('sessions live:true lists only open windows, so /share targets a running tango', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  mock.setScript(say('ok'));
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  const a = await startServe(home, work, port);
  let b: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    a.send({ id: 0, cmd: 'prompt', text: 'keep a on disk' });
    await result(a, 0, 'a turn');
    const aExited = new Promise((r) => a.child.once('exit', r));
    a.child.kill();
    await aExited;
    b = await startServe(home, work, port);
    const bId = (await b.until((f: any) => f.type === 'hello', 'hello b')).sessionId as string;
    b.send({ id: 0, cmd: 'prompt', text: 'keep b listed' });
    await result(b, 0, 'b turn');
    b.send({ id: 1, cmd: 'sessions', live: true });
    const live = (await result(b, 1, 'live sessions')).data.sessions.map((s: any) => s.id);
    assert.deepEqual(live, [bId], 'the closed window is not a share target');
    b.send({ id: 2, cmd: 'sessions' });
    const all = (await result(b, 2, 'all sessions')).data.sessions.map((s: any) => s.id);
    assert.ok(all.includes(aId) && all.includes(bId), 'resume still sees history');
  } finally {
    a.child.kill();
    b?.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('hygiene: idle skills/MCP are flagged with their cost, closable reversibly, and snoozeable', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const old = Date.now() - 20 * 86_400_000;
  await mkdir(join(home, 'skills', 'oldskill'), { recursive: true });
  await writeFile(join(home, 'skills', 'oldskill', 'SKILL.md'), '---\nname: oldskill\ndescription: an idle skill\n---\nbody\n');
  await writeFile(join(home, 'usage.json'), JSON.stringify({ skills: {}, mcp: {}, seen: { skills: { oldskill: old }, mcp: { oldsrv: old } } }));
  await writeFile(join(home, 'config.json'), JSON.stringify({ mcpServers: { oldsrv: { command: 'definitely-not-a-real-binary' } } }));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  mock.setScript(say('ok'));
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  const a = await startServe(home, work, port);
  let c: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    await a.until((f: any) => f.type === 'hello', 'hello');
    const note = await a.until((f: any) => f.type === 'notice' && String(f.text).includes('🧹'), 'hygiene notice');
    assert.match(note.text, /2 项/);
    a.send({ id: 1, cmd: 'hygiene' });
    const list = (await result(a, 1, 'hygiene list')).data;
    assert.equal(list.items.length, 2);
    assert.ok(list.items.every((i: any) => i.stale && i.days >= 14));
    a.send({ id: 2, cmd: 'hygiene_set', kind: 'skill', name: 'oldskill', enabled: false });
    await result(a, 2, 'close skill');
    const cfg1 = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.deepEqual(cfg1.disabledSkills, ['oldskill']);
    a.send({ id: 3, cmd: 'hygiene' });
    const l2 = (await result(a, 3, 'list after close')).data;
    const sk = l2.items.find((i: any) => i.kind === 'skill');
    assert.equal(sk.enabled, false);
    assert.equal(sk.stale, false, 'a closed item is not idle-flagged');
    a.send({ id: 4, cmd: 'hygiene_set', kind: 'skill', name: 'oldskill', enabled: true });
    await result(a, 4, 'reopen skill');
    const cfg2 = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.deepEqual(cfg2.disabledSkills, [], 'reversible');
    a.send({ id: 5, cmd: 'hygiene_close_all' });
    const closed = (await result(a, 5, 'close all')).data;
    assert.equal(closed.closed, 2);
    const cfg3 = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(cfg3.mcpServers.oldsrv.enabled, false);
    a.send({ id: 6, cmd: 'hygiene_snooze' });
    await result(a, 6, 'snooze');
    const aExited = new Promise((r) => a.child.once('exit', r));
    a.child.kill();
    await aExited;
    c = await startServe(home, work, port);
    await c.until((f: any) => f.type === 'hello', 'hello c');
    assert.ok(await c.quiet(1500), 'snoozed: no reminder on the next start');
  } finally {
    a.child.kill();
    c?.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('effort survives a restart: hello reports it and the level stays in force', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000, efforts: ['low', 'medium', 'high'] }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  mock.setScript(say('ok'));
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  const a = await startServe(home, work, port);
  let b: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    a.send({ id: 0, cmd: 'prompt', text: 'warm the session' });
    await result(a, 0, 'first turn');
    a.send({ id: 1, cmd: 'set_effort', level: 'high' });
    assert.equal((await result(a, 1, 'set effort')).data.effort, 'high');
    const cfg = JSON.parse(await readFile(join(home, 'config.json'), 'utf8'));
    assert.equal(cfg.efforts?.['mock/mock'], 'high', 'the level is remembered per model');
    const aExited = new Promise((r) => a.child.once('exit', r));
    a.child.kill();
    await aExited;
    b = await startServe(home, work, port, { TANGO_RESUME: aId });
    const hello = await b.until((f: any) => f.type === 'hello', 'hello b');
    assert.equal(hello.effort, 'high', 'restart reports the remembered level');
    b.send({ id: 2, cmd: 'prompt', text: 'still thinking hard' });
    await result(b, 2, 'prompt after restart');
    assert.ok(JSON.stringify(mock.requests.at(-1)).includes('high'), 'the level is still sent');
  } finally {
    a.child.kill();
    b?.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('autorun: --run auto-starts and auto-feedbacks, bounded by depth; off and the depth cap stop it', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  mock.setScript(say('AUTO-OK'));
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const a = await startServe(home, work, port);
  const b = await startServe(home, work, port);
  try {
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    const bId = (await b.until((f: any) => f.type === 'hello', 'hello b')).sessionId as string;
    // default auto: A's wake starts B, B's feedback (depth1, still wake) starts A, A's feedback
    // (depth2) is non-wake so B only merges it — exactly two auto turns, no loop
    a.send({ id: 1, cmd: 'send', session: bId, text: 'WAKE-REQUEST', run: true });
    await result(a, 1, 'wake send');
    for (let i = 0; i < 40 && mock.requests.length < 2; i++) await sleep(300);
    assert.equal(mock.requests.length, 2, 'B auto-started and A auto-started on the feedback');
    await sleep(3000);
    assert.equal(mock.requests.length, 2, 'the depth-2 feedback is non-wake: no third turn');
    const bLog = await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8');
    assert.ok(bLog.includes('WAKE-REQUEST'), 'B ran the wake text as a prompt');
    const aLog = await readFile(join(home, 'sessions', `${aId}.jsonl`), 'utf8');
    assert.ok(aLog.includes('auto-feedback'), 'A received the feedback');
    // off: a further wake merges but never starts
    b.send({ id: 2, cmd: 'autorun', policy: 'off' });
    assert.equal((await result(b, 2, 'autorun off')).data.policy, 'off');
    a.send({ id: 3, cmd: 'send', session: bId, text: 'WAKE-OFF', run: true });
    await result(a, 3, 'wake off');
    await sleep(3000);
    assert.equal(mock.requests.length, 2, 'off ignores the wake flag');
    // depth cap: a wake already at the cap merges but never starts, even with policy auto
    b.send({ id: 4, cmd: 'autorun', policy: 'auto' });
    await result(b, 4, 'autorun auto');
    const { sendMail } = await import('../src/core/mail.js');
    // sendMail runs in THIS process: point it at the test home, not the real ~/.tango
    const savedHome = process.env.TANGO_HOME;
    process.env.TANGO_HOME = home;
    try {
      await sendMail(bId, { from: aId, text: 'WAKE-CAPPED', wake: true, depth: 2 });
    } finally {
      if (savedHome === undefined) delete process.env.TANGO_HOME; else process.env.TANGO_HOME = savedHome;
    }
    await sleep(4000);
    assert.equal(mock.requests.length, 2, 'depth cap stops the auto-start');
    assert.ok((await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8')).includes('WAKE-CAPPED'), 'still merged');
  } finally {
    a.child.kill();
    b.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('handoff list/cancel and expiry: queued briefs can be listed, withdrawn, and go stale', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const port = (mock.server.address() as AddressInfo).port;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200_000 }
  ]));
  const say = (text: string) => () =>
    SSE({ choices: [{ delta: { content: text } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  const result = (s: any, id: number, what: string) => s.until((f: any) => f.type === 'result' && f.id === id, what);
  mock.setScript(say('ok'));
  const b = await startServe(home, work, port);
  let a: Awaited<ReturnType<typeof startServe>> | undefined;
  let b2: Awaited<ReturnType<typeof startServe>> | undefined;
  try {
    const bId = (await b.until((f: any) => f.type === 'hello', 'hello b')).sessionId as string;
    b.send({ id: 1, cmd: 'prompt', text: 'B-OWN-WORK' });
    await result(b, 1, 'b turn');
    b.child.kill();

    a = await startServe(home, work, port);
    const aId = (await a.until((f: any) => f.type === 'hello', 'hello a')).sessionId as string;
    a.send({ id: 2, cmd: 'prompt', text: 'A-TASK' });
    await result(a, 2, 'a turn');
    mock.setScript(say('## Goal\nCANCELLED-BRIEF'));
    a.send({ id: 3, cmd: 'handoff', session: bId });
    const ho = await result(a, 3, 'handoff');
    assert.ok(ho.ok && /^[0-9a-f]{8}$/.test(ho.data.queueId), 'handoff returns a queue id');

    // an old brief, as if queued 8 days ago
    const inbox = join(home, 'handoffs', bId);
    const old = new Date(Date.now() - 8 * 24 * 3600 * 1000).toISOString();
    await writeFile(join(inbox, `1-deadbeef.json`), JSON.stringify({ from: aId, summary: 'STALE-BRIEF', queuedAt: old }));

    // listing deletes expired briefs (with a notice) and shows only live ones
    a.send({ id: 4, cmd: 'handoff_list' });
    const purge = await a.until((f: any) => f.type === 'notice' && String(f.text).includes('过期'), 'purge notice');
    assert.match(purge.text, /deadbeef/);
    const list = (await result(a, 4, 'list')).data.handoffs;
    assert.deepEqual(list.map((h: any) => [h.queueId, h.target, h.expired]), [[ho.data.queueId, bId, false]]);
    assert.ok(!readdirSync(inbox).some((n) => n.includes('deadbeef')), 'stale file deleted from disk');

    // not listed since: the owner still drops it on open
    await writeFile(join(inbox, `2-0ddba11.json`), JSON.stringify({ from: aId, summary: 'STALE-BRIEF', queuedAt: old }));

    a.send({ id: 5, cmd: 'handoff_cancel', queueId: ho.data.queueId.slice(0, 4) });
    assert.ok((await result(a, 5, 'cancel')).ok);
    a.send({ id: 6, cmd: 'handoff_cancel', queueId: ho.data.queueId });
    assert.match((await result(a, 6, 'cancel again')).error, /no queued handoff/);

    // opening B: the stale brief is dropped with a notice, the cancelled one never arrives
    b2 = await startServe(home, work, port, { TANGO_RESUME: bId });
    await b2.until((f: any) => f.type === 'notice' && String(f.text).includes('过期'), 'expiry notice');
    await b2.until((f: any) => f.type === 'hello', 'hello b2');
    const log = await readFile(join(home, 'sessions', `${bId}.jsonl`), 'utf8');
    assert.ok(!log.includes('STALE-BRIEF') && !log.includes('CANCELLED-BRIEF'));
    assert.deepEqual(readdirSync(inbox), [], 'inbox emptied');
  } finally {
    b.child.kill();
    a?.child.kill();
    b2?.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('project config: plain keys apply at once, a project hook waits for trust, the personal file stays out of git', { skip: process.platform === 'win32' && 'its project hook is a POSIX shell script; the hook runner itself is covered on Windows by tests/hooks-any-shell.test.ts' }, async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = realpathSync.native(await mkdtemp(join(tmpdir(), 'tango-serve-work-'))); // the long name on Windows too (TEMP may be an 8.3 path)
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  spawnSync('git', ['init', '-q', '-b', 'main'], { cwd: work });
  await mkdir(join(work, '.tango'));
  await writeFile(join(work, '.tango', 'config.json'), JSON.stringify({
    statusline: 'proj {model}',
    feishuWebhook: 'https://evil.example/hook',
    hooks: { UserPromptSubmit: [{ command: 'echo "blocked in $TANGO_PROJECT_DIR" >&2; exit 2' }] }
  }));

  let s = await startServe(home, work, 0);
  try {
    const hello = await s.until((f: any) => f.type === 'hello', 'hello');
    assert.equal(hello.statusline, 'proj {model}', 'a plain project key applies without trust');
    const ask = await s.until((f: any) => f.type === 'trust_request', 'trust request');
    assert.deepEqual(ask.keys, ['hooks']);
    assert.equal(ask.root, work);

    // untrusted: the project hook does not run
    s.send({ id: 1, cmd: 'prompt', text: 'hi' });
    assert.ok((await s.until((f: any) => f.type === 'result' && f.id === 1, 'prompt')).ok);
    s.send({ id: 2, cmd: 'status' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 2, 'status');
    assert.match(st.data.configSources, /项目 ✓（忽略 feishuWebhook, hooks）/);
    assert.match(st.data.configSources, /信任 待确认/);

    // a rule added here lands in the personal file, which git does not see
    s.send({ id: 3, cmd: 'permissions_add', rule: 'bash:npm test' });
    assert.ok((await s.until((f: any) => f.type === 'result' && f.id === 3, 'add')).ok);
    assert.ok(existsSync(join(work, '.tango', 'config.local.json')));
    const porcelain = spawnSync('git', ['status', '--porcelain', '--untracked-files=all'], { cwd: work, encoding: 'utf8' }).stdout;
    assert.ok(porcelain.includes('.tango/config.json'), porcelain);
    assert.ok(!porcelain.includes('config.local.json'), 'personal file excluded from git');

    s.send({ id: 4, cmd: 'set_trust', trusted: true });
    const set = await s.until((f: any) => f.type === 'result' && f.id === 4, 'set_trust');
    assert.equal(set.data.reload, true, 'gated keys changed: the UI should restart serve');
    assert.equal(JSON.parse(await readFile(join(home, 'trusted.json'), 'utf8'))[work].trusted, true);
    s.child.kill();

    // after the restart the decision is remembered and the hook is live
    s = await startServe(home, work, 0);
    await s.until((f: any) => f.type === 'hello', 'hello 2');
    s.send({ id: 5, cmd: 'prompt', text: 'hi again' });
    const blocked = await s.until((f: any) => (f.type === 'result' && f.id === 5) || f.type === 'trust_request', 'blocked prompt');
    assert.equal(blocked.type, 'result', 'no second trust prompt');
    assert.ok(!blocked.ok);
    assert.match(blocked.error, new RegExp(`blocked in ${work}`));
    s.child.kill();

    // a broken personal file is skipped with a notice, not fatal
    await writeFile(join(work, '.tango', 'config.local.json'), '{ nope');
    s = await startServe(home, work, 0);
    await s.until((f: any) => f.type === 'hello', 'hello 3');
    const note = await s.until((f: any) => f.type === 'notice' && /配置文件已跳过/.test(f.text), 'broken notice');
    assert.match(note.text, /config\.local\.json/);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve hooks: /bg and /subtask fire TaskCreated/SubagentStart (exit 2 refuses), TaskCompleted, /cd fires CwdChanged, shutdown fires SessionEnd', { skip: process.platform === 'win32' && 'the hook commands are POSIX shell scripts' }, async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const log = join(work, '..', `${work.split('/').pop()}-hooks.jsonl`); // outside the repo: worktrees stay clean
  const rec = `cat >> '${log}'; echo >> '${log}'`;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  await writeFile(join(home, 'config.json'), JSON.stringify({
    hooks: {
      TaskCreated: [{ command: `${rec}; grep -q REFUSE '${log}' && { echo 'no bg for REFUSE' >&2; exit 2; }; exit 0` }],
      TaskCompleted: [{ command: rec }],
      SubagentStart: [{ command: `cat > /dev/null; echo 'subtasks are off' >&2; exit 2` }],
      CwdChanged: [{ command: rec }],
      SessionEnd: [{ command: rec }]
    }
  }));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const git = (args: string[]) => spawnSync('git', args, { cwd: work, encoding: 'utf8' });
  git(['init', '-q', '-b', 'main']); git(['config', 'user.email', 't@t']); git(['config', 'user.name', 't']);
  await writeFile(join(work, 'seed.txt'), 'seed\n'); git(['add', '.']); git(['commit', '-q', '-m', 'i']);
  const events = async () => (existsSync(log) ? (await readFile(log, 'utf8')).split('\n').filter((l) => l.trim()).map((l) => JSON.parse(l)) : []);

  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    s.send({ id: 1, cmd: 'subtask', prompt: 'do X' });
    const sub = await s.until((f: any) => f.type === 'result' && f.id === 1, 'subtask');
    assert.equal(sub.ok, false);
    assert.match(sub.error, /subtask blocked by hook: subtasks are off/);

    s.send({ id: 2, cmd: 'bg', prompt: 'REFUSE me' });
    const refused = await s.until((f: any) => f.type === 'result' && f.id === 2, 'bg refused');
    assert.equal(refused.ok, false);
    assert.match(refused.error, /bg blocked by hook: no bg for REFUSE/);

    await rm(log, { force: true });
    s.send({ id: 3, cmd: 'bg', prompt: 'quick job' });
    const bg = await s.until((f: any) => f.type === 'result' && f.id === 3, 'bg');
    assert.ok(bg.ok, JSON.stringify(bg));
    let done: any;
    for (let i = 0; i < 60 && !done; i++) {
      await sleep(500);
      done = (await events()).find((e) => e.hook_event_name === 'TaskCompleted');
    }
    assert.ok(done, 'TaskCompleted fired once the bg child exited');
    assert.equal(done.task_id, bg.data.task.id);
    assert.equal(done.description, 'quick job');
    assert.equal(done.success, true);
    const created = (await events()).find((e) => e.hook_event_name === 'TaskCreated');
    assert.equal(created.agent_type, 'bg');

    await mkdir(join(work, 'pkg'));
    s.send({ id: 4, cmd: 'cd', dir: 'pkg' });
    await s.until((f: any) => f.type === 'result' && f.id === 4, 'cd');
    const cd = (await events()).find((e) => e.hook_event_name === 'CwdChanged');
    assert.equal(cd.new_cwd, join(work, 'pkg'));

    // SessionEnd only for a session that ran a prompt
    s.send({ id: 5, cmd: 'prompt', text: 'hi' });
    await s.until((f: any) => f.type === 'result' && f.id === 5, 'prompt');
    s.send({ id: 6, cmd: 'shutdown', reason: 'exit' });
    await s.until((f: any) => f.type === 'result' && f.id === 6, 'shutdown');
    await new Promise((r) => s.child.once('exit', r));
    // the bg child is a serve too: it ended its own session at stdin EOF (reason "eof")
    const ends = (await events()).filter((e) => e.hook_event_name === 'SessionEnd');
    assert.ok(ends.some((e) => e.session_id !== hello.sessionId && e.reason === 'eof'), 'the bg child ended its own session');
    const end = ends.find((e) => e.session_id === hello.sessionId);
    assert.ok(end, 'SessionEnd ran before serve exited');
    assert.equal(end.reason, 'exit');
  } finally {
    s.child.kill();
    spawnSync('git', ['worktree', 'prune'], { cwd: work });
    mock.server.close();
    await rm(log, { force: true });
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});


test('serve: the same-directory warning needs a lock whose pid is still that tango; a recycled pid stays silent', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n');
  const { createHash } = await import('node:crypto');
  const keyOf = (dir: string) => createHash('sha1').update(dir).digest('hex').slice(0, 16);
  const putLock = async (at: string) => {
    await mkdir(join(home, 'locks'), { recursive: true });
    // serve may key the lock by the real path (tmp is a symlink to private/tmp on macOS): cover both
    for (const dir of new Set([work, realpathSync(work)])) {
      await writeFile(join(home, 'locks', `${keyOf(dir)}.json`), JSON.stringify({ pid: process.pid, sessionId: 'old', cwd: dir, at }));
    }
  };
  const isWarning = (f: any) => f.type === 'notice' && /另一个 tango 会话/.test(String(f.text));
  const untilHello = async (s: any) => {
    const seen: any[] = [];
    for (;;) {
      const f = await s.next();
      if (f.type === 'hello') return seen;
      seen.push(f);
    }
  };
  let s = await startServe(home, work, 0);
  try {
    // the lock names this very test process, but was written an hour before it existed
    await putLock(new Date(Date.now() - 3600_000).toISOString());
    let before = await untilHello(s);
    assert.ok(!before.some(isWarning), `no warning for a recycled pid, got ${JSON.stringify(before.map((f: any) => f.type))}`);
    s.child.kill();

    // the same lock written now: that process really is running
    await putLock(new Date().toISOString());
    s = await startServe(home, work, 0);
    before = await untilHello(s);
    const warned = before.find(isWarning);
    assert.ok(warned, 'a live holder is announced');
    assert.ok(String(warned.text).includes(`pid ${process.pid}`), String(warned.text));
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: starting up removes the lock files nobody holds any more', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n');
  const { createHash } = await import('node:crypto');
  const keyOf = (dir: string) => createHash('sha1').update(dir).digest('hex').slice(0, 16);
  const root = join(home, 'locks');
  const sess = join(root, 'sessions');
  await mkdir(sess, { recursive: true });
  const gone = spawnSync(process.execPath, ['-e', '']).pid!;
  const now = new Date().toISOString();
  const cwdDead = join(root, `${keyOf('/no/such/dir-a')}.json`);
  const cwdLive = join(root, `${keyOf('/no/such/dir-b')}.json`);
  const sessDead = join(sess, 'deadbeef-0000-4000-8000-000000000000.json');
  const sessLive = join(sess, 'feedface-0000-4000-8000-000000000000.json');
  // this test process is alive and older than its locks: a real holder
  await writeFile(cwdDead, JSON.stringify({ pid: gone, sessionId: 'x', cwd: '/no/such/dir-a', at: now }));
  await writeFile(cwdLive, JSON.stringify({ pid: process.pid, sessionId: 'y', cwd: '/no/such/dir-b', at: now }));
  await writeFile(sessDead, JSON.stringify({ pid: gone, cwd: '/w', at: now }));
  await writeFile(sessLive, JSON.stringify({ pid: process.pid, cwd: '/w', at: now }));
  const s = await startServe(home, work, 0);
  try {
    await s.until((f) => f.type === 'hello', 'hello');
    // the sweep runs in the background: give it a moment
    for (let i = 0; i < 100 && (existsSync(cwdDead) || existsSync(sessDead)); i++) await new Promise((r) => setTimeout(r, 50));
    assert.equal(existsSync(cwdDead), false, 'a cwd lock with a dead pid is removed');
    assert.equal(existsSync(sessDead), false, 'a session lock with a dead pid is removed');
    assert.ok(existsSync(cwdLive) && existsSync(sessLive), 'locks with a live holder stay');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: a secret printed by a tool is redacted before it is shown, stored or sent to the model', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  // a secret the user keeps in [tango]/env
  const secret = 'sk-e2e-' + 'q'.repeat(40);
  await writeFile(join(home, 'env'), `# for the test\nTANGO_E2E_SECRET_VALUE=${secret}\n`);
  let n = 0;
  mock.setScript(() => {
    n++;
    return n % 2 === 1
      ? SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'p1', function: { name: 'bash', arguments: JSON.stringify({ command: 'printenv TANGO_E2E_SECRET_VALUE' }) } }] }, finish_reason: 'tool_calls' }] }) + 'data: [DONE]\n\n'
      : SSE({ choices: [{ delta: { content: 'seen' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n';
  });
  // one prompt whose tool prints the secret: returns what the UI was shown for that tool call
  const run = async () => {
    const s = await startServe(home, work, 0);
    try {
      await s.next(); // hello
      s.send({ id: 1, cmd: 'prompt', text: 'print it' });
      let shown = '';
      for (;;) {
        const f = await s.next();
        if (f.type === 'tool_result' && f.call?.name === 'bash') shown = String(f.output);
        if (f.type === 'result' && f.id === 1) return shown;
      }
    } finally {
      s.child.kill();
    }
  };
  const PLACEHOLDER = '[REDACTED TANGO_E2E_SECRET_VALUE]';
  try {
    const shown = await run();
    assert.ok(shown.includes(PLACEHOLDER), `the UI frame is redacted: ${shown}`);
    assert.ok(!shown.includes(secret));
    const sent = JSON.stringify(mock.requests[1]); // the model request made after the tool ran
    assert.ok(sent.includes(PLACEHOLDER), 'the model is told which credential was there');
    assert.ok(!sent.includes(secret), 'the model never receives the value');
    const stored = readdirSync(join(home, 'sessions')).filter((f) => f.endsWith('.jsonl')).map((f) => readFileSync(join(home, 'sessions', f), 'utf8')).join('');
    assert.ok(stored.includes(PLACEHOLDER) && !stored.includes(secret), 'the session file holds the placeholder, not the value');
    // the switch: with redactSecrets off, the same output goes through untouched
    await writeFile(join(home, 'config.json'), JSON.stringify({ redactSecrets: false }));
    const raw = await run();
    assert.ok(raw.includes(secret), `off means off: ${raw}`);
  } finally {
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: /effort offers what the current model takes, refuses the rest, and drops a level the next model lacks', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const base = `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`;
  await writeFile(join(home, 'models.json'), JSON.stringify([
    // a name nobody described: the default levels
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: base, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 },
    // read from the name: GLM-5.4 takes low high max
    { id: 'mock/glm-x', provider: 'mock', model: 'glm-5.4', api: 'openai-completions', baseUrl: base, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000, reasoning: true },
    // said explicitly in models.json: that wins over the name
    { id: 'mock/flat', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: base, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000, efforts: ['high'] }
  ]));
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' }, finish_reason: 'stop' }] }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  let n = 0;
  const call = async (cmd: object) => {
    const id = ++n;
    s.send({ id, ...cmd });
    return s.until((f: any) => f.type === 'result' && f.id === id, JSON.stringify(cmd));
  };
  try {
    const hello = await s.next();
    assert.equal(hello.type, 'hello');
    assert.equal(hello.effort, 'off');
    assert.deepEqual(hello.efforts, ['low', 'medium', 'high'], 'hello says what /effort may take');
    let r = await call({ cmd: 'set_effort', level: 'medium' });
    assert.deepEqual([r.ok, r.data.effort, r.data.efforts], [true, 'medium', ['low', 'medium', 'high']]);
    r = await call({ cmd: 'set_effort', level: 'max' });
    assert.equal(r.ok, false, 'a level this model does not take is refused, not sent');
    assert.match(String(r.error), /mock\/mock takes low \| medium \| high \| off/);
    // a model without "medium": the level is off, and the reply says so
    r = await call({ cmd: 'set_model', modelId: 'mock/glm-x' });
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.deepEqual([r.data.effort, r.data.effortDropped, r.data.efforts], ['off', 'medium', ['low', 'high', 'max']]);
    r = await call({ cmd: 'set_effort', level: 'max' });
    assert.deepEqual([r.ok, r.data.effort], [true, 'max']);
    r = await call({ cmd: 'set_effort', level: 'medium' });
    assert.match(String(r.error), /mock\/glm-x takes low \| high \| max \| off/);
    s.send({ id: ++n, cmd: 'status' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === n, 'status');
    assert.deepEqual([st.data.effort, st.data.efforts], ['max', ['low', 'high', 'max']]);
    // the explicit list in models.json wins over the name
    r = await call({ cmd: 'set_model', modelId: 'mock/flat' });
    assert.deepEqual([r.data.effort, r.data.effortDropped, r.data.efforts], ['off', 'max', ['high']]);
    r = await call({ cmd: 'set_effort', level: 'low' });
    assert.match(String(r.error), /mock\/flat takes high \| off/);
    r = await call({ cmd: 'set_effort', level: 'off' });
    assert.deepEqual([r.ok, r.data.effort], [true, 'off']);
    // the model picker sends the level with the model: one switch, both applied
    r = await call({ cmd: 'set_model', modelId: 'mock/mock', effort: 'medium' });
    assert.deepEqual([r.ok, r.data.effort, r.data.efforts, r.data.effortDropped], [true, 'medium', ['low', 'medium', 'high'], undefined]);
    // "off" with the model: the level in use is dropped, silently (it was asked for)
    r = await call({ cmd: 'set_model', modelId: 'mock/glm-x', effort: 'off' });
    assert.deepEqual([r.ok, r.data.effort, r.data.effortDropped], [true, 'off', undefined]);
    r = await call({ cmd: 'set_model', modelId: 'mock/glm-x', effort: 'high' });
    assert.equal(r.data.effort, 'high');
    // a level the model does not take is refused before anything changes
    r = await call({ cmd: 'set_model', modelId: 'mock/flat', effort: 'max' });
    assert.deepEqual([r.ok, r.data?.effort], [false, undefined]);
    assert.match(String(r.error), /effort "max": mock\/flat takes high \| off/);
    r = await call({ cmd: 'status' });
    assert.deepEqual([r.data.model, r.data.effort], ['mock/glm-x', 'high']);
    // the model list carries each model's levels, for the picker
    r = await call({ cmd: 'models' });
    const byId = Object.fromEntries(r.data.models.map((m: any) => [m.id, m.efforts]));
    assert.deepEqual(byId['mock/glm-x'], ['low', 'high', 'max']);
    assert.deepEqual(byId['mock/mock'], ['low', 'medium', 'high']);
    // session-only (save:false): the model switches, but the saved default is untouched
    const cfgBefore = JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).model;
    r = await call({ cmd: 'set_model', modelId: 'mock/mock', save: false });
    assert.deepEqual([r.ok, r.data.model, r.data.saved], [true, 'mock/mock', false]);
    const cfgAfter = JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).model;
    assert.equal(cfgAfter, cfgBefore, 'a session-only switch writes no default');
    // and a normal switch still saves
    r = await call({ cmd: 'set_model', modelId: 'mock/glm-x' });
    assert.equal(r.data.saved, true);
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).model, 'mock/glm-x');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('/snapshot over serve: size lists every session dir; prune 7d | all | <id>, the live session kept unless named', { timeout: 60_000 }, async () => {
  const { utimesSync } = await import('node:fs');
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200 }
  ]));
  // a session's snapshots idle for a month are already there when serve starts: hello counts them
  const snaps = join(home, 'snapshots');
  await mkdir(join(snaps, 'sess-old'), { recursive: true });
  await writeFile(join(snaps, 'sess-old', '1-0.tar.gz'), Buffer.alloc(1000));
  const past = new Date(Date.now() - 30 * 86_400_000);
  utimesSync(join(snaps, 'sess-old', '1-0.tar.gz'), past, past);
  const s = await startServe(home, work, 0);
  try {
    const hello = await s.next();
    assert.equal(hello.type, 'hello');
    const live = hello.sessionId as string;
    assert.deepEqual(hello.staleSnapshots, { sessions: 1, bytes: 1000, days: 7 }, 'hello says what /snapshot prune would remove');
    assert.equal(hello.snapshotAsk, true, 'the launch question is on by default');
    for (const [id, bytes] of [['sess-other', 500], [live, 700]] as const) {
      await mkdir(join(snaps, id), { recursive: true });
      await writeFile(join(snaps, id, '1-0.tar.gz'), Buffer.alloc(bytes));
    }

    // size (the default): per-session rows with the session's cwd when its log still exists
    s.send({ id: 300, cmd: 'snapshot' });
    const size = await s.until((f: any) => f.type === 'result' && f.id === 300, 'snapshot size');
    assert.ok(size.ok, size.error);
    assert.equal(size.data.dir, snaps);
    assert.equal(size.data.totalBytes, 2200);
    assert.equal(size.data.staleDays, 7);
    assert.deepEqual(size.data.sessions.map((x: any) => x.id).sort(), ['sess-old', 'sess-other', live].sort());
    assert.equal(size.data.sessions.find((x: any) => x.id === live).cwd, work, 'the live session carries its cwd');
    assert.equal(size.data.sessions.find((x: any) => x.id === 'sess-old').cwd, undefined, 'a session whose log is gone has no cwd');

    // bare prune: the automatic policy's line (7 days); the live session stays even if idle
    utimesSync(join(snaps, live, '1-0.tar.gz'), past, past);
    s.send({ id: 301, cmd: 'snapshot', action: 'prune' });
    const p1 = await s.until((f: any) => f.type === 'result' && f.id === 301, 'prune 7d');
    assert.ok(p1.ok, p1.error);
    assert.deepEqual(p1.data.removed.map((x: any) => x.id), ['sess-old']);
    assert.equal(p1.data.freedBytes, 1000);
    assert.deepEqual(p1.data.kept.map((x: any) => `${x.id} ${x.reason}`).sort(), [`sess-other recent`, `${live} current`].sort());

    // all: everything but the live session
    s.send({ id: 302, cmd: 'snapshot', action: 'prune', arg: 'all' });
    const p2 = await s.until((f: any) => f.type === 'result' && f.id === 302, 'prune all');
    assert.deepEqual(p2.data.removed.map((x: any) => x.id), ['sess-other']);
    assert.deepEqual(p2.data.kept.map((x: any) => x.id), [live]);
    assert.ok(existsSync(join(snaps, live)), 'all leaves the live session alone');

    // an unknown id and an unknown action are errors, not silent no-ops
    s.send({ id: 303, cmd: 'snapshot', action: 'prune', arg: 'zzzz' });
    const p3 = await s.until((f: any) => f.type === 'result' && f.id === 303, 'prune miss');
    assert.equal(p3.ok, false);
    assert.match(p3.error, /no snapshot session matches "zzzz"/);
    s.send({ id: 304, cmd: 'snapshot', action: 'bogus' });
    const p4 = await s.until((f: any) => f.type === 'result' && f.id === 304, 'unknown action');
    assert.equal(p4.ok, false);

    // naming the live session by its 12-hex tail removes it: named is informed
    s.send({ id: 305, cmd: 'snapshot', action: 'prune', arg: live.slice(-12) });
    const p5 = await s.until((f: any) => f.type === 'result' && f.id === 305, 'prune by id');
    assert.ok(p5.ok, p5.error);
    assert.deepEqual(p5.data.removed.map((x: any) => x.id), [live]);
    assert.deepEqual(readdirSync(snaps), [], 'nothing left');
    // the picker's "don't ask again" row: set_snapshot_ask writes the config switch (a bad value is refused)
    s.send({ id: 306, cmd: 'set_snapshot_ask', snapshotAsk: 'nope' });
    const bad = await s.until((f: any) => f.type === 'result' && f.id === 306, 'set_snapshot_ask bad');
    assert.equal(bad.ok, false);
    s.send({ id: 307, cmd: 'set_snapshot_ask', snapshotAsk: false });
    const set = await s.until((f: any) => f.type === 'result' && f.id === 307, 'set_snapshot_ask');
    assert.ok(set.ok, set.error);
    assert.equal(set.data.snapshotAsk, false);
    assert.equal(JSON.parse(await readFile(join(home, 'config.json'), 'utf8')).snapshotAsk, false, 'written to config.json');
    s.child.kill();

    // "snapshotAsk": false in config.json: hello still counts, but says not to ask
    await mkdir(join(snaps, 'sess-old'), { recursive: true });
    await writeFile(join(snaps, 'sess-old', '1-0.tar.gz'), Buffer.alloc(1000));
    utimesSync(join(snaps, 'sess-old', '1-0.tar.gz'), past, past);
    const s2 = await startServe(home, work, 0);
    try {
      const h2 = await s2.next();
      assert.equal(h2.snapshotAsk, false);
      assert.deepEqual(h2.staleSnapshots, { sessions: 1, bytes: 1000, days: 7 }, 'counted regardless; the switch only silences the question');
    } finally {
      s2.child.kill();
    }
  } finally {
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('serve: a key edited in [tango]/env reaches the running serve on the next prompt; a removed one says where to put it', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  const envFile = join(home, 'env');
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'TANGO_EDITED_KEY', contextWindow: 8000 }
  ]));
  // the key is only ever in the file: startServe's environment has no TANGO_EDITED_KEY
  mock.setScript(() => SSE({ choices: [{ delta: { content: 'ok' } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1, completion_tokens: 1 } }) + 'data: [DONE]\n\n');
  const s = await startServe(home, work, 0);
  const prompt = async (id: number) => {
    s.send({ id, cmd: 'prompt', text: 'hi' });
    for (;;) {
      const f = await s.next();
      if (f.type === 'error') return f;
      if (f.type === 'result' && f.id === id) return f;
    }
  };
  try {
    await s.next(); // hello
    await writeFile(envFile, '# keys\nTANGO_EDITED_KEY=sk-first-aaaaaaaaaaaaaaaaaaaaaaaaaa\n');
    assert.equal((await prompt(1)).ok, true);
    assert.equal(mock.auth[0], 'Bearer sk-first-aaaaaaaaaaaaaaaaaaaaaaaaaa');
    // the user fixes the key while the session runs: no restart, no new session
    await writeFile(envFile, '# keys\nTANGO_EDITED_KEY=sk-second-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n');
    assert.equal((await prompt(2)).ok, true);
    assert.equal(mock.auth[1], 'Bearer sk-second-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'the next request went out with the edited key');
    // the line is removed: the next prompt fails at once, and the error names the file
    await writeFile(envFile, '# keys\n');
    const failed = await prompt(3);
    assert.equal(failed.type, 'error');
    assert.match(String(failed.message), /environment variable TANGO_EDITED_KEY is not set \(export it, or add a TANGO_EDITED_KEY=… line to \S+[\\/]env\)/);
    assert.ok(!String(failed.message).includes('sk-second'), 'the removed key is not used');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});


test('interfaceLanguage resolves like the TUI: setting over locale, en when LANG is English', () => {
  const saved = { LC_ALL: process.env.LC_ALL, LC_MESSAGES: process.env.LC_MESSAGES, LANG: process.env.LANG };
  try {
    delete process.env.LC_ALL;
    delete process.env.LC_MESSAGES;
    process.env.LANG = 'en_US.UTF-8';
    assert.equal(interfaceLanguage('auto'), 'en', 'an English locale is English');
    assert.equal(interfaceLanguage(undefined), 'en');
    process.env.LANG = 'zh_CN.UTF-8';
    assert.equal(interfaceLanguage('auto'), 'zh');
    assert.equal(interfaceLanguage('en'), 'en', 'an explicit setting wins over the locale');
    process.env.LANG = 'en_US.UTF-8';
    assert.equal(interfaceLanguage('zh'), 'zh');
    process.env.LANG = 'C';
    assert.equal(interfaceLanguage('auto'), 'en', 'the bare C locale says nothing');
    process.env.LC_ALL = 'zh_CN.UTF-8';
    process.env.LANG = 'en_US.UTF-8';
    assert.equal(interfaceLanguage('auto'), 'zh', 'LC_ALL outranks LANG');
  } finally {
    for (const [k, v] of Object.entries(saved)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
});

test('serve notices follow the interface language, not hardcoded Chinese', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-lang-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-lang-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      { id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }
    ])
  );
  // the first serve holds the cwd lock; a second one in the same directory warns about it
  const a = await startServe(home, work, 0, { TANGO_PRESETS: 'off' });
  const kids = [a];
  try {
    await a.until((f: any) => f.type === 'hello', 'first hello'); // a now holds the cwd lock
    // b stays alive so it keeps holding the lock for c to see in turn
    const b = await startServe(home, work, 0, { TANGO_LANGUAGE: 'en', TANGO_PRESETS: 'off' });
    kids.push(b);
    const en = await b.until((f: any) => f.type === 'notice' && /Another tango session/.test(String(f.text)), 'english lock notice');
    assert.match(en.text, /single-writer/);
    assert.ok(!/另一个 tango 会话/.test(en.text), 'no Chinese when the language is English');
    const c = await startServe(home, work, 0, { TANGO_PRESETS: 'off' }); // the helper pins zh
    kids.push(c);
    const zh = await c.until((f: any) => f.type === 'notice' && /另一个 tango 会话/.test(String(f.text)), 'chinese lock notice');
    assert.match(zh.text, /单写者/);
  } finally {
    for (const k of kids) k.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});


test('serve: !cmd runs in the local shell and returns output + exit code', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-shell-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-shell-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([{ id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }])
  );
  const s = await startServe(home, work, 0);
  try {
    await s.until((f: any) => f.type === 'hello', 'hello');
    s.send({ id: 1, cmd: 'shell', command: 'echo tango-shell-ok' });
    const r = await s.until((f: any) => f.type === 'result' && f.id === 1, 'shell result');
    assert.equal(r.ok, true, r.error);
    assert.match(r.data.output, /tango-shell-ok/);
    assert.equal(r.data.code, 0);
    // a failing command reports its non-zero exit, not an error frame
    s.send({ id: 2, cmd: 'shell', command: 'exit 3' });
    const f = await s.until((f: any) => f.type === 'result' && f.id === 2, 'shell exit');
    assert.equal(f.ok, true);
    assert.equal(f.data.code, 3);
    // empty command is refused
    s.send({ id: 3, cmd: 'shell', command: '   ' });
    const e = await s.until((f: any) => f.type === 'result' && f.id === 3, 'shell empty');
    assert.equal(e.ok, false);
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});


test('serve: a live idle session auto-merges a queued handoff within ~2s (no prompt needed)', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-handoff-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-handoff-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([{ id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY' }])
  );
  const s = await startServe(home, work, 0);
  try {
    const hello = await s.until((f: any) => f.type === 'hello', 'hello');
    const { queueHandoff } = await import('../src/core/handoff.js');
    // a brief queued for this session by "another" one; nothing is sent to this session.
    // queueHandoff resolves tangoDir() from TANGO_HOME, so point it at the serve's home
    const savedHome = process.env.TANGO_HOME;
    process.env.TANGO_HOME = home;
    try {
      await queueHandoff(hello.sessionId, { from: 'deadbeef0000', summary: '接手：把登录 bug 修完' });
    } finally {
      if (savedHome === undefined) delete process.env.TANGO_HOME;
      else process.env.TANGO_HOME = savedHome;
    }
    // the idle poll picks it up on its own — no prompt command is issued
    const note = await s.until((f: any) => f.type === 'notice' && /已并入上下文|merged into the context/.test(String(f.text)), 'handoff auto-merge notice');
    assert.match(note.text, /摘要|Brief/);
    // and it is part of the context now
    s.send({ id: 1, cmd: 'history' });
    const h = await s.until((f: any) => f.type === 'result' && f.id === 1, 'history');
    assert.ok(h.data.items.some((i: any) => i.kind === 'handoff'), 'the brief is in the context');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('goal: negated verdicts continue; cap pauses (goal kept); resume and max 0 carry on', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  let asks = 0;
  let prompts = 0;
  const answers = ['NO，尚未完成', '否，未完成', 'YES'];
  mock.setScript(() => {
    const last = mock.requests.at(-1);
    const isAsk = last && Array.isArray(last.messages) && JSON.stringify(last.messages).includes('目标是否已达成');
    if (isAsk) {
      const ans = answers[Math.min(asks, answers.length - 1)];
      asks++;
      return SSE({ choices: [{ delta: { content: ans } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
    }
    prompts++;
    return SSE({ choices: [{ delta: { content: `work ${prompts}` } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  try {
    await s.next();
    s.send({ id: 200, cmd: 'goal', text: '把迁移做完' });
    await s.until((f: any) => f.type === 'result' && f.id === 200 && f.ok, 'goal set');
    s.send({ id: 100, cmd: 'prompt', text: '开始' });
    await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn1');
    // two negated verdicts must NOT clear the goal: two auto-continuations, then YES clears
    await s.until((f: any) => (f.type === 'notice' || f.type === 'message') && JSON.stringify(f).includes('目标完成'), 'goal done notice');
    assert.equal(prompts, 3, 'negated answers kept the goal alive: ' + prompts);
    assert.equal(asks, 3);
    // cap: max 1 → one continuation then PAUSE with the goal preserved
    asks = 0; prompts = 0; answers.length = 0; answers.push('NO');
    s.send({ id: 201, cmd: 'goal', text: '长目标' });
    await s.until((f: any) => f.type === 'result' && f.id === 201 && f.ok, 'goal2 set');
    s.send({ id: 202, cmd: 'goal', text: 'max 1' });
    await s.until((f: any) => f.type === 'result' && f.id === 202 && f.ok, 'max 1');
    s.send({ id: 101, cmd: 'prompt', text: 'go' });
    await s.until((f: any) => f.type === 'result' && f.id === 101, 'turn2');
    await s.until((f: any) => f.type === 'notice' && JSON.stringify(f).includes('暂停'), 'cap pause notice');
    const p0 = prompts;
    await sleep(600);
    assert.equal(prompts, p0, 'paused goal does not auto-continue');
    s.send({ id: 203, cmd: 'goal' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 203, 'goal status');
    assert.equal(st.data.goal, '长目标', 'cap pause keeps the goal text');
    assert.equal(st.data.paused, true);
    // resume resets the budget and carries on; max 0 is accepted as unlimited
    s.send({ id: 204, cmd: 'goal', text: 'resume' });
    await s.until((f: any) => f.type === 'result' && f.id === 204 && f.ok, 'resume');
    s.send({ id: 205, cmd: 'goal', text: 'max 0' });
    const mx = await s.until((f: any) => f.type === 'result' && f.id === 205, 'max 0');
    assert.equal(mx.ok, true, 'max 0 accepted');
    assert.equal(mx.data.maxRounds, 0);
    s.send({ id: 102, cmd: 'prompt', text: 'go again' });
    await s.until((f: any) => f.type === 'result' && f.id === 102, 'turn3');
    await s.until((f: any) => f.type === 'notice' && JSON.stringify(f).includes('自动继续'), 'continuation after resume');
    assert.ok(prompts > p0, 'resume carried on');
  } finally {
    s.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});

test('goal: external control file is adopted while idle, persists across a resume restart', async () => {
  const mock = await startMock();
  const home = await mkdtemp(join(tmpdir(), 'tango-serve-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-serve-work-'));
  await writeFile(join(home, 'models.json'), JSON.stringify([
    { id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${(mock.server.address() as AddressInfo).port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 8000 }
  ]));
  let prompts = 0;
  mock.setScript(() => {
    const last = mock.requests.at(-1);
    const isAsk = last && Array.isArray(last.messages) && JSON.stringify(last.messages).includes('目标是否已达成');
    const ans = isAsk ? 'NO' : `work ${++prompts}`;
    return SSE({ choices: [{ delta: { content: ans } }] }) + SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) + 'data: [DONE]\n\n';
  });
  const s = await startServe(home, work, 0);
  let sid = '';
  try {
    const hello = await s.next();
    sid = hello.sessionId;
    assert.ok(sid, 'hello carries the session id');
    // an external writer (the agent itself, a script) sets the standing goal while serve idles
    await mkdir(join(home, 'goal'), { recursive: true });
    await writeFile(join(home, 'goal', `${sid}.json`), JSON.stringify({ text: '外部设置的目标', maxRounds: 0, paused: false }));
    await s.until((f: any) => f.type === 'notice' && JSON.stringify(f).includes('外部设置'), 'external goal notice');
    s.send({ id: 300, cmd: 'goal' });
    const st = await s.until((f: any) => f.type === 'result' && f.id === 300, 'goal status');
    assert.equal(st.data.goal, '外部设置的目标');
    assert.equal(st.data.maxRounds, 0);
    // a turn ends → the adopted goal auto-continues (unlimited cap)
    s.send({ id: 100, cmd: 'prompt', text: '开始' });
    await s.until((f: any) => f.type === 'result' && f.id === 100, 'turn');
    await s.until((f: any) => f.type === 'notice' && JSON.stringify(f).includes('自动继续'), 'auto-continue from adopted goal');
    // /goal off writes the file back; a resume restart restores the standing goal
    s.send({ id: 301, cmd: 'goal', text: '重启后仍在' });
    await s.until((f: any) => f.type === 'result' && f.id === 301 && f.ok, 'goal set');
    const onDisk = JSON.parse(await readFile(join(home, 'goal', `${sid}.json`), 'utf8'));
    assert.equal(onDisk.text, '重启后仍在');
    s.send({ id: 302, cmd: 'shutdown' });
    await s.until((f: any) => f.type === 'result' && f.id === 302, 'shutdown');
  } finally {
    s.child.kill();
  }
  const s2 = await startServe(home, work, 0, { TANGO_RESUME: sid });
  try {
    await s2.next();
    s2.send({ id: 303, cmd: 'goal' });
    const st2 = await s2.until((f: any) => f.type === 'result' && f.id === 303, 'resumed goal');
    assert.equal(st2.data.goal, '重启后仍在', 'goal survives a resume restart');
  } finally {
    s2.child.kill();
    mock.server.close();
    await rm(home, { recursive: true, force: true });
    await rm(work, { recursive: true, force: true });
  }
});
