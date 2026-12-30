// Diagnostic only. Serialized into the document realm; no application hooks.
export function probe(win, scene, engine) {
  const now=()=>win.performance.now(), raf=[], callbacks=[], draws=[], changes=[], undo=[];
  const tasks=win.PerformanceObserver?.supportedEntryTypes?.includes('longtask') ? [] : null;
  const collect=entries=>{ for(const {startTime,duration} of entries) tasks.push([startTime,startTime+duration]); };
  const observer=tasks && new win.PerformanceObserver(list=>collect(list.getEntries()));
  observer?.observe({type:'longtask'});
  let id;
  function tick(stamp) {
    callbacks.push(now()); raf.push(stamp);
    id=win.requestAnimationFrame(tick);
  }
  id=win.requestAnimationFrame(tick);
  const counts={captures:0,restores:0,effects:0};
  function time(obj,kind,counter) {
    const fn=obj[kind], own=Object.hasOwn(obj,kind);
    if(typeof fn!=='function') return;
    obj[kind]=function(...args) {
      // Engine-wide call counts, not cache hits or actual GPU state changes.
      if(counter) {
        counts[counter]++;
        return fn.apply(this,args);
      }
      const start=now();
      try { return fn.apply(this,args); }
      finally {
        const end=now();
        if(kind==='render') draws.push([start,end]);
        else changes.push({kind,start,end,scale:engine.getHardwareScalingLevel(),
          width:engine.getRenderWidth(),height:engine.getRenderHeight()});
      }
    };
    undo.push(()=>{ if(own) obj[kind]=fn; else delete obj[kind]; });
  }
  if(scene) {
    time(scene,'render');
    time(engine,'bindFramebuffer','captures');
    time(engine,'drawArraysType','restores');
    time(engine,'enableEffect','effects');
    for(const key of ['resize','setHardwareScalingLevel','createRenderTargetTexture']) time(engine,key);
  }
  return ()=>{
    win.cancelAnimationFrame(id);
    for(const restore of undo) restore();
    if(observer) { collect(observer.takeRecords()); observer.disconnect(); }
    return {raf,callbacks,draws,tasks,changes,counts};
  };
}

export function summarize({raf,callbacks,draws,tasks,changes,counts}) {
  const diff=a=>a.slice(1).map((v,i)=>v-a[i]);
  function dist(values) {
    const sorted=values.slice().sort((a,b)=>a-b);
    const at=q=>sorted[Math.ceil(q*sorted.length)-1] ?? null;
    const bins=[0,0,0,0,0,0];
    for(const v of values) bins[[20,35,50,90,110,Infinity].findIndex(x=>v<x)]++;
    return {n:values.length,p50:at(.5),p95:at(.95),max:at(1),bins};
  }
  const gaps=diff(draws.map(d=>d[1])), slow=[];
  gaps.forEach((gap,i)=>{
    if(gap<50) return;
    const prev=draws[i][1], [start,end]=draws[i+1];
    slow.push({end,gap,render:end-start,outside:start-prev,
      tasks:tasks===null?null:tasks.filter(([a,b])=>a<end && b>prev).length,
      changes:changes.filter(c=>c.start<end && c.end>=prev).length});
  });
  return {raf:dist(diff(raf)),callbacks:dist(diff(callbacks)),render:dist(draws.map(([a,b])=>b-a)),
    gaps:dist(gaps),slow,counts,tasks:tasks && dist(tasks.map(([a,b])=>b-a)),
    changes:changes.map(c=>({...c,ms:c.end-c.start}))};
}
