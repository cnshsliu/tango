// Run with Node, not inside ego. Only serve bundled assets on a fresh ephemeral port.
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync, mkdtempSync, mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { gunzipSync } from 'node:zlib';

// Appended only to the in-memory test copy. Drive the actual HQ frame loop in
// 50ms increments so screenshot latency cannot move the contact frame.
function installProbe() {
  engine.stopRenderLoop();
  engine.getDeltaTime = () => 50;
  const starts = [], original = OscillatorNode.prototype.start;
  let step = 0;
  OscillatorNode.prototype.start = function (when) {
    starts.push({ step, when });
    return original.call(this, when);
  };
  window.qa = {
    starts, refresh,
    aim() {
      const { x, z } = room.desks[0];
      canvas.focus();
      camera.setTarget(vec(x - .57, 1.21, z - .64));
      frame();
      return gestureTarget();
    },
    advance(n) {
      while (n-- > 0) { step++; frame(); }
      const node = name => scene.getTransformNodeByName(name);
      const prop = name => node(name).isEnabled() ? node(name).parent.name : null;
      return { step, left: node('visitor-left').isEnabled(), right: node('visitor-right').isEnabled(),
        bottle: prop('reward'), club: prop('warning'), scale: node('inflatable').scaling.y,
        feedback: $('gesture').textContent, starts, calls: window.calls };
    },
  };
}

// No auth, runtime, or catch-all proxy. Even an unexpected write fails closed.
function fixture() {
  const swarm = { swarmId: 's', goal: 'QA', state: 'running' };
  let seq = 0;
  window.calls = [];
  window.fetch = async (url, opts) => {
    const { method, params } = JSON.parse(opts.body);
    window.calls.push({ method, params });
    if (url !== '/api/rpc' || window.disconnected) throw Error('offline');
    const result = {
      'runtime.status': { lastEventSeq: ++seq }, 'swarm.list': { swarms: [swarm] },
      'approval.list': { approvals: [] },
      'swarm.get': { swarm, owner: { memberId: 'owner:s' },
        members: [{ memberId: 'm', name: 'QA', role: 'Tester', status: 'busy', lastHeartbeatMs: Date.now() }],
        tasks: [{ taskId: 't', title: 'QA', status: 'in_progress', assigneeMemberId: 'm' }] },
      'audit.query': { events: [{ seq, kind: 'task.progress', occurredAtMs: Date.now(),
        payload: { swarmId: 's', taskId: 't', memberId: 'm', message: 'QA' } }] },
    }[method];
    if (method === 'message.direct' && params.kind === 'warning') {
      return Response.json({ ok: true, result: { messageId: 'msg-qa', count: 2 } });
    }
    if (!result) throw Error('lost response');
    return Response.json({ ok: true, result });
  };
}

// Serialized into ego-browser nodejs; all inputs are supplied by the parent.
async function exercise(url, dir, name) {
  const assert = (await import('node:assert/strict')).default;
  const task = await createTaskSpace(name);
  const page = task.page('p1');
  await page.cdp('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await page.cdp('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
  const key = k => page.keyboard.press(k);
  const advance = n => page.evaluate(n => window.qa.advance(n), n);
  const shot = label => page.screenshot({ path: `${dir}/${label}.png` });
  const visit = async (path, member) => {
    await page.goto(url + path);
    await page.waitForFunction(() => window.qa && document.querySelector('#live').dataset.state && !document.hidden);
    assert.equal((await page.evaluate(() => window.qa.aim()))?.memberId, member);
  };
  const empty = state => {
    assert.ok(state.left && state.right);
    assert.equal(state.bottle, null);
    assert.equal(state.club, null);
  };
  await visit('/hq/demo/agent/1', '1');
  empty(await advance(1));
  await shot('01-empty');
  await key('r');
  assert.equal((await advance(13)).bottle, 'visitor-right');
  await shot('02-offer');
  const handoff = await advance(2);
  assert.match(handoff.feedback, /演示.*奖励.*未发送/);
  assert.ok(handoff.bottle && handoff.bottle !== 'visitor-right');
  assert.equal(handoff.starts.length, 0);
  await shot('03-handoff');
  const sip = await advance(14);
  assert.equal(sip.starts.length, 2);
  assert.ok([7, 8].includes(sip.starts[0].step - handoff.step));
  await shot('04-drink');
  empty(await advance(25));
  await key('r');
  await advance(9);
  await key('p');
  const switched = await advance(9);
  assert.equal(switched.bottle, null);
  assert.equal(switched.club, 'visitor-right');
  await shot('05-switch');
  const hit = await advance(6);
  assert.match(hit.feedback, /演示.*警告.*未发送/);
  assert.ok(hit.scale < .8);
  assert.equal(hit.starts.length, 6);
  const voices = hit.starts.slice(2);
  for (const [i, offset] of [0, .083, .166, .18].entries()) {
    assert.equal(voices[i].step, hit.step);
    assert.ok(Math.abs(voices[i].when - voices[0].when - offset) < .02);
  }
  console.log('Audio scheduling', hit.starts);
  await shot('06-impact');
  assert.ok((await advance(2)).scale > 1);
  await shot('07-rebound');
  empty(await advance(26));
  await shot('08-restored');
  await key('b'); await key('p');
  assert.equal((await advance(40)).starts.length, 6);
  await key('e');
  assert.ok(await page.evaluate(() => document.querySelector('#record').open));
  await key('Escape'); await key('c');
  assert.deepEqual((await advance(1)).calls, []);

  await visit('/hq/swarm/s/agent/m', 'm');
  const writes = s => s.calls.filter(c => c.method === 'message.direct');
  await key('r'); await advance(9); await key('Escape');
  empty(await advance(20));
  await key('v'); await key('p'); await advance(20); await key('v');
  await key('p'); await advance(10);
  await page.evaluate(async () => { window.disconnected = true; await window.qa.refresh(); });
  assert.equal(writes(await advance(20)).length, 0);
  await page.evaluate(async () => { window.disconnected = false; await window.qa.refresh(); });
  assert.equal((await page.evaluate(() => window.qa.aim()))?.memberId, 'm');
  await key('r');
  assert.equal(writes(await advance(14)).length, 0);
  const contact = await advance(1);
  assert.equal(writes(contact).length, 1);
  const { idempotencyKey, ...args } = writes(contact)[0].params;
  assert.ok(idempotencyKey);
  assert.deepEqual(args, { swarmId: 's', recipientMemberId: 'm', taskId: 't', kind: 'reward' });
  await page.waitForFunction(() => document.querySelector('#gesture').textContent.includes('未确认发送'));
  await page.evaluate(() => window.qa.refresh());
  assert.equal(writes(await advance(40)).length, 1);
  await key('p');
  assert.equal(writes(await advance(14)).length, 1);
  const warning = writes(await advance(1));
  assert.equal(warning.length, 2);
  assert.notEqual(warning[1].params.idempotencyKey, idempotencyKey);
  assert.equal(warning[1].params.kind, 'warning');
  await page.waitForFunction(() => document.querySelector('#gesture').textContent.includes('已合并 ×2 msg-qa'));
  console.log('PASS', dir);
}

const asset = path => readFileSync(new URL('../' + path, import.meta.url));
const files = new Map(['hq.js','hq-scene.js','hq-console.js','hq-data.js','owner.js','owner.css'].map(name => ['/' + name, asset('src/' + name)]));
files.set('/hq-engine.js', gunzipSync(asset('vendor/hq-engine.js.gz')));
files.set('/hq.js', `(${fixture})();\n${files.get('/hq.js')}\n;(${installProbe})();`);
const html = asset('src/hq.html');
let unexpected = 0;
const server = createServer((req, res) => {
  const body = ['/hq/demo/agent/1','/hq/swarm/s/agent/m'].includes(req.url) ? html : files.get(req.url);
  if (req.method !== 'GET' || !body) {
    if (req.url !== '/favicon.ico' || req.method !== 'GET') unexpected++;
    return res.writeHead(404).end();
  }
  res.setHeader('Content-Type', body === html ? 'text/html' : req.url.endsWith('.css') ? 'text/css' : 'text/javascript');
  res.end(body);
});
const name = 'hq-' + randomUUID();
async function round(script) {
  const child = spawn('ego-browser', ['nodejs'], { stdio: ['pipe','inherit','inherit'] });
  child.stdin.end(script);
  await new Promise((ok, fail) => {
    child.on('error', fail);
    child.on('exit', code => code === 0 ? ok() : fail(Error(`${name} exit ${code}`)));
  });
}
server.listen(0, '127.0.0.1', async () => {
  try {
    mkdirSync('target', { recursive: true });
    const dir = mkdtempSync(resolve('target/hq-shots-'));
    const args = [`http://127.0.0.1:${server.address().port}`, dir, name];
    await round(`const runFeedback = ${exercise}; await runFeedback(...${JSON.stringify(args)});`);
    if (unexpected) throw Error(`Unexpected requests: ${unexpected}`);
    await round(`const task = await useTaskSpace('${name}'); await task.finish({keep: []});`);
  } finally { server.close(); }
});
