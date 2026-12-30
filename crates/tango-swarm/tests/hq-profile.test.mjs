import test from 'node:test';
import assert from 'node:assert/strict';
import { summarize, probe } from './hq-profile.mjs';
import { checkTab, runProfile } from './hq-profile-ego.mjs';

const args={name:'hq-profile-random',host:'http://127.0.0.1:23456'};
const own={label:'p1',openedBy:'agent',targetId:'owned'};
function simulate(log,{fail,rows=[own],url=args.host+'/hq/demo',targetId='owned',late=rows}={}) {
  function step(key){log.push(key);if(key===fail) throw Error('private details');}
  const task={tabs:()=>log.includes('url')?late:rows,
    page(label){assert.equal(label,'p1');return {url(){step('url');return url;}};},
    finish(options){assert.deepEqual(options,{keep:[]});step('finish');}};
  async function invoke(source){
    if(!log.length){
      step('collect');assert.doesNotMatch(source,/\.finish\(/);assert.match(source,/targetId/);
      return {targetId,traces:{burst:{}}};
    }
    step('resume');let result;
    const AsyncFunction=(async()=>{}).constructor;
    await new AsyncFunction('useTaskSpace','console',source)(name=>{
      assert.equal(name,args.name);return task;
    },{log(line){result=JSON.parse(line.slice('HQ_RESULT:'.length));}});
    return result;
  }
  return runProfile(args,invoke,async traces=>{assert.ok(traces.burst);step('verify');},async()=>step('save'));
}

test('profile finishes in a separate round only after verification and persistence',async()=>{
  const log=[];await simulate(log);
  assert.deepEqual(log,['collect','verify','save','resume','url','finish']);
  for(const fail of log){
    const events=[];await assert.rejects(simulate(events,{fail}),/private details/);
    assert.deepEqual(events,log.slice(0,log.indexOf(fail)+1));
  }
});

test('profile never closes an ambiguous, changed or off-route page',async()=>{
  for(const opts of [{targetId:' '},{targetId:null},{rows:[]},{rows:[own,own]},
    ...[{label:'p2'},{openedBy:undefined},{openedBy:'user'},{targetId:'other'}].map(t=>({rows:[{...own,...t}]})),
    {late:[own,own]},...['http://127.0.0.1:23457/hq/demo',args.host+'/hq/swarm/x',args.host+'/hq/demo?x',args.host+'/hq/demo#x'].map(url=>({url}))]){
    const log=[];await assert.rejects(simulate(log,opts));assert.ok(!log.includes('finish'));
  }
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
