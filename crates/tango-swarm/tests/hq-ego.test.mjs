import test from 'node:test';
import assert from 'node:assert/strict';
import { verifyInstance, verifyWorkers, frameStats, verifyTrace, verifyAudit, verifyBurst } from './hq-ego.mjs';

import { readFileSync } from 'node:fs';
import { spawn } from 'node:child_process';

async function mockRound(body) {
  const {runRound}=await import('./hq-ego.mjs');
  const child=spawn(process.execPath,['-e',`
    let input='';
    process.stdin.on('data',s=>input+=s).on('end',()=>{
      if(input!==${JSON.stringify("console.log('HQ_RESULT:'+JSON.stringify({ready:true}));\n")}) process.exit(9);
      const {stdout:out,stderr:err}=process;
      const marker='HQ_RESULT:{"ready":true}';
      ${body}
    });`],{env:{}});
  return runRound(child,{phase:'preflight'});
}

test('preflight accepts stderr result after notice, even with unterminated stdout',async()=>{
  assert.deepEqual(await mockRound(`err.write('notice\\n'+marker+'\\n');`),{ready:true});
  assert.deepEqual(await mockRound(`out.write('private'); err.write('notice\\n'+marker+'\\n');`),{ready:true});
});

test('reject duplicate markers across streams and nonzero exit without raw output',async()=>{
  await assert.rejects(mockRound(`out.write(marker); err.write('private\\n'+marker);`),{message:'ego invalid result'});
  await assert.rejects(mockRound(`err.write('private\\n'+marker); process.exitCode=5;`),{message:'ego exit 5'});
});

test('reassemble fragmented marker only within its own stream',async()=>{
  assert.deepEqual(await mockRound(`out.write(marker.slice(0,5));
    setTimeout(()=>{err.write('notice'); out.write(marker.slice(5));},20);`),{ready:true});
  await assert.rejects(mockRound(`out.write(marker.slice(0,5)); err.write(marker.slice(5));`),{message:'ego invalid result'});
});

test('use the running default bootstrap, never a random ego server',()=>{
  const source=readFileSync(new URL('./hq-ego.mjs',import.meta.url),'utf8');
  assert.equal(source.includes('--ego-server-name'),false);
  assert.match(source,/spawn\(ego,\['nodejs'\].*stdio:\['pipe','pipe','pipe'\]/);
});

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

test('preflight executes without page or space access; CLI errors discard raw output',async()=>{
  const {egoScript,egoResult}=await import('./hq-ego.mjs');
  const script=egoScript({phase:'preflight'});
  assert.doesNotMatch(script,/page|TaskSpace|auth.token/i);
  const lines=[];
  await Function('console',`return (async()=>{${script}})()` )({log:s=>lines.push(s)});
  assert.deepEqual(egoResult(0,lines.join('\n')),{ready:true});
  assert.throws(()=>egoResult(5,'secret'),{message:'ego exit 5'});
  assert.throws(()=>egoResult(0,'HQ_RESULT:secret'),{message:'ego invalid result'});
});

const owned={label:'p1',openedBy:'agent',targetId:'original'};
const invalidTabs=[[],[owned,{...owned,label:'p2'}],...[
  {label:'p2'},{openedBy:'user'},{openedBy:undefined},{openedBy:'unknown'},
  {targetId:undefined},{targetId:'  '},{targetId:42},{targetId:'replacement'}
].map(patch=>[{...owned,...patch}])];

test('create reaches navigation with metadata only on task.tabs()',async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  const host='http://127.0.0.1:49155', calls=[];
  globalThis.createTaskSpace=async name=>({tabs:async()=>[owned],page:id=>({
    cdp:async()=>{},goto:async url=>{calls.push([name,id,url]);throw Error('navigation probe');}
  })});
  try {
    await assert.rejects(exercise({name:'fresh',phase:'create',host}),/navigation probe/);
    assert.deepEqual(calls,[['fresh','p1',host+'/hq/demo']]);
  } finally {delete globalThis.createTaskSpace;}
});

test('resume and finish reject ambiguous or changed tabs before page access',async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  try {
    const cases=invalidTabs.map(rows=>[rows,owned.targetId]);
    cases.push([[owned],undefined]);
    for(const phase of ['pause','finish']) for(const [rows,targetId] of cases) {
      globalThis.useTaskSpace=async()=>({tabs:async()=>rows,page:()=>assert.fail('page accessed')});
      await assert.rejects(exercise({phase,targetId}),/unexpected ego page/);
    }
    let closed=false;
    const host='http://127.0.0.1:49155';
    let rows=[owned];
    globalThis.useTaskSpace=async()=>({tabs:async()=>rows,finish:async()=>{closed=true;},
      page:()=>({url:async()=>{rows=[{...owned,targetId:'replacement'}];return host+'/hq/demo';}})});
    await assert.rejects(exercise({phase:'finish',host,targetId:owned.targetId}),/unexpected ego page/);
    assert.equal(closed,false);
  } finally {delete globalThis.useTaskSpace;}
});

test('diagnostic rechecks tabs after UI failure before any further page access',async()=>{
  const {egoScript}=await import('./hq-ego.mjs');
  const host='http://127.0.0.1:49155';
  for(const rows of invalidTabs) {
    let checks=0, reads=0;
    const use=async()=>({tabs:async()=>++checks===1?[owned]:rows,page:()=>({
      url:async()=>{reads++;return host+'/hq/demo';},cdp:async()=>{throw Error();},evaluate:()=>reads++
    })});
    const script=egoScript({phase:'pause',host,targetId:owned.targetId});
    await Function('console','useTaskSpace',`return (async()=>{${script}})()` )({log(){}},use);
    assert.deepEqual([checks,reads],[2,1]);
  }
});

test('UI failure diagnoses only the same owned p1 without replay or raw error',async()=>{
  const {egoScript}=await import('./hq-ego.mjs');
  const host='http://127.0.0.1:49155', calls=[], lines=[];
  const use=async name=>({tabs:async()=>[owned],page:id=>{
    calls.push([name,id]);
    return {url:async()=>host+'/hq/demo?secret',cdp:async()=>{throw Error('secret');},
      evaluate:async()=>({dialogs:1,canvases:2})};
  }});
  const script=egoScript({phase:'pause',name:'hq-test',host,targetId:owned.targetId});
  await Function('console','useTaskSpace',`return (async()=>{${script}})()` )({log:s=>lines.push(s)},use);
  assert.deepEqual(calls,[['hq-test','p1']]);
  assert.match(lines.join(''),/"dialogs":1/);
  assert.doesNotMatch(lines.join(''),/secret/);
});

test('create uses a fresh space only and refuses a user p1 before even reading its URL',async()=>{
  const {egoScript,egoResult}=await import('./hq-ego.mjs');
  const calls=[], lines=[];
  const create=async name=>({tabs:async()=>{
    calls.push(name);
    return [{...owned,openedBy:'user'}];
  },page:()=>calls.push('page')});
  const script=egoScript({phase:'create',name:'hq-fresh'});
  await Function('console','createTaskSpace',`return (async()=>{${script}})()` )({log:s=>lines.push(s)},create);
  assert.deepEqual(calls,['hq-fresh']);
  assert.throws(()=>egoResult(0,lines.join('\n')),/ownership AssertionError/);
});

test('ego round must not drive a page outside the expected isolated origin', async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  const host='http://127.0.0.1:49155';
  let driven=false;
  globalThis.useTaskSpace=async()=>({tabs:async()=>[owned],page:()=>({url:async()=>host.replace('49155','49156')+'/hq/demo',cdp:async()=>{driven=true;}})});
  try {
    await assert.rejects(exercise({phase:'pause',host,targetId:owned.targetId}),/unexpected ego page/);
    assert.equal(driven,false);
  } finally {delete globalThis.useTaskSpace;}
});

test('finish refuses a user page, missing ownership or a non-HQ route before closing', async()=>{
  const {exercise}=await import('./hq-ego-page.mjs');
  const host='http://127.0.0.1:49155';
  let finished=0;
  try {
    for (const [openedBy,url] of [['user',host+'/hq/demo'],['unknown',host+'/hq/demo'],[undefined,host+'/hq/demo'],['agent',host+'/'],['agent',host+'/hq/demo']]) {
      globalThis.useTaskSpace=async()=>({tabs:async()=>[{...owned,openedBy}],page:()=>({url:async()=>url}),finish:async()=>{finished++;}});
      const run=exercise({phase:'finish',host,targetId:owned.targetId});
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
