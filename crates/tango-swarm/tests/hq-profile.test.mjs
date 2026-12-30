import test from 'node:test';
import assert from 'node:assert/strict';
import { summarize, probe } from './hq-profile.mjs';
import { checkTab, runProfile, profileResult } from './hq-profile-ego.mjs';
import {mkdtempSync,writeFileSync,rmSync} from 'node:fs';

const args={name:'hq-profile-random',host:'http://127.0.0.1:23456'};
const own={label:'p1',openedBy:'agent',targetId:'owned'};
async function simulate(log,{fail,rows=[own],late=rows,url,at=5,initial='about:blank',redirect,afterGoto,events=[]}={}) {
  const root=mkdtempSync('/tmp/profile-test-'), ids=Array.from({length:32},(_,i)=>'id'+i);
  writeFileSync(root+'/auth.token','fixture');
  let round=0,location=initial,read=false,navigated=false;
  const step=k=>{log.push(k);if(k===fail)throw Error('private details');};
  const page={url(){read=true;if(round===1)events.push(location);return round===at&&url||location;},
    goto(u){if(round===1){events.push('goto '+u);navigated=true;}location=redirect??u;},
    waitForFunction(){},selectOption(){},evaluate(fn){if(String(fn).includes('data-seat'))location+='/agent/2';},
    async cdp(method,{expression}){
      if(round===1)events.push(method);
      if(method!=='Runtime.evaluate')return;
      step('probe'+round);
      let tick;
      const performance={now:()=>1.123456789};
      const window={performance,requestAnimationFrame(fn){tick=fn;},cancelAnimationFrame(){}};
      const scene={getEngine:()=>({getHardwareScalingLevel:()=>1}),whenReadyAsync(){},render(){},activeCamera:{}};
      const document={querySelectorAll:()=>[{textContent:ids.join(' ')}]};
      const timer=(fn,ms)=>{assert.ok(ms>=6500);for(let i=0;i<800;i++){tick(i);scene.render();}fn();};
      const fetch=async(_,opts)=>({json:()=>({ok:true,result:{messageId:JSON.parse(opts.body).params.recipientMemberId}})});
      const run=Function('window','document','performance','sessionStorage','fetch','setTimeout','moduleFixture',
        'return '+expression.replace("import('/hq-engine.js')",'moduleFixture'));
      const value=await run(window,document,performance,{getItem:()=> 'fixture'},fetch,timer,{Engine:{LastCreatedScene:scene}});
      return {result:{value}};
    }};
  const task={tabs:()=>navigated&&afterGoto?afterGoto:round===at?(read?late:rows):[own],page:()=>page,
    finish(options){assert.deepEqual(options,{keep:[]});step('finish');}};
  async function invoke(source){
    round++;read=false;const lines=[];
    // Native AsyncFunction accepts await (…), but ego 0.6.5.39 does not.
    assert.ok(!/\bawait\s*\(/.test(source),'avoid parenthesized await in ego');
    assert.ok(!/\b(?:const|let|var)\s+fs\b/.test(source),'avoid ego fs binding');
    for(const binding of ['const run=async function profile','const checkTab=function checkTab','const probe=function probe'])
      assert.ok(source.indexOf(binding)>=0 && source.indexOf(binding)<source.indexOf('result=await run('),binding);
    const space=name=>{assert.equal(name,args.name);step(round===1?'create':'resume');return task;};
    const AsyncFunction=(async()=>{}).constructor;
    await new AsyncFunction('createTaskSpace','useTaskSpace','console',source)(round===1?space:null,round===1?null:space,{log:s=>lines.push(s)});
    assert.ok(lines.join('').length<512);
    return profileResult(0,'',lines.join('\n'));
  }
  try {await runProfile({...args,root,ids,swarmId:'test'},invoke,traces=>{
    assert.deepEqual(traces.burst.messages,ids);assert.equal(traces.mobile.draws.length,800);step('verify');
  },()=>step('save'));} finally {rmSync(root,{recursive:true});}
}

test('serialized rounds execute page probes without sending raw samples over ego',async()=>{
  const log=[];await simulate(log);
  assert.deepEqual(log,['create','probe1','resume','probe2','resume','probe3','resume','probe4','verify','save','resume','finish']);
  for(const fail of ['create','probe1','probe2','probe3','probe4','verify','save','finish']){
    const expected=fail.startsWith('probe')?'探针调用':({create:'创建空间',finish:'结束空间'})[fail]??'private details';
    const events=[];await assert.rejects(simulate(events,{fail}),{message:expected});
    assert.deepEqual(events,log.slice(0,log.indexOf(fail)+1));
  }
});

test('serialized blank control normalizes only the fresh owned Chrome new tab before CDP',async()=>{
  const initial='chrome://new-tab-page/',events=[];
  await simulate([],{initial,events});
  assert.deepEqual(events.slice(0,4),[initial,'goto about:blank','about:blank','Emulation.setDeviceMetricsOverride']);
  for(const opts of [{initial:initial+'?x'},{initial:'chrome://newtab/'},{redirect:'about:blank#x'},{redirect:initial},
    {rows:[{...own,openedBy:'user'}]},{late:[own,own]},{afterGoto:[{...own,targetId:'other'}]}]){
    const calls=[],log=[];
    await assert.rejects(simulate(log,{initial,at:1,events:calls,...opts}),
      {message:opts.rows||opts.late||opts.afterGoto?'页面归属':'页面地址'});
    assert.deepEqual(log,['create']);
    assert.deepEqual(calls.filter(x=>x.startsWith('goto ')),opts.redirect||opts.afterGoto?['goto about:blank']:[]);
    assert.ok(!calls.some(x=>/^(Emulation|Runtime)\./.test(x)));
  }
  await assert.rejects(simulate([],{at:2,url:initial}),{message:'页面地址'});
});

test('profile never closes an ambiguous, changed or off-route page',async()=>{
  for(const opts of [{rows:[]},{rows:[own,own]},
    ...[{label:'p2'},{openedBy:undefined},{openedBy:'user'},{targetId:'other'},{targetId:' '}].map(t=>({rows:[{...own,...t}]})),
    ...[1,2,3,4,5].map(at=>({at,late:[own,own]})),
    ...['http://127.0.0.1:23457/hq/demo',args.host+'/hq/swarm/x',args.host+'/hq/demo?x',args.host+'/hq/demo#x'].map(url=>({url}))]){
    const log=[];await assert.rejects(simulate(log,opts));assert.ok(!log.includes('finish'));
  }
});

test('only constant failure stages cross the dual-stream boundary',()=>{
  const marker='HQ_RESULT:{"ready":true}';
  assert.deepEqual(profileResult(0,marker,''),{ready:true});
  for(const [code,out,err,stage] of [[null,'private','','中断'],[5,'','private','退出'],[0,marker,marker,'解析'],
    [0,'HQ_RESULT:{"failed":"private"}','','解析'],[0,'','HQ_RESULT:{"failed":"场景就绪"}','场景就绪']])
    assert.throws(()=>profileResult(code,out,err),e=>e.message.includes(stage)&&!e.message.includes('private'));
});

test('profile uses only its new singleton agent tab and isolated HQ routes',()=>{
  const tab={label:'p1',openedBy:'agent',targetId:'a'}, host='http://127.0.0.1:23456';
  assert.equal(checkTab([tab]),'a');
  assert.equal(checkTab([tab],'a',host,host+'/hq/demo'),'a');
  for(const rows of [[],[tab,tab],[{...tab,openedBy:undefined}],[{...tab,targetId:'b'}],[{...tab,targetId:' '} ]])
    assert.throws(()=>checkTab(rows,'a',host,host+'/hq/demo'));
  for(const url of [host+'/dashboard','http://127.0.0.1:23457/hq/demo']) assert.throws(()=>checkTab([tab],'a',host,url));
});

test('distinguish a 103 ms scheduler gap from slow draw, resize and long task',()=>{
  const stats=summarize({raf:[0,103,119,135], callbacks:[1,104,120,136],
    draws:[[1,4],[104,107],[120,219],[224,226]],tasks:[[130,210]],
    changes:[{kind:'resize',start:220,end:224}]});
  assert.equal(stats.raf.p95,103);
  assert.equal(stats.callbacks.p95,103);
  assert.equal(stats.render.p95,99);
  assert.equal(stats.gaps.p95,112);
  assert.deepEqual(stats.gaps.bins,[1,0,0,0,1,1]);
  assert.deepEqual(stats.slow.map(f=>[f.gap,f.render,f.outside,f.tasks,f.changes]),[[103,3,100,0,0],[112,99,13,1,0]]);
  assert.equal(stats.changes[0].ms,4);
  assert.equal(stats.tasks.max,80);
});

test('serialized probe times real calls, keeps return values and removes all hooks',()=>{
  let now=0, callback, cancelled;
  const win={performance:{now:()=>now},requestAnimationFrame(fn){callback=fn;return 7;},cancelAnimationFrame(id){cancelled=id;}};
  const scene={render(x){now+=3;return this===scene && x;}};
  const engine={getRenderWidth:()=>300,getRenderHeight:()=>200,getHardwareScalingLevel:()=>1,
    resize(){now+=2;},createRenderTargetTexture(){now+=4;return 42;},
    drawArraysType(){},bindFramebuffer(){},enableEffect(){}};
  const render=scene.render, resize=engine.resize;
  const stop=Function('return ('+probe+')')()(win,scene,engine);
  callback(0);assert.equal(scene.render('frame'),'frame');
  engine.resize();assert.equal(engine.createRenderTargetTexture(),42);
  engine.bindFramebuffer();engine.drawArraysType(0,0,3);
  now=16;callback(16);scene.render();engine.drawArraysType(0,0,3);engine.enableEffect();
  const result=stop();
  assert.deepEqual(result.draws,[[0,3],[16,19]]);
  assert.deepEqual(result.changes.map(c=>c.kind),['resize','createRenderTargetTexture']);
  assert.equal(result.tasks,null);
  assert.deepEqual(result.counts,{captures:1,restores:2,effects:1});
  assert.deepEqual(summarize(result).counts,result.counts);
  engine.bindFramebuffer();engine.drawArraysType();engine.enableEffect();
  assert.deepEqual(result.counts,{captures:1,restores:2,effects:1});
  assert.equal(scene.render,render);assert.equal(engine.resize,resize);assert.equal(cancelled,7);
});
