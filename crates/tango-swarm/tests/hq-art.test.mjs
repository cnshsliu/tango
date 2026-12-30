import test from 'node:test';
import assert from 'node:assert/strict';
import { team } from '../src/hq-data.js';
import { buildRoom, deskSignal, renderScale } from '../src/hq-scene.js';
import { gunzipSync } from 'node:zlib';
import { readFileSync } from 'node:fs';

test('vendored Babylon geometry follows desk signals without rebuilding the scene', async () => {
  const bytes = readFileSync(new URL('../vendor/hq-engine.js.gz', import.meta.url));
  const B = await import('data:text/javascript;base64,' + gunzipSync(bytes).toString('base64'));
  // The offline build omits NullEngine. Stub GPU buffers only; use real joints and meshes.
  const engine = new B.Engine(null);
  engine._features = {};
  engine._caps = {};
  engine.createVertexBuffer = engine.createIndexBuffer = () => ({references:1});
  engine._releaseBuffer = () => true;
  engine.wipeCaches = () => {};
  const scene = new B.Scene(engine);
  let signal = 'away';
  const tick = buildRoom(B, scene, {desks:[{x:2.4,z:0,identity:'m',signal:()=>signal}],
    stations:[{x:-2.65,z:-3.25,label:'人工工位'}]});
  const person = scene.getTransformNodeByName('hq_person_0');
  const light = scene.getMeshByName('hq_signal_0');
  assert.equal(person.isEnabled(), false);
  const count = scene.meshes.length;
  assert.ok(scene.meshes.some(m => m.material?.name === 'hq_sign_人工工位'));
  signal = 'typing'; tick(1);
  assert.equal(person.isEnabled(), true);
  assert.equal(light.material.name, 'hq_live');
  const elbow = scene.getTransformNodeByName('hq_elbow_0');
  assert.ok(elbow.rotation.x < 0);
  signal = 'idle'; tick(2);
  assert.ok(elbow.rotation.x === 0);
  assert.equal(light.material.name, 'hq_glowWarm');
  signal = 'away'; tick(3);
  assert.equal(person.isEnabled(), false);
  assert.equal(scene.meshes.length, count);
});

const now = 1800000000000;
function signal({status = 'busy', heartbeat = now, age = 2000, kind = 'task.progress', state = 'running'} = {}) {
  const [m] = team({swarm:{swarmId:'s', state}, members:[{memberId:'m', status, lastHeartbeatMs:heartbeat}],
    tasks:[{taskId:'t', assigneeMemberId:'m', status:'in_progress'}]},
    [{seq:1, occurredAtMs:now-age, kind, payload:{swarmId:'s', memberId:'m', taskId:'t'}}], now);
  return deskSignal(m, now);
}
test('motion needs current execution evidence, not just a seat, assignment or heartbeat', () => {
  assert.equal(signal(), 'typing');
  assert.equal(signal({age:9000}), 'idle');
  assert.equal(signal({kind:'task.assigned'}), 'idle');
  assert.equal(signal({status:'idle'}), 'idle');
  assert.equal(signal({status:'unknown'}), 'idle');
  assert.equal(signal({age:-30000}), 'idle');
  const [reassigned] = team({swarm:{swarmId:'s',state:'running'}, members:[{memberId:'m',status:'busy',lastHeartbeatMs:now}],
    tasks:[{taskId:'t',assigneeMemberId:'m',status:'in_progress'}]},
    ['task.progress','task.assigned'].map((kind,i)=>({kind,seq:i+1,occurredAtMs:now-100+i,payload:{swarmId:'s',memberId:'m',taskId:'t'}})), now);
  assert.equal(deskSignal(reassigned, now), 'idle');
  assert.equal(signal({state:'paused'}), 'idle');
  assert.equal(signal({heartbeat:now-31000}), 'away');
  assert.equal(signal({status:'stopped'}), 'away');
  assert.equal(deskSignal(undefined, now), 'away');
});
test('quality has a dead band and bounded recovery', () => {
  assert.equal(renderScale(1, 21), 1.25);
  assert.equal(renderScale(1.25, 39), 1.25);
  assert.equal(renderScale(1.5, 58), 1.25);
  assert.equal(renderScale(1.75, 12), 1.75);
  assert.equal(renderScale(1, 60), 1);
});
