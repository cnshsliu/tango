import test from 'node:test';
import assert from 'node:assert/strict';
import { team } from '../src/hq-data.js';
import { buildRoom, deskSignal, renderScale, officeLayout, canStand, memberTarget } from '../src/hq-scene.js';
import { gunzipSync } from 'node:zlib';
import { readFileSync } from 'node:fs';

import { gestureKey, visitorArms, aimedMember, gestureSounds } from '../src/hq-scene.js';

test('audio is gesture unlocked, muted on dispose, and releases each voice', t => {
  const previous = globalThis.AudioContext;
  t.after(() => { globalThis.AudioContext = previous; });
  let close = 0, release = 0, cleanup;
  const starts = [];
  const param = { setValueAtTime(){}, exponentialRampToValueAtTime(){}, linearRampToValueAtTime(){} };
  globalThis.AudioContext = class {
    currentTime = 0;
    state = 'running';
    createGain() { return { gain:param, connect(){}, disconnect(){ release++; } }; }
    createOscillator() { return { frequency:param, connect:g => g, disconnect(){ release++; },
      start(t){ starts.push(t); }, stop(){ this.onended(); } }; }
    async close(){ close++; }
  };
  const fx = gestureSounds({ onDisposeObservable:{ addOnce(fn){ cleanup = fn; } } });
  fx.play('warning');
  fx.unlock(); fx.play('warning');
  assert.deepEqual(starts,[0,.083,.166,.18]);
  fx.dispose(); fx.play('reward');
  assert.equal(starts.length,4);
  fx.unlock(); fx.play('reward'); cleanup();
  assert.equal(starts.length,6);
  assert.equal(release,12);
  assert.equal(close,2);
});

test('only deliberate canvas shortcuts start gestures', () => {
  const canvas = {}, e = { target: canvas, code: 'KeyR' };
  assert.equal(gestureKey(e, canvas, canvas), 'reward');
  assert.equal(gestureKey({ ...e, code: 'KeyP' }, canvas, canvas), 'warning');
  for (const extra of [{ code: 'KeyE' }, { target: {} }, { keyCode: 229 },
    ...['defaultPrevented','repeat','isComposing','altKey','ctrlKey','metaKey','shiftKey'].map(k => ({[k]:true}))])
    assert.equal(gestureKey({ ...e, ...extra }, canvas, canvas), null);
  assert.equal(gestureKey(e, canvas, {}), null);
});

test('vendored Babylon geometry follows desk signals without rebuilding the scene', async () => {
  const bytes = readFileSync(new URL('../vendor/hq-engine.js.gz', import.meta.url));
  const B = await import('data:text/javascript;base64,' + gunzipSync(bytes).toString('base64'));
  // The offline build omits NullEngine. Stub GPU buffers only; use real joints and meshes.
  const engine = new B.Engine(null);
  engine._features = {};
  engine._caps = {};
  engine.createVertexBuffer = engine.createIndexBuffer = () => ({references:1});
  engine._releaseBuffer = () => true;
  engine.wipeCaches = () => {};
  const scene = new B.Scene(engine);
  let signal = 'away';
  const tick = buildRoom(B, scene, {desks:[{x:2.4,z:0,identity:'m',signal:()=>signal}],
    stations:[{x:-2.65,z:-3.25,label:'人工工位'}]});
  const person = scene.getTransformNodeByName('hq_person_0');
  const light = scene.getMeshByName('hq_signal_0');
  assert.equal(person.isEnabled(), false);
  const camera = new B.FreeCamera('visitor', new B.Vector3(1.83, 1.1, -2), scene);
  const arms = visitorArms(B, scene, camera);
  const count = scene.meshes.length;
  assert.ok(scene.meshes.some(m => m.material?.name === 'hq_sign_人工工位'));
  signal = 'typing'; tick(1);
  assert.equal(person.isEnabled(), true);
  assert.equal(light.material.name, 'hq_live');
  const elbow = scene.getTransformNodeByName('hq_elbow_0');
  assert.ok(elbow.rotation.x < 0);
  signal = 'idle'; tick(2);
  assert.ok(elbow.rotation.x === 0);
  assert.equal(light.material.name, 'hq_glowWarm');
  const left = scene.getTransformNodeByName('visitor-left');
  const reward = scene.getTransformNodeByName('reward'), warning = scene.getTransformNodeByName('warning');
  assert.ok(left.isEnabled() && left.getChildMeshes().length >= 9);
  assert.ok(!reward.isEnabled() && !warning.isEnabled());
  for (const mesh of camera.getChildMeshes()) assert.equal(mesh.isPickable, false);
  for (const mesh of scene.meshes) mesh.computeWorldMatrix(true);
  const lock = aimedMember(scene, camera, 's');
  assert.deepEqual(lock, { swarmId: 's', memberId: 'm' });
  const wall = B.MeshBuilder.CreateBox('block', {size:0.2}, scene);
  wall.position.set(1.83,1.1,-1.5); wall.isPickable = false; wall.computeWorldMatrix(true);
  assert.equal(aimedMember(scene, camera, 's'), null);
  wall.dispose();
  camera.position.z = -5;
  assert.equal(aimedMember(scene, camera, 's'), null);
  arms.start('reward', lock);
  let now = 2;
  const step = (n, target = lock, reduced = false) => Array.from({length:n}, () => {
    tick(now += .05);
    return arms.tick(.05, 1.6, false, reduced, () => target);
  }).filter(Boolean);
  step(6);
  assert.ok(reward.isEnabled() && !warning.isEnabled());
  arms.start('warning', lock);
  step(1);
  assert.ok(!warning.isEnabled());
  step(7);
  assert.ok(!reward.isEnabled() && warning.isEnabled());
  assert.deepEqual(step(35), [{...lock, kind:'warning'}]);
  assert.ok(!reward.isEnabled() && !warning.isEnabled());
  for (const change of [{memberId:'other'}, {swarmId:'other'}, {taskId:'other'}]) {
    arms.start('reward', lock);
    assert.deepEqual(step(35, {...lock, ...change}), []);
  }
  arms.start('warning', lock); step(6); arms.reset();
  assert.deepEqual(step(35), []);
  arms.start('warning', lock); step(5); step(1, null);
  assert.deepEqual(step(30), [], 'reacquiring after a miss cannot trigger contact');
  arms.start('warning', lock);
  const head = scene.getTransformNodeByName('inflatable');
  const body = scene.getTransformNodeByName('hq_body_0');
  assert.deepEqual(step(15), [{...lock, kind:'warning'}]);
  assert.ok(head.scaling.y < .8 && body.rotation.z !== 0);
  arms.start('warning', lock);
  step(2);
  assert.ok(head.scaling.y > 1 && warning.isEnabled());
  assert.deepEqual(step(11), [{...lock, kind:'warning'}]);
  step(25);
  assert.ok(!warning.isEnabled() && body.rotation.z === 0);
  arms.start('reward', lock);
  assert.deepEqual(step(15), [{...lock, kind:'reward'}]);
  assert.ok(reward.isDescendantOf(person));
  const cap = scene.getTransformNodeByName('bottle-cap');
  assert.ok(cap.isEnabled());
  step(14);
  assert.ok(!cap.isEnabled());
  const face = scene.getTransformNodeByName('hq_head_0');
  const mouth = B.Vector3.TransformCoordinates(new B.Vector3(0,.032,.106),face.computeWorldMatrix(true));
  const neck = B.Vector3.TransformCoordinates(new B.Vector3(0,.19,0),reward.computeWorldMatrix(true));
  assert.ok(B.Vector3.Distance(mouth,neck)<.06, `sip: ${mouth} vs ${neck}`);
  step(30);
  assert.ok(!reward.isEnabled() && reward.isDescendantOf(camera));
  arms.start('warning', lock);
  assert.deepEqual(step(15,lock,true), [{...lock, kind:'warning'}]);
  assert.equal(head.scaling.y,1);
  assert.equal(body.rotation.z,0);
  arms.reset();
  arms.visible(false);
  assert.equal(left.isEnabled(), false);
  signal = 'away'; tick(3);
  assert.equal(person.isEnabled(), false);
  assert.equal(scene.meshes.length, count);
  scene.dispose();
  for (const n of [1,3,6,8,12,16,32]) {
    const roster = Array.from({length:n}, (_,i)=>({memberId:String(i),signal:'typing'}));
    const layout = officeLayout(roster, i => roster[i].signal);
    const next = new B.Scene(engine);
    const approval = { x: -3.8, z: layout.depth / 2 - 2, label: '审批桌', approval: true };
    const animate = buildRoom(B, next, { ...layout, stations: [approval] });
    const sign = next.meshes.find(m => m.material?.name === 'hq_sign_审批桌');
    assert.equal(sign.metadata.destination, '审批桌');
    assert.equal(canStand(layout, approval.x, approval.z), false);
    assert.ok(canStand(layout, 0, approval.z - 1.65));
    if (n === 32) {
      const vertices = next.meshes.filter(m => m.name.startsWith('hq_p')).reduce((n,m) => n + m.getTotalVertices(), 0);
      console.log('32 人角色顶点数:', vertices);
      assert.ok(vertices > 0 && vertices < 180000);
    }
    assert.equal(next.transformNodes.filter(node=>node.name.startsWith('hq_person_')).length,n);
    const camera = new B.FreeCamera('touch', B.Vector3.Zero(), next);
    camera.fov = 1.04;
    engine.getRenderWidth = () => 390;
    engine.getRenderHeight = () => 844;
    for (const {x,z} of layout.desks) {
      assert.equal(canStand(layout,x,z),false);
      assert.ok(canStand(layout,x+0.6,z-1.78),`blocked desk ${n}: ${x},${z}`);
      camera.position.set(x+0.6,1.66,z-1.78);
      const monitor = B.MeshBuilder.CreatePlane('monitor',{width:1.55,height:0.91},next);
      monitor.position.set(x,1.34,z);
      const seat = memberTarget(B,next,x,z);
      for (const [mesh, aim] of [[monitor,new B.Vector3(x,1.3,z)], [seat,new B.Vector3(x-0.57,1.15,z-0.64)]]) {
        mesh.computeWorldMatrix(true);
        camera.setTarget(aim);
        camera.getViewMatrix(true);
        assert.equal(next.pick(195,422)?.pickedMesh?.uniqueId, mesh.uniqueId, `${n}: ${mesh.name} at ${x},${z}`);
      }
    }
    // Match the ego fixture: use the actual desk arrival height and a ray at
    // head level, including the avatar, chair and monitor in the hit test.
    if (n === 1 || n === 3) {
      const {x,z} = layout.desks[0];
      camera.position.set(x+.6,1.66,z-1.78);
      camera.setTarget(new B.Vector3(x-.57,1.21,z-.64));
      camera.getViewMatrix(true);
      animate(1);
      for (const mesh of next.meshes) mesh.computeWorldMatrix(true);
      assert.deepEqual(aimedMember(next,camera,'s'), {swarmId:'s',memberId:'0'});
    }
    if (n === 32) {
      const person = next.getTransformNodeByName('hq_person_0');
      const head = next.getTransformNodeByName('hq_head_0');
      const visible = () => person.getChildMeshes().filter(m => m.isEnabled());
      camera.position.set(person.position.x, 1.66, person.position.z - 1);
      animate(0);
      const detailed = visible();
      assert.ok(detailed.length > 10);
      const vertexCount = detailed.reduce((sum,m)=>sum+m.getTotalVertices(),0);
      for (const m of roster) m.signal = 'idle';
      camera.position.z -= 12;
      animate(1);
      console.log('32 人远景启用网格 / 总网格:', next.meshes.filter(m=>m.isEnabled()).length, next.meshes.length);
      assert.ok(next.meshes.filter(m=>m.isEnabled()).length < 400);
      assert.equal(visible().length,1);
      const batch = visible()[0];
      assert.equal(batch.getTotalVertices(),vertexCount);
      assert.ok(new Set(batch.getVerticesData('color')).size > 8);
      assert.ok(batch.isWorldMatrixFrozen && !batch.isPickable);
      const center = batch.getBoundingInfo().boundingBox.centerWorld;
      assert.ok(Math.abs(center.x-person.position.x)<0.3 && Math.abs(center.z-person.position.z)<0.5);
      camera.position.z = person.position.z - 6.3;
      animate(1.5);
      assert.equal(visible()[0],batch);
      camera.setTarget(new B.Vector3(person.position.x, 1, person.position.z));
      next.updateTransformMatrix(true);
      const candidates = () => next.getActiveMeshCandidates().data;
      const first = candidates();
      console.log('32 人静止视角候选网格:', first.length, '/', next.meshes.length);
      assert.ok(first.length < 400);
      assert.equal(first === candidates(), true);
      assert.ok(!first.some(m => detailed.includes(m)));
      const floor = next.meshes.find(m => m.material?.name === 'hq_floor');
      assert.ok(floor.material.disableLighting && floor.material.isFrozen);
      const sky = next.getMeshByName('hq_sky');
      assert.ok(sky.material.uniqueId > floor.material.uniqueId, 'opaque room before full-screen sky');
      assert.ok([sky,batch,...detailed].every(m=>m.material.isFrozen), 'immutable shaders, animated transforms');
      const baked = floor.getVerticesData('color');
      assert.ok(baked.length === floor.getTotalVertices()*4 && new Set(baked).size > 10);
      assert.ok(next.lights.length >= 4);
      const { opaqueRoomMeshes } = await import('../src/hq-scene.js');
      const opaque = opaqueRoomMeshes(next);
      assert.ok(opaque.has(floor) && opaque.has(sky) && opaque.has(batch));
      assert.ok(!opaque.has(next.getMeshByName('hq_signal_0')) && detailed.every(m=>!opaque.has(m)));
      assert.ok(![...opaque].some(m=>m.material.alpha < 1));
      const saved = first.filter(m=>opaque.has(m));
      const savedVertices = saved.reduce((n,m)=>n+m.getTotalVertices(),0);
      console.log('32 人静态层命中时免提交候选网格 / 顶点:', saved.length, savedVertices);
      assert.ok(savedVertices > 100000);
      const smallProps = next.meshes.filter(m=>m.name.startsWith('hq_static_') && /^hq_(plasticDark|leaf|glowBulb)/.test(m.material.name));
      const propVertices = smallProps.reduce((sum,m)=>sum+m.getTotalVertices(),0);
      console.log('32 人小道具顶点:', propVertices);
      assert.ok(propVertices < 75000 && propVertices > 30000);
      camera.position.z -= 6.7;
      next.updateTransformMatrix(true);
      assert.notEqual(first === candidates(), true);
      const yaw = head.rotation.y;
      animate(2);
      assert.equal(head.rotation.y,yaw);
      const idle = candidates();
      roster[0].signal = 'typing'; animate(3);
      assert.ok(candidates() !== idle && detailed.every(m => candidates().includes(m)));
      assert.ok(!candidates().includes(batch));
      assert.equal(next.getMeshByName('hq_signal_0').material.name,'hq_live');
      assert.ok(next.getTransformNodeByName('hq_elbow_0').rotation.x < 0);
      roster[0].signal = 'away'; animate(4);
      assert.equal(visible().length,0);
      roster[0].signal = 'idle'; camera.position.z += 12; animate(5);
      assert.deepEqual(visible().map(m=>m.uniqueId),detailed.map(m=>m.uniqueId));
      assert.notEqual(head.rotation.y,yaw);
      for (const m of roster) m.signal = 'typing';
      // Activity board: the entire team is behind the visitor. Do not send
      // hundreds of moving parts through Babylon's per-mesh readiness path.
      camera.position.set(4.45, 1.66, layout.depth/2-2.34);
      camera.setTarget(new B.Vector3(4.45, 1.94, layout.depth/2-0.24));
      animate(5.5);
      next.updateTransformMatrix(true);
      const behind = candidates().filter(m => m.name.startsWith('hq_p') || m.name.startsWith('hq_signal_'));
      console.log('活动大屏背后角色和信号候选:', behind.length);
      assert.equal(behind.length, 0);
      camera.position.set(person.position.x, 1.66, person.position.z-1);
      camera.setTarget(new B.Vector3(person.position.x, 1, person.position.z));
      next.updateTransformMatrix(true);
      assert.ok(detailed.every(m => candidates().includes(m)));
      const start = performance.now();
      for(let i=0;i<120;i++) animate(6+i/60);
      console.log('32 人动画逻辑 120 帧 (无 GPU) ms:', performance.now()-start);
    }
    next.dispose();
    assert.deepEqual([next.meshes.length,next.transformNodes.length,engine.scenes.length],[0,0,0]);
  }
});

test('stationary opaque pass reuses color AND depth, leaves glass, screens and animation live', async () => {
  const { cacheOpaqueRoom } = await import('../src/hq-scene.js');
  const hook = () => ({ add(fn) { this.run = fn; }, remove() {} });
  const draws = [], bound = [], targets = [];
  let width = 1280, ready = false;
  const engine = { webGLVersion:2, getCaps:()=>({depthTextureExtension:true}),
    getRenderWidth:()=>width, getRenderHeight:()=>720, onContextRestoredObservable:hook(),
    createRenderTargetTexture(size) {
      const target = {...size, texture:'color', createDepthStencilTexture(){this.depthStencilTexture='depth';},
        dispose(){this.disposed=true;}};
      targets.push(target); return target;
    },
    createEffect({fragmentSource}) {
      assert.match(fragmentSource,/gl_FragDepth/);
      return { isReady:()=>true, _bindTexture:(_,value)=>bound.push(value), dispose(){} };
    },
    bindFramebuffer(){draws.push('capture');}, unBindFramebuffer(){draws.push('release');}, clear(){},
    setState(){}, setDepthWrite(){}, enableEffect(){}, bindBuffers(){}, drawArraysType(){draws.push('restore');} };
  const wall = {isReady:()=>ready}, glass = {}, screen = {}, head = {};
  let view = {data:[wall,glass,screen,head],length:4};
  const scene = {getEngine:()=>engine, meshes:view.data, getActiveMeshCandidates:()=>view,
    onBeforeDrawPhaseObservable:hook(), onBeforeRenderingGroupObservable:hook(), onAfterRenderingGroupObservable:hook(), onDisposeObservable:hook(),
    setRenderingAutoClearDepthStencil(id,clear){assert.deepEqual([id,clear],[1,false]);}, resetCachedMaterial(){} };
  cacheOpaqueRoom(scene, new Set([wall]));
  function frame() {
    const {data,length} = scene.getActiveMeshCandidates();
    assert.equal(length,data.length);
    scene.onBeforeDrawPhaseObservable.run();
    if (data.includes(wall)) {
      scene.onBeforeRenderingGroupObservable.run?.({renderingGroupId:0});
      scene.onAfterRenderingGroupObservable.run({renderingGroupId:0});
    }
    scene.onAfterRenderingGroupObservable.run({renderingGroupId:1});
    return data;
  }
  assert.equal(frame(),view.data);
  assert.deepEqual(draws,[]);
  assert.equal(targets.length,0,'no allocation on a moving view');
  ready=true;
  frame();
  assert.deepEqual(frame(),[glass,screen,head]);
  assert.deepEqual(draws,['capture','release','restore','restore']);
  assert.deepEqual(bound,['color','depth','color','depth']);
  view={...view}; // existing candidate provider replaces on camera or pose changes
  assert.equal(frame(),view.data);
  width/=2;
  assert.equal(frame(),view.data);
  width-=8;
  assert.equal(frame(),view.data);
  assert.equal(targets.length,1,'no intermediate render targets while resizing');
  frame();
  assert.equal(targets.length,2);
  assert.ok(targets[0].disposed);
  assert.equal(targets.at(-1).width,width);
  engine.onContextRestoredObservable.run();
  assert.equal(frame(),view.data);
  view = {data:[head],length:1};
  const before = draws.length;
  frame(); frame();
  assert.equal(draws.length,before,'no framebuffer binding without a visible opaque group');
  scene.onDisposeObservable.run();
  assert.ok(targets.at(-1).disposed);
});

test('monitor upload coalesces invisible changes and refreshes on first visible draw', async () => {
  const { monitorUpload } = await import('../src/hq-scene.js');
  let flush;
  const painted = [];
  const update = monitorUpload({onBeforeRenderObservable:{add(fn){flush=fn;}}}, value=>painted.push(value));
  update(['initial']); flush(); flush();
  update(['initial']); flush();
  update(['old']); update(['latest']);
  assert.deepEqual(painted,[['initial']]);
  flush();
  assert.deepEqual(painted,[['initial'],['latest']]);
});

test('32 long monitor lines fit by logarithmic measurement without splitting code points', async () => {
  const { fitMonitorLine } = await import('../src/hq-scene.js');
  let measurements = 0;
  const measure = s => { measurements++; return Array.from(s).length * 32; };
  for (let i=0; i<32; i++) assert.equal(fitMonitorLine('📌'.repeat(110),measure),'📌'.repeat(28)+'…');
  assert.ok(measurements <= 32*8);
  assert.equal(fitMonitorLine('短消息',measure),'短消息');
});

test('500 scoped events reach all 32 seats',()=>{
  const members = Array.from({length:32},(_,i)=>({memberId:`m${i}`,status:'busy',lastHeartbeatMs:now}));
  const tasks = members.map(({memberId},i)=>({taskId:`t${i}`,status:'in_progress',assigneeMemberId:memberId}));
  const events = Array.from({length:500},(_,i)=>({seq:i+1,occurredAtMs:now-500+i,kind:'task.progress',
    payload:{swarmId:'s',memberId:`m${i%32}`,taskId:`t${i%32}`,message:`进度 ${i}`}}));
  const start = performance.now();
  const roster = team({swarm:{swarmId:'s',state:'running'},members,tasks},events,now);
  console.log('500 事件归并 ms:',performance.now()-start);
  assert.equal(roster.filter(m=>deskSignal(m,now)==='typing').length,32);
});

const now = 1800000000000;
function signal({status = 'busy', heartbeat = now, age = 2000, kind = 'task.progress', state = 'running'} = {}) {
  const [m] = team({swarm:{swarmId:'s', state}, members:[{memberId:'m', status, lastHeartbeatMs:heartbeat}],
    tasks:[{taskId:'t', assigneeMemberId:'m', status:'in_progress'}]},
    [{seq:1, occurredAtMs:now-age, kind, payload:{swarmId:'s', memberId:'m', taskId:'t'}}], now);
  return deskSignal(m, now);
}
test('motion needs current execution evidence, not just a seat, assignment or heartbeat', () => {
  assert.equal(signal(), 'typing');
  assert.equal(signal({age:9000}), 'idle');
  assert.equal(signal({kind:'task.assigned'}), 'idle');
  assert.equal(signal({status:'idle'}), 'idle');
  assert.equal(signal({status:'unknown'}), 'idle');
  assert.equal(signal({age:-30000}), 'idle');
  const [reassigned] = team({swarm:{swarmId:'s',state:'running'}, members:[{memberId:'m',status:'busy',lastHeartbeatMs:now}],
    tasks:[{taskId:'t',assigneeMemberId:'m',status:'in_progress'}]},
    ['task.progress','task.assigned'].map((kind,i)=>({kind,seq:i+1,occurredAtMs:now-100+i,payload:{swarmId:'s',memberId:'m',taskId:'t'}})), now);
  assert.equal(deskSignal(reassigned, now), 'idle');
  assert.equal(signal({state:'paused'}), 'idle');
  assert.equal(signal({heartbeat:now-31000}), 'away');
  assert.equal(signal({status:'stopped'}), 'away');
  assert.equal(deskSignal(undefined, now), 'away');
});
test('quality responds to sustained slow frames from first render, ignores suspension and recovers slowly', async () => {
  const { qualitySampler } = await import('../src/hq-scene.js');
  const sample = qualitySampler();
  let scale = 1, now = 17000;
  const frames = (n,ms) => { while(n--) scale = sample(now += ms,scale); };
  frames(1,0);
  frames(13,62);
  assert.equal(scale,1.5);
  frames(20,42);
  assert.equal(scale,1.75);
  frames(1,8000);
  frames(120,16);
  assert.equal(scale,1.75);
  frames(80,16);
  assert.equal(scale,1.5);
  frames(1,6000);
  assert.equal(scale,1.5);
});
test('crowded rooms avoid re-blurring WebGL behind the HUD and modal backdrop', () => {
  const html = readFileSync(new URL('../src/hq.html',import.meta.url),'utf8');
  const js = readFileSync(new URL('../src/hq.js',import.meta.url),'utf8');
  assert.match(js,/classList.toggle\('crowded', desks.length >= 16\)/);
  assert.match(html,/body\.crowded dialog::backdrop\s*\{\s*backdrop-filter: none/);
});
test('quality has a dead band and bounded recovery', () => {
  assert.equal(renderScale(1, 21), 1.25);
  assert.equal(renderScale(1.25, 39), 1.25);
  assert.equal(renderScale(1.5, 58), 1.25);
  assert.equal(renderScale(1.75, 12), 1.75);
  assert.equal(renderScale(1, 60), 1);
});
