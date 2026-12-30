// External acceptance only. No attach mode, inherited credentials or CLI auto-start.
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createConnection } from 'node:net';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';
import { setTimeout as delay } from 'node:timers/promises';
import { exercise } from './hq-ego-page.mjs';

export function verifyInstance(root, pid, meta, listener, peer) {
  assert.ok(Number.isInteger(pid) && pid > 0 && meta.runtimeId);
  assert.equal(meta.pid, pid);
  assert.equal(meta.authTokenFile, 'auth.token');
  assert.equal(meta.endpoint, root + '/run/r.sock');
  assert.equal(listener.trim(), String(pid));
  assert.equal(peer.pid, pid);
  assert.equal(peer.runtimeId, meta.runtimeId);
}
export function verifyWorkers(rows, active) {
  assert.equal(active, 0);
  assert.ok(rows.length && rows.every(w => w.processId === null));
}
export function verifyAudit(events, id, approvals) {
  assert.ok(events.every(e => e.payload.swarmId === id));
  for (const kind of ['swarm.created','swarm.paused','swarm.resumed','swarm.budget_changed','message.discussion','swarm.cancelled'])
    assert.equal(events.filter(e => e.kind === kind).length, 1, kind);
  assert.equal(events.find(e=>e.kind==='swarm.created').payload.creationSource,'hq');
  const pause = events.find(e=>e.kind==='swarm.paused').payload;
  assert.equal(pause.transport,'dashboard');
  assert.equal(pause.requestedBy,'dashboard-user');
  assert.equal(pause.reason,'隔离维护');
  const budget = events.find(e=>e.kind==='swarm.budget_changed').payload;
  assert.deepEqual([budget.beforeCny,budget.afterCny,budget.changedBy,budget.reason],[10,15,'dashboard-user','隔离复核']);
  const meeting = events.find(e=>e.kind==='message.discussion').payload;
  assert.equal(meeting.owner,'owner:'+id);
  assert.equal(meeting.kind,'meeting');
  assert.equal(new Set(meeting.memberIds).size,2);
  const decisions = events.filter(e => e.kind === 'approval.decided');
  assert.equal(decisions.length, 2);
  assert.equal(new Set(approvals).size, 2);
  approvals.forEach((id,i) => {
    const decision = decisions.find(e => e.payload.approvalId === id)?.payload;
    assert.equal(decision?.approved,i===0);
    assert.equal(decision.decidedBy,'dashboard-user');
    assert.equal(decision.reason,i===0?'隔离批准':'隔离拒绝');
  });
  return {transport:pause.transport,budget:[budget.beforeCny,budget.afterCny],meetingRecipients:meeting.memberIds,
    decisions:decisions.map(({payload:{approvalId,approved,decidedBy,reason}})=>({approvalId,approved,decidedBy,reason}))};
}
export function verifyMeeting(meeting, selected, messages) {
  assert.ok(meeting.threadId && selected.length===2 && new Set(selected).size===2);
  assert.deepEqual([...meeting.memberIds].sort(),[...selected].sort());
  assert.deepEqual(messages.map(m=>m.recipientMemberId).sort(),[...selected].sort());
  assert.equal(new Set(messages.map(m=>m.messageId)).size,2);
  for(const m of messages) {
    assert.ok(m.messageId);
    assert.equal(m.senderMemberId,meeting.owner);
    assert.equal(m.payload.kind,'meeting');
    assert.equal(m.payload.threadId,meeting.threadId);
    assert.equal(m.payload.text,'隔离会议记录');
    assert.equal(m.receipt,'queued');
  }
  return messages.map(({messageId,recipientMemberId,receipt})=>({messageId,recipientMemberId,receipt}));
}
export function verifyBurst(events, swarmId, ids, messages) {
  const sent = events.filter(e=>e.kind==='message.sent');
  assert.equal(sent.length,32);
  for(const list of [ids,messages]) {
    assert.equal(list.length,32);
    assert.equal(new Set(list).size,32);
    assert.ok(list.every(id=>typeof id==='string' && id.length));
  }
  ids.forEach((id,i)=>{
    const p = sent.find(e=>e.payload.messageId===messages[i])?.payload;
    assert.equal(p?.swarmId,swarmId);
    assert.equal(p.senderMemberId,'owner:'+swarmId);
    assert.equal(p.kind,'chat');
    assert.equal(p.recipientMemberId,id);
  });
}
export function frameStats(times) {
  const frames = times.length - 1, ms = times.at(-1) - times[0];
  const gaps = times.slice(1).map((t,i) => t-times[i]).sort((a,b) => a-b);
  assert.ok(frames > 0 && gaps.every(g => g > 0 && Number.isFinite(g)));
  return {frames, ms, fps:frames*1000/ms, p95Ms:gaps[Math.ceil(frames*.95)-1], maxMs:gaps.at(-1)};
}
export function verifyTrace(live, demo, ms) {
  assert.ok(live > 0 && demo === 0 && ms >= 6000);
}

// Read-only IPC probe: worker.list is deliberately not a Dashboard method.
async function workers(meta, token, swarmId) {
  const socket = createConnection(meta.endpoint);
  socket.setTimeout(8000, () => socket.destroy());
  const lines = createInterface({input:socket})[Symbol.asyncIterator]();
  async function send(frame) {
    socket.write(JSON.stringify(frame)+'\n');
    return JSON.parse((await lines.next()).value);
  }
  try {
    const hello = await send({type:'hello',protocolVersion:1,token,client:{name:'hq-qa',version:'1',pid:process.pid}});
    assert.equal(hello.type,'hello_ack');
    assert.equal(hello.runtimeId,meta.runtimeId);
    assert.equal(hello.pid,meta.pid);
    const result = await send({type:'request',id:'qa',method:'worker.list',params:{swarmId}});
    assert.ok(result.ok && result.result.swarmId === swarmId);
    return result.result.workers;
  } finally { socket.destroy(); }
}

async function listen(server) {
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  const {port} = server.address();
  assert.ok(port > 1024 && ![7868,17868].includes(port));
  return port;
}

// Only the archival comparison uses a static origin. No API or fallback routes.
function archive(env) {
  const files = new Map();
  for (const name of ['hq.html','hq.js','hq-data.js','hq-scene.js','owner.css','owner.js','hq-engine.js']) {
    const engine = name === 'hq-engine.js';
    const path = engine ? 'vendor/hq-engine.js.gz' : 'src/'+name;
    const bytes = execFileSync('git',['show','94321f10:crates/tango-swarm/'+path],{env,maxBuffer:8000000,stdio:['ignore','pipe','ignore']});
    files.set(name === 'hq.html' ? '/hq/demo' : '/'+name, engine ? gunzipSync(bytes) : bytes);
  }
  return createServer((req,res) => {
    const body = files.get(req.url);
    if (!body || req.method !== 'GET') return res.writeHead(404).end();
    const mime = req.url.endsWith('.js') ? 'text/javascript' : req.url.endsWith('.css') ? 'text/css' : 'text/html';
    res.writeHead(200,{'Content-Type':mime+'; charset=utf-8','Cache-Control':'no-store'}).end(body);
  });
}

export function egoScript(args) {
  if(args.phase==='preflight') return `console.log('HQ_RESULT:'+JSON.stringify({ready:true}));`;
  return `{
    const diagnostic={step:'init'};
    let result;
    try { result=await (${exercise})(${JSON.stringify(args)},diagnostic); }
    catch (error) {
      diagnostic.kind=['AssertionError','TimeoutError','TypeError'].includes(error?.name)?error.name:'Error';
      try { await diagnostic.inspect?.(); } catch {}
      result={failure:diagnostic};
    }
    console.log('HQ_RESULT:'+JSON.stringify(result));
  }`;
}

class SafeFailure extends Error {}
export function egoResult(code,stdout,stderr='') {
  if(code!==0) throw new SafeFailure(code===null?'ego interrupted/timeout':'ego exit '+code);
  const lines=[stdout,stderr].flatMap(text=>text.split('\n')).filter(s=>s.startsWith('HQ_RESULT:'));
  let result;
  try { if(lines.length===1) result=JSON.parse(lines[0].slice(10)); } catch {}
  if(!result || typeof result!=='object') throw new SafeFailure('ego invalid result');
  if(result.failure) {
    const {step,kind,dialogs,canvases}=result.failure;
    const where=['init','space','ownership','route','emulation','ui'].includes(step)?step:'unknown';
    const reason=['AssertionError','TimeoutError','TypeError'].includes(kind)?kind:'Error';
    const counts=Number.isInteger(dialogs)&&Number.isInteger(canvases)?` dialogs=${dialogs} canvases=${canvases}`:'';
    throw new SafeFailure(`ego ${where} ${reason}${counts}`);
  }
  return result;
}

export async function runRound(round,args) {
  let stdout='', stderr='';
  round.stdout.setEncoding('utf8').on('data',s => stdout+=s);
  round.stderr.setEncoding('utf8').on('data',s => stderr+=s);
  const done = once(round,'close');
  round.stdin.on('error',()=>{}).end(egoScript(args)+'\n');
  const [code] = await done;
  return egoResult(code,stdout,stderr);
}

let stage='preflight';
async function main() {
  assert.equal(process.argv.length,2,'no attach options');
  const ego = execFileSync('/usr/bin/which',['ego-browser'],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
  const egoEnv=Object.fromEntries(['HOME','PATH','TMPDIR','USER','LOGNAME','LANG','XDG_RUNTIME_DIR']
    .filter(k=>process.env[k]).map(k=>[k,process.env[k]]));
  let round;
  async function invoke(args) {
    round = spawn(ego,['nodejs'],{env:egoEnv,timeout:args.phase==='preflight'?15000:180000,stdio:['pipe','pipe','pipe']});
    return runRound(round,args);
  }
  assert.deepEqual(await invoke({phase:'preflight'}),{ready:true});
  console.log('ego preflight OK');
  stage='setup';
  const binary = fileURLToPath(new URL('../../../target/debug/tango-swarm-runtime',import.meta.url));
  const home = realpathSync(mkdtempSync('/tmp/hq-ego-'));
  const root = home+'/runtime', project = home+'/project', output = home+'/evidence';
  const name = 'hq-'+crypto.randomUUID();
  const env = {HOME:home, CFFIXED_USER_HOME:home, TMPDIR:home+'/', TANGO_HOME:home+'/tango', TANGO_SWARM_HOME:root,
    PATH:'/usr/bin:/bin:/usr/sbin:/sbin', GIT_CONFIG_NOSYSTEM:'1', LANG:'en_US.UTF-8'};
  for (const path of [project,output,env.TANGO_HOME]) mkdirSync(path);
  const before = archive(env), reservation = createServer();
  let child;
  const abort = () => { round?.kill(); child?.kill(); };
  process.once('SIGINT',abort); process.once('SIGTERM',abort);
  console.log('evidence:',output,'TaskSpace:',name);
  stage='runtime';
  try {
    const baseline = 'http://127.0.0.1:'+await listen(before);
    const port = await listen(reservation), host = 'http://127.0.0.1:'+port;
    writeFileSync(env.TANGO_HOME+'/config.json',JSON.stringify({swarm:{dashboardPort:port,idleExitSeconds:0}}));
    await new Promise(resolve => reservation.close(resolve));
    child = spawn(binary,['serve','--root',root],{cwd:project,env,stdio:'ignore'});
    await once(child,'spawn');
    const meta = () => JSON.parse(readFileSync(root+'/runtime.json','utf8'));
    const listener = () => execFileSync('lsof',['-nP','-a','-p',String(child.pid),`-iTCP@127.0.0.1:${port}`,'-sTCP:LISTEN','-t'],{env,encoding:'utf8',stdio:['ignore','pipe','ignore']});
    const deadline = Date.now()+15000;
    while (true) {
      assert.ok(child.exitCode === null && !child.signalCode && Date.now()<deadline,'own Runtime failed to listen');
      try { if (meta().pid === child.pid && listener().trim() === String(child.pid)) break; } catch {}
      await delay(150);
    }
    const identity = meta();
    const guard = () => {
      assert.ok(child.exitCode === null && !child.signalCode);
      verifyInstance(root,child.pid,meta(),listener(),identity);
    };
    guard();
    const token = readFileSync(root+'/auth.token','utf8').trim();
    const rpc = async (method,params={}) => {
      assert.ok(child.exitCode === null && !child.signalCode);
      const res = await fetch(host+'/api/rpc',{method:'POST',redirect:'error',signal:AbortSignal.timeout(12000),
        headers:{Authorization:'Bearer '+token,'X-Tango-Dashboard':'1','Content-Type':'application/json'},body:JSON.stringify({method,params})});
      const data = await res.json();
      assert.ok(data.ok,method+' '+data.error?.code);
      return data.result;
    };
    const status = async () => {
      guard();
      const rt = await rpc('runtime.status');
      verifyInstance(root,child.pid,identity,listener(),rt);
      assert.equal(rt.activeProcesses,0);
      return rt;
    };
    assert.equal((await fetch(host+'/api/status',{redirect:'error'})).status,401);
    await status();
    assert.deepEqual((await rpc('swarm.list')).swarms,[]);
    const report = {port,pid:child.pid,runtimeId:identity.runtimeId,baseline:'94321f10',phases:{}};
    const save = () => writeFileSync(output+'/report.json',JSON.stringify(report,null,2));
    let targetId;
    async function run(phase,extra={}) {
      stage=phase;
      await status();
      const result=await invoke({name,phase,host,baseline,output,project,root,...extra,targetId});
      stage=phase+' verification';
      if(phase==='create') {
        assert.ok(typeof result.targetId==='string' && result.targetId.trim(),'missing ego target');
        targetId=result.targetId;
        delete result.targetId;
      }
      if (result.times) { result.frames = frameStats(result.times); delete result.times; }
      report.phases[phase] = result;
      save(); console.log(phase,result);
      return result;
    }
    await run('create');
    const {swarms} = await rpc('swarm.list');
    assert.equal(swarms.length,1);
    const {swarmId} = swarms[0], scope = {swarmId};
    async function state(expected,budget) {
      const {swarm} = await rpc('swarm.get',scope);
      assert.equal(swarm.state,expected);
      assert.equal(swarm.budgetCny,budget);
      const rows = await workers(identity,token,swarmId);
      verifyWorkers(rows,(await status()).activeProcesses);
      report.phases[expected+'-'+budget] = {swarmId,workers:rows.length,processes:0};
      return swarm;
    }
    assert.equal((await state('running',10)).autonomy,'guarded');
    assert.equal((await rpc('coordinator.status',scope)).state,'running');
    await run('pause');
    assert.equal((await state('paused',10)).pauseReason,'隔离维护');
    await run('resume'); await state('running',10);
    await run('budget'); await state('running',15);
    const {selected}=await run('owner',{swarmId});
    const {messages}=await rpc('message.list',scope);
    const approvals = [];
    for (const decision of ['批准','拒绝']) {
      const {approvalId} = await rpc('approval.request',{swarmId,kind:'qa'});
      approvals.push(approvalId);
      await run(decision,{approvalId});
      const row = (await rpc('approval.list',scope)).approvals.find(a=>a.approvalId===approvalId);
      assert.equal(row.status,decision==='批准'?'approved':'denied');
      assert.equal(row.reason,'隔离'+decision); assert.equal(row.decidedBy,'dashboard-user');
    }
    const {live} = await run('cancel'); await state('cancelled',15);
    const {events} = await rpc('audit.query',{swarmId,strictScope:true,limit:500});
    report.transitions = verifyAudit(events,swarmId,approvals);
    report.receipts = verifyMeeting(events.find(e=>e.kind==='message.discussion').payload,selected,messages);
    report.audit = events.map(({seq,kind})=>({seq,kind}));
    const demo = await run('demo'); verifyTrace(live,demo.calls,demo.ms);
    await run('mobile');
    // The creation form defaults to 16 members. Separate load fixture, no process grants.
    const load = await rpc('swarm.create',{goal:'隔离压力采样',maxMembers:32,budgetCny:1,autonomy:'guarded',autoPlan:false});
    const ids = [];
    for (let i=0;i<32;i++) ids.push((await rpc('member.add',{swarmId:load.swarmId,name:'QA'+i,role:'tester'})).memberId);
    const burst = await run('burst',{swarmId:load.swarmId,ids});
    const loadRows = await workers(identity,token,load.swarmId);
    verifyWorkers(loadRows,(await status()).activeProcesses);
    assert.equal(loadRows.length,32);
    const audit = await rpc('audit.query',{swarmId:load.swarmId,strictScope:true,limit:500});
    verifyBurst(audit.events,load.swarmId,ids,burst.messages);
    await run('before'); await run('after');
    await run('finish'); report.complete = true; save();
  } finally {
    before.close(); reservation.close();
    if (child?.pid && child.exitCode === null && !child.signalCode) {
      const stopped = once(child,'exit'); child.kill(); await stopped;
    }
    rmSync(root,{recursive:true,force:true});
    rmSync(project,{recursive:true,force:true});
    rmSync(env.TANGO_HOME,{recursive:true,force:true});
  }
}
if (process.argv[1] === fileURLToPath(import.meta.url)) await main().catch(error=>{
  console.error(`[${stage}]`,error instanceof SafeFailure ? error.message : '验证失败（已隐藏原始错误）');
  process.exitCode=1;
});
