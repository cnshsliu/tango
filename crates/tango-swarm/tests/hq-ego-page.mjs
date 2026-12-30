// Serialized as one ego-browser nodejs round. No external bindings or inherited environment.
export async function exercise({name,phase,host,baseline,output,project,root,swarmId,approvalId,ids,targetId},diagnostic={}) {
  const assert = (await import('node:assert/strict')).default;
  const fs = await import('node:fs/promises');
  diagnostic.step='space';
  const task = phase === 'create' ? await createTaskSpace(name) : await useTaskSpace(name);
  diagnostic.step='ownership';
  // ego 0.6.5.39 exposes ownership on TaskSpace tab rows, not Page handles.
  async function ownedTarget() {
    const tabs=await task.tabs();
    assert.ok(Array.isArray(tabs) && tabs.length===1,'unexpected ego page count');
    const tab=tabs[0];
    assert.ok(tab?.label==='p1' && tab.openedBy==='agent','unexpected ego page owner');
    assert.ok(typeof tab.targetId==='string' && tab.targetId.trim(),'unexpected ego page target');
    return tab.targetId;
  }
  const current=await ownedTarget();
  if(phase!=='create') assert.equal(current,targetId,'unexpected ego page target');
  const page = task.page('p1');
  diagnostic.step='route';
  if(phase!=='create') {
    const expected=phase==='after'?baseline:host;
    const url=new URL(await page.url());
    assert.ok(url.origin===expected && url.pathname.startsWith('/hq/'),'unexpected ego page');
    if(phase==='finish') {
      assert.equal(url.pathname,'/hq/demo','unexpected ego page');
      diagnostic.step='ownership';
      assert.equal(await ownedTarget(),current,'unexpected ego page target');
      await task.finish({keep:[]});
      return {phase};
    }
  }
  diagnostic.inspect=async()=>{
    if(await ownedTarget()!==current) return;
    const url=new URL(await page.url());
    if(![host,baseline].includes(url.origin) || !/^\/hq(?:\/|$)/.test(url.pathname)) return;
    const {dialogs,canvases}=await page.evaluate(()=>({
      dialogs:document.querySelectorAll('dialog[open]').length,
      canvases:document.querySelectorAll('canvas').length
    }));
    if(Number.isInteger(dialogs) && Number.isInteger(canvases)) Object.assign(diagnostic,{dialogs,canvases});
  };
  diagnostic.step='emulation';
  const mobile = phase === 'mobile' || phase === 'pause';
  const width = mobile ? 390 : 1440, height = mobile ? 844 : 900;
  await page.cdp('Emulation.setDeviceMetricsOverride',{width,height,mobile,deviceScaleFactor:1});
  await page.cdp('Emulation.setTouchEmulationEnabled',{enabled:mobile,maxTouchPoints:5});
  diagnostic.step='ui';
  const wait = (fn,arg) => page.waitForFunction(fn,arg,{timeout:18000});
  const seen = text => wait(t=>[...document.querySelectorAll('dialog[open]')].some(d=>d.innerText.includes(t)),text);
  const shot = async label => {
    const {data} = await page.cdp('Page.captureScreenshot',{format:'png'});
    const png = Buffer.from(data,'base64');
    assert.equal(png.readUInt32BE(16),width); assert.equal(png.readUInt32BE(20),height);
    await fs.writeFile(output+'/'+label+'.png',png);
  };
  const touch = (type,point) => page.cdp('Input.dispatchTouchEvent',{type,touchPoints:point?[point]:[]});
  async function point(selector) {
    await page.waitForSelector(selector);
    return page.evaluate(s=>{
      const e=document.querySelector(s);
      e.scrollIntoView({block:'center'});
      const b=e.getBoundingClientRect(), x=b.left+b.width/2, y=b.top+b.height/2;
      if(!e.contains(document.elementFromPoint(x,y))) throw Error('occluded: '+s);
      return {x,y};
    },selector);
  }
  async function tap(selector) {
    await touch('touchStart',await point(selector)); await touch('touchEnd');
  }
  async function click(selector) {
    await page.snapshot({scope:'full_page'});
    return mobile ? tap(selector) : page.click(selector);
  }
  async function press(label,scope='dialog[open]') {
    const selector = scope+' button';
    await wait(([s,t])=>[...document.querySelectorAll(s)].some(b=>b.textContent===t && !b.disabled && !b.closest('[inert]')),[selector,label]);
    // Exact text, scoped to the visible modal (e.g. 暂停 vs 确认暂停).
    const path = await page.evaluate(([s,t])=>{
      const found=[...document.querySelectorAll(s)].filter(b=>b.textContent===t);
      if(found.length!==1) throw Error('ambiguous button '+t);
      const parts=[];
      for(let b=found[0];b.parentElement;b=b.parentElement)
        parts.unshift(':nth-child('+([...b.parentElement.children].indexOf(b)+1)+')');
      return 'html > '+parts.join(' > ');
    },[selector,label]);
    await click(path);
  }
  const fill = (label,value)=>page.fill(`dialog[open] [aria-label="${label}"]`,value);
  async function submit(label,title=label) {
    await press(label); await seen('确认'+title+'？');
    if(mobile) {
      assert.ok(await page.evaluate(()=>{
        const d=document.querySelector('.hq-panel[open]');
        return d.scrollWidth<=d.clientWidth+1 && d.getBoundingClientRect().right<=innerWidth;
      }));
      await shot('pause-confirm-mobile');
    }
    await press('确认'+title); await seen('已提交：'+title);
  }
  const live = ()=>wait(()=>document.querySelector('#live')?.dataset.state==='live' && !document.querySelector('#manage').disabled);
  const calls = ()=>page.evaluate(()=>performance.getEntriesByType('resource').filter(e=>new URL(e.name).pathname==='/api/rpc').length);
  const seats = n=>wait(n=>document.querySelectorAll('#floor [data-seat]').length===n,n);
  // Read Babylon objects in the document's own JS realm, not a second module graph.
  async function scene(fn,arg=null) {
    const expression=`(async()=>{const B=await import('/hq-engine.js');const s=B.Engine.LastCreatedScene;
      if(!s?.activeCamera || document.querySelector('#error').textContent)throw Error('HQ not ready');
      await s.whenReadyAsync();return (${fn})(s,s.getEngine(),B,${JSON.stringify(arg)})})()`;
    const response=await page.cdp('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});
    assert.ok(!response.exceptionDetails,response.exceptionDetails?.exception?.description);
    return response.result.value;
  }
  async function sample(burst) {
    return scene(async (s,e,B,burst)=>{
      const times=[], scale=e.getHardwareScalingLevel();
      const observer=s.onAfterRenderObservable.add(()=>times.push(performance.now()));
      const until=async fn=>{
        const start=performance.now();
        while(!fn()) {
          if(performance.now()-start>20000) throw Error('render or live event timeout');
          await new Promise(resolve=>setTimeout(resolve,50));
        }
      };
      try {
        await until(()=>times.length>=2);
        let latencyMs, messages;
        if(burst) {
          const start=performance.now();
          const token=sessionStorage.getItem('tango.swarm.token');
          // Real, scoped fixture traffic. No interception of HQ requests.
          const responses=await Promise.all(burst.ids.map(async (recipientMemberId,i)=>{
            const response=await fetch('/api/rpc',{method:'POST',redirect:'error',headers:{'Content-Type':'application/json',
              'X-Tango-Dashboard':'1',Authorization:'Bearer '+token},body:JSON.stringify({method:'message.direct',params:{
                swarmId:burst.swarmId,recipientMemberId,kind:'chat',text:'突发 '+i,idempotencyKey:'qa-'+i}})});
            const data=await response.json();
            if(!data.ok || !data.result.messageId) throw Error('burst failed');
            return data.result.messageId;
          }));
          await until(()=>{
            const raw=[...document.querySelectorAll('.hq-activity pre')].map(e=>e.textContent).join('\n');
            return responses.every(id=>raw.includes(id));
          });
          latencyMs=performance.now()-start;
          messages=responses;
        }
        const last=times.length;
        await until(()=>times.length>last && times.at(-1)-times[0]>=6500);
        return {times,scaleStart:scale,scaleEnd:e.getHardwareScalingLevel(),latencyMs,messages,meshes:s.meshes.length};
      } finally {s.onAfterRenderObservable.remove(observer);}
    },burst || null);
  }
  if(phase==='create') {
    // Use HQ's bearer path. Never put credentials in the URL, command line or cookie jar.
    await page.goto(host+'/hq/demo');
    assert.equal(await page.evaluate(()=>location.origin),host);
    await page.evaluate(t=>{sessionStorage.setItem('tango.swarm.token',t);},(await fs.readFile(root+'/auth.token','utf8')).trim());
    await page.goto(host+'/hq'); await live();
    await click('#dock button:first-child');
    await wait(()=>location.pathname==='/hq/ceo'); await live();
    await click('#manage'); await press('新建项目');
    await fill('项目目标','隔离调研'); await fill('验收标准（一行一项）','有证据');
    await fill('项目根目录（可选）',project); await fill('模板 ID（留空自动推荐）','research-analysis');
    await press('只读预览'); await seen('尚未创建');
    await page.selectOption('[aria-label="权限模式"]','guarded'); await fill('硬预算（元）','10');
    await submit('创建并启动'); await seen('运行中'); await shot('created');
    return {phase,width,height,targetId:current};
  } else if(phase==='pause') {
    await press('查看项目'); await seen('项目诊断'); await fill('暂停或调整预算原因','隔离维护');
    await submit('暂停');
  } else if(phase==='resume') {
    await press('查看项目'); await seen('隔离维护'); await submit('恢复','恢复调度');
  } else if(phase==='budget') {
    await press('查看项目'); await seen('项目诊断'); await fill('暂停或调整预算原因','隔离复核');
    await fill('新硬预算（元）','15'); await submit('调整预算');
  } else if(phase==='owner') {
    await press('进入办公室'); await wait(id=>location.pathname==='/hq/swarm/'+id,swarmId); await live();
    await press('会议桌','#floor-grid'); await seen('会议选择');
    await click('dialog[open] label:nth-of-type(1) input'); await click('dialog[open] label:nth-of-type(2) input');
    const selected=await page.evaluate(()=>[...document.querySelectorAll('dialog[open] input:checked')].map(e=>e.value));
    assert.equal(selected.length,2);
    await page.fill('dialog[open] textarea','隔离会议记录'); await press('发起会议 · Meeting');
    await seen('Runtime accepted'); await seen('回执 · Receipts (2)');
    await wait(()=>[...document.querySelectorAll('dialog[open] section p')].filter(p=>
      p.innerText.includes('隔离会议记录') && p.innerText.includes('queued')).length===2);
    await shot('owner'); await press('关闭 · Close');
    return {selected};
  } else if(approvalId) {
    await click('#floor-approval'); await seen(approvalId); await fill('审批理由','隔离'+phase);
    await submit(phase); await press('关闭');
    return {approvalId};
  } else if(phase==='cancel') {
    await click('#manage'); await seen('¥15'); await submit('取消项目','取消项目并撤销租约（不可恢复）');
    await press('关闭'); await press('活动大屏','#floor-grid'); await press('查看原始事件');
    await seen('swarm.cancelled'); await seen('approval.decided'); await seen('message.discussion');
    await shot('audit'); return {live:await calls()};
  } else if(phase==='demo' || phase==='mobile') {
    await page.goto(host+'/hq/demo'); await seats(3);
    const versions=await page.evaluate(()=>[...document.querySelector('#demo-size').options].map(o=>Number(o.value)));
    assert.deepEqual(versions,[1,3,6,8,12,16,32]);
    const counts=[];
    for(const n of mobile?[32]:[...versions,1,32,1,32]) {
      await page.selectOption('#demo-size',String(n)); await seats(n);
      counts.push(await scene((s,e,B,n)=>{
        if(window.previousScene && (!window.previousScene.isDisposed || window.previousScene.meshes.length)) throw Error('scene retained');
        window.previousScene=s;
        if(e.scenes.length!==1) throw Error('multiple scenes');
        for(const nodes of [s.transformNodes.filter(m=>m.name.startsWith('hq_person_')),s.meshes.filter(m=>m.name==='seat'),s.meshes.filter(m=>m.name.startsWith('电脑 · '))])
          if(nodes.length!==n || new Set(nodes.map(m=>m.position.x+','+m.position.z)).size!==n) throw Error('invalid layout '+n);
        return {n,meshes:s.meshes.length,textures:s.textures.length,materials:s.materials.length,cache:e.getLoadedTexturesCache().length};
      },n));
    }
    for(const n of [1,32]) {
      const rows=counts.filter(r=>r.n===n);
      for(const row of rows.slice(1)) assert.deepEqual(row,rows[0]);
    }
    if(mobile) {
      assert.ok(await page.evaluate(()=>innerWidth===390 && innerHeight===844 && document.documentElement.scrollWidth===390 && matchMedia('(pointer:coarse)').matches));
      const z=await scene(s=>s.activeCamera.position.z);
      await page.evaluate(()=>{
        document.querySelector('[data-key="KeyW"]').addEventListener('pointerdown',e=>{
          window.trustedTouch=e.isTrusted && e.pointerType==='touch';
        },{once:true});
      });
      await touch('touchStart',await point('[data-key="KeyW"]'));
      try {
        await wait(()=>window.trustedTouch===true);
        await scene(async (s,e,B,z)=>new Promise((resolve,reject)=>{
          const start=performance.now(); const o=s.onAfterRenderObservable.add(()=>{
            if(s.activeCamera.position.z>z+.03 || performance.now()-start>3000) {
              s.onAfterRenderObservable.remove(o); s.activeCamera.position.z>z+.03?resolve(true):reject(Error('touch did not move'));
            }
          });
        }),z);
      } finally { await touch('touchEnd'); }
      await tap('#floor-toggle'); await tap('[data-seat="2"]'); await wait(()=>location.pathname.endsWith('/agent/2'));
    } else {
      await page.focus('#world'); await page.keyboard.press('c');
      assert.ok(await page.evaluate(()=>document.querySelector('#manage').disabled && !document.querySelector('dialog[open]')));
    }
    await shot(phase+'-32');
    const perf=await sample(); const requests=await calls(); assert.equal(requests,0);
    return {...perf,counts,calls:requests,ms:perf.times.at(-1)-perf.times[0]};
  } else if(phase==='burst') {
    await page.goto(host+'/hq/swarm/'+swarmId); await live(); await seats(32);
    await press('活动大屏','#floor-grid'); await press('查看原始事件'); await seen('swarm.created');
    const perf=await sample({ids,swarmId}); await shot('burst'); return perf;
  } else if(phase==='before' || phase==='after') {
    await page.goto((phase==='before'?baseline:host)+'/hq/demo'); await seats(3);
    for(const [view,pos,target] of [['aisle',[0,2.38,-4.55],[0,1.55,0]],['desk',[3.8,1.76,-1.85],[2.95,1.22,0]]]) {
      const data=await scene((s,e,B,[p,t])=>{
        e.stopRenderLoop(); e.setHardwareScalingLevel(1);
        s.activeCamera.position.set(...p); s.activeCamera.setTarget(new B.Vector3(...t)); s.render();
        if(e.getRenderWidth()!==1440 || e.getRenderHeight()!==900) throw Error('wrong resolution');
        return e.getRenderingCanvas().toDataURL().split(',')[1];
      },[pos,target]);
      assert.ok(data.length>20000,'empty canvas');
      await fs.writeFile(output+'/'+phase+'-'+view+'.png',Buffer.from(data,'base64'));
    }
  } else throw Error('unknown phase');
  return {phase,width,height};
}
