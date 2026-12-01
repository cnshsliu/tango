import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { AddressInfo } from 'node:net';
import { Agent } from '../src/core/agent.js';
import { SessionStore } from '../src/core/session.js';
import { ToolRegistry } from '../src/core/tools/registry.js';
import { bashTool } from '../src/core/tools/bash.js';
import { contentBlockDetail } from '../src/core/models/util.js';

/**
 * China-provider content-policy refusals: the prompt is recognized as refused, dropped from
 * the context to come (the log keeps it), and the turn ends with something the user can act on.
 */

const chunk = (delta: object, finish: string | null = null) =>
  `data: ${JSON.stringify({ choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;

/** 400 with zhipu's exact refusal body. */
const zhipuRefusal = () => `{"error":{"code":"1301","message":"不安全或敏感内容"}}`;

function modelSpec(port: number) {
  return {
    id: 'fake/m',
    provider: 'fake',
    model: 'm',
    api: 'openai-completions' as const,
    baseUrl: `http://127.0.0.1:${port}/v1`,
    apiKey: 'test',
    cost: { input: 1, output: 1 }
  };
}

async function makeAgent(port: number) {
  const dir = await mkdtemp(join(tmpdir(), 'tango-block-'));
  const store = await SessionStore.create(dir, dir);
  const tools = new ToolRegistry();
  tools.register(bashTool);
  return { dir, store, agent: new Agent({ store, tools, cwd: dir, model: modelSpec(port) }) };
}

test('a zhipu-style 400 refusal rewinds the prompt out of the context', async () => {
  let requests = 0;
  const server = createServer((req, res) => {
    req.on('data', () => {});
    req.on('end', () => {
      requests++;
      res.writeHead(400, { 'content-type': 'application/json' });
      res.end(zhipuRefusal());
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const port = (server.address() as AddressInfo).port;
  const { dir, store, agent } = await makeAgent(port);
  try {
    await assert.rejects(agent.prompt('这条提问被审查'), (e: any) => e?.name === 'BlockedError' && /1301/.test(e.detail));
    // gone from the context the next request would carry…
    assert.ok(!JSON.stringify(store.messages()).includes('这条提问被审查'), 'prompt left the context');
    // …but still in the session file, so /find can bring it back
    const raw = await readFile(store.file, 'utf8');
    assert.ok(raw.includes('这条提问被审查'), 'the log keeps the original');
    assert.equal(requests, 1, 'a refusal is not retried');
  } finally {
    await rm(dir, { recursive: true, force: true }).catch(() => {});
    server.close();
  }
});

test('a mid-turn refusal after tool calls drops the whole turn from the context', async () => {
  const bodies: any[] = [];
  let call = 0;
  const server = createServer((req, res) => {
    let raw = '';
    req.on('data', (d) => (raw += d));
    req.on('end', () => {
      bodies.push(JSON.parse(raw));
      if (call++ === 0) {
        res.writeHead(200, { 'content-type': 'text/event-stream' });
        res.write(chunk({ tool_calls: [{ index: 0, id: 'c1', function: { name: 'bash', arguments: '{"command":"echo tango-ok"}' } }] }, 'tool_calls'));
        res.end('data: [DONE]\n\n');
      } else {
        res.writeHead(400, { 'content-type': 'application/json' });
        res.end(`{"error":{"message":"Content Exists Risk","type":"data_inspection_failed"}}`);
      }
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const port = (server.address() as AddressInfo).port;
  const { dir, store, agent } = await makeAgent(port);
  try {
    await assert.rejects(agent.prompt('先跑命令再被审查'), (e: any) => e?.name === 'BlockedError');
    const ctx = JSON.stringify(store.messages());
    assert.ok(!ctx.includes('先跑命令再被审查'), 'the prompt left the context');
    assert.ok(!ctx.includes('tango-ok'), 'the tool traffic it caused left too');
    assert.ok(!ctx.includes('tool_call'), 'no half a turn stays behind');
  } finally {
    await rm(dir, { recursive: true, force: true }).catch(() => {});
    server.close();
  }
});

test('a qwen-style finish_reason sensitive ends the turn with a note, not an empty reply', async () => {
  const server = createServer((req, res) => {
    req.on('data', () => {});
    req.on('end', () => {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(chunk({}, 'sensitive'));
      res.write(`data: ${JSON.stringify({ choices: [], usage: { prompt_tokens: 10, completion_tokens: 0 } })}\n\n`);
      res.end('data: [DONE]\n\n');
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const port = (server.address() as AddressInfo).port;
  const { dir, store, agent } = await makeAgent(port);
  try {
    const streamed: string[] = [];
    const msg = await agent.prompt('这条提问被审查', (ev) => {
      if (ev.type === 'text') streamed.push(ev.delta);
    });
    assert.equal(msg.stopReason, 'content_filter');
    const messages = store.messages();
    assert.ok(!JSON.stringify(messages.slice(0, -1)).includes('这条提问被审查'), 'the prompt left the context');
    const note = messages[messages.length - 1];
    assert.equal(note.role, 'assistant');
    assert.ok(note.content[0] && note.content[0]!.type === 'text' && (note.content[0] as any).text.includes('内容审查'), 'a note replaces the empty reply');
    assert.ok(streamed.join('').includes('内容审查'), 'the note streams, so the UI shows it');
    // the log keeps the original for /find
    assert.ok((await readFile(store.file, 'utf8')).includes('这条提问被审查'));
  } finally {
    await rm(dir, { recursive: true, force: true }).catch(() => {});
    server.close();
  }
});

test('contentBlockDetail names the provider reasons and ignores the rest', () => {
  assert.equal(contentBlockDetail(zhipuRefusal()), '1301 · 不安全或敏感内容');
  assert.equal(contentBlockDetail('{"error":{"message":"Content Exists Risk","type":"data_inspection_failed"}}'), 'Content Exists Risk');
  assert.match(contentBlockDetail('{"error":{"message":"Your request is declined because it involves high risk content"}}')!, /declined/i);
  assert.equal(contentBlockDetail('{"error":{"message":"invalid api key"}}'), null);
  assert.equal(contentBlockDetail('{"error":{"code":"content_filter","message":"blocked"}}'), 'content_filter · blocked');
});

/** serve end-to-end: the refusal reply carries the prompt back, and the next request is clean. */
test('serve: a refused prompt is dropped from context and handed back for rephrasing', async () => {
  const requests: any[] = [];
  let refuse = true;
  const server = createServer((req, res) => {
    let raw = '';
    req.on('data', (d) => (raw += d));
    req.on('end', () => {
      requests.push(JSON.parse(raw));
      if (refuse) {
        res.writeHead(400, { 'content-type': 'application/json' });
        res.end(zhipuRefusal());
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(chunk({ content: '好的' }));
      res.write(chunk({}, 'stop'));
      res.write(`data: ${JSON.stringify({ choices: [], usage: { prompt_tokens: 10, completion_tokens: 2 } })}\n\n`);
      res.end('data: [DONE]\n\n');
    });
  });
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  const home = await mkdtemp(join(tmpdir(), 'tango-block-home-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-block-work-'));
  const { writeFile } = await import('node:fs/promises');
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([{ ...modelSpec((server.address() as AddressInfo).port) }])
  );
  const env: NodeJS.ProcessEnv = { ...process.env, TANGO_HOME: home, TANGO_PRESETS: 'off' };
  for (const k of ['HTTP_PROXY', 'http_proxy', 'HTTPS_PROXY', 'https_proxy', 'TANGO_RESUME', 'TANGO_MODE', 'TANGO_MODEL']) delete env[k];
  const child = spawn(process.execPath, ['--import', 'tsx', 'src/cli.ts', 'serve', '-m', 'fake/m', '--cwd', work], {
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
  const next = () => new Promise<any>((resolve) => {
    if (frames.length) return resolve(frames.shift());
    waiters.push(resolve);
  });
  const until = async (pred: (f: any) => boolean) => {
    for (let i = 0; i < 100; i++) {
      const f = await next();
      if (pred(f)) return f;
    }
    throw new Error('frame never came');
  };
  try {
    await until((f) => f.type === 'hello');
    child.stdin.write(JSON.stringify({ id: 1, cmd: 'prompt', text: '这句话被拒绝' }) + '\n');
    const result = await until((f) => f.type === 'result' && f.id === 1);
    assert.equal(result.ok, false);
    assert.match(result.error, /内容审查/);
    assert.equal(result.data.blocked, true);
    assert.equal(result.data.text, '这句话被拒绝');
    refuse = false;
    child.stdin.write(JSON.stringify({ id: 2, cmd: 'prompt', text: '换个说法再来' }) + '\n');
    await until((f) => f.type === 'result' && f.id === 2 && f.ok);
    const second = JSON.stringify(requests[requests.length - 1]);
    assert.ok(!second.includes('这句话被拒绝'), 'the refused prompt is gone from the next request');
    assert.ok(second.includes('换个说法再来'), 'the new prompt rides along');
  } finally {
    child.kill();
    server.close();
    await Promise.all([rm(home, { recursive: true, force: true }), rm(work, { recursive: true, force: true })]).catch(() => {});
  }
});
