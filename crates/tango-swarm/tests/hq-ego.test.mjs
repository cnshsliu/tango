import test from 'node:test';
import assert from 'node:assert/strict';
import { verifyInstance, verifyWorkers, frameStats, verifyTrace, verifyAudit } from './hq-ego.mjs';

test('reject stale metadata, different listener, and mismatched authenticated peer', () => {
  const meta = {pid:42, runtimeId:'fresh', endpoint:'/tmp/test/run/r.sock', authTokenFile:'auth.token'};
  const check = (listener, peer, data = meta) => verifyInstance('/tmp/test', 42, data, listener, peer);
  check('42\n', meta);
  for (const bad of ['','142','42\n43']) assert.throws(() => check(bad, meta));
  for (const bad of [{pid:41},{runtimeId:'old'}]) assert.throws(() => check('42', {...meta,...bad}));
  assert.throws(() => check('42', meta, {...meta,endpoint:'/tmp/other'}));
});

test('running project is not worker evidence; require populated roster and no process', () => {
  verifyWorkers([{processId:null}], 0);
  for (const rows of [[],[{}],[{processId:'p1'}]]) assert.throws(() => verifyWorkers(rows,0));
  assert.throws(() => verifyWorkers([{processId:null}],1));
});

test('audit requires exactly one scoped transition and both distinct decisions', () => {
  const events = ['swarm.created','swarm.paused','swarm.resumed','swarm.budget_changed',
    'message.discussion','approval.decided','approval.decided','swarm.cancelled']
    .map((kind,i) => ({kind,payload:{swarmId:'qa',approvalId:String(i),approved:i===5}}));
  events[0].payload.creationSource = 'hq';
  Object.assign(events[4].payload,{owner:'owner:qa',kind:'meeting',memberIds:['a','b']});
  const check = rows => verifyAudit(rows,'qa',['5','6']);
  check(events);
  assert.throws(() => check(events.slice(1)));
  assert.throws(() => check(events.map(e=>({...e,payload:{...e.payload,creationSource:'api'}}))));
  assert.throws(() => check(events.map(e=>({...e,payload:{...e.payload,owner:'other'}}))));
  assert.throws(() => check([...events,events[1]]));
  events[6].payload.approved = true;
  assert.throws(() => check(events));
  events[6].payload.approved = false;
  events[1].payload.swarmId = 'other';
  assert.throws(() => check(events));
});

test('measure rendered frames using elapsed time and retain stalls', () => {
  assert.deepEqual(frameStats([0,10,20,30,200]), {frames:4,ms:200,fps:20,p95Ms:170,maxMs:170});
  for (const times of [[],[0],[1,1],[1,0]]) assert.throws(() => frameStats(times));
});

test('zero demo requests needs positive live control and complete observation', () => {
  verifyTrace(3,0,6500);
  for (const args of [[0,0,6500],[3,1,6500],[3,0,1200]]) assert.throws(() => verifyTrace(...args));
});
