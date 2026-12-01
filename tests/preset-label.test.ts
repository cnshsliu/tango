import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import type { AddressInfo } from 'node:net';

/**
 * A preset prompt's display label: sent with the prompt, stored on the session entry,
 * replayed with the history — the model always receives the full text.
 */

const chunk = (delta: object, finish: string | null = null) =>
  `data: ${JSON.stringify({ choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
const GO_AHEAD =
  '(Go ahead) Do what you proposed in your last reply. Start now, work through it, and report the result briefly, in the language the user writes in.';

test('serve: a prompt display label is stored and replays with history', async () => {
  const requests: any[] = [];
  const model = createServer((req, res) => {
    let raw = '';
    req.on('data', (d) => (raw += d));
    req.on('end', () => {
      requests.push(JSON.parse(raw));
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(chunk({ content: '做完了' }));
      res.write(chunk({}, 'stop'));
      res.write(`data: ${JSON.stringify({ choices: [], usage: { prompt_tokens: 5, completion_tokens: 2 } })}\n\n`);
      res.end('data: [DONE]\n\n');
    });
  });
  await new Promise<void>((r) => model.listen(0, '127.0.0.1', r));
  const port = (model.address() as AddressInfo).port;
  const home = await mkdtemp(join(tmpdir(), 'tango-label-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-label-work-'));
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([{ id: 'mock/mock', provider: 'mock', model: 'm', api: 'openai-completions', baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'k' }])
  );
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
    await new Promise<void>((resolve) => {
      const on = (f: any) => f.type === 'hello' && resolve();
      waiters.push(on);
      setTimeout(() => waiters.splice(waiters.indexOf(on), 1), 15_000);
    });

    send(1, 'prompt', { text: GO_AHEAD, display: '去做' });
    const r = await result(1);
    assert.equal(r.ok, true, r.error);
    // the model got the full text
    assert.ok(JSON.stringify(requests[0]).includes('in the language the user writes in'), 'full prompt sent');
    // the session entry carries the label
    const sessions = await readdir(join(home, 'sessions'));
    assert.equal(sessions.length, 1);
    const log = await readFile(join(home, 'sessions', sessions[0]), 'utf8');
    const entry = log.split('\n').filter(Boolean).map((l) => JSON.parse(l)).find((e: any) => e.kind === 'message' && e.message.role === 'user' && e.message.content.some((b: any) => b.text === GO_AHEAD));
    assert.equal(entry.display, '去做', 'label stored on the entry');
    // history replays it
    send(2, 'history');
    const h = await result(2);
    const user = h.data.items.find((i: any) => i.kind === 'user');
    assert.equal(user.display, '去做');
    assert.equal(user.text, GO_AHEAD);
    // a prompt without a label: no display field anywhere
    send(3, 'prompt', { text: '普通提问' });
    await result(3);
    send(4, 'history');
    const h2 = await result(4);
    const plain = h2.data.items.find((i: any) => i.text === '普通提问');
    assert.equal(plain.display, undefined);
  } finally {
    child.kill();
    model.close();
    await Promise.all([rm(home, { recursive: true, force: true }), rm(work, { recursive: true, force: true })]).catch(() => {});
  }
});
