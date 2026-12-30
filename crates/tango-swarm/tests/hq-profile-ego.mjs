// Standalone diagnostic, never loaded by the acceptance runner.
import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {once} from 'node:events';
import {mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {createServer} from 'node:net';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';
import {egoResult,egoScript,verifyInstance,verifyBurst} from './hq-ego.mjs';
import {probe,summarize} from './hq-profile.mjs';

export function checkTab(rows,id,host,url) {
  const t=rows?.[0];
  if(!Array.isArray(rows)||rows.length!==1||t?.label!=='p1'||t.openedBy!=='agent'||
    typeof t.targetId!=='string'||!t.targetId.trim()||(id!==undefined && t.targetId!==id)) throw Error('ownership');
  if(host && (new URL(url).origin!==host || !new URL(url).pathname.startsWith('/hq/'))) throw Error('route');
  return t.targetId;
}

// One round, one new TaskSpace. Never attach to a supplied tab or Runtime.
async function profile({name,host,root,swarmId,ids},checkTab,probe) {
  const fs=await import('node:fs/promises');
  const task=await createTaskSpace(name), id=checkTab(await task.tabs());
  const page=task.page('p1');
  async function guard(path) {
    checkTab(await task.tabs(),id);
    const url=await page.url();
    checkTab(await task.tabs(),id,host,url);
    if(path && new URL(url).pathname!==path) throw Error('unexpected path');
  }
  async function evaluate(expression) {
    const r=await page.cdp('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true});
    if(r.exceptionDetails) throw Error('probe');
    return r.result.value;
  }
  async function size(mobile) {
    await page.cdp('Emulation.setDeviceMetricsOverride',{mobile,width:mobile?390:1440,height:mobile?844:900,deviceScaleFactor:1});
    await page.cdp('Emulation.setTouchEmulationEnabled',{enabled:mobile,maxTouchPoints:5});
  }
  const traces={};
  await size(false);
  // Control before loading any application code. Only a fresh blank page qualifies.
  if(await page.url()!=='about:blank') throw Error('not blank');
  traces.blank=await evaluate(`(async()=>{const stop=(${probe})(window);await new Promise(r=>setTimeout(r,6600));return stop()})()`);
  for(const phase of ['desktop','mobile','burst']) {
    const mobile=phase==='mobile', burst=phase==='burst';
    if(burst) {
      await guard();
      await page.evaluate(t=>sessionStorage.setItem('tango.swarm.token',t),(await fs.readFile(root+'/auth.token','utf8')).trim());
    }
    await size(mobile);
    const path=burst?'/hq/swarm/'+swarmId:'/hq/demo';
    await page.goto(host+path); await guard(path);
    if(!burst) {
      await page.waitForFunction(()=>document.querySelectorAll('#floor [data-seat]').length===3);
      await page.selectOption('#demo-size','32');
    }
    await page.waitForFunction(()=>document.querySelectorAll('#floor [data-seat]').length===32);
    if(mobile) await page.evaluate(()=>document.querySelector('[data-seat="2"]').click());
    if(burst) {
      for(const [selector,label] of [['#floor-grid','活动大屏'],['dialog[open]','查看原始事件']]) {
        await page.waitForFunction(([s,t])=>[...document.querySelectorAll(s+' button')].some(b=>b.textContent===t&&!b.disabled),[selector,label]);
        await page.evaluate(([s,t])=>[...document.querySelectorAll(s+' button')].find(b=>b.textContent===t).click(),[selector,label]);
      }
      await page.waitForFunction(()=>[...document.querySelectorAll('.hq-activity pre')].some(p=>p.textContent.includes('swarm.created')));
    }
    await guard();
    traces[phase]=await evaluate(`(async()=>{
      const B=await import('/hq-engine.js'), s=B.Engine.LastCreatedScene, e=s.getEngine();
      await s.whenReadyAsync();
      const scale=e.getHardwareScalingLevel(), stop=(${probe})(window,s,e);
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      let messages,latencyMs,trace;
      try {
        const start=performance.now();
        if(${burst}) {
          const token=sessionStorage.getItem('tango.swarm.token');
          messages=await Promise.all(${JSON.stringify(ids)}.map(async(recipientMemberId,i)=>{
            const res=await fetch('/api/rpc',{method:'POST',redirect:'error',headers:{'Content-Type':'application/json','X-Tango-Dashboard':'1',Authorization:'Bearer '+token},
              body:JSON.stringify({method:'message.direct',params:{swarmId:${JSON.stringify(swarmId)},recipientMemberId,kind:'chat',text:'突发 '+i,idempotencyKey:'profile-'+i}})});
            return (await res.json()).result.messageId;
          }));
          while(true){
            const text=[...document.querySelectorAll('.hq-activity pre')].map(p=>p.textContent).join(' ');
            if(messages.every(id=>text.includes(id))) break;
            if(performance.now()-start>20000) throw Error('burst');
            await wait(50);
          }
          latencyMs=performance.now()-start;
        }
        await wait(Math.max(200,6600-performance.now()+start));
        if(s.isDisposed||document.hidden) throw Error('invalid view');
      } finally {trace=stop();}
      return {...trace,scale,endScale:e.getHardwareScalingLevel(),messages,latencyMs};
    })()`);
  }
  await guard(); await page.goto(host+'/hq/demo'); await guard('/hq/demo');
  return {targetId:id,traces};
}

async function finishProfile({name,host,targetId},checkTab) {
  const task=await useTaskSpace(name);
  checkTab(await task.tabs(),targetId);
  if(await task.page('p1').url()!==host+'/hq/demo') throw Error('route');
  checkTab(await task.tabs(),targetId);
  await task.finish({keep:[]});
  return {finished:true};
}

let stage='预检';
export async function runProfile(args,invoke,verify,save) {
  stage='采集';
  const {targetId,traces}=await invoke(`{const data=await (${profile})(${JSON.stringify(args)},${checkTab},${probe});console.log('HQ_RESULT:'+JSON.stringify(data));}`,180000);
  assert.ok(typeof targetId==='string' && targetId.trim());
  stage='实例与审计核验';
  await verify(traces);
  stage='采样核验与保存';
  await save(traces);
  stage='归属复核与结束';
  const scope={name:args.name,host:args.host,targetId};
  assert.deepEqual(await invoke(`{const data=await (${finishProfile})(${JSON.stringify(scope)},${checkTab});console.log('HQ_RESULT:'+JSON.stringify(data));}`,15000),{finished:true});
}

async function main() {
  assert.equal(process.argv.length,2);
  const ego=execFileSync('/usr/bin/which',['ego-browser'],{encoding:'utf8'}).trim();
  const egoEnv=Object.fromEntries(['HOME','PATH','TMPDIR','USER','LOGNAME','LANG','XDG_RUNTIME_DIR'].filter(k=>process.env[k]).map(k=>[k,process.env[k]]));
  let round, child;
  async function invoke(source,timeout) {
    round=spawn(ego,['nodejs'],{env:egoEnv,timeout,stdio:['pipe','pipe','pipe']});
    let out='',err='';
    round.stdout.setEncoding('utf8').on('data',s=>out+=s);
    round.stderr.setEncoding('utf8').on('data',s=>err+=s);
    const done=once(round,'close');
    round.stdin.on('error',()=>{}).end(source+'\n');
    return egoResult((await done)[0],out,err);
  }
  assert.deepEqual(await invoke(egoScript({phase:'preflight'}),15000),{ready:true});
  stage='隔离实例准备';
  const home=realpathSync(mkdtempSync('/tmp/hq-profile-')), root=home+'/runtime', project=home+'/project';
  const env={HOME:home,CFFIXED_USER_HOME:home,TMPDIR:home+'/',TANGO_HOME:home+'/tango',TANGO_SWARM_HOME:root,PATH:'/usr/bin:/bin:/usr/sbin:/sbin',GIT_CONFIG_NOSYSTEM:'1',LANG:'en_US.UTF-8'};
  const abort=()=>{round?.kill();child?.kill();};
  process.once('SIGINT',abort);process.once('SIGTERM',abort);
  const reservation=createServer();
  try {
    mkdirSync(project);mkdirSync(env.TANGO_HOME);
    reservation.listen(0,'127.0.0.1');await once(reservation,'listening');
    const {port}=reservation.address(),host='http://127.0.0.1:'+port;
    assert.ok(port>1024&&![7868,17868].includes(port));
    writeFileSync(env.TANGO_HOME+'/config.json',JSON.stringify({swarm:{dashboardPort:port,idleExitSeconds:0}}));
    await new Promise(resolve=>reservation.close(resolve));
    const binary=fileURLToPath(new URL('../../../target/debug/tango-swarm-runtime',import.meta.url));
    child=spawn(binary,['serve','--root',root],{cwd:project,env,stdio:'ignore'});await once(child,'spawn');
    const listener=()=>execFileSync('lsof',['-nP','-a','-p',String(child.pid),`-iTCP@127.0.0.1:${port}`,'-sTCP:LISTEN','-t'],{env,encoding:'utf8',stdio:['ignore','pipe','ignore']});
    const meta=()=>JSON.parse(readFileSync(root+'/runtime.json','utf8'));
    const deadline=Date.now()+15000;
    while(true){
      assert.ok(child.exitCode===null&&!child.signalCode&&Date.now()<deadline);
      try { if(meta().pid===child.pid&&listener().trim()===String(child.pid)) break; } catch {}
      await delay(150);
    }
    const identity=meta();
    verifyInstance(root,child.pid,identity,listener(),identity);
    assert.equal((await fetch(host+'/api/status',{redirect:'error'})).status,401);
    const token=readFileSync(root+'/auth.token','utf8').trim();
    async function rpc(method,params={}) {
      assert.ok(child.exitCode===null&&!child.signalCode);
      const res=await fetch(host+'/api/rpc',{method:'POST',redirect:'error',signal:AbortSignal.timeout(12000),headers:{'Content-Type':'application/json','X-Tango-Dashboard':'1',Authorization:'Bearer '+token},body:JSON.stringify({method,params})});
      const data=await res.json();assert.ok(data.ok);return data.result;
    }
    async function status(){
      const peer=await rpc('runtime.status');verifyInstance(root,child.pid,meta(),listener(),peer);
      assert.equal(peer.runtimeId,identity.runtimeId);assert.equal(peer.activeProcesses,0);
    }
    await status();assert.deepEqual((await rpc('swarm.list')).swarms,[]);
    const {swarmId}=await rpc('swarm.create',{goal:'隔离帧诊断',maxMembers:32,budgetCny:1,autonomy:'guarded',autoPlan:false});
    const ids=[];
    for(let i=0;i<32;i++) ids.push((await rpc('member.add',{swarmId,name:'QA'+i,role:'tester'})).memberId);
    await status();
    const args={name:'hq-profile-'+crypto.randomUUID(),host,root,swarmId,ids};
    const summary={};
    await runProfile(args,invoke,async traces=>{
      await status();
      verifyBurst((await rpc('audit.query',{swarmId,strictScope:true,limit:500})).events,swarmId,ids,traces.burst.messages);
      delete traces.burst.messages;
    },traces=>{
      for(const key of ['blank','desktop','mobile','burst']) {
        const trace=traces[key];assert.ok(trace.raf.length>1&&(key==='blank'||trace.draws.length>1));
        summary[key]=summarize(trace);
      }
      writeFileSync(home+'/profile.json',JSON.stringify({summary,traces},null,2));
    });
    for(const [key,{raf,render,gaps}] of Object.entries(summary)) console.log(key,{raf,render,gaps});
    console.log(home+'/profile.json');
  } finally {
    reservation.close();
    if(child?.pid&&child.exitCode===null&&!child.signalCode){const done=once(child,'exit');child.kill();await done;}
    for(const dir of [root,project,env.TANGO_HOME]) rmSync(dir,{recursive:true,force:true});
  }
}
if(process.argv[1]===fileURLToPath(import.meta.url)) await main().catch(()=>{console.error('隔离帧诊断失败：'+stage);process.exitCode=1;});
