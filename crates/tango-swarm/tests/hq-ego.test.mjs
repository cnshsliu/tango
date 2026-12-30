import test from 'node:test';
import assert from 'node:assert/strict';
import { verifyInstance, verifyWorkers, frameStats, verifyTrace, verifyAudit, verifyBurst } from './hq-ego.mjs';

test('burst must reach 32 distinct intended recipients with the same IDs in UI and audit',()=>{
  const ids = Array.from({length:32},(_,i)=>'m'+i);
  const messages = ids.map(id=>'msg-'+id);
  const events = ids.map((recipientMemberId,i)=>({kind:'message.sent',payload:{swarmId:'s',senderMemberId:'owner:s',
    kind:'chat',recipientMemberId,messageId:messages[i]}}));
  const check = () => verifyBurst(events,'s',ids,messages);
  check();
  events[0].payload.messageId = messages[1];
  assert.throws(check);
  events[0].payload.messageId = messages[0];
  events[0].payload.senderMemberId = 'm1';
  assert.throws(check);
  events[0].payload.senderMemberId = 'owner:s';
  ids.reverse();
  assert.throws(check);
});

test('ego round must not drive a page outside the expected isolated origin', async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  const host='http://127.0.0.1:49155';
  let driven=false;
  globalThis.useTaskSpace=async()=>({page:()=>({openedBy:'agent',url:async()=>host.replace('49155','49156')+'/hq',cdp:async()=>{driven=true;}})});
  try {
    await assert.rejects(exercise({phase:'pause',host}),/unexpected ego page/);
    assert.equal(driven,false);
  } finally {delete globalThis.useTaskSpace;}
});

test('finish refuses a user page, missing ownership or a non-HQ route before closing', async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  const host='http://127.0.0.1:49155';
  let finished=0;
  try {
    for (const [openedBy,url] of [['unknown',host+'/hq/demo'],[undefined,host+'/hq/demo'],['agent',host+'/'],['agent',host+'/hq/demo']]) {
      globalThis.useTaskSpace=async()=>({page:()=>({openedBy,url:async()=>url}),finish:async()=>{finished++;}});
      const run=exercise({phase:'finish',host});
      if(openedBy==='agent' && url.endsWith('/hq/demo')) await run;
      else await assert.rejects(run,/unexpected ego page/);
    }
    assert.equal(finished,1);
  } finally {delete globalThis.useTaskSpace;}
});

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

test('meeting must match UI checkboxes, audited audience and both queued messages', async()=>{
  const {verifyMeeting}=await import('./hq-ego.mjs');
  const meeting={owner:'owner:s',kind:'meeting',threadId:'thread',memberIds:['a','b']};
  const messages=meeting.memberIds.map(recipientMemberId=>({recipientMemberId,senderMemberId:'owner:s',
    receipt:'queued',messageId:'msg-'+recipientMemberId,payload:{text:'隔离会议记录',threadId:'thread',kind:'meeting'}}));
  const check=(ids,rows)=>verifyMeeting(meeting,ids,rows);
  check(['b','a'],messages);
  assert.throws(()=>check(['a','c'],messages));
  assert.throws(()=>check(['a','b'],[messages[0],messages[0]]));
  assert.throws(()=>check(['a','b'],messages.slice(1)));
  messages[0].payload.threadId='another';
  assert.throws(()=>check(['a','b'],messages));
});

test('audit requires exactly one scoped transition and both distinct decisions', () => {
  const events = ['swarm.created','swarm.paused','swarm.resumed','swarm.budget_changed',
    'message.discussion','approval.decided','approval.decided','swarm.cancelled']
    .map((kind,i) => ({kind,payload:{swarmId:'qa',approvalId:String(i),approved:i===5}}));
  events[0].payload.creationSource = 'hq';
  Object.assign(events[1].payload,{transport:'dashboard',requestedBy:'dashboard-user',reason:'隔离维护'});
  Object.assign(events[3].payload,{beforeCny:10,afterCny:15,changedBy:'dashboard-user',reason:'隔离复核'});
  for(const i of [5,6]) Object.assign(events[i].payload,{decidedBy:'dashboard-user',reason:i===5?'隔离批准':'隔离拒绝'});
  Object.assign(events[4].payload,{owner:'owner:qa',kind:'meeting',memberIds:['a','b']});
  const check = rows => verifyAudit(rows,'qa',['5','6']);
  check(events);
  for(const [index,patch] of [[1,{transport:'ipc'}],[3,{afterCny:16}],[5,{reason:'隔离拒绝'}],[6,{decidedBy:'other'}]]) {
    const copy=structuredClone(events);
    Object.assign(copy[index].payload,patch);
    assert.throws(()=>check(copy));
  }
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
