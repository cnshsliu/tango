// Shared helpers for the parity harness: a scripted mock model endpoint, a serve child,
// and frame normalization so TS-vs-Rust (or TS-vs-TS) runs compare on substance, not noise.
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { mkdtemp, mkdir, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export const ROOT = new URL('..', import.meta.url).pathname.replace(/\/$/, '');

export const SSE = (obj) => `data: ${JSON.stringify(obj)}\n\n`;
export const say = (text) =>
  SSE({ choices: [{ delta: { content: text } }] }) +
  SSE({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) +
  'data: [DONE]\n\n';
export const toolThen = (name, input, text) =>
  SSE({ choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name, arguments: JSON.stringify(input) } }] } }] }) +
  SSE({ choices: [{ delta: {}, finish_reason: 'tool_calls' }], usage: { prompt_tokens: 5, completion_tokens: 2 } }) +
  'data: [DONE]\n\n' +
  say(text);

/** A mock OpenAI-compatible endpoint: scripts[i] answers request i (last repeats). */
export async function mockModel(scripts) {
  let i = 0;
  const requests = [];
  const server = createServer((req, res) => {
    let raw = '';
    req.on('data', (d) => (raw += d));
    req.on('end', () => {
      requests.push(JSON.parse(raw));
      const body = scripts[Math.min(i++, scripts.length - 1)]();
      const m = /^STATUS:(\d+):/.exec(body);
      if (m) {
        res.writeHead(Number(m[1]), { 'content-type': 'application/json' });
        res.end('{"error":{"message":"boom"}}');
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(body);
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  return { server, port: server.address().port, requests };
}

export async function tmpHome() {
  const home = await mkdtemp(join(tmpdir(), 'tango-parity-'));
  const work = await mkdtemp(join(tmpdir(), 'tango-parity-work-'));
  await mkdir(join(home, 'sessions'), { recursive: true });
  return { home, work };
}

export async function writeModels(home, port, extra = {}) {
  // pin the default to the mock: no real endpoint may be touched by a fixture.
  // predictNext off: the Rust-only prediction would add a frame the TS reference never sends
  await writeFile(join(home, 'config.json'), JSON.stringify({ model: 'mock/mock', predictNext: false }) + '\n');
  await writeFile(
    join(home, 'models.json'),
    JSON.stringify([
      {
        id: 'mock/mock', provider: 'mock', model: 'mock-model', api: 'openai-completions',
        baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: 'MOCK_SERVE_KEY', contextWindow: 200000,
        ...extra
      }
    ])
  );
}

/** Spawn a serve child; collect stdout frames until `stop` lines are sent or close. */
export function serve(home, work, env = {}) {
  // the harness must not inherit the operator's own session/env overrides
  const base = { ...process.env };
  for (const k of Object.keys(base))
    if (/^TANGO_(RESUME|CONTINUE|HOME|MODE|PRESETS|GATEWAYS_JSON)$/.test(k) || /_API_KEY$/.test(k)) delete base[k];
  // TANGO_PARITY_SERVE: replay against another serve binary (the Rust port)
  const alt = process.env.TANGO_PARITY_SERVE;
  const child = spawn(alt || process.execPath, alt ? ['serve'] : [join(ROOT, 'bin/tango.js'), 'serve'], {
    cwd: work,
    env: { ...base, TANGO_HOME: home, MOCK_SERVE_KEY: 'sk-test', TANGO_LANGUAGE: 'zh', TANGO_NO_GROK_SESSION: '1', ...env },
    stdio: ['pipe', 'pipe', 'pipe']
  });
  const frames = [];
  let buf = '';
  child.stdout.on('data', (d) => {
    buf += d.toString();
    let n;
    while ((n = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, n);
      buf = buf.slice(n + 1);
      if (line.trim()) frames.push(JSON.parse(line));
    }
  });
  child.stderr.resume();
  const send = (o) => child.stdin.write(JSON.stringify(o) + '\n');
  const wait = (pred, ms = 15000) =>
    new Promise((resolve, reject) => {
      const t0 = Date.now();
      const tick = () => {
        const f = frames.find(pred);
        if (f) return resolve(f);
        if (Date.now() - t0 > ms) return reject(new Error('timeout waiting frame'));
        setTimeout(tick, 25);
      };
      tick();
    });
  const close = async () => {
    child.stdin.end();
    await new Promise((r) => child.once('exit', r));
  };
  return { child, frames, send, wait, close };
}

const VOLATILE_KEYS = new Set(['ts', 'ms', 'pid', 'fetchedAt', 'queuedAt', 'lastAttemptAt', 'ago', 'elapsed', 'startedAt', 'createdAt']);
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const AGO = /\d+\s*(分钟|小时|天|秒)前/g;

/** Strip noise, map random ids to stable placeholders (also inside notice strings). */
export function normalize(frames) {
  const ids = new Map();
  const put = (m) => {
    if (!ids.has(m)) ids.set(m, `S${ids.size + 1}`);
    return ids.get(m);
  };
  const mapId = (s) =>
    s
      .replace(UUID, put)
      .replace(/\b[0-9a-f]{12}\b/g, put)
      .replace(/\b[0-9a-f]{8}\b/g, put);
  const walk = (v) => {
    if (Array.isArray(v)) return v.map(walk);
    if (v && typeof v === 'object') {
      const o = {};
      for (const [k, val] of Object.entries(v)) {
        if (VOLATILE_KEYS.has(k)) continue;
        o[k] = walk(val);
      }
      return o;
    }
    if (typeof v === 'string')
      return mapId(v)
        .replace(AGO, '<ago>')
        .replace(/[^"\s]*tango-parity-(work-)?[A-Za-z0-9]+/g, '<tmp>');
    return v;
  };
  return frames.map(walk);
}

export function diffFrames(a, b) {
  const na = normalize(a);
  const nb = normalize(b);
  const problems = [];
  const n = Math.max(na.length, nb.length);
  for (let i = 0; i < n; i++) {
    const x = JSON.stringify(na[i] ?? null);
    const y = JSON.stringify(nb[i] ?? null);
    if (x !== y) problems.push({ frame: i, expected: na[i] ?? null, actual: nb[i] ?? null });
  }
  return problems;
}

export const cleanup = (home, work) => Promise.all([rm(home, { recursive: true, force: true }), rm(work, { recursive: true, force: true })]);

/**
 * spawnSync for drivers that call back into an HTTP server in this same process: spawnSync would
 * block the event loop, so the server could never answer. Resolves { status, stdout, stderr }.
 */
export async function spawnAsync(cmd, args, { input = '', env = process.env, timeout = 120000 } = {}) {
  const { spawn } = await import('node:child_process');
  return new Promise((resolve) => {
    const p = spawn(cmd, args, { env, stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    p.stdout.setEncoding('utf8').on('data', (d) => (stdout += d));
    p.stderr.setEncoding('utf8').on('data', (d) => (stderr += d));
    const t = setTimeout(() => p.kill('SIGKILL'), timeout);
    p.on('close', (status) => { clearTimeout(t); resolve({ status, stdout, stderr }); });
    p.stdin.end(input);
  });
}
