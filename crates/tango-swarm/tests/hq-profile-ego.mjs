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

// Only the blank control creates a space. Subsequent rounds require its exact target.
async function profile({name,host,root,swarmId,ids,phase,targetId},checkTab,probe,d) {
  const io=await import('node:fs/promises');
  const blank=phase==='blank', mobile=phase==='mobile', burst=phase==='burst';
  d.step=blank?'创建空间':'恢复空间';
  const task=blank?await createTaskSpace(name):await useTaskSpace(name);
  d.step='页面归属';
  const id=checkTab(await task.tabs(),targetId), page=task.page('p1');
  async function ownedUrl() {
    d.step='页面归属';checkTab(await task.tabs(),id);
    d.step='页面地址';const url=await page.url();
    d.step='页面归属';checkTab(await task.tabs(),id);
    d.step='页面地址';return url;
  }
  async function guard(path) {
    const url=await ownedUrl();
    if(url!==(path==='about:blank'?path:host+path)) throw Error();
  }
  async function evaluate(expression) {
    d.step='探针调用';
    const r=await page.cdp('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true});
    d.step='探针回包';
    if(r.exceptionDetails||!r.result?.value) throw Error();
    if(r.result.value.failed){d.step=r.result.value.failed;throw Error();}
    return r.result.value;
  }
  async function size(mobile) {
    await page.cdp('Emulation.setDeviceMetricsOverride',{mobile,width:mobile?390:1440,height:mobile?844:900,deviceScaleFactor:1});
    await page.cdp('Emulation.setTouchEmulationEnabled',{enabled:mobile,maxTouchPoints:5});
  }
  const demo='/hq/demo', desk=demo+'/agent/2';
  if(blank) {
    const initial=await ownedUrl();
    if(initial==='chrome://new-tab-page/') {
      d.step='页面导航';await page.goto('about:blank');
      await guard('about:blank');
    } else if(initial!=='about:blank') throw Error();
  } else await guard(phase==='desktop'?'about:blank':burst?desk:demo);
  if(phase==='finish') {
    d.step='结束空间';await task.finish({keep:[]});return {finished:true};
  }
  d.step='设备模拟';await size(mobile);
  let trace;
  if(blank) {
    await guard('about:blank');
    trace=await evaluate(`(async()=>{
      const stop=(${probe})(window);let result;
      try {await new Promise(r=>setTimeout(r,6600));if(document.hidden)throw Error();}
      finally {result=stop();}
      return result;
    })()`);
    await guard('about:blank');
  } else {
    if(burst) {
      await guard(desk);
      d.step='隔离认证';
      await page.evaluate(t=>sessionStorage.setItem('tango.swarm.token',t),(await io.readFile(root+'/auth.token','utf8')).trim());
    }
    const path=burst?'/hq/swarm/'+swarmId:demo;
    d.step='页面导航';await page.goto(host+path); await guard(path);
    d.step='工位加载';
    if(!burst) {
      await page.waitForFunction(()=>document.querySelectorAll('#floor [data-seat]').length===3);
      await page.selectOption('#demo-size','32');
    }
    await page.waitForFunction(()=>document.querySelectorAll('#floor [data-seat]').length===32);
    if(mobile) {
      d.step='移动工位';await page.evaluate(()=>document.querySelector('[data-seat="2"]').click());
    }
    if(burst) {
      d.step='活动大屏';
      for(const [selector,label] of [['#floor-grid','活动大屏'],['dialog[open]','查看原始事件']]) {
        await page.waitForFunction(([s,t])=>[...document.querySelectorAll(s+' button')].some(b=>b.textContent===t&&!b.disabled),[selector,label]);
        await page.evaluate(([s,t])=>[...document.querySelectorAll(s+' button')].find(b=>b.textContent===t).click(),[selector,label]);
      }
      await page.waitForFunction(()=>[...document.querySelectorAll('.hq-activity pre')].some(p=>p.textContent.includes('swarm.created')));
    }
    await guard(mobile?desk:path);
    trace=await evaluate(`(async()=>{
      let failed='引擎加载';try {
      const B=await import('/hq-engine.js'), s=B.Engine.LastCreatedScene;
      failed='场景就绪';
      if(!s?.activeCamera)throw Error();
      await s.whenReadyAsync();const e=s.getEngine();
      failed='挂载探针';
      const scale=e.getHardwareScalingLevel(), stop=(${probe})(window,s,e);
      const wait=ms=>new Promise(r=>setTimeout(r,ms));
      let messages,latencyMs,trace;
      try {
        const start=performance.now();
        if(${burst}) {
          failed='突发请求';const token=sessionStorage.getItem('tango.swarm.token');
          messages=await Promise.all(${JSON.stringify(ids)}.map(async(recipientMemberId,i)=>{
            const res=await fetch('/api/rpc',{method:'POST',redirect:'error',headers:{'Content-Type':'application/json','X-Tango-Dashboard':'1',Authorization:'Bearer '+token},
              body:JSON.stringify({method:'message.direct',params:{swarmId:${JSON.stringify(swarmId)},recipientMemberId,kind:'chat',text:'突发 '+i,idempotencyKey:'profile-'+i}})});
            const data=await res.json();if(!data.ok||!data.result.messageId)throw Error();
            return data.result.messageId;
          }));
          failed='突发可见';
          while(true){
            const text=[...document.querySelectorAll('.hq-activity pre')].map(p=>p.textContent).join(' ');
            if(messages.every(id=>text.includes(id))) break;
            if(performance.now()-start>20000) throw Error('burst');
            await wait(50);
          }
          latencyMs=performance.now()-start;
        }
        failed='帧采样';await wait(Math.max(200,6600-performance.now()+start));
        if(s.isDisposed||document.hidden) throw Error('invalid view');
      } finally {trace=stop();}
      return {...trace,scale,endScale:e.getHardwareScalingLevel(),messages,latencyMs};
      }catch{return {failed};}
    })()`);
    await guard(mobile?desk:path);
    if(burst){d.step='返回演示页';await page.goto(host+demo);await guard(demo);}
  }
  d.step='采样落盘';
  await io.writeFile(root+'/'+phase+'.json',JSON.stringify(trace),{flag:'wx',mode:0o600});
  return {targetId:id,phase};
}

const steps=['初始化','创建空间','恢复空间','页面归属','页面地址','设备模拟','隔离认证','页面导航','工位加载','移动工位','活动大屏',
  '探针调用','探针回包','引擎加载','场景就绪','挂载探针','突发请求','突发可见','帧采样','返回演示页','采样落盘','结束空间'];
class Diagnostic extends Error {}
export function profileResult(code,out,err) {
  if(code!==0) throw new Diagnostic(code===null?'调用中断或超时':'调用退出');
  let value;
  try {value=egoResult(code,out,err);}catch{throw new Diagnostic('回包解析');}
  if('failed' in value) throw new Diagnostic(steps.includes(value.failed)?value.failed:'回包解析');
  return value;
}
function script(args) {
  return `{
    const d={step:'初始化'};let result;
    const run=${profile};
    const checkTab=${checkTab};
    const probe=${probe};
    try {result=await run(${JSON.stringify(args)},checkTab,probe,d);}
    catch {result={failed:${JSON.stringify(steps)}.includes(d.step)?d.step:'初始化'};}
    console.log('HQ_RESULT:'+JSON.stringify(result));
  }`;
}
let stage='预检';
export async function runProfile(args,invoke,verify,save) {
  const traces={};let targetId;
  for(const [phase,label] of Object.entries({blank:'空白页',desktop:'桌面',mobile:'移动',burst:'突发'})) {
    stage=label;
    const result=await invoke(script({...args,phase,targetId}),180000);
    if(result.phase!==phase||typeof result.targetId!=='string'||!result.targetId.trim()||
      (targetId!==undefined&&targetId!==result.targetId))throw new Diagnostic('回包解析');
    targetId=result.targetId;
    stage=label+'采样读取';
    const trace=JSON.parse(readFileSync(args.root+'/'+phase+'.json','utf8'));
    assert.ok(trace.raf.length>1&&(phase==='blank'||trace.draws.length>1));
    traces[phase]=trace;
  }
  stage='实例与审计核验';
  await verify(traces);
  stage='采样核验与保存';
  await save(traces);
  stage='归属复核与结束';
  const scope={name:args.name,host:args.host,targetId,phase:'finish'};
  if((await invoke(script(scope),15000)).finished!==true)throw new Diagnostic('回包解析');
}

async function main() {
  assert.equal(process.argv.length,2);
  const ego=execFileSync('/usr/bin/which',['ego-browser'],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
  const egoEnv=Object.fromEntries(['HOME','PATH','TMPDIR','USER','LOGNAME','LANG','XDG_RUNTIME_DIR'].filter(k=>process.env[k]).map(k=>[k,process.env[k]]));
  let round, child;
  async function invoke(source,timeout) {
    round=spawn(ego,['nodejs'],{env:egoEnv,timeout,stdio:['pipe','pipe','pipe']});
    let out='',err='';
    round.stdout.setEncoding('utf8').on('data',s=>out+=s);
    round.stderr.setEncoding('utf8').on('data',s=>err+=s);
    const done=once(round,'close');
    round.stdin.on('error',()=>{}).end(source+'\n');
    const [code]=await done.catch(()=>{throw new Diagnostic('调用启动');});
    return profileResult(code,out,err);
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
if(process.argv[1]===fileURLToPath(import.meta.url)) await main().catch(error=>{
  console.error('隔离帧诊断失败：'+stage+(error instanceof Diagnostic?' / '+error.message:''));process.exitCode=1;
});
