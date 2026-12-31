// Tango HQ Web — first-person headquarters art for Babylon.js.
//
// Plain ES module, no external assets. All textures are generated procedurally
// on canvas (DynamicTexture) and all static geometry is merged per material.
//
// Coordinates: left-handed, X right, Y up, Z forward.
// Room centered at origin, floor y = 0, bounds x +/- width/2, z +/- depth/2,
// front wall at +depth/2 (boards), doors on the -Z wall.
//
// Usage:
//   import { buildRoom } from '/hq-scene.js';
//   const tick = buildRoom(BABYLON, scene, {
//     kind: 'office' | 'lobby' | 'ceo',
//     desks: [{ x, z, index, identity, signal() }],
//     boards: [{ x, y, z, w, h }],
//     doors: [{ x, z }],
//     width, depth,
//   });
//   // each frame:
//   tick(seconds);
//
// Everything created here is non-interactive (isPickable = false). The caller
// owns camera, navigation, monitors, door meshes, board screens and pointer
// interactions.

export function deskSignal(member, now) {
  if (!member?.online || member.status === 'stopped' || now - member.lastHeartbeatMs > 30000) return 'away';
  return member.active && member.motionUntil > now ? 'typing' : 'idle';
}

// Hardware scaling is inverse resolution. Avoid oscillation on mid-range GPUs.
export function renderScale(scale, fps) {
  return fps < 28 ? Math.min(1.75, scale + (fps < 20 ? 0.5 : 0.25)) : fps > 52 ? Math.max(1, scale - 0.25) : scale;
}

// Count intervals, not callbacks. Start at the first frame of this room, not
// navigation time. Require four consecutive fast windows before stepping up.
export function qualitySampler() {
  let start, previous, intervals = 0, fast = 0;
  return (now, scale) => {
    if (previous === undefined || now - previous >= 1000) {
      start = previous = now;
      intervals = fast = 0;
      return scale;
    }
    previous = now;
    intervals++;
    const elapsed = now - start;
    if (elapsed < 750) return scale;
    const fps = intervals * 1000 / elapsed;
    start = now;
    intervals = 0;
    fast = fps > 52 ? fast + 1 : 0;
    if (fast && fast < 4) return scale;
    fast = 0;
    return renderScale(scale, fps);
  };
}

export function officeLayout(roster, signal) {
  const columns = roster.length <= 2 ? 2 : 4;
  const rows = Math.ceil(roster.length / columns);
  return {
    width: columns === 4 ? 18 : 13,
    depth: Math.max(11, rows * 3.6 + 7.4),
    obstacles: [],
    desks: roster.map((m, i) => ({
      index: i,
      identity: m.memberId,
      x: ((i % columns) - (columns - 1) / 2) * 3.5 + (i % columns < columns / 2 ? -0.65 : 0.65),
      z: (rows - 1) * 1.8 - Math.floor(i / columns) * 3.6,
      signal: () => signal(i),
    })),
  };
}

// Only the opaque, immobile geometry goes into group 0. Keep depth for the
// ordinary Babylon pass (screens, people, signals and all transparent surfaces).
// Never cache a composited frame. The candidate provider below already keys
// its result by view-projection, mesh count, signal and rig switches.
export function opaqueRoomMeshes(scene) {
  return new Set(scene.meshes.filter(m =>
    (m.name.startsWith('hq_static_') || ['hq_sky', 'hq_sun', 'hq_idle'].includes(m.name)) &&
    !m.material.needAlphaBlendingForMesh(m)));
}

export function cacheOpaqueRoom(scene, opaque = opaqueRoomMeshes(scene)) {
  const engine = scene.getEngine();
  if (engine.webGLVersion !== 2 || !engine.getCaps().depthTextureExtension) return;
  const effect = engine.createEffect({
    vertexSource: `void main() {
      vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
      gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
    }`,
    fragmentSource: `uniform highp sampler2D roomColor;
      uniform highp sampler2D roomDepth;
      void main() {
        ivec2 pixel = ivec2(gl_FragCoord.xy);
        gl_FragColor = texelFetch(roomColor, pixel, 0);
        gl_FragDepth = texelFetch(roomDepth, pixel, 0).r;
      }`,
  }, [], [], ['roomColor', 'roomDepth']);
  const allocate = () => {
    const target = engine.createRenderTargetTexture({width:engine.getRenderWidth(), height:engine.getRenderHeight()},
      {generateMipMaps:false, generateDepthBuffer:false});
    target.createDepthStencilTexture(0, false);
    return target;
  };
  let target, cached, live, capture, reuse, previous, width, height;
  const restored = engine.onContextRestoredObservable.add(() => { cached = null; });
  scene.onDisposeObservable.add(() => {
    engine.onContextRestoredObservable.remove(restored);
    target?.dispose();
    effect.dispose();
    previous = cached = live = capture = null;
    opaque.clear();
  });
  for (const mesh of scene.meshes) mesh.renderingGroupId = opaque.has(mesh) ? 0 : 1;
  scene.setRenderingAutoClearDepthStencil(1, false);
  const candidates = scene.getActiveMeshCandidates;
  scene.getActiveMeshCandidates = () => {
    const all = candidates();
    // A scale change can preserve aspect ratio (and thus the candidate key).
    // Draw directly until both dimensions settle; allocate only on capture.
    const w = engine.getRenderWidth(), h = engine.getRenderHeight();
    if (width !== w || height !== h) {
      width = w; height = h;
      previous = cached = live = null;
      target?.dispose();
      target = null;
    }
    capture = null;
    reuse = cached === all && effect.isReady();
    if (reuse) return live;
    // While walking, draw normally. Capture only after two identical views
    // and never retain the partial pass during asynchronous shader compilation.
    if (previous === all && effect.isReady() && all.data.every(m => !opaque.has(m) || m.isReady(true)))
      capture = all;
    previous = all;
    return all;
  };
  function restore() {
    engine.enableEffect(effect);
    engine.setState(false);
    engine.setDepthWrite(true);
    engine.bindBuffers({}, null, effect);
    effect._bindTexture('roomColor', target.texture);
    effect._bindTexture('roomDepth', target.depthStencilTexture);
    engine.drawArraysType(0, 0, 3);
    scene.resetCachedMaterial();
  }
  scene.onBeforeDrawPhaseObservable.add(() => {
    if (reuse) restore();
  });
  scene.onBeforeRenderingGroupObservable.add(({renderingGroupId}) => {
    if (renderingGroupId !== 0 || !capture) return;
    target ??= allocate();
    engine.bindFramebuffer(target);
    engine.clear(scene.clearColor, true, true);
  });
  scene.onAfterRenderingGroupObservable.add(({renderingGroupId}) => {
    if (renderingGroupId !== 0 || !capture) return;
    engine.unBindFramebuffer(target);
    cached = capture;
    const data = cached.data.filter(m => !opaque.has(m));
    live = {data, length:data.length};
    capture = null;
    restore();
  });
}

export function fitMonitorLine(text, measure) {
  if (measure(text) <= 930) return text;
  const chars = Array.from(text);
  let lo = 0, hi = chars.length;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (measure(chars.slice(0, mid).join('') + '…') <= 930) lo = mid;
    else hi = mid;
  }
  return chars.slice(0, lo).join('') + '…';
}

// DynamicTexture must have its first upload before Babylon can draw it.
// Subsequent updates to off-camera screens need only the latest snapshot.
export function monitorUpload(plane, paint) {
  let previous, pending;
  plane.onBeforeRenderObservable.add(() => {
    if (!pending) return;
    paint(pending);
    pending = null;
  });
  return value => {
    const signature = JSON.stringify(value);
    if (signature === previous) return;
    if (previous === undefined) paint(value);
    else pending = value;
    previous = signature;
  };
}

export function memberTarget(B, scene, x, z) {
  const hit = B.MeshBuilder.CreateBox('seat', { width: 0.53, height: 1.36, depth: 0.47 }, scene);
  hit.position.set(x - 0.57, 0.7, z - 0.64);
  hit.visibility = 0;
  return hit;
}

export function gestureKey(e, canvas, focus) {
  if (focus !== canvas || e.target !== canvas || e.defaultPrevented || e.repeat || e.isComposing ||
      e.keyCode === 229 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return null;
  return e.code === 'KeyR' ? 'reward' : e.code === 'KeyP' ? 'warning' : null;
}

// Unlike E, use actual body triangles, not the invisible seat proxy. Include
// non-pickable furniture in the nearest-hit test, but never the view model.
export function aimedMember(scene, camera, swarmId) {
  if (!swarmId) return null;
  const hit = scene.pickWithRay(camera.getForwardRay(2.5), mesh =>
    mesh.isEnabled() && mesh.isVisible && mesh.visibility > 0 && !mesh.metadata?.visitor);
  const memberId = hit?.pickedMesh?.metadata?.agent;
  return memberId && hit.distance <= 2.5 ? { swarmId, memberId } : null;
}

const actors = new WeakMap();

// Gesture sounds are synthesized locally. Unlock only on a user keypress.
export function gestureSounds(scene) {
  let ctx;
  function dispose() {
    ctx?.close().catch(() => {});
    ctx = null;
  }
  scene.onDisposeObservable.addOnce(dispose);
  function tone(delay, from, to, length, volume) {
    const osc = ctx.createOscillator(), gain = ctx.createGain(), t = ctx.currentTime + delay;
    osc.frequency.setValueAtTime(from, t);
    osc.frequency.exponentialRampToValueAtTime(to, t + length);
    gain.gain.setValueAtTime(0, t);
    gain.gain.linearRampToValueAtTime(volume, t + .004);
    gain.gain.exponentialRampToValueAtTime(.0001, t + length);
    osc.connect(gain).connect(ctx.destination);
    osc.onended = () => { osc.disconnect(); gain.disconnect(); };
    osc.start(t); osc.stop(t + length);
  }
  return { dispose, unlock() {
    if (!globalThis.AudioContext) return;
    try {
      ctx ??= new AudioContext();
      if (ctx.state === 'suspended') ctx.resume().catch(() => {});
    } catch { /* silent fallback */ }
  }, play(kind) {
    if (ctx?.state !== 'running') return;
    if (kind === 'reward') {
      tone(0, 1700, 490, .055, .065);
      tone(.036, 355, 930, .11, .08);
    } else {
      for (let i = 0; i < 3; i++) tone(i*.083, 205-i*19, 53, .16, .24-i*.055);
      tone(.18, 138, 670, .22, .09);
    }
  } };
}

export function visitorArms(B, scene, camera) {
  const sounds = gestureSounds(scene);
  const node = (name, parent) => {
    const n = new B.TransformNode(name, scene);
    n.parent = parent;
    return n;
  };
  const rig = node('visitor-arms', camera);
  function material(color) {
    const m = new B.StandardMaterial(color, scene);
    m.diffuseColor = B.Color3.FromHexString(color);
    m.emissiveColor = m.diffuseColor.scale(.25);
    m.specularColor = new B.Color3(.12,.12,.12);
    return m;
  }
  const navy = material('#234361'), linen = material('#eee6cf'), skin = material('#c48360'),
    gold = material('#f4b433'), red = material('#cc412e');
  function part(parent, mat, shape, x, y, z, w, h, d) {
    const m = B.MeshBuilder[shape]('visitor-part', {height:1, segments:6, tessellation:16}, scene);
    m.parent = parent;
    m.material = mat;
    m.position.set(x,y,z);
    m.scaling.set(w,h,d);
    m.metadata = { visitor:true };
    m.isPickable = false;
    m.renderingGroupId = 1;
    return m;
  }
  const hands = [-1,1].map(side => {
    const wrist = node(side < 0 ? 'visitor-left' : 'visitor-right', rig);
    const band = (mat,z,width,length) => {
      part(wrist,mat,'CreateCylinder',0,0,z,width,length,width*.84).rotation.x = Math.PI/2;
    };
    band(navy,-.156,.128,.26);
    band(gold,-.034,.13,.006);
    band(linen,-.015,.113,.031);
    band(skin,.014,.088,.034);
    part(wrist,skin,'CreateSphere',0,0,.063,.109,.063,.112);
    part(wrist,skin,'CreateSphere',-side*.052,.009,.078,.035,.036,.078).rotation.y = -side*.36;
    const fingers = [.078,.086,.079,.063].map((length,i) => {
      const digit = node('finger', wrist);
      digit.position.set(side*(i-1.5)*.023,0,.092);
      part(digit,skin,'CreateSphere',0,0,length*.36,.024,.029,length);
      part(digit,skin,'CreateSphere',0,-.013,length*.79,.022,.025,.039).rotation.x = .69;
      return digit;
    });
    return { wrist, fingers };
  });
  const reward = node('reward', hands[1].wrist), warning = node('warning', hands[1].wrist);
  for (const prop of [reward, warning]) {
    prop.position.set(-.035,0,.1);
    prop.rotation.z = .56;
  }
  const cylinder = (parent, mat, y, d, h) => part(parent,mat,'CreateCylinder',0,y,0,d,h,d);
  cylinder(reward,red,.042,.09,.18);
  for (const y of [-.04,.024,.125,.179]) cylinder(reward,gold,y,y > .13 ? .044 : .092,.006);
  part(reward,red,'CreateSphere',0,.131,0,.09,.062,.09);
  cylinder(reward,red,.165,.04,.05);
  const cap = node('bottle-cap', reward);
  cylinder(cap,gold,.195,.047,.026);
  const label = material('#fff4ca');
  label.name = '金鸿特饮';
  if (typeof document !== 'undefined') {
    const tex = new B.DynamicTexture(label.name,{width:256,height:320},scene,true);
    const c = tex.getContext();
    c.fillStyle = '#b61625'; c.fillRect(0,0,256,320);
    c.strokeStyle = '#ffcb52'; c.lineWidth = 9; c.strokeRect(5,5,246,310);
    c.textAlign = 'center'; c.fillStyle = '#ffdf75';
    c.font = 'bold 109px sans-serif'; c.fillText('金鸿',128,144);
    c.font = 'bold 80px sans-serif'; c.fillText('特饮',128,250);
    tex.update(true);
    label.diffuseTexture = tex;
    label.emissiveColor = B.Color3.Black();
  }
  part(reward,label,'CreatePlane',0,.076,-.046,.078,.096,1);

  cylinder(warning,navy,.037,.045,.22);
  for (const y of [-.068,.112]) cylinder(warning,gold,y,.061,.019);
  const bulb = node('inflatable',warning);
  bulb.position.y = .124;
  part(bulb,red,'CreateSphere',0,.127,0,.179,.292,.179);
  for (let row=0; row<3; row++) for (let j=0; j<6; j++) {
    const a = (j + row*.5)*Math.PI/3, r = row === 1 ? .088 : .076;
    part(bulb,gold,'CreateSphere',r*Math.sin(a),.054+row*.073,r*Math.cos(a),.058,.056,.058);
  }
  part(bulb,gold,'CreateSphere',0,.271,0,.065,.052,.065);

  // A single bottle changes parents at contact; no extra per-seat props.
  const bottleMeshes = reward.getChildMeshes();
  let receiver, reacting, drinkTime, bounceTime, popped;
  function stowBottle() {
    receiver = null;
    reward.setEnabled(false);
    reward.parent = hands[1].wrist;
    reward.position.set(-.035,0,.1);
    reward.rotation.set(0,0,.56);
    cap.setEnabled(true);
    cap.position.y = cap.rotation.y = 0;
    for (const mesh of bottleMeshes) mesh.renderingGroupId = 1;
  }
  function react(dt, reduced) {
    if (reacting) {
      bounceTime += dt;
      const kick = reduced ? 0 : Math.exp(-7*bounceTime)*Math.cos(23*bounceTime);
      reacting.body.rotation.z = .24*kick;
      reacting.head.rotation.z -= .45*kick;
      reacting.armR.rotation.x -= .8*Math.abs(kick);
      if (bounceTime > .72 || !reacting.root.isEnabled()) {
        reacting.body.rotation.z = 0;
        reacting = null;
      }
    }
    if (!receiver) return;
    drinkTime += dt;
    const p = receiver, t = drinkTime;
    if (t >= 1.55 || !p.root.isEnabled()) return stowBottle();
    const twist = Math.min(1,t/.35), sip = Math.max(0,Math.min(1,(t-.36)*3,(1.48-t)*3));
    cap.rotation.y = twist*5;
    cap.position.y = twist**4*.045;
    if (!popped && t >= .35) {
      popped = true;
      cap.setEnabled(false);
      sounds.play('reward');
    }
    const lift = Math.min(1,(1.55-t)*4);
    p.armL.rotation.x = -(.2+.33*sip)*lift;
    p.elbowL.rotation.x = -(.24+.72*sip)*lift;
    p.elbowR.rotation.x = -1.5*Math.sin(Math.PI*twist);
    p.armR.rotation.y = -.72*Math.sin(Math.PI*twist);
    p.head.rotation.x = -.1-(reduced ? .09 : .21)*sip;
    p.head.rotation.y *= 1-sip;
    p.armL.rotation.y = -.13*sip;
    reward.position.copyFrom(p.handL.position);
    // Counter the elbow lift, then tip the neck back to the mouth.
    reward.rotation.x = -p.armL.rotation.x-p.elbowL.rotation.x-1.15*sip;
  }

  // Lower -> draw -> present -> transfer or rebound -> lower -> empty.
  let pending, held, phase, dip, elapsed, stride = 0;
  function equip(kind) {
    held = kind;
    if (!receiver) reward.setEnabled(kind === 'reward');
    warning.setEnabled(kind === 'warning');
  }
  function reset() {
    const cancelled = !!pending;
    stowBottle();
    if (reacting) reacting.body.rotation.z = 0;
    reacting = null;
    sounds.dispose();
    equip(null);
    pending = null;
    phase = 'idle';
    dip = elapsed = 0;
    return cancelled;
  }
  function tick(dt, aspect, walking, reduced, aim) {
    let action;
    if (pending) {
      const hit = aim();
      if (!hit || hit.swarmId !== pending.swarmId || hit.memberId !== pending.memberId || hit.taskId !== pending.taskId) {
        action = pending = null;
        phase = 'lower';
      }
    }
    if (phase === 'lower') {
      dip = Math.min(1,dip + dt*5);
      if (dip === 1) {
        equip(pending?.kind);
        phase = 'raise';
      }
    } else if (phase === 'raise') {
      dip = Math.max(0,dip - dt*5);
      if (!dip) {
        phase = held ? 'present' : 'idle';
        elapsed = 0;
      }
    } else if (phase === 'present') {
      elapsed += dt;
      if (elapsed >= .32) {
        const person = actors.get(scene)?.get(pending.memberId);
        action = person?.root.isEnabled() ? pending : null;
        pending = null;
        elapsed = 0;
        if (!action) phase = 'lower';
        else if (held === 'warning') {
          phase = 'bounce';
          if (reacting) reacting.body.rotation.z = 0;
          reacting = person;
          bounceTime = -dt;
          sounds.play('warning');
        } else {
          phase = 'return';
          held = null;
          receiver = person;
          drinkTime = -dt;
          popped = false;
          reward.parent = person.elbowL;
          reward.rotation.z = 0;
          for (const mesh of bottleMeshes) mesh.renderingGroupId = 0;
        }
      }
    } else if (phase === 'bounce') {
      elapsed += dt;
      if (pending && elapsed >= .16) {
        phase = 'present';
        elapsed = .1;
      } else if (elapsed >= .55) phase = 'lower';
    } else if (phase === 'return') {
      elapsed += dt;
      if (elapsed >= .28) phase = 'idle';
    }
    react(dt,reduced);
    const present = phase === 'present', bounce = phase === 'bounce';
    const spring = bounce && !reduced ? Math.cos(elapsed*32)*Math.exp(-9*elapsed) : 0;
    bulb.scaling.set(1+.19*spring,1-.38*spring,1+.19*spring);
    bulb.rotation.z = .24*spring;
    const swing = held === 'warning' && present ? Math.max(0,(elapsed-.1)/.22) : 0;
    const strike = bounce ? Math.exp(-elapsed*15) : swing*swing;
    const reach = present ? (held === 'warning' ? strike : elapsed/.32) :
      phase === 'return' ? 1-elapsed/.28 : strike;
    stride += walking ? dt*10 : 0;
    const sway = walking && !reduced ? Math.sin(stride) : 0;
    const breath = reduced ? 0 : .005*Math.sin(performance.now()*.002);
    hands.forEach(({wrist,fingers}, i) => {
      const side = i ? 1 : -1, grip = i && held, drop = i*dip*dip*(3-2*dip);
      const extend = i*reach*(reduced ? .5 : 1);
      const club = i && held === 'warning';
      const wind = club && !reduced ? (present ? Math.min(1,elapsed*10)*(1-strike) :
        bounce ? Math.sin(Math.min(Math.PI,elapsed*9)) : 0) : 0;
      wrist.position.set(side*Math.min(.316,aspect*.155)*(grip ? .79 : 1)*(1-.55*extend),
        (grip ? -.15 : -.221) + breath + side*.009*sway - drop*.73 + .09*wind + .095*extend,
        .47 + side*.019*sway + extend*.23);
      wrist.rotation.set(club ? .38-.46*wind+extend*.72-.1*spring : grip ? -.08 : .19,
        -side*Math.min(.42,aspect*.26)*(1-.45*extend), -side*.56);
      fingers.forEach((f,j) => { f.rotation.x = grip ? 1.38 : .32 + j*.09; });
    });
    return action;
  }
  reset();
  tick(0,1,false,true);
  return { tick, reset, sounds, visible: value => rig.setEnabled(value), start(kind, lock) {
    if (pending?.kind === kind || (receiver && kind === 'reward')) return false;
    pending = { ...lock, kind };
    if (phase !== 'bounce' || kind !== 'warning') phase = 'lower';
    return true;
  } };
}

export function canStand(room, x, z) {
  return Math.abs(x) < room.width / 2 - 0.4 && Math.abs(z) < room.depth / 2 - 0.4 &&
    !room.obstacles.some(o => x > o.x1 - 0.16 && x < o.x2 + 0.16 && z > o.z1 - 0.16 && z < o.z2 + 0.16);
}

export function buildRoom(B, scene, options = {}) {
  if (!B || !scene) throw new Error('buildRoom: BABYLON namespace and scene are required');

  const opt = options || {};
  const kind = opt.kind === 'lobby' || opt.kind === 'ceo' ? opt.kind : 'office';
  const desksIn = Array.isArray(opt.desks) ? opt.desks : [];
  const desks = desksIn.filter((d) => d && Number.isFinite(d.x) && Number.isFinite(d.z));
  const boards = (Array.isArray(opt.boards) ? opt.boards : []).filter(
    (b) => b && Number.isFinite(b.x) && Number.isFinite(b.y) && Number.isFinite(b.z)
      && Number.isFinite(b.w) && Number.isFinite(b.h) && b.w > 0 && b.h > 0
  );
  const doors = (Array.isArray(opt.doors) ? opt.doors : []).filter((d) => d && Number.isFinite(d.x));

  const W = Math.max(7, Number.isFinite(opt.width) ? opt.width : (kind === 'lobby' ? 18 : kind === 'ceo' ? 14 : 16));
  const D = Math.max(7, Number.isFinite(opt.depth) ? opt.depth : (kind === 'lobby' ? 14 : kind === 'ceo' ? 12 : 13));
  const HW = W / 2;
  const HD = D / 2;

  let maxBoardTop = 0;
  for (const b of boards) maxBoardTop = Math.max(maxBoardTop, b.y + b.h / 2);
  const baseH = kind === 'lobby' ? 4.2 : kind === 'ceo' ? 3.7 : 3.45;
  const H = Math.max(baseH, maxBoardTop + 0.95);

  const TAU = Math.PI * 2;
  const AISLE = 1.35; // no floor decor inside |x| < AISLE

  // ---------------------------------------------------------------------------
  // Math / color helpers
  // ---------------------------------------------------------------------------

  function makeRng(seed) {
    let a = (seed >>> 0) || 0x9e3779b9;
    return function rnd() {
      a |= 0;
      a = (a + 0x6d2b79f5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }
  function rr(r, a, b) { return a + (b - a) * r(); }
  function pick(r, arr) { return arr[Math.min(arr.length - 1, Math.floor(r() * arr.length))]; }

  const colorCache = new Map();
  function C(v) {
    if (Array.isArray(v)) return new B.Color3(v[0], v[1], v[2]);
    if (v && typeof v === 'object') return v;
    const key = String(v);
    let hit = colorCache.get(key);
    if (hit) return hit;
    let s = key.charAt(0) === '#' ? key.slice(1) : key;
    if (s.length === 3) s = s[0] + s[0] + s[1] + s[1] + s[2] + s[2];
    const r = parseInt(s.slice(0, 2), 16) / 255;
    const g = parseInt(s.slice(2, 4), 16) / 255;
    const b = parseInt(s.slice(4, 6), 16) / 255;
    const col = new B.Color3(isFinite(r) ? r : 1, isFinite(g) ? g : 1, isFinite(b) ? b : 1);
    colorCache.set(key, col);
    return col;
  }
  function shadeHex(hex, f) {
    let s = String(hex).replace('#', '');
    if (s.length === 3) s = s[0] + s[0] + s[1] + s[1] + s[2] + s[2];
    const ch = [0, 2, 4].map((i) => {
      const n = Math.max(0, Math.min(255, Math.round(parseInt(s.slice(i, i + 2), 16) * f)));
      return (n < 16 ? '0' : '') + n.toString(16);
    });
    return '#' + ch.join('');
  }
  function clamp(v, a, b) { return v < a ? a : v > b ? b : v; }

  // ---------------------------------------------------------------------------
  // Procedural textures (canvas -> DynamicTexture); all guarded so headless
  // environments without DOM simply fall back to flat material colors.
  // ---------------------------------------------------------------------------

  const WRAP = B.Texture ? B.Texture.WRAP_ADDRESSMODE : 1;
  const CLAMP = B.Texture ? B.Texture.CLAMP_ADDRESSMODE : 0;

  function makeTex(name, w, h, draw, opts) {
    opts = opts || {};
    if (typeof document === 'undefined' || !B.DynamicTexture) return null;
    try {
      const tex = new B.DynamicTexture(name, { width: w, height: h }, scene, true);
      const ctx = tex.getContext();
      if (!ctx) return null;
      ctx.clearRect(0, 0, w, h);
      draw(ctx, w, h);
      tex.update(true);
      if (opts.wrap) { tex.wrapU = WRAP; tex.wrapV = WRAP; }
      else { tex.wrapU = CLAMP; tex.wrapV = CLAMP; }
      if (opts.uScale) tex.uScale = opts.uScale;
      if (opts.vScale) tex.vScale = opts.vScale;
      tex.hasAlpha = !!opts.alpha;
      try { tex.anisotropicFilteringLevel = 8; } catch (e) { /* ignore */ }
      return tex;
    } catch (e) {
      return null;
    }
  }

  function makeFloorTexture() {
    return makeTex('hq_floor_tex', 512, 512, (ctx, w, h) => {
      const r = makeRng(1103);
      ctx.fillStyle = '#ab7c51';
      ctx.fillRect(0, 0, w, h);
      const cols = 12;
      const cw = w / cols;
      const tones = ['#b7885c', '#aa7b51', '#c09164', '#a07349', '#b38458', '#c29466', '#a87a50'];
      for (let i = 0; i < cols; i++) {
        const x = i * cw;
        ctx.fillStyle = tones[Math.floor(r() * tones.length)];
        ctx.fillRect(x, 0, cw + 1, h);
        const g = ctx.createLinearGradient(x, 0, x + cw, 0);
        g.addColorStop(0, 'rgba(255,236,206,0.12)');
        g.addColorStop(0.5, 'rgba(255,236,206,0.0)');
        g.addColorStop(1, 'rgba(44,24,10,0.14)');
        ctx.fillStyle = g;
        ctx.fillRect(x, 0, cw, h);
        for (let k = 0; k < 12; k++) {
          const gx = x + rr(r, 2, cw - 2);
          const bend = rr(r, -5, 5);
          ctx.strokeStyle = r() > 0.5 ? 'rgba(72,44,22,0.12)' : 'rgba(248,226,194,0.10)';
          ctx.lineWidth = rr(r, 0.6, 1.8);
          ctx.beginPath();
          ctx.moveTo(gx, 0);
          ctx.bezierCurveTo(gx + bend, h * 0.33, gx - bend, h * 0.66, gx + bend * 0.5, h);
          ctx.stroke();
        }
        ctx.fillStyle = 'rgba(56,34,18,0.55)';
        ctx.fillRect(x, 0, 1.4, h);
        ctx.fillStyle = 'rgba(255,238,212,0.10)';
        ctx.fillRect(x + 1.4, 0, 1, h);
      }
      for (let i = 0; i < cols; i++) {
        const x = i * cw;
        const joints = 2 + Math.floor(r() * 2);
        for (let j = 0; j < joints; j++) {
          const y = ((j + r()) / joints) * h;
          ctx.fillStyle = 'rgba(54,32,16,0.5)';
          ctx.fillRect(x, y, cw, 1.3);
          ctx.fillStyle = 'rgba(255,238,212,0.08)';
          ctx.fillRect(x, y + 1.3, cw, 1);
        }
      }
    }, { wrap: true });
  }

  function makeWoodTexture(name, base, dark, light, seed) {
    return makeTex(name, 256, 256, (ctx, w, h) => {
      const r = makeRng(seed || 77);
      ctx.fillStyle = base;
      ctx.fillRect(0, 0, w, h);
      for (let i = 0; i < 6; i++) {
        const y = rr(r, 0, h);
        const bh = rr(r, 10, 34);
        const g = ctx.createLinearGradient(0, y - bh, 0, y + bh);
        g.addColorStop(0, 'rgba(0,0,0,0)');
        g.addColorStop(0.5, r() > 0.5 ? 'rgba(40,22,10,0.16)' : 'rgba(255,226,186,0.10)');
        g.addColorStop(1, 'rgba(0,0,0,0)');
        ctx.fillStyle = g;
        ctx.fillRect(0, y - bh, w, bh * 2);
      }
      for (let i = 0; i < 58; i++) {
        const y = rr(r, 0, h);
        const amp = rr(r, 1, 7);
        const freq = rr(r, 1.2, 3.4);
        const phase = rr(r, 0, TAU);
        ctx.strokeStyle = r() < 0.58 ? dark : light;
        ctx.globalAlpha = rr(r, 0.08, 0.30);
        ctx.lineWidth = rr(r, 0.5, 2.4);
        ctx.beginPath();
        for (let x = 0; x <= w; x += 8) {
          const yy = y + Math.sin((x / w) * freq * TAU + phase) * amp;
          if (x === 0) ctx.moveTo(x, yy); else ctx.lineTo(x, yy);
        }
        ctx.stroke();
      }
      ctx.globalAlpha = 1;
      for (let i = 0; i < 3; i++) {
        const kx = rr(r, 30, w - 30);
        const ky = rr(r, 30, h - 30);
        ctx.strokeStyle = dark;
        ctx.globalAlpha = 0.28;
        ctx.lineWidth = 1.4;
        for (let k = 0; k < 3; k++) {
          ctx.beginPath();
          ctx.ellipse(kx, ky, 4 + k * 4, 2 + k * 2.4, 0.3, 0, TAU);
          ctx.stroke();
        }
      }
      ctx.globalAlpha = 1;
    }, { wrap: true });
  }

  function makePlasterTexture() {
    return makeTex('hq_plaster_tex', 256, 256, (ctx, w, h) => {
      const r = makeRng(4242);
      ctx.fillStyle = '#f0ebe2';
      ctx.fillRect(0, 0, w, h);
      for (let i = 0; i < 42; i++) {
        const x = rr(r, 0, w);
        const y = rr(r, 0, h);
        const rad = rr(r, 14, 60);
        const g = ctx.createRadialGradient(x, y, 0, x, y, rad);
        const warm = r() > 0.5;
        g.addColorStop(0, warm ? 'rgba(214,200,180,0.16)' : 'rgba(255,255,250,0.14)');
        g.addColorStop(1, 'rgba(0,0,0,0)');
        ctx.fillStyle = g;
        ctx.fillRect(x - rad, y - rad, rad * 2, rad * 2);
      }
      for (let i = 0; i < 1400; i++) {
        ctx.fillStyle = r() > 0.5 ? 'rgba(120,104,86,0.08)' : 'rgba(255,252,246,0.12)';
        ctx.fillRect(rr(r, 0, w), rr(r, 0, h), 1.2, 1.2);
      }
      for (let y = 0; y < h; y += 4) {
        ctx.fillStyle = 'rgba(130,116,98,0.035)';
        ctx.fillRect(0, y, w, 1);
      }
    }, { wrap: true });
  }

  function makeClothTexture() {
    return makeTex('hq_cloth_tex', 128, 128, (ctx, w, h) => {
      const r = makeRng(818);
      ctx.fillStyle = '#f4f2ee';
      ctx.fillRect(0, 0, w, h);
      for (let y = 0; y < h; y += 3) {
        ctx.fillStyle = 'rgba(120,112,102,0.12)';
        ctx.fillRect(0, y, w, 1);
      }
      for (let x = 0; x < w; x += 3) {
        ctx.fillStyle = 'rgba(255,255,255,0.16)';
        ctx.fillRect(x, 0, 1, h);
      }
      for (let i = 0; i < 500; i++) {
        ctx.fillStyle = r() > 0.5 ? 'rgba(90,84,76,0.10)' : 'rgba(255,255,255,0.14)';
        ctx.fillRect(rr(r, 0, w), rr(r, 0, h), 1.6, 1.0);
      }
    }, { wrap: true });
  }

  function makeMarbleTexture() {
    return makeTex('hq_marble_tex', 256, 256, (ctx, w, h) => {
      const r = makeRng(5521);
      ctx.fillStyle = '#ede8de';
      ctx.fillRect(0, 0, w, h);
      for (let i = 0; i < 16; i++) {
        ctx.strokeStyle = i % 4 === 0 ? 'rgba(188,158,110,0.28)' : 'rgba(128,124,120,0.20)';
        ctx.lineWidth = rr(r, 0.6, 2.4);
        ctx.beginPath();
        let x = rr(r, -20, w);
        let y = rr(r, -10, h * 0.3);
        ctx.moveTo(x, y);
        for (let s = 0; s < 4; s++) {
          const nx = x + rr(r, 30, 95);
          const ny = y + rr(r, 25, 80);
          ctx.quadraticCurveTo(x + rr(r, 10, 70), y + rr(r, -20, 50), nx, ny);
          x = nx;
          y = ny;
        }
        ctx.stroke();
      }
      for (let i = 0; i < 400; i++) {
        ctx.fillStyle = 'rgba(255,255,255,0.10)';
        ctx.fillRect(rr(r, 0, w), rr(r, 0, h), 2, 2);
      }
    }, { wrap: true });
  }

  function makeKeyboardTexture() {
    return makeTex('hq_kb_tex', 128, 64, (ctx, w, h) => {
      ctx.fillStyle = '#1e2227';
      ctx.fillRect(0, 0, w, h);
      const cols = 13;
      const rows = 4;
      const pad = 3;
      const cw = (w - pad * 2) / cols;
      const ch = (h - pad * 2) / rows;
      for (let row = 0; row < rows; row++) {
        for (let col = 0; col < cols; col++) {
          const kw = col === 3 && row === rows - 1 ? cw * 4.4 : cw;
          if (col === 4 && row === rows - 1) continue;
          if (col === 5 && row === rows - 1) continue;
          if (col === 6 && row === rows - 1) continue;
          ctx.fillStyle = row === 0 ? '#3a4048' : '#30353c';
          const x = pad + col * cw + 0.6;
          const y = pad + row * ch + 0.8;
          const drawW = col === 3 && row === rows - 1 ? cw * 3.4 : kw - 1.4;
          ctx.fillRect(x, y, Math.max(1.2, drawW), ch - 1.6);
          ctx.fillStyle = 'rgba(255,255,255,0.10)';
          ctx.fillRect(x, y, Math.max(1.2, drawW), 0.7);
        }
      }
    });
  }

  function makeBlobTexture() {
    return makeTex('hq_blob_tex', 128, 128, (ctx, w, h) => {
      const g = ctx.createRadialGradient(w / 2, h / 2, w * 0.03, w / 2, h / 2, w * 0.5);
      g.addColorStop(0, 'rgba(0,0,0,0.62)');
      g.addColorStop(0.5, 'rgba(0,0,0,0.36)');
      g.addColorStop(0.82, 'rgba(0,0,0,0.10)');
      g.addColorStop(1, 'rgba(0,0,0,0)');
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
    }, { alpha: true });
  }

  function makeHaloTexture() {
    return makeTex('hq_halo_tex', 128, 128, (ctx, w, h) => {
      const g = ctx.createRadialGradient(w / 2, h / 2, w * 0.26, w / 2, h / 2, w * 0.5);
      g.addColorStop(0, 'rgba(255,222,176,0)');
      g.addColorStop(0.55, 'rgba(255,214,158,0.26)');
      g.addColorStop(0.82, 'rgba(255,204,142,0.42)');
      g.addColorStop(1, 'rgba(255,196,130,0)');
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
    }, { alpha: true });
  }

  function makeSkyTexture() {
    return makeTex('hq_sky_tex', 32, 256, (ctx, w, h) => {
      // canvas y = 0 maps to the horizon on the sphere in this engine build,
      // so the warm glow lives at the top of the canvas and the zenith at the bottom.
      const g = ctx.createLinearGradient(0, 0, 0, h);
      g.addColorStop(0.0, '#f5d4a8');
      g.addColorStop(0.13, '#f1ba82');
      g.addColorStop(0.24, '#cfa993');
      g.addColorStop(0.34, '#8f9bb4');
      g.addColorStop(0.48, '#5576a1');
      g.addColorStop(0.66, '#32517c');
      g.addColorStop(0.84, '#223b63');
      g.addColorStop(1.0, '#17294b');
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
    });
  }

  function makeCityTexture(name, seed, baseHex, glassHex, litProb, warmProb) {
    return makeTex(name, 128, 256, (ctx, w, h) => {
      const r = makeRng(seed);
      ctx.fillStyle = baseHex;
      ctx.fillRect(0, 0, w, h);
      // subtle vertical tone gradient on the facade
      const fg = ctx.createLinearGradient(0, 0, 0, h);
      fg.addColorStop(0, 'rgba(255,255,255,0.07)');
      fg.addColorStop(0.5, 'rgba(0,0,0,0)');
      fg.addColorStop(1, 'rgba(0,0,0,0.18)');
      ctx.fillStyle = fg;
      ctx.fillRect(0, 0, w, h);
      const cols = 8;
      const rows = 22;
      const marginX = 7;
      const marginY = 6;
      const cw = (w - marginX * 2) / cols;
      const ch = (h - marginY * 2) / rows;
      for (let row = 0; row < rows; row++) {
        ctx.fillStyle = 'rgba(0,0,0,0.18)';
        ctx.fillRect(0, marginY + row * ch, w, 1.4);
        const floorLit = r() > 0.2 ? 1 : 0.45;
        for (let col = 0; col < cols; col++) {
          const x = marginX + col * cw + cw * 0.12;
          const y = marginY + row * ch + ch * 0.18;
          const ww = cw * 0.76;
          const wh = ch * 0.64;
          if (r() < litProb * floorLit) {
            if (r() < warmProb) {
              ctx.fillStyle = r() < 0.28 ? 'rgba(255,238,196,1)' : 'rgba(255,207,136,0.96)';
            } else {
              ctx.fillStyle = 'rgba(196,230,255,0.92)';
            }
          } else {
            ctx.fillStyle = glassHex;
          }
          ctx.fillRect(x, y, ww, wh);
          if (r() < 0.20) {
            ctx.fillStyle = 'rgba(255,255,255,0.13)';
            ctx.fillRect(x, y, ww, wh * 0.35);
          }
        }
      }
      // vertical mullion highlights
      ctx.fillStyle = 'rgba(255,255,255,0.06)';
      ctx.fillRect(marginX * 0.5, 0, 2, h);
      ctx.fillRect(w - marginX * 0.5 - 2, 0, 2, h);
    });
  }

  function makeRugTexture(seed, style) {
    return makeTex('hq_rug_' + seed, 512, 512, (ctx, w, h) => {
      const r = makeRng(seed);
      if (style === 'ceo') {
        ctx.fillStyle = '#274642';
        ctx.fillRect(0, 0, w, h);
        ctx.strokeStyle = '#b6965f';
        ctx.lineWidth = 7;
        ctx.strokeRect(26, 26, w - 52, h - 52);
        ctx.strokeStyle = 'rgba(226,211,184,0.55)';
        ctx.lineWidth = 2;
        ctx.strokeRect(46, 46, w - 92, h - 92);
        // central medallion
        ctx.save();
        ctx.translate(w / 2, h / 2);
        for (let i = 0; i < 4; i++) {
          ctx.rotate(Math.PI / 4);
          ctx.strokeStyle = i % 2 ? 'rgba(226,211,184,0.38)' : 'rgba(182,150,95,0.65)';
          ctx.lineWidth = i % 2 ? 2 : 3;
          ctx.beginPath();
          ctx.arc(0, 0, 152 - i * 26, 0.25, Math.PI / 2 - 0.25);
          ctx.stroke();
        }
        ctx.fillStyle = 'rgba(182,150,95,0.5)';
        ctx.beginPath();
        ctx.arc(0, 0, 34, 0, TAU);
        ctx.fill();
        ctx.strokeStyle = 'rgba(226,211,184,0.45)';
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.arc(0, 0, 64, 0, TAU);
        ctx.stroke();
        ctx.restore();
      } else {
        ctx.fillStyle = '#d9cab4';
        ctx.fillRect(0, 0, w, h);
        ctx.fillStyle = '#2f3d3b';
        ctx.fillRect(22, 22, w - 44, 18);
        ctx.fillRect(22, h - 40, w - 44, 18);
        ctx.fillStyle = '#c47a52';
        ctx.fillRect(22, 48, w - 44, 7);
        ctx.fillRect(22, h - 55, w - 44, 7);
        // big organic shapes
        ctx.fillStyle = 'rgba(44,61,68,0.88)';
        ctx.beginPath();
        ctx.arc(w * 0.34, h * 0.46, 118, Math.PI * 0.55, Math.PI * 1.72);
        ctx.quadraticCurveTo(w * 0.4, h * 0.6, w * 0.37, h * 0.77);
        ctx.closePath();
        ctx.fill();
        ctx.fillStyle = 'rgba(201,124,82,0.86)';
        ctx.beginPath();
        ctx.arc(w * 0.64, h * 0.54, 88, 0, TAU);
        ctx.fill();
        ctx.fillStyle = 'rgba(218,170,92,0.9)';
        ctx.beginPath();
        ctx.arc(w * 0.60, h * 0.38, 40, 0, TAU);
        ctx.fill();
        ctx.strokeStyle = 'rgba(239,231,216,0.78)';
        ctx.lineWidth = 9;
        ctx.beginPath();
        ctx.moveTo(w * 0.22, h * 0.66);
        ctx.bezierCurveTo(w * 0.42, h * 0.54, w * 0.56, h * 0.74, w * 0.80, h * 0.6);
        ctx.stroke();
        ctx.lineWidth = 3;
        ctx.beginPath();
        ctx.moveTo(w * 0.26, h * 0.71);
        ctx.bezierCurveTo(w * 0.46, h * 0.61, w * 0.58, h * 0.79, w * 0.78, h * 0.67);
        ctx.stroke();
        ctx.strokeStyle = 'rgba(44,61,68,0.35)';
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.arc(w * 0.64, h * 0.54, 112, 0, TAU);
        ctx.stroke();
      }
      // woven texture noise
      for (let i = 0; i < 2600; i++) {
        ctx.fillStyle = r() > 0.5 ? 'rgba(255,255,255,0.045)' : 'rgba(0,0,0,0.055)';
        ctx.fillRect(rr(r, 0, w), rr(r, 0, h), rr(r, 1, 3), rr(r, 1, 3));
      }
    });
  }

  function makeArtTexture(seed, variant) {
    return makeTex('hq_art_' + seed, 256, 512, (ctx, w, h) => {
      const r = makeRng(seed);
      const pals = [
        ['#efe6d6', '#c96f4a', '#2c3d44', '#d9a85a', '#82928a'],
        ['#243434', '#e3d5bf', '#c97a4e', '#6c8c82', '#d4ae6a'],
        ['#e6dccb', '#8c3c2c', '#31434e', '#c7a05e', '#465c4d']
      ];
      const p = pals[variant % pals.length];
      ctx.fillStyle = p[0];
      ctx.fillRect(0, 0, w, h);
      if (variant % 3 === 0) {
        ctx.fillStyle = p[2];
        ctx.fillRect(0, h * 0.58, w, h * 0.42);
        ctx.fillStyle = p[1];
        ctx.beginPath();
        ctx.arc(w * 0.56, h * 0.36, w * 0.26, 0, TAU);
        ctx.fill();
        ctx.strokeStyle = p[3];
        ctx.lineWidth = 8;
        ctx.beginPath();
        ctx.arc(w * 0.42, h * 0.42, w * 0.36, Math.PI * 0.1, Math.PI * 0.75);
        ctx.stroke();
        ctx.strokeStyle = p[4];
        ctx.lineWidth = 5;
        for (let i = 0; i < 4; i++) {
          ctx.beginPath();
          ctx.moveTo(w * 0.12, h * (0.68 + i * 0.06));
          ctx.lineTo(w * 0.88, h * (0.64 + i * 0.06));
          ctx.stroke();
        }
        ctx.fillStyle = p[3];
        ctx.fillRect(w * 0.14, h * 0.12, w * 0.16, h * 0.18);
      } else if (variant % 3 === 1) {
        ctx.fillStyle = p[3];
        ctx.beginPath();
        ctx.arc(w * 0.5, h * 0.36, w * 0.34, 0, TAU);
        ctx.fill();
        ctx.fillStyle = p[2];
        ctx.beginPath();
        ctx.moveTo(0, h * 0.62);
        ctx.quadraticCurveTo(w * 0.5, h * 0.46, w, h * 0.6);
        ctx.lineTo(w, h);
        ctx.lineTo(0, h);
        ctx.closePath();
        ctx.fill();
        ctx.fillStyle = p[1];
        ctx.beginPath();
        ctx.arc(w * 0.68, h * 0.2, w * 0.12, 0, TAU);
        ctx.fill();
        ctx.strokeStyle = p[4];
        ctx.lineWidth = 6;
        for (let i = 0; i < 5; i++) {
          ctx.beginPath();
          ctx.moveTo(w * 0.16, h * (0.68 + i * 0.05));
          ctx.bezierCurveTo(w * 0.32, h * (0.64 + i * 0.05), w * 0.62, h * (0.74 + i * 0.05), w * 0.84, h * (0.68 + i * 0.05));
          ctx.stroke();
        }
      } else {
        ctx.fillStyle = p[2];
        ctx.fillRect(w * 0.14, h * 0.1, w * 0.72, h * 0.34);
        ctx.fillStyle = p[1];
        ctx.beginPath();
        ctx.moveTo(0, h * 0.5);
        ctx.lineTo(w, h * 0.4);
        ctx.lineTo(w, h * 0.68);
        ctx.lineTo(0, h * 0.74);
        ctx.closePath();
        ctx.fill();
        ctx.fillStyle = p[0];
        ctx.beginPath();
        ctx.arc(w * 0.38, h * 0.6, w * 0.16, 0, TAU);
        ctx.fill();
        ctx.fillStyle = p[3];
        ctx.fillRect(w * 0.14, h * 0.82, w * 0.5, h * 0.08);
        ctx.fillStyle = p[4];
        ctx.fillRect(w * 0.62, h * 0.8, w * 0.24, h * 0.12);
      }
      for (let i = 0; i < 900; i++) {
        ctx.fillStyle = r() > 0.5 ? 'rgba(255,255,255,0.05)' : 'rgba(0,0,0,0.05)';
        ctx.fillRect(rr(r, 0, w), rr(r, 0, h), rr(r, 1, 3), rr(r, 1, 3));
      }
    });
  }

  // ---------------------------------------------------------------------------
  // Materials
  // ---------------------------------------------------------------------------

  const allMats = [];
  const matCache = new Map();
  function stdMat(key, cfg) {
    cfg = cfg || {};
    if (matCache.has(key)) return matCache.get(key);
    const m = new B.StandardMaterial('hq_' + key, scene);
    m.maxSimultaneousLights = 8;
    m.diffuseColor = C(cfg.color || '#ffffff');
    if (cfg.texture) {
      m.diffuseTexture = cfg.texture;
      m.diffuseColor = C(cfg.tint || '#ffffff');
    }
    if (cfg.emissive !== undefined) m.emissiveColor = C(cfg.emissive);
    if (cfg.emissiveTex) {
      m.emissiveTexture = cfg.emissiveTex;
      m.emissiveColor = new B.Color3(0, 0, 0);
    }
    m.specularColor = cfg.noSpec ? new B.Color3(0, 0, 0) : C(cfg.spec !== undefined ? cfg.spec : [0.07, 0.065, 0.06]);
    m.specularPower = cfg.power !== undefined ? cfg.power : 32;
    if (cfg.alpha !== undefined) m.alpha = cfg.alpha;
    if (cfg.unlit) m.disableLighting = true;
    if (cfg.double) m.backFaceCulling = false;
    matCache.set(key, m);
    allMats.push(m);
    return m;
  }
  function decalMat(name, tex, fallbackColor, fallbackAlpha, emissive) {
    const m = new B.StandardMaterial('hq_' + name, scene);
    m.maxSimultaneousLights = 2;
    if (tex) {
      m.diffuseTexture = tex;
      m.useAlphaFromDiffuseTexture = true;
    }
    m.diffuseColor = tex ? new B.Color3(1, 1, 1) : C(fallbackColor || '#000000');
    m.specularColor = new B.Color3(0, 0, 0);
    m.emissiveColor = emissive ? C(emissive) : new B.Color3(0, 0, 0);
    m.disableLighting = true;
    m.backFaceCulling = false;
    if (!tex) m.alpha = fallbackAlpha !== undefined ? fallbackAlpha : 0.4;
    allMats.push(m);
    return m;
  }

  const floorTex = makeFloorTexture();
  if (floorTex) { floorTex.uScale = W / 2.4; floorTex.vScale = D / 2.4; }
  const wallTex = makePlasterTexture();
  if (wallTex) { wallTex.uScale = W / 3.2; wallTex.vScale = H / 3.0; }
  const clothTex = makeClothTexture();
  if (clothTex) { clothTex.uScale = 4; clothTex.vScale = 4; }
  const woodWarmTex = makeWoodTexture('hq_wood_warm', '#a6734b', '#7a5030', '#c6976a', 311);
  const woodDarkTex = makeWoodTexture('hq_wood_dark', '#5b4030', '#3c2a1f', '#775843', 719);
  const marbleTex = makeMarbleTexture();
  const kbTex = makeKeyboardTexture();
  const blobTex = makeBlobTexture();
  const haloTex = makeHaloTexture();

  const M = {};
  M.floor = stdMat('floor', { texture: floorTex, color: '#ac7d52', tint: '#ffffff', spec: [0.17, 0.145, 0.12], power: 46 });
  M.floorSlab = stdMat('floorSlab', { color: '#211d19', noSpec: true });
  M.wallFront = stdMat('wallFront', { texture: wallTex, color: '#eee7dc', tint: '#f6f0e7', spec: [0.03, 0.03, 0.028], power: 10 });
  M.wallBack = stdMat('wallBack', { texture: wallTex, color: '#b3a594', tint: '#b6a797', spec: [0.03, 0.03, 0.028], power: 10 });
  M.ceiling = stdMat('ceiling', { color: '#38322d', spec: [0.02, 0.02, 0.02], power: 8 });
  M.baffle = stdMat('baffle', { texture: woodDarkTex, color: '#624534', tint: '#ffffff', spec: [0.10, 0.08, 0.06], power: 18 });
  M.woodWarm = stdMat('woodWarm', { texture: woodWarmTex, color: '#a6734b', tint: '#ffffff', spec: [0.20, 0.155, 0.11], power: 26 });
  M.woodDark = stdMat('woodDark', { texture: woodDarkTex, color: '#5b4030', tint: '#ffffff', spec: [0.17, 0.13, 0.10], power: 22 });
  M.metalBlack = stdMat('metalBlack', { color: '#1c1e22', spec: [0.28, 0.29, 0.32], power: 56 });
  M.metalChrome = stdMat('metalChrome', { color: '#c5c4c1', spec: [0.72, 0.72, 0.75], power: 72 });
  M.brass = stdMat('brass', { color: '#b3905a', spec: [0.74, 0.57, 0.30], power: 64 });
  M.plasticDark = stdMat('plasticDark', { color: '#22252a', spec: [0.22, 0.23, 0.25], power: 34 });
  M.glass = stdMat('glass', {
    color: '#b9d6de', spec: [0.16, 0.2, 0.24], power: 96, alpha: 0.055, double: true
  });
  M.marble = stdMat('marble', { texture: marbleTex, color: '#ebe5da', tint: '#ffffff', spec: [0.26, 0.25, 0.23], power: 58 });
  M.clothLinen = stdMat('clothLinen', { texture: clothTex, color: '#cdbfab', tint: '#d6c8b4', spec: [0.04, 0.04, 0.035], power: 8 });
  M.chairMesh = stdMat('chairMesh', { texture: clothTex, color: '#33373c', tint: '#383c42', spec: [0.04, 0.04, 0.04], power: 8 });
  M.fabricDark = stdMat('fabricDark', { texture: clothTex, color: '#2b2f33', tint: '#2d3136', spec: [0.03, 0.03, 0.03], power: 8 });
  M.clothCharcoal = stdMat('clothCharcoal', { texture: clothTex, color: '#3b3e43', tint: '#404449', spec: [0.04, 0.04, 0.04], power: 8 });
  M.leatherCognac = stdMat('leatherCognac', { texture: clothTex, color: '#98562f', tint: '#9c5a32', spec: [0.20, 0.145, 0.09], power: 26 });
  M.boucleCream = stdMat('boucleCream', { texture: clothTex, color: '#e3d8c6', tint: '#e6dbc9', spec: [0.03, 0.03, 0.03], power: 6 });
  M.velvetTeal = stdMat('velvetTeal', { texture: clothTex, color: '#2f5854', tint: '#315b57', spec: [0.07, 0.07, 0.065], power: 12 });
  M.velvetRust = stdMat('velvetRust', { texture: clothTex, color: '#a9553a', tint: '#ad593d', spec: [0.06, 0.06, 0.055], power: 12 });
  M.velvetForest = stdMat('velvetForest', { texture: clothTex, color: '#395243', tint: '#3b5545', spec: [0.06, 0.06, 0.055], power: 12 });
  M.velvetCream = stdMat('velvetCream', { texture: clothTex, color: '#e2d7c4', tint: '#e4dac8', spec: [0.04, 0.04, 0.04], power: 8 });
  M.paper = stdMat('paper', { color: '#efe9dc', spec: [0.03, 0.03, 0.03], power: 12 });
  M.soil = stdMat('soil', { color: '#2d2219', noSpec: true });
  M.potWhite = stdMat('potWhite', { color: '#e6dfd4', spec: [0.16, 0.16, 0.15], power: 28 });
  M.potTerra = stdMat('potTerra', { color: '#b36a4b', spec: [0.10, 0.09, 0.08], power: 18 });
  M.potChar = stdMat('potChar', { color: '#33302c', spec: [0.14, 0.14, 0.14], power: 24 });
  M.leafDark = stdMat('leafDark', { color: '#2c5636', spec: [0.10, 0.12, 0.09], power: 16 });
  M.leafMid = stdMat('leafMid', { color: '#437648', spec: [0.10, 0.12, 0.09], power: 16 });
  M.leafOlive = stdMat('leafOlive', { color: '#748c56', spec: [0.10, 0.12, 0.09], power: 16 });
  M.kb = stdMat('kb', { texture: kbTex, color: '#24282d', tint: '#ffffff', spec: [0.10, 0.10, 0.11], power: 26 });
  M.glowWarm = stdMat('glowWarm', { color: '#1d1208', emissive: [1.0, 0.70, 0.36], unlit: true, noSpec: true });
  M.glowSoft = stdMat('glowSoft', { color: '#1d140a', emissive: [0.98, 0.78, 0.50], unlit: true, noSpec: true });
  M.glowCeil = stdMat('glowCeil', { color: '#201c14', emissive: [1.0, 0.93, 0.78], unlit: true, noSpec: true });
  M.glowBulb = stdMat('glowBulb', { color: '#201408', emissive: [1.0, 0.78, 0.46], unlit: true, noSpec: true });
  M.shadeCream = stdMat('shadeCream', { color: '#e7d9bf', emissive: [0.42, 0.30, 0.17], spec: [0, 0, 0], power: 8, double: true });
  M.pendantGlobe = stdMat('pendantGlobe', { color: '#2a1d10', emissive: [1.0, 0.84, 0.56], unlit: true, noSpec: true });
  M.bookColors = ['#8f4632', '#26384a', '#35523f', '#c09a52', '#ddd2bd', '#2f3034', '#2e5d61', '#b17a6c'];
  M.books = M.bookColors.map((hex, i) => stdMat('book' + i, { color: hex, spec: [0.08, 0.075, 0.06], power: 18 }));

  // decal materials (blobs fake shadows + halo glow)
  M.blob = decalMat('blob', blobTex, '#000000', 0.35);
  M.halo = decalMat('halo', haloTex, '#ffd6a0', 0.25, [1.0, 0.86, 0.64]);

  // shared dynamic-person materials
  const personMatCache = new Map();
  function pMat(hex, spec, power) {
    const key = hex + '|' + spec + '|' + power;
    let m = personMatCache.get(key);
    if (m) return m;
    const nm = new B.StandardMaterial('hq_p_' + personMatCache.size, scene);
    nm.maxSimultaneousLights = 8;
    nm.diffuseColor = C(hex);
    nm.specularColor = (spec || 0) > 0 ? new B.Color3(spec, spec, spec) : new B.Color3(0, 0, 0);
    nm.specularPower = power || 20;
    personMatCache.set(key, nm);
    allMats.push(nm);
    return nm;
  }

  // ---------------------------------------------------------------------------
  // Geometry registry + primitive helpers (static meshes merged by material)
  // ---------------------------------------------------------------------------

  const groups = new Map();
  function own(mesh) {
    if (!mesh) return mesh;
    mesh.isPickable = false;
    mesh.checkCollisions = false;
    try { mesh.metadata = { hq: true }; } catch (e) { /* ignore */ }

    return mesh;
  }
  function addStatic(mesh, mat) {
    if (!mesh) return null;
    mesh.material = mat;
    own(mesh);
    try {
      if (typeof mesh.bakeCurrentTransformIntoVertices === 'function') mesh.bakeCurrentTransformIntoVertices();
    } catch (e) { /* merge still handles world transform */ }
    let arr = groups.get(mat);
    if (!arr) { arr = []; groups.set(mat, arr); }
    arr.push(mesh);
    return mesh;
  }

  function addBox(mat, w, h, d, x, y, z, rx, ry, rz) {
    const m = B.MeshBuilder.CreateBox('hq_b', { width: w, height: h, depth: d }, scene);
    m.position.set(x, y, z);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return addStatic(m, mat);
  }
  function addCyl(mat, dTop, dBottom, height, x, y, z, rx, ry, rz, tess) {
    const m = B.MeshBuilder.CreateCylinder('hq_c', {
      diameterTop: dTop, diameterBottom: dBottom, height, tessellation: tess || 12
    }, scene);
    m.position.set(x, y, z);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return addStatic(m, mat);
  }
  function addSphere(mat, dia, x, y, z, sx, sy, sz, rx, ry, rz, seg) {
    // A Babylon sphere with segments=4 still has 12 slices around its equator.
    const small = dia <= 0.12 || mat === M.leafDark || mat === M.leafMid || mat === M.leafOlive;
    const segments = desks.length >= 16 && small ? Math.min(4, seg || 8) : seg || 8;
    const m = B.MeshBuilder.CreateSphere('hq_s', { diameter: dia, segments }, scene);
    m.position.set(x, y, z);
    m.scaling.set(sx === undefined ? 1 : sx, sy === undefined ? 1 : sy, sz === undefined ? 1 : sz);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return addStatic(m, mat);
  }
  function addTorus(mat, dia, thick, x, y, z, rx, ry, rz, tess) {
    const m = B.MeshBuilder.CreateTorus('hq_t', {
      diameter: dia, thickness: thick, tessellation: tess || 16
    }, scene);
    m.position.set(x, y, z);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return addStatic(m, mat);
  }
  function addPlane(mat, w, h, x, y, z, rx, ry, rz) {
    const m = B.MeshBuilder.CreatePlane('hq_pl', { width: w, height: h }, scene);
    m.position.set(x, y, z);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return addStatic(m, mat);
  }
  function addGround(mat, w, d, x, y, z, ry) {
    const subdivisions = desks.length >= 16 && mat === M.floor ? Math.ceil(Math.max(w, d)) : 1;
    const m = B.MeshBuilder.CreateGround('hq_g', { width: w, height: d, subdivisions }, scene);
    m.position.set(x, y, z);
    if (ry) m.rotation.y = ry;
    return addStatic(m, mat);
  }
  function addBlob(x, z, w, d, y) {
    return addGround(M.blob, w, d, x, y === undefined ? 0.011 : y, z);
  }

  // ---------------------------------------------------------------------------
  // Collision-style placement registry (only used to keep our decor out of
  // desks, doors, walls and the central aisle)
  // ---------------------------------------------------------------------------

  const blocks = []; // {x1,z1,x2,z2}
  const deskRects = [];
  function addBlock(cx, cz, w, d) {
    blocks.push({ x1: cx - w / 2, z1: cz - d / 2, x2: cx + w / 2, z2: cz + d / 2 });
  }
  for (const d of doors) {
    blocks.push({ x1: d.x - 0.95, z1: -HD - 0.5, x2: d.x + 0.95, z2: -HD + 1.85 });
  }
  function footprintFree(cx, cz, w, d, opts) {
    opts = opts || {};
    const pad = opts.pad !== undefined ? opts.pad : 0.2;
    const edge = opts.edge !== undefined ? opts.edge : 0.22;
    const x1 = cx - w / 2 - pad;
    const x2 = cx + w / 2 + pad;
    const z1 = cz - d / 2 - pad;
    const z2 = cz + d / 2 + pad;
    if (x1 < -HW + edge || x2 > HW - edge || z1 < -HD + edge || z2 > HD - edge) return false;
    if (x1 < AISLE && x2 > -AISLE) return false;
    for (const b of blocks) {
      if (x2 > b.x1 && x1 < b.x2 && z2 > b.z1 && z1 < b.z2) return false;
    }
    return true;
  }
  function boardConflictRect(x1, x2, y0, y1, pad) {
    const pd = pad === undefined ? 0.22 : pad;
    for (const b of boards) {
      const bx1 = b.x - b.w / 2 - pd;
      const bx2 = b.x + b.w / 2 + pd;
      const by1 = b.y - b.h / 2 - pd;
      const by2 = b.y + b.h / 2 + pd;
      if (x2 > bx1 && x1 < bx2 && y1 > by1 && y0 < by2) return true;
    }
    return false;
  }
  // furniture backed against the front (+Z) wall, facing -Z
  function wallPieceFree(cx, w, depth, topY, pad) {
    const pd = pad === undefined ? 0.08 : pad;
    const frontWallFace = HD + 0.02;
    const backZ = frontWallFace - 0.08; // 8cm breathing gap from wall face
    const x1 = cx - w / 2;
    const x2 = cx + w / 2;
    const z1 = backZ - depth;
    const z2 = backZ;
    if (x1 < -HW + 0.28 || x2 > HW - 0.28) return false;
    if (x1 < AISLE && x2 > -AISLE) return false;
    for (const b of blocks) {
      if (x2 + pd > b.x1 && x1 - pd < b.x2 && z2 + pd > b.z1 && z1 - pd < b.z2) return false;
    }
    if (boardConflictRect(x1, x2, 0.02, topY, 0.16)) return false;
    return true;
  }
  function frontWallBackZ() { return HD + 0.02 - 0.08; }

  // ---------------------------------------------------------------------------
  // Room shell: floor, walls, wainscot, window walls, ceiling, lighting strips
  // ---------------------------------------------------------------------------

  const FRONT_FACE = HD + 0.02; // interior surface of front wall
  const BACK_FACE = -HD - 0.02; // interior surface of back wall

  // Jade felt, fired clay and brass recur on signs, work mats and headsets.
  const zones = ['#367b77', '#b96246', '#ba904d'];
  const felt = zones.map((tint, i) => stdMat('felt' + i, { texture: clothTex, tint, color: tint, noSpec: true }));
  const signalMats = {
    away: M.plasticDark,
    idle: M.glowWarm,
    typing: stdMat('live', { color: '#000000', emissive: '#7dfad0', unlit: true })
  };
  function sign(label, zone, x, z, y) {
    const tex = makeTex('sign_' + label, 512, 96, (ctx, w, h) => {
      ctx.fillStyle = '#142f37';
      ctx.fillRect(0, 0, w, h);
      ctx.fillStyle = zones[zone];
      ctx.fillRect(0, 0, 96, h);
      ctx.fillStyle = '#fff6db';
      ctx.textAlign = 'center';
      ctx.font = 'bold 52px system-ui';
      ctx.fillText(label === '项目白板' ? '↑' : '0' + (zone + 1), 48, 66);
      ctx.fillText(label, 304, 66);
    });
    const face = stdMat('sign_' + label, { color: '#000000', emissiveTex: tex, unlit: true });
    addBox(M.brass, 2.2, 0.44, 0.07, x, y, z);
    // A unique material keeps this sign a separate mesh after batching.
    addPlane(face, 2.16, 0.405, x, y, z - 0.038).metadata = { destination: label };
    for (const side of [-1, 1]) {
      const drop = H - y - 0.22;
      addBox(M.metalBlack, 0.018, drop, 0.018, x + side * 0.92, H - drop / 2, z);
    }
  }

  function buildShell() {
    // floor + slab
    addGround(M.floor, W, D, 0, 0, 0);
    addBox(M.floorSlab, W + 0.6, 0.14, D + 0.6, 0, -0.085, 0);

    // Window light baked into a single translucent floor pass. Soft edges
    // and mullion gaps follow the actual window bay spacing, even at 32 desks.
    const bays = Math.max(2, Math.round(D / 2.8));
    const spill = makeTex('window_spill', 256, 256, (ctx, w, h) => {
      const g = ctx.createLinearGradient(0, 0, w, 0);
      g.addColorStop(0, '#ffdc9b70');
      g.addColorStop(1, '#ffe4ba00');
      ctx.fillStyle = g;
      ctx.filter = 'blur(6px)';
      ctx.transform(1, 0.21, 0, 1, 0, 0);
      for (const i of [-1, 0]) ctx.fillRect(0, h * i + 12, w, h - 24);
    }, { alpha: true, wrap: true, vScale: bays });
    if (spill) addGround(decalMat('spill', spill), 4.8, D - 0.4, -HW + 2.4, 0.007, 0);
    const title = kind === 'office' ? '项目白板' : kind === 'lobby' ? '项目大厅' : '总裁室';
    sign(title, 0, 0, HD - 0.32, H - 0.45);
    if (kind === 'office') {
      addGround(felt[0], 1.64, D - 3, 0, 0.004, 0);
      for (const side of [-1, 1]) {
        addGround(M.brass, 0.024, D - 3.1, side * 0.76, 0.006, 0);
        for (let z = -HD + 2; z < HD - 1.7; z += 3.6)
          addGround(M.brass, 0.32, 0.045, side * 0.135, 0.006, z, side * 0.54);
      }
    }

    // luxury border inlay
    const borderMat = M.woodDark;
    const bw = 0.26;
    const inset = 0.14;
    const bLen = W - 2 * inset - bw;
    const bLenZ = D - 2 * inset - bw;
    addBox(borderMat, bLen, 0.006, bw, 0, 0.003, HD - inset - bw / 2);
    addBox(borderMat, bLen, 0.006, bw, 0, 0.003, -HD + inset + bw / 2);
    addBox(borderMat, bw, 0.006, bLenZ, -HW + inset + bw / 2, 0.003, 0);
    addBox(borderMat, bw, 0.006, bLenZ, HW - inset - bw / 2, 0.003, 0);
    if (kind !== 'office') {
      const bi = 0.48;
      const bl = W - 2 * bi;
      const blz = D - 2 * bi;
      addBox(M.brass, bl, 0.006, 0.022, 0, 0.006, HD - bi);
      addBox(M.brass, bl, 0.006, 0.022, 0, 0.006, -HD + bi);
      addBox(M.brass, 0.022, 0.006, blz, -HW + bi, 0.006, 0);
      addBox(M.brass, 0.022, 0.006, blz, HW - bi, 0.006, 0);
    }

    // front wall (+Z) and back wall (-Z)
    addBox(M.wallFront, W + 0.5, H, 0.16, 0, H / 2, HD + 0.10);
    addBox(M.wallBack, W + 0.5, H, 0.16, 0, H / 2, -HD - 0.10);

    // ceiling slab
    addBox(M.ceiling, W + 0.5, 0.12, D + 0.5, 0, H + 0.06, 0);

    // corner pilasters (walnut)
    for (const sx of [-1, 1]) {
      for (const sz of [-1, 1]) {
        addBox(M.woodDark, 0.20, H, 0.20, sx * (HW - 0.10), H / 2, sz * (HD - 0.08));
      }
    }

    // wainscot front wall
    const wainH = 0.86;
    addBox(M.woodWarm, W - 0.04, wainH, 0.035, 0, wainH / 2, FRONT_FACE - 0.0175);
    addBox(M.woodDark, W - 0.04, 0.036, 0.058, 0, wainH + 0.018, FRONT_FACE - 0.029);

    // wainscot back wall, with gaps for doors
    const doorGap = 0.64;
    const cuts = doors
      .map((d) => [Math.max(-HW, d.x - doorGap), Math.min(HW, d.x + doorGap)])
      .filter((c) => c[1] > c[0])
      .sort((a, b) => a[0] - b[0]);
    const segs = [];
    let cursor = -HW;
    for (const c of cuts) {
      if (c[0] > cursor + 0.18) segs.push([cursor, c[0]]);
      cursor = Math.max(cursor, c[1]);
    }
    if (cursor < HW - 0.18) segs.push([cursor, HW]);
    for (const seg of segs) {
      const len = seg[1] - seg[0];
      const cx = (seg[0] + seg[1]) / 2;
      addBox(M.woodWarm, len, wainH, 0.035, cx, wainH / 2, BACK_FACE + 0.0175);
      addBox(M.woodDark, len, 0.036, 0.058, cx, wainH + 0.018, BACK_FACE + 0.029);
    }

    // side window walls (floor-to-ceiling glazing + mullions)
    for (const side of [-1, 1]) {
      const xGlass = side * (HW - 0.028);
      addBox(M.glass, 0.02, H - 0.20, D - 0.34, xGlass, H / 2 - 0.03, 0);
      addBox(M.metalBlack, 0.12, 0.06, D - 0.2, side * (HW - 0.06), 0.03, 0);
      addBox(M.metalBlack, 0.14, 0.14, D - 0.2, side * (HW - 0.07), H - 0.07, 0);
      const transomY = Math.min(2.55, H * 0.68);
      addBox(M.metalBlack, 0.075, 0.045, D - 0.34, side * (HW - 0.045), transomY, 0);
      const bays = Math.max(2, Math.round(D / 2.8));
      const span = D - 0.4;
      const bayW = span / bays;
      for (let k = 0; k <= bays; k++) {
        const zPost = -span / 2 + k * bayW;
        addBox(M.metalBlack, 0.11, H - 0.02, 0.066, side * (HW - 0.055), H / 2, zPost);
      }
      // exterior floor slab lip visible through windows
      addBox(M.metalBlack, 0.36, 0.26, D + 0.4, side * (HW + 0.16), -0.14, 0);
    }

    // ceiling timber baffles
    const edgeX = Math.min(0.85, W * 0.08);
    const usableW = Math.max(1, W - 2 * edgeX);
    const spacing = 0.56;
    const nBaff = Math.floor(usableW / spacing) + 1;
    const startX = -((nBaff - 1) * spacing) / 2;
    const slatLen = Math.max(2.4, D - 1.05);
    for (let i = 0; i < nBaff; i++) {
      const bx = startX + i * spacing;
      addBox(M.baffle, 0.045, 0.095, slatLen, bx, H - 0.063, 0);
    }

    // suspended linear luminaires running along Z
    const channelXs = W >= 11.5 ? [-W * 0.27, 0, W * 0.27] : [0];
    const chanLen = Math.max(2.2, D - 2.5);
    for (const cx of channelXs) {
      addBox(M.metalBlack, 0.11, 0.042, chanLen, cx, H - 0.136, 0);
      addBox(M.glowCeil, 0.064, 0.014, chanLen - 0.08, cx, H - 0.166, 0);
    }

    // perimeter cove light lines
    const coveLenX = Math.max(1, W - 1.7);
    const coveLenZ = Math.max(1, D - 1.7);
    addBox(M.glowSoft, coveLenX, 0.028, 0.032, 0, H - 0.085, HD - 0.012);
    addBox(M.glowSoft, coveLenX, 0.028, 0.032, 0, H - 0.085, -HD + 0.012);
    addBox(M.glowSoft, 0.032, 0.028, coveLenZ, -(HW - 0.052), H - 0.085, 0);
    addBox(M.glowSoft, 0.032, 0.028, coveLenZ, HW - 0.052, H - 0.085, 0);

    // door mats (flat, never an obstacle)
    for (const d of doors) {
      const mx = d.x;
      const mz = (Number.isFinite(d.z) ? d.z : -HD) + 0.58;
      let clash = false;
      for (const b of deskRects) {
        if (mx + 0.6 > b.x1 && mx - 0.6 < b.x2 && mz + 0.42 > b.z1 && mz - 0.42 < b.z2) { clash = true; break; }
      }
      if (clash) continue;
      addGround(M.fabricDark, 1.18, 0.80, mx, 0.0105, mz);
    }
  }

  // ---------------------------------------------------------------------------
  // Exterior: sky dome, sunset sun, city skyline
  // ---------------------------------------------------------------------------

  function buildSky() {
    const skyTex = makeSkyTexture();
    const skyMat = new B.StandardMaterial('hq_sky', scene);
    skyMat.maxSimultaneousLights = 1;
    skyMat.diffuseColor = new B.Color3(0, 0, 0);
    skyMat.specularColor = new B.Color3(0, 0, 0);
    skyMat.emissiveColor = new B.Color3(0, 0, 0);
    if (skyTex) skyMat.emissiveTexture = skyTex;
    else skyMat.emissiveColor = new B.Color3(0.36, 0.5, 0.7);
    skyMat.disableLighting = true;
    skyMat.backFaceCulling = false;
    allMats.push(skyMat);

    const sky = B.MeshBuilder.CreateSphere('hq_sky', { diameter: 380, segments: 20 }, scene);
    sky.material = skyMat;
    sky.position.set(0, 10, 0);
    try { sky.infiniteDistance = true; } catch (e) { /* ignore */ }
    own(sky);
  }

  function buildCity() {
    // distant ground far below
    const groundMat = new B.StandardMaterial('hq_cityground', scene);
    groundMat.maxSimultaneousLights = 1;
    groundMat.diffuseColor = new B.Color3(0.1, 0.14, 0.2);
    groundMat.specularColor = new B.Color3(0, 0, 0);
    groundMat.emissiveColor = new B.Color3(0.045, 0.062, 0.09);
    groundMat.disableLighting = true;
    allMats.push(groundMat);
    const cg = B.MeshBuilder.CreateGround('hq_cityground', { width: 640, height: 640, subdivisions: 1 }, scene);
    cg.position.y = -26.5;
    cg.material = groundMat;
    own(cg);

    const facadeDefs = [
      { name: 'cityWarm', seed: 9001, base: '#2a394d', glass: '#3d5774', lit: 0.52, warm: 0.9 },
      { name: 'citySparse', seed: 9002, base: '#243142', glass: '#364d66', lit: 0.3, warm: 0.78 },
      { name: 'cityCool', seed: 9003, base: '#2f4258', glass: '#486584', lit: 0.44, warm: 0.32 }
    ];
    const facadeMats = facadeDefs.map((fd) => {
      const tex = makeCityTexture('hq_' + fd.name, fd.seed, fd.base, fd.glass, fd.lit, fd.warm);
      const m = new B.StandardMaterial('hq_' + fd.name, scene);
      m.maxSimultaneousLights = 1;
      m.diffuseColor = new B.Color3(0, 0, 0);
      m.specularColor = new B.Color3(0, 0, 0);
      m.emissiveColor = new B.Color3(0, 0, 0);
      if (tex) m.emissiveTexture = tex;
      else m.emissiveColor = C(fd.base);
      m.disableLighting = true;
      allMats.push(m);
      return m;
    });
    const roofMat = new B.StandardMaterial('hq_cityroof', scene);
    roofMat.maxSimultaneousLights = 1;
    roofMat.diffuseColor = new B.Color3(0.1, 0.13, 0.18);
    roofMat.specularColor = new B.Color3(0, 0, 0);
    roofMat.emissiveColor = new B.Color3(0.055, 0.075, 0.11);
    roofMat.disableLighting = true;
    allMats.push(roofMat);

    const r = makeRng(20261229);
    const baseY = -26;
    const rows = [
      { minD: 13, maxD: 22, count: 11, hMin: 10, hMax: 22, wMin: 4.5, wMax: 7 },
      { minD: 30, maxD: 48, count: 12, hMin: 20, hMax: 40, wMin: 6, wMax: 9.5 },
      { minD: 56, maxD: 86, count: 14, hMin: 28, hMax: 60, wMin: 7, wMax: 12 }
    ];
    const zSpread = Math.max(D, 24) / 2 + 70;
    for (const side of [-1, 1]) {
      for (const row of rows) {
        for (let i = 0; i < row.count; i++) {
          const zBase = -zSpread + ((i + 0.5) / row.count) * zSpread * 2;
          const z = zBase + rr(r, -2.4, 2.4);
          const dist = rr(r, row.minD, row.maxD);
          const x = side * (HW + dist);
          const bw = rr(r, row.wMin, row.wMax);
          const bd = rr(r, 4.5, 9);
          const bh = rr(r, row.hMin, row.hMax);
          const mat = facadeMats[r() < 0.42 ? 0 : r() < 0.55 ? 1 : 2];
          addBox(mat, bw, bh, bd, x, baseY + bh / 2, z);
          if (r() < 0.55) {
            const cw = bw * rr(r, 0.35, 0.6);
            const cd = bd * rr(r, 0.35, 0.6);
            const ch = rr(r, 1.0, 3.2);
            addBox(roofMat, cw, ch, cd, x, baseY + bh + ch / 2, z);
          }
          if (r() < 0.28) {
            const sh = rr(r, 4, 12);
            addCyl(roofMat, 0.35, 0.65, sh, x, baseY + bh + sh / 2 + 1.4, z, 0, 0, 0, 6);
          }
        }
      }
    }

    // low sun disc + warm glow (visible from the left window wall)
    const sunMat = new B.StandardMaterial('hq_sun', scene);
    sunMat.maxSimultaneousLights = 1;
    sunMat.diffuseColor = new B.Color3(0, 0, 0);
    sunMat.specularColor = new B.Color3(0, 0, 0);
    sunMat.emissiveColor = new B.Color3(1.0, 0.86, 0.62);
    sunMat.disableLighting = true;
    sunMat.backFaceCulling = false;
    allMats.push(sunMat);
    const sun = B.MeshBuilder.CreateDisc('hq_sun', { radius: 6.2, tessellation: 28 }, scene);
    sun.position.set(-(HW + 118), 64, 38);
    sun.rotation.y = Math.PI / 2;
    sun.material = sunMat;
    own(sun);
    addPlane(M.halo, 34, 34, -(HW + 118.4), 64, 38, 0, Math.PI / 2, 0);
  }

  // ---------------------------------------------------------------------------
  // Board frames + ambient halo
  // ---------------------------------------------------------------------------

  const boardLight = { sumX: 0, count: 0 };
  function buildBoardFrames() {
    const bezel = 0.065;
    for (const b of boards) {
      const fz = b.z + 0.015;
      addBox(M.metalBlack, b.w + bezel * 2, bezel, 0.085, b.x, b.y + b.h / 2 + bezel / 2, fz);
      addBox(M.metalBlack, b.w + bezel * 2, bezel, 0.085, b.x, b.y - b.h / 2 - bezel / 2, fz);
      addBox(M.metalBlack, bezel, b.h, 0.085, b.x - b.w / 2 - bezel / 2, b.y, fz);
      addBox(M.metalBlack, bezel, b.h, 0.085, b.x + b.w / 2 + bezel / 2, b.y, fz);
      // slim brass accent line inside the bezel
      addBox(M.brass, b.w + 0.012, 0.008, 0.02, b.x, b.y - b.h / 2 - bezel - 0.006, b.z - 0.02);
      // under-board indirect light bar
      addBox(M.glowSoft, Math.min(b.w * 0.6, 2.4), 0.026, 0.028, b.x, b.y - b.h / 2 - bezel - 0.035, b.z + 0.01);
      // soft spill halo plane behind screen around the frame
      const hz = Math.min(b.z + 0.035, FRONT_FACE - 0.012);
      addPlane(M.halo, b.w + 0.7, b.h + 0.62, b.x, b.y, hz, 0, 0, 0);
      addBox(M.woodDark, Math.min(b.w * 0.9, W - 1.2), 0.028, 0.05, b.x, b.y + b.h / 2 + bezel + 0.035, b.z + 0.04);
      boardLight.sumX += b.x;
      boardLight.count++;
    }
  }

  // ---------------------------------------------------------------------------
  // Desks, chairs, accessories
  // ---------------------------------------------------------------------------

  const DESK_TOP_Y = 0.745;

  function buildDesk(dx, dz, i, r) {
    const topY = DESK_TOP_Y;
    // steel frame
    for (const sx of [-1.06, 1.06]) {
      addBox(M.metalBlack, 0.055, 0.685, 0.055, dx + sx, 0.3425, dz - 0.36);
      addBox(M.metalBlack, 0.055, 0.685, 0.055, dx + sx, 0.3425, dz + 0.36);
      addBox(M.metalBlack, 0.06, 0.04, 0.80, dx + sx, 0.032, dz);
      addBox(M.metalBlack, 0.05, 0.05, 0.78, dx + sx, topY - 0.085, dz);
    }
    addBox(M.metalBlack, 2.18, 0.05, 0.045, dx, topY - 0.085, dz + 0.36);
    addBox(M.metalBlack, 2.18, 0.05, 0.045, dx, topY - 0.085, dz - 0.36);

    // tabletop
    addBox(M.woodWarm, 2.55, 0.045, 0.94, dx, topY - 0.0225, dz);
    addBox(M.woodDark, 2.47, 0.012, 0.86, dx, topY - 0.052, dz);
    // modesty panel + cable tray toward +Z
    addBox(M.woodDark, 1.86, 0.30, 0.03, dx, 0.54, dz + 0.41);
    addBox(M.metalBlack, 1.65, 0.07, 0.16, dx, topY - 0.125, dz + 0.25);
    addBox(M.paper, 0.22, 0.028, 0.06, dx - 0.42, topY - 0.095, dz + 0.25);

    // right-hand drawer pedestal
    addBox(M.woodDark, 0.46, 0.52, 0.58, dx + 0.86, 0.40, dz + 0.10);
    addBox(M.metalBlack, 0.42, 0.06, 0.52, dx + 0.86, 0.075, dz + 0.10);
    addBox(M.woodWarm, 0.44, 0.235, 0.02, dx + 0.86, 0.525, dz - 0.201);
    addBox(M.woodWarm, 0.44, 0.235, 0.02, dx + 0.86, 0.275, dz - 0.201);
    addBox(M.metalBlack, 0.20, 0.014, 0.018, dx + 0.86, 0.595, dz - 0.218);
    addBox(M.metalBlack, 0.20, 0.014, 0.018, dx + 0.86, 0.345, dz - 0.218);

    // under-desk LED strips
    addBox(M.glowWarm, 1.9, 0.012, 0.028, dx, topY - 0.062, dz - 0.43);
    addBox(M.glowWarm, 1.9, 0.012, 0.028, dx, topY - 0.062, dz + 0.44);

    // keyboard + wrist rest (left-of-center, person's natural reach)
    addBox(M.kb, 0.42, 0.016, 0.14, dx - 0.43, topY + 0.008, dz - 0.31);
    addBox(M.fabricDark, 0.42, 0.012, 0.045, dx - 0.43, topY + 0.006, dz - 0.405);
    // mouse pad + mouse
    addBox(M.fabricDark, 0.26, 0.005, 0.21, dx - 0.11, topY + 0.003, dz - 0.285);
    addSphere(M.plasticDark, 0.085, dx - 0.11, topY + 0.026, dz - 0.275, 1.0, 0.48, 1.42, 0, r() * 0.4 - 0.2, 0, 10);

    // notebook + pen
    const nbAng = rr(r, -0.22, 0.22);
    const cover = M.books[Math.floor(r() * M.books.length)];
    addBox(cover, 0.21, 0.007, 0.28, dx + 0.92, topY + 0.004, dz - 0.22, 0, nbAng, 0);
    addBox(M.paper, 0.198, 0.016, 0.266, dx + 0.92, topY + 0.015, dz - 0.22, 0, nbAng, 0);
    addBox(cover, 0.21, 0.007, 0.28, dx + 0.92, topY + 0.027, dz - 0.22, 0, nbAng, 0);
    addBox(M.brass, 0.012, 0.012, 0.16, dx + 0.76, topY + 0.008, dz - 0.33, 0, -0.35, 0);

    // mug + coaster
    const mugMat = r() < 0.4 ? M.potChar : (r() < 0.5 ? M.potTerra : M.potWhite);
    addCyl(M.woodDark, 0.115, 0.115, 0.01, dx + 1.02, topY + 0.006, dz + 0.04, 0, 0, 0, 14);
    addCyl(mugMat, 0.086, 0.076, 0.10, dx + 1.02, topY + 0.055, dz + 0.04, 0, 0, 0, 12);
    addTorus(mugMat, 0.072, 0.018, dx + 1.068, topY + 0.055, dz + 0.04, 0, 0, Math.PI / 2, 10);

    // Mini plant opposite the lamp.
    buildMiniPlant(dx - 1.1, topY, dz - 0.27, r, 0.85);
    // Felt writing pad and folded brass bookend, clear of the keyboard.
    addGround(felt[i % 3], 0.56, 0.39, dx + 0.87, topY + 0.001, dz - 0.23);
    addBox(M.brass, 0.014, 0.21, 0.23, dx - 1.23, topY + 0.105, dz + 0.24);
    addBlob(dx + 1.02, dz + 0.04, 0.24, 0.21, topY + 0.002);

    // task lamp at right rear
    const lx = dx + 1.10, lz = dz + 0.27;
    addCyl(M.metalBlack, 0.15, 0.16, 0.022, lx, topY + 0.011, lz, 0, 0, 0, 14);
    addCyl(M.metalBlack, 0.024, 0.028, 0.42, lx, topY + 0.22, lz, 0, 0, 0, 8);
    addBox(M.metalBlack, 0.026, 0.026, 0.20, lx, topY + 0.445, lz - 0.085, -0.18, 0, 0);
    addCyl(M.metalBlack, 0.06, 0.125, 0.14, lx, topY + 0.455, lz - 0.175, -0.35, 0, 0, 12);
    addSphere(M.glowBulb, 0.06, lx, topY + 0.405, lz - 0.19, 1, 1, 1, 0, 0, 0, 8);

    // books stack on far left rear
    addBookStack(dx - 1.05, topY, dz + 0.24, 6100 + i * 53, 3);

    // soft blob shadow covering desk + chair zone
    addBlob(dx, dz - 0.22, 3.15, 1.95, 0.011);
  }

  function buildChair(cx, cz, seed) {
    const r = makeRng(7001 + seed * 131);
    const baseAng = r() * TAU;
    for (let k = 0; k < 5; k++) {
      const ang = baseAng + (k * TAU) / 5;
      const ca = Math.cos(ang), sa = Math.sin(ang);
      addBox(M.metalBlack, 0.055, 0.032, 0.27, cx + ca * 0.135, 0.085, cz + sa * 0.135, 0, Math.PI / 2 - ang, 0);
      addSphere(M.plasticDark, 0.095, cx + ca * 0.27, 0.048, cz + sa * 0.27, 0.62, 0.48, 0.62, 0, 0, 0, 8);
    }
    addCyl(M.metalChrome, 0.06, 0.06, 0.34, cx, 0.255, cz, 0, 0, 0, 10);
    addCyl(M.plasticDark, 0.095, 0.085, 0.055, cx, 0.44, cz, 0, 0, 0, 12);
    addBox(M.plasticDark, 0.49, 0.06, 0.46, cx, 0.475, cz);
    addBox(M.chairMesh, 0.46, 0.055, 0.43, cx, 0.53, cz + 0.01);
    // backrest assembly (leans slightly backwards -Z)
    addBox(M.plasticDark, 0.11, 0.075, 0.28, cx, 0.57, cz - 0.235);
    addBox(M.plasticDark, 0.075, 0.30, 0.05, cx, 0.69, cz - 0.315, -0.12, 0, 0);
    addBox(M.plasticDark, 0.485, 0.47, 0.03, cx, 0.845, cz - 0.335, -0.10, 0, 0);
    addBox(M.chairMesh, 0.46, 0.45, 0.055, cx, 0.84, cz - 0.305, -0.10, 0, 0);
    for (const s of [-1, 1]) {
      addBox(M.plasticDark, 0.036, 0.20, 0.06, cx + s * 0.262, 0.615, cz - 0.04);
      addBox(M.chairMesh, 0.078, 0.038, 0.30, cx + s * 0.262, 0.725, cz + 0.02);
    }
  }

  // ---------------------------------------------------------------------------
  // Stylized people (dynamic, animated in tick)
  // ---------------------------------------------------------------------------

  const SKINS = ['#f0c7a4', '#e2ac84', '#c98e68', '#a56c48', '#7d5238', '#f5d6bc'];
  const HAIRS = ['#1d1714', '#32221a', '#4a3121', '#141317', '#5d4128', '#2b1c15'];
  const SHIRTS = ['#455f73', '#7a4034', '#31503f', '#d3c6b3', '#4d4864', '#8b6a3e', '#2f343c', '#b05a3f', '#3d6b6a', '#c5a15a'];
  const JACKETS = ['#2c3138', '#4e4337', '#33404b', '#5b4636'];
  const PANTS = ['#252a31', '#3a3a3c', '#4a4034', '#2c3643', '#36302c'];
  const SHOES = ['#191a1d', '#2c211b', '#3d3a36', '#514a42'];

  function pBox(parent, mat, w, h, d, x, y, z, rx, ry, rz) {
    const m = B.MeshBuilder.CreateBox('hq_p', { width: w, height: h, depth: d }, scene);
    m.parent = parent;
    m.material = mat;
    m.position.set(x || 0, y || 0, z || 0);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return own(m);
  }
  function pCyl(parent, mat, dTop, dBot, h, x, y, z, rx, ry, rz, tess) {
    const m = B.MeshBuilder.CreateCylinder('hq_p', {
      diameterTop: dTop, diameterBottom: dBot, height: h, tessellation: tess || 8
    }, scene);
    m.parent = parent;
    m.material = mat;
    m.position.set(x || 0, y || 0, z || 0);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return own(m);
  }
  function pSphere(parent, mat, dia, x, y, z, sx, sy, sz, rx, ry, rz, seg) {
    // Tiny curved details dominate triangle count on crowded floors.
    const segments = desks.length >= 16 || opt.compact ? Math.min(seg || 8, 6) : seg || 8;
    const m = B.MeshBuilder.CreateSphere('hq_p', { diameter: dia, segments }, scene);
    m.parent = parent;
    m.material = mat;
    m.position.set(x || 0, y || 0, z || 0);
    m.scaling.set(sx === undefined ? 1 : sx, sy === undefined ? 1 : sy, sz === undefined ? 1 : sz);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return own(m);
  }
  function pTorus(parent, mat, dia, thick, x, y, z, rx, ry, rz) {
    const m = B.MeshBuilder.CreateTorus('hq_p', { diameter: dia, thickness: thick, tessellation: 12 }, scene);
    m.parent = parent;
    m.material = mat;
    m.position.set(x || 0, y || 0, z || 0);
    m.rotation.set(rx || 0, ry || 0, rz || 0);
    return own(m);
  }
  function alignY(mesh, dx, dy, dz) {
    const len = Math.sqrt(dx * dx + dy * dy + dz * dz) || 0.0001;
    const ay = dy / len;
    const ax = dz;
    const az = -dx;
    const crossLen = Math.sqrt(ax * ax + az * az);
    if (crossLen < 1e-5) {
      mesh.rotationQuaternion = ay >= 0
        ? new B.Quaternion(0, 0, 0, 1)
        : B.Quaternion.RotationAxis(new B.Vector3(1, 0, 0), Math.PI);
    } else {
      const angle = Math.acos(clamp(ay, -1, 1));
      mesh.rotationQuaternion = B.Quaternion.RotationAxis(new B.Vector3(ax / crossLen, 0, az / crossLen), angle);
    }
    return len;
  }

  // Bake the complete seated pose once, before animation. MergeMeshes bakes
  // world coordinates in input order; keep the original rig for close views
  // and live typing. Only the distant idle pose shares a matte shader.
  let distantMaterial;
  function idleBatch(root) {
    if (desks.length < 16) return null;
    const parts = root.getChildMeshes();
    const colors = new Float32Array(parts.reduce((sum, m) => sum + m.getTotalVertices(), 0) * 4);
    let offset = 0;
    for (const part of parts) {
      part.computeWorldMatrix(true);
      const { r, g, b } = part.material.diffuseColor;
      for (let i = part.getTotalVertices(); i > 0; i--) {
        colors[offset++] = r;
        colors[offset++] = g;
        colors[offset++] = b;
        colors[offset++] = 1;
      }
    }
    const mesh = B.Mesh.MergeMeshes(parts, false, true);
    if (!mesh) return null;
    own(mesh).name = 'hq_idle';
    mesh.setVerticesData('color', colors);
    if (!distantMaterial) {
      distantMaterial = stdMat('idle', { noSpec: true });
      distantMaterial.maxSimultaneousLights = 4;
    }
    mesh.material = distantMaterial;
    mesh.setParent(root);
    mesh.freezeWorldMatrix();
    mesh.setEnabled(false);
    return { mesh, parts, active: false };
  }

  function makePerson(desk, index, dx, dz) {
    // A seat shuffle must not give someone a new silhouette.
    let identity = 4111;
    for (const ch of String(desk.identity ?? index)) identity = (Math.imul(identity, 31) + ch.codePointAt(0)) >>> 0;
    const r = makeRng(identity);
    const px = dx - 0.57, pz = dz - 0.64;
    const root = new B.TransformNode('hq_person_' + index, scene);
    root.position.set(px, 0, pz);

    const skinHex = pick(r, SKINS);
    const hairHex = pick(r, HAIRS);
    const shirtHex = pick(r, SHIRTS);
    const pantsHex = pick(r, PANTS);
    const shoeHex = pick(r, SHOES);
    const styleIdx = Math.floor(r() * 5);
    const useJacket = styleIdx === 1 || styleIdx === 4;
    const hasLanyard = styleIdx === 0 || (styleIdx === 2 && r() < 0.8);
    const jacketHex = pick(r, JACKETS);
    const hasGlasses = r() < 0.3;
    const hairStyle = Math.floor(r() * 5);

    const skin = pMat(skinHex, 0.10, 22);
    const hairM = pMat(hairHex, 0.18, 30);
    const topM = pMat(useJacket ? jacketHex : shirtHex, 0.055, 16);
    const lapelM = pMat(useJacket ? shadeHex(jacketHex, 0.8) : shadeHex(shirtHex, 0.82), 0.055, 16);
    const shirtM = pMat('#e9e3d7', 0.04, 12);
    const pantsM = pMat(pantsHex, 0.045, 12);
    const shoeM = pMat(shoeHex, 0.2, 36);
    const lipM = pMat('#9d5c53', 0.1, 20);
    const eyeWhiteM = pMat('#f4efe8', 0.18, 30);
    const eyeM = pMat('#1f1917', 0.28, 40);
    const badgeM = pMat('#f1ede4', 0.08, 16);

    const body = new B.TransformNode('hq_body_' + index, scene);
    body.parent = root;
    body.position.set(0, 0.56, 0);

    // hips + torso
    pSphere(body, pantsM, 0.36, 0, 0.01, -0.01, 1.0, 0.62, 0.86, 0, 0, 0, 12);
    pCyl(body, topM, 0.40, 0.32, 0.46, 0, 0.22, 0.005, 0.05, 0, 0, 14);
    pSphere(body, topM, 0.42, 0, 0.425, 0.015, 1.0, 0.42, 0.60, 0, 0, 0, 12);
    pCyl(body, skin, 0.105, 0.115, 0.105, 0, 0.505, 0.012, 0, 0, 0, 12);

    if (useJacket) {
      // shirt panel + lapels
      pBox(body, shirtM, 0.15, 0.35, 0.03, 0, 0.29, 0.160, 0.09, 0, 0);
      pBox(body, lapelM, 0.06, 0.28, 0.028, -0.088, 0.315, 0.176, 0.09, 0, 0.30);
      pBox(body, lapelM, 0.06, 0.28, 0.028, 0.088, 0.315, 0.176, 0.09, 0, -0.30);
      pTorus(body, shirtM, 0.16, 0.032, 0, 0.462, 0.018, 0, 0, 0);
    } else {
      // shirt collar + placket
      pTorus(body, lapelM, 0.16, 0.034, 0, 0.462, 0.018, 0, 0, 0);
      pBox(body, lapelM, 0.026, 0.36, 0.014, 0, 0.25, 0.148, 0.10, 0, 0);
    }
    if (hasLanyard) {
      const strapM = pMat(pick(r, ['#27384a', '#7a3b30', '#2f4a3d']), 0.05, 14);
      pBox(body, strapM, 0.016, 0.23, 0.012, -0.050, 0.365, 0.158, 0.16, 0, 0.07);
      pBox(body, strapM, 0.016, 0.23, 0.012, 0.050, 0.365, 0.158, 0.16, 0, -0.07);
      pBox(body, badgeM, 0.078, 0.105, 0.014, 0, 0.255, 0.186, 0.10, 0, 0);
      pBox(body, strapM, 0.054, 0.018, 0.006, 0, 0.224, 0.195, 0.10, 0, 0);
    }

    // head
    const head = new B.TransformNode('hq_head_' + index, scene);
    head.parent = body;
    head.position.set(0, 0.56, 0.015);

    pSphere(head, skin, 0.235, 0, 0.10, 0.008, 0.94, 1.06, 0.98, 0, 0, 0, 16);
    pSphere(head, skin, 0.12, 0, 0.038, 0.05, 1.0, 0.76, 0.82, 0, 0, 0, 10);
    for (const s of [-1, 1]) {
      pSphere(head, skin, 0.046, s * 0.111, 0.088, 0.004, 0.55, 1.0, 0.8, 0, 0, 0, 8);
      pSphere(head, eyeWhiteM, 0.038, s * 0.043, 0.113, 0.099, 1.0, 1.0, 0.52, 0, 0, 0, 10);
      pSphere(head, eyeM, 0.020, s * 0.043, 0.112, 0.110, 1.0, 1.0, 0.7, 0, 0, 0, 8);
      pBox(head, hairM, 0.052, 0.011, 0.012, s * 0.043, 0.152, 0.102, 0, 0, s * 0.09);
    }
    pSphere(head, skin, 0.033, 0, 0.078, 0.118, 0.82, 1.15, 1.15, 0, 0, 0, 8);
    pBox(head, lipM, 0.05, 0.010, 0.016, 0, 0.032, 0.106, 0, 0, 0);

    if (hasGlasses) {
      const frameM = pMat('#1b1c20', 0.45, 60);
      for (const s of [-1, 1]) {
        pTorus(head, frameM, 0.062, 0.007, s * 0.044, 0.113, 0.120, Math.PI / 2, 0, 0);
        pBox(head, frameM, 0.006, 0.006, 0.115, s * 0.103, 0.115, 0.064, 0, 0, 0);
      }
      pBox(head, frameM, 0.022, 0.008, 0.008, 0, 0.117, 0.121, 0, 0, 0);
    }

    // hair volumes
    pSphere(head, hairM, 0.262, 0, 0.145, -0.02, 1.0, 0.97, 1.0, 0, 0, 0, 14);
    if (hairStyle === 0) {
      // short crop
      pSphere(head, hairM, 0.05, -0.106, 0.135, 0.0, 0.45, 0.85, 0.9, 0, 0, 0, 6);
      pSphere(head, hairM, 0.05, 0.106, 0.135, 0.0, 0.45, 0.85, 0.9, 0, 0, 0, 6);
    } else if (hairStyle === 1) {
      // side part fringe
      pSphere(head, hairM, 0.19, 0.03, 0.205, 0.065, 1.0, 0.40, 0.50, 0, 0, -0.18, 8);
      pSphere(head, hairM, 0.12, -0.075, 0.195, 0.055, 0.7, 0.5, 0.65, 0, 0, 0.25, 8);
    } else if (hairStyle === 2) {
      // long hair draping over shoulders
      pSphere(head, hairM, 0.20, 0, -0.10, -0.145, 1.05, 1.7, 0.45, 0, 0, 0, 10);
      for (const s of [-1, 1]) {
        pSphere(head, hairM, 0.058, s * 0.103, 0.0, 0.028, 0.55, 2.0, 0.75, 0, 0, 0, 8);
      }
    } else if (hairStyle === 3) {
      // bun
      pSphere(head, hairM, 0.095, 0, 0.215, -0.115, 1.0, 1.0, 0.9, 0, 0, 0, 10);
      pSphere(head, hairM, 0.17, 0, 0.205, 0.04, 1.0, 0.42, 0.62, 0, 0, 0, 8);
    } else {
      // curls
      for (let k = 0; k < 8; k++) {
        const a = (k / 8) * TAU + 0.4;
        const cr = k < 5 ? 0.088 : 0.045;
        const cy = k < 5 ? 0.205 : 0.245;
        pSphere(head, hairM, 0.078, Math.cos(a) * cr, cy, -0.02 + Math.sin(a) * cr * 0.85, 1, 1, 1, 0, 0, 0, 6);
      }
    }

    const trim = felt[identity % 3];
    if (identity % 3 === 0) {
      pTorus(head, M.plasticDark, 0.277, 0.021, 0, 0.147, -0.02, Math.PI / 2, 0, 0);
      for (const side of [-1, 1]) {
        pSphere(head, trim, 0.11, side * 0.129, 0.105, -0.01, 0.54, 1, 0.94);
        pSphere(head, M.brass, 0.045, side * 0.155, 0.105, -0.01, 0.25, 1, 1);
      }
    } else if (identity % 3 === 1) {
      pSphere(head, trim, 0.29, 0, 0.218, -0.018, 1, 0.6, 1);
      pTorus(head, trim, 0.274, 0.034, 0, 0.19, -0.018);
      pSphere(head, M.brass, 0.034, 0, 0.31, -0.018);
    } else {
      pTorus(body, trim, 0.19, 0.067, 0, 0.51, 0);
      pBox(body, trim, 0.083, 0.24, 0.028, -0.095, 0.38, -0.115, 0, 0, -0.16);
    }

    // arms (shoulder -> elbow -> wrist nodes)
    const armNodes = [];
    const armDefs = [
      {
        side: -1, shoulder: [-0.205, 0.445, 0.02], elbowOff: [0.025, -0.205, 0.15],
        wristLocal: [0.20, -0.005, 0.165]
      },
      {
        side: 1, shoulder: [0.205, 0.445, 0.02], elbowOff: [0.015, -0.205, 0.13],
        wristLocal: [0.03, -0.005, 0.185]
      }
    ];
    for (const def of armDefs) {
      const armNode = new B.TransformNode('hq_arm_' + index, scene);
      armNode.parent = body;
      armNode.position.set(def.shoulder[0], def.shoulder[1], def.shoulder[2]);
      const ex = def.elbowOff[0], ey = def.elbowOff[1], ez = def.elbowOff[2];
      const upperLen = Math.sqrt(ex * ex + ey * ey + ez * ez);
      const upper = pCyl(armNode, topM, 0.108, 0.094, upperLen, ex / 2, ey / 2, ez / 2, 0, 0, 0, 10);
      alignY(upper, ex, ey, ez);
      const elbowNode = new B.TransformNode('hq_elbow_' + index, scene);
      elbowNode.parent = armNode;
      elbowNode.position.set(ex, ey, ez);
      const fx = def.wristLocal[0], fy = def.wristLocal[1], fz = def.wristLocal[2];
      const foreLen = Math.sqrt(fx * fx + fy * fy + fz * fz) || 0.2;
      const fore = pCyl(elbowNode, topM, 0.092, 0.076, foreLen, fx / 2, fy / 2, fz / 2, 0, 0, 0, 9);
      alignY(fore, fx, fy, fz);
      // cuff
      pCyl(elbowNode, lapelM, 0.085, 0.082, 0.03, fx - (fx / foreLen) * 0.015, fy - (fy / foreLen) * 0.015, fz - (fz / foreLen) * 0.015, 0, 0, 0, 9);
      const hx = fx + (fx / foreLen) * 0.048;
      const hy = fy + (fy / foreLen) * 0.048 - 0.006;
      const hz = fz + (fz / foreLen) * 0.048;
      const hand = pSphere(elbowNode, skin, 0.125, hx, hy, hz, 0.60, 0.40, 0.90, 0.25, 0, 0, 10);
      armNodes.push({ armNode, elbowNode, hand, handBaseY: hy });
    }

    // legs (attached to root so torso lean doesn't move feet)
    for (const s of [-1, 1]) {
      const hipX = s * 0.095, hipY = 0.565, hipZ = -0.02;
      const kneeX = s * 0.105, kneeY = 0.545, kneeZ = 0.31;
      const ankleX = s * 0.11, ankleY = 0.085, ankleZ = 0.295;
      const tx = kneeX - hipX, ty = kneeY - hipY, tz = kneeZ - hipZ;
      const tLen = Math.sqrt(tx * tx + ty * ty + tz * tz);
      const thigh = pCyl(root, pantsM, 0.16, 0.14, tLen, (hipX + kneeX) / 2, (hipY + kneeY) / 2, (hipZ + kneeZ) / 2, 0, 0, 0, 10);
      alignY(thigh, tx, ty, tz);
      const cx2 = ankleX - kneeX, cy2 = ankleY - kneeY, cz2 = ankleZ - kneeZ;
      const cLen = Math.sqrt(cx2 * cx2 + cy2 * cy2 + cz2 * cz2);
      const calf = pCyl(root, pantsM, 0.135, 0.105, cLen, (kneeX + ankleX) / 2, (kneeY + ankleY) / 2, (kneeZ + ankleZ) / 2, 0, 0, 0, 10);
      alignY(calf, cx2, cy2, cz2);
      pSphere(root, shoeM, 1, s * 0.105, 0.048, 0.365, 0.095, 0.058, 0.16, 0, 0, 0, 10);
      pBox(root, M.plasticDark, 0.17, 0.022, 0.29, s * 0.105, 0.021, 0.36);
    }

    // Batch rigid parts in joint-local space; leave articulated arms alone.
    for (const joint of [head, body, root]) {
      const batches = new Map();
      for (const part of joint.getChildMeshes(true)) {
        if (!batches.has(part.material)) batches.set(part.material, []);
        batches.get(part.material).push(part);
      }
      for (const parts of batches.values()) {
        if (parts.length < 2) continue;
        for (const part of parts) {
          part.parent = null;
          part.computeWorldMatrix(true);
        }
        const merged = B.Mesh.MergeMeshes(parts, true, true);
        if (merged) own(merged).parent = joint;
        else for (const part of parts) part.parent = joint;
      }
    }
    for (const mesh of root.getChildMeshes()) mesh.metadata.agent = desk.identity;
    const beacon = own(B.MeshBuilder.CreateBox('hq_signal_' + index,
      { width: 0.46, height: 0.024, depth: 0.094 }, scene));
    beacon.position.set(dx, 1.832, dz + 0.05);
    const person = {
      root, body, head, beacon, batch: idleBatch(root),
      armL: armNodes[0].armNode, armR: armNodes[1].armNode,
      elbowL: armNodes[0].elbowNode, elbowR: armNodes[1].elbowNode,
      handL: armNodes[0].hand, handR: armNodes[1].hand,
      handLBaseY: armNodes[0].handBaseY, handRBaseY: armNodes[1].handBaseY,
      bodyBaseY: 0.56,
      seed: index,
      phase: (index * 1.93) % TAU + r() * 2,
      state: null,
      blend: 0,
      signal: desk.signal
    };
    return person;
  }

  // ---------------------------------------------------------------------------
  // Shared props
  // ---------------------------------------------------------------------------

  let rugSeq = 0;
  const rugMatCache = new Map();
  function rugMaterial(style) {
    if (rugMatCache.has(style)) return rugMatCache.get(style);
    const tex = makeRugTexture(style === 'ceo' ? 707 : 505, style);
    const m = new B.StandardMaterial('hq_rug_' + (++rugSeq), scene);
    m.maxSimultaneousLights = 8;
    m.diffuseTexture = tex || null;
    m.diffuseColor = tex ? new B.Color3(1, 1, 1) : C(style === 'ceo' ? '#284643' : '#d8c9b2');
    m.specularColor = new B.Color3(0.025, 0.025, 0.025);
    m.specularPower = 8;
    allMats.push(m);
    rugMatCache.set(style, m);
    return m;
  }

  function addBookRow(xStart, yBase, z, length, seed, depth, maxH) {
    const r = makeRng(seed);
    let x = xStart;
    const end = xStart + length;
    let guard = 0;
    while (x < end - 0.012 && guard++ < 160) {
      let bw = rr(r, 0.026, 0.052);
      if (x + bw > end) bw = Math.max(0.012, end - x);
      const bh = Math.min(maxH, rr(r, 0.17, 0.25));
      const bd = Math.min(depth, rr(r, 0.13, 0.185));
      const mat = M.books[Math.floor(r() * M.books.length)];
      addBox(mat, bw * 0.92, bh, bd, x + bw / 2, yBase + bh / 2, z, 0, 0, (r() - 0.5) * 0.05);
      x += bw + 0.002;
    }
  }
  function addBookStack(cx, yBase, cz, seed, count) {
    const r = makeRng(seed);
    let y = yBase;
    const n = count || 3;
    for (let i = 0; i < n; i++) {
      const w = rr(r, 0.21, 0.27);
      const d = rr(r, 0.16, 0.20);
      const h = rr(r, 0.028, 0.045);
      addBox(M.books[Math.floor(r() * M.books.length)], w, h, d, cx + rr(r, -0.015, 0.015), y + h / 2, cz + rr(r, -0.015, 0.015), 0, rr(r, -0.35, 0.35), 0);
      y += h + 0.002;
    }
  }

  function buildMiniPlant(x, yBase, z, r, scale) {
    const sc = scale || 1;
    const potM = r() < 0.5 ? M.potWhite : M.potTerra;
    addCyl(potM, 0.105 * sc, 0.085 * sc, 0.11 * sc, x, yBase + 0.055 * sc, z, 0, 0, 0, 12);
    addCyl(M.soil, 0.085 * sc, 0.085 * sc, 0.02 * sc, x, yBase + 0.11 * sc, z, 0, 0, 0, 10);
    const leafCount = 5 + Math.floor(r() * 3);
    for (let i = 0; i < leafCount; i++) {
      const a = (i / leafCount) * TAU + r() * 0.5;
      const t = rr(r, 0.45, 1.0);
      const lx = x + Math.cos(a) * 0.05 * sc * t;
      const lz = z + Math.sin(a) * 0.05 * sc * t;
      const ly = yBase + (0.15 + t * 0.065) * sc;
      const mat = i % 3 === 0 ? M.leafDark : (i % 3 === 1 ? M.leafMid : M.leafOlive);
      addSphere(mat, 0.105 * sc, lx, ly, lz, 1.0, 0.36, 0.68, rr(r, -0.35, 0.35), -a, rr(r, -0.3, 0.3), 6);
    }
  }

  function buildTallPlant(cx, cz, seed, style) {
    const r = makeRng(seed);
    const potM = r() < 0.38 ? M.potTerra : (r() < 0.5 ? M.potChar : M.potWhite);
    const snake = style === 'snake';
    const potH = snake ? 0.40 : 0.50;
    const potDTop = snake ? 0.40 : 0.52;
    const potDBot = snake ? 0.32 : 0.40;
    addCyl(potM, potDTop, potDBot, potH, cx, potH / 2, cz, 0, 0, 0, 18);
    addCyl(potM, potDTop + 0.025, potDTop + 0.025, 0.035, cx, potH + 0.005, cz, 0, 0, 0, 18);
    addCyl(M.soil, potDTop - 0.07, potDTop - 0.07, 0.02, cx, potH + 0.018, cz, 0, 0, 0, 16);
    if (snake) {
      const blades = 9 + Math.floor(r() * 4);
      for (let i = 0; i < blades; i++) {
        const a = r() * TAU;
        const d = rr(r, 0.02, 0.10);
        const bh = rr(r, 0.55, 0.95);
        const mat = i % 3 === 0 ? M.leafOlive : (i % 2 ? M.leafMid : M.leafDark);
        const bx = cx + Math.cos(a) * d;
        const bz = cz + Math.sin(a) * d;
        addSphere(mat, 1,
          bx + Math.cos(a) * 0.03, potH + bh * 0.46, bz + Math.sin(a) * 0.03,
          0.085, bh, 0.03,
          rr(r, -0.14, 0.14), -a, rr(r, -0.16, 0.16), 7);
      }
      addBlob(cx, cz, 1.15, 1.15, 0.0135);
      return;
    }
    const olive = style === 'olive';
    const trunkH = olive ? 0.70 : 0.74;
    if (olive) {
      // airy multi-stem olive tree
      for (let i = 0; i < 4; i++) {
        const a = (i / 4) * TAU + r();
        const th = trunkH * rr(r, 0.72, 1.0);
        addCyl(M.woodDark, 0.028, 0.052, th,
          cx + Math.cos(a) * 0.045, potH + th * 0.44, cz + Math.sin(a) * 0.045,
          Math.sin(a) * 0.14, 0, -Math.cos(a) * 0.14, 7);
        for (let b = 0; b < 3; b++) {
          const ta = r() * TAU;
          const tl = rr(r, 0.24, 0.40);
          addCyl(M.woodDark, 0.012, 0.022, tl,
            cx + Math.cos(ta) * tl * 0.32 + Math.cos(a) * 0.07,
            potH + th * rr(r, 0.62, 0.94) + tl * 0.25,
            cz + Math.sin(ta) * tl * 0.32 + Math.sin(a) * 0.07,
            Math.sin(ta) * 0.8, 0, -Math.cos(ta) * 0.8, 6);
        }
      }
    } else {
      addCyl(M.woodDark, 0.042, 0.062, trunkH, cx, potH + trunkH / 2, cz, 0, 0, 0.025, 8);
      for (let i = 0; i < 6; i++) {
        const a = (i / 6) * TAU + rr(r, -0.35, 0.35);
        const by = potH + trunkH * rr(r, 0.40, 0.9);
        const bl = rr(r, 0.28, 0.48);
        addCyl(M.woodDark, 0.016, 0.032, bl,
          cx + Math.cos(a) * bl * 0.34, by + bl * 0.22, cz + Math.sin(a) * bl * 0.34,
          Math.sin(a) * 0.76, 0, -Math.cos(a) * 0.76, 6);
      }
    }
    // lush ellipsoidal crown centered on the upper trunk
    const crownR = olive ? 0.41 : 0.47;
    const crownCy = potH + trunkH * 0.76 + 0.14;
    const crownRy = trunkH * 0.55 + 0.32;
    const count = olive ? 112 : 80;
    for (let i = 0; i < count; i++) {
      const v = rr(r, -1, 1);
      const lon = r() * TAU;
      const radial = Math.sqrt(Math.max(0.05, 1 - v * v * 0.78)) * (0.30 + 0.70 * Math.pow(r(), 0.42));
      const lx = cx + Math.cos(lon) * radial * crownR;
      const lz = cz + Math.sin(lon) * radial * crownR;
      const ly = crownCy + v * crownRy * 0.93;
      const size = olive ? rr(r, 0.125, 0.20) : rr(r, 0.24, 0.37);
      let mat;
      if (olive) mat = i % 4 === 0 ? M.leafMid : (i % 8 === 0 ? M.leafDark : M.leafOlive);
      else mat = i % 3 === 0 ? M.leafDark : (i % 3 === 1 ? M.leafMid : M.leafOlive);
      addSphere(mat, 1,
        lx, ly, lz,
        size * 0.95, size * 0.105, size * 0.56,
        rr(r, -0.4, 0.4), -lon + rr(r, -0.6, 0.6), rr(r, -0.45, 0.45), 6);
    }
    addBlob(cx, cz, 1.35, 1.35, 0.0135);
  }

  function buildShelfDecor(x, yBase, z, seed, r) {
    const t = Math.floor(r() * 3);
    if (t === 0) {
      const potM = r() < 0.5 ? M.potWhite : M.potChar;
      addCyl(potM, 0.07, 0.11, 0.23, x, yBase + 0.115, z, 0, 0, 0, 12);
      addCyl(M.leafOlive, 0.018, 0.022, 0.32, x, yBase + 0.36, z, 0.08, 0, 0.12, 6);
      addSphere(M.leafOlive, 0.12, x + 0.06, yBase + 0.44, z + 0.01, 0.9, 0.14, 0.5, 0.2, 0.5, 0.2, 6);
      addSphere(M.leafMid, 0.10, x - 0.05, yBase + 0.5, z - 0.01, 0.9, 0.14, 0.5, -0.2, -0.6, -0.2, 6);
    } else if (t === 1) {
      const m = r() < 0.5 ? M.potWhite : M.potTerra;
      addCyl(m, 0.21, 0.10, 0.085, x, yBase + 0.043, z, 0, 0, 0, 14);
      addSphere(M.brass, 0.085, x + 0.015, yBase + 0.085, z, 1, 0.85, 1, 0, 0, 0, 10);
    } else {
      addBox(M.woodDark, 0.13, 0.055, 0.13, x, yBase + 0.028, z);
      addTorus(M.brass, 0.16, 0.03, x, yBase + 0.16, z, 0.35, 0.6, 0.2, 14);
      addSphere(M.brass, 0.075, x + 0.02, yBase + 0.165, z + 0.01, 1, 1, 1, 0, 0, 0, 10);
    }
  }

  function buildPedestal(cx, cz, seed) {
    addBox(M.woodDark, 0.50, 0.055, 0.50, cx, 0.0275, cz);
    addBox(M.marble, 0.42, 0.98, 0.42, cx, 0.545, cz);
    addBox(M.marble, 0.46, 0.03, 0.46, cx, 1.05, cz);
    addTorus(M.brass, 0.42, 0.055, cx, 1.31, cz, 1.12, 0.35, 0.25, 20);
    addTorus(M.brass, 0.30, 0.042, cx + 0.05, 1.33, cz + 0.04, 0.35, 0.9, 1.05, 16);
    addSphere(M.brass, 0.11, cx, 1.56, cz, 1, 1, 1, 0, 0, 0, 12);
    addBlob(cx, cz, 0.95, 0.95, 0.012);
  }

  let artSeq = 0;
  function buildArtwork(cx, cy, w, h, seed, variant) {
    const tex = makeArtTexture(seed, variant);
    const m = new B.StandardMaterial('hq_art_' + (++artSeq), scene);
    m.maxSimultaneousLights = 8;
    if (tex) {
      m.diffuseTexture = tex;
      m.diffuseColor = new B.Color3(1, 1, 1);
    } else {
      m.diffuseColor = C(['#efe6d6', '#243434', '#e6dccb'][variant % 3]);
    }
    m.specularColor = new B.Color3(0.05, 0.045, 0.04);
    m.specularPower = 16;
    allMats.push(m);
    const planeZ = BACK_FACE + 0.052;
    addPlane(m, w - 0.02, h - 0.02, cx, cy, planeZ, 0, Math.PI, 0);
    // frame bars (back wall faces +Z)
    const fw = 0.045;
    const fmat = variant % 2 === 0 ? M.woodDark : M.metalBlack;
    const fz = BACK_FACE + 0.04;
    addBox(fmat, w + fw * 2, fw, 0.06, cx, cy + h / 2 + fw / 2, fz);
    addBox(fmat, w + fw * 2, fw, 0.06, cx, cy - h / 2 - fw / 2, fz);
    addBox(fmat, fw, h, 0.06, cx - w / 2 - fw / 2, cy, fz);
    addBox(fmat, fw, h, 0.06, cx + w / 2 + fw / 2, cy, fz);
    // small picture light bar above
    addBox(M.brass, Math.min(w * 0.5, 0.6), 0.022, 0.05, cx, cy + h / 2 + fw + 0.075, BACK_FACE + 0.075);
    addBox(M.glowSoft, Math.min(w * 0.44, 0.52), 0.012, 0.022, cx, cy + h / 2 + fw + 0.058, BACK_FACE + 0.075);
  }

  // ---------------------------------------------------------------------------
  // Seating / lounge furniture
  // ---------------------------------------------------------------------------

  function buildSeating(o) {
    const cx = o.cx, cz = o.cz;
    const yaw = o.yaw || 0;
    const w = o.width;
    const seats = o.seats || 2;
    const depth = o.depth || 0.80;
    const armW = o.armW || 0.15;
    const c = Math.cos(yaw), s = Math.sin(yaw);
    const flip = c >= 0 ? 1 : -1;
    const baseMat = o.baseMat, seatMat = o.seatMat, legMat = o.legMat || M.woodDark;
    function L(mat, bw, bh, bd, lx, ly, lz, rx, ry, rz) {
      const wx = cx + lx * c + lz * s;
      const wz = cz - lx * s + lz * c;
      addBox(mat, bw, bh, bd, wx, ly, wz, (rx || 0) * flip, yaw + (ry || 0), (rz || 0) * flip);
    }
    // legs
    for (const sx of [-1, 1]) {
      for (const sz of [-1, 1]) {
        L(legMat, 0.05, 0.16, 0.05, sx * (w / 2 - 0.12), 0.08, sz * (depth / 2 - 0.14));
      }
    }
    // base body
    L(baseMat, w, 0.20, depth, 0, 0.27, 0);
    // seat cushions
    const inner = w - armW * 2;
    const gap = 0.025;
    const cw = (inner - gap * (seats - 1)) / seats;
    for (let k = 0; k < seats; k++) {
      const x0 = -inner / 2 + cw / 2 + k * (cw + gap);
      L(seatMat, cw, 0.155, depth - 0.20, x0, 0.455, -0.08, 0.02, 0, 0);
    }
    // back frame + cushions
    L(baseMat, w, 0.50, 0.15, 0, 0.60, depth / 2 - 0.075, 0.06, 0, 0);
    for (let k = 0; k < seats; k++) {
      const x0 = -inner / 2 + cw / 2 + k * (cw + gap);
      L(seatMat, cw, 0.40, 0.14, x0, 0.745, depth / 2 - 0.16, 0.13, 0, 0);
    }
    // arms + pads
    for (const sx of [-1, 1]) {
      const ax = sx * (w / 2 - armW / 2);
      L(baseMat, armW, 0.40, depth - 0.02, ax, 0.50, 0, 0, 0, 0);
      L(seatMat, armW + 0.012, 0.065, depth - 0.02, ax, 0.7325, 0, 0, 0, 0);
    }
    // throw pillows
    const pms = o.pillowMats || [];
    for (let k = 0; k < pms.length; k++) {
      const side = pms.length === 1 ? 0 : (k % 2 === 0 ? -1 : 1);
      const px = side === 0 ? 0 : side * Math.min(inner / 2 - 0.26, 0.72);
      L(pms[k], Math.min(0.36, cw - 0.06), 0.34, 0.10, px, 0.735, depth / 2 - 0.27, 0.32, 0, side * 0.12);
    }
  }

  function buildFloorLamp(x, z) {
    addCyl(M.metalBlack, 0.30, 0.32, 0.028, x, 0.014, z, 0, 0, 0, 18);
    addCyl(M.brass, 0.034, 0.042, 1.52, x, 0.78, z, 0, 0, 0, 10);
    addCyl(M.shadeCream, 0.22, 0.30, 0.28, x, 1.67, z, 0, 0, 0, 18);
    addSphere(M.glowBulb, 0.095, x, 1.515, z, 1, 0.8, 1, 0, 0, 0, 10);
    addCyl(M.brass, 0.05, 0.05, 0.022, x, 1.812, z, 0, 0, 0, 10);
    addBlob(x, z, 0.66, 0.66, 0.013);
  }

  function buildPendant(x, z) {
    const drop = Math.max(0.4, H - 1.98);
    addCyl(M.metalBlack, 0.012, 0.012, drop, x, 1.98 + drop / 2, z, 0, 0, 0, 6);
    addCyl(M.brass, 0.16, 0.16, 0.026, x, H - 0.015, z, 0, 0, 0, 14);
    addSphere(M.pendantGlobe, 0.32, x, 1.82, z, 1, 1, 1, 0, 0, 0, 16);
    addTorus(M.brass, 0.305, 0.024, x, 1.955, z, 0, 0, 0, 16);
  }

  function buildRectCoffeeTable(lx, lz) {
    addBox(M.woodWarm, 1.08, 0.045, 0.48, lx, 0.42, lz);
    addBox(M.woodDark, 1.0, 0.026, 0.42, lx, 0.155, lz);
    for (const sx of [-1, 1]) {
      for (const sz of [-1, 1]) {
        addBox(M.brass, 0.03, 0.40, 0.03, lx + sx * 0.45, 0.20, lz + sz * 0.18);
      }
      addBox(M.brass, 0.03, 0.03, 0.38, lx + sx * 0.45, 0.025, lz);
    }
    addBookStack(lx - 0.26, 0.443, lz + 0.01, 8801, 2);
    addCyl(M.potWhite, 0.21, 0.11, 0.085, lx + 0.22, 0.486, lz - 0.02, 0, 0, 0, 14);
    addSphere(M.brass, 0.07, lx + 0.22, 0.528, lz - 0.02, 1, 0.85, 1, 0, 0, 0, 10);
    addSphere(M.potChar, 0.11, lx + 0.02, 0.515, lz + 0.12, 1, 0.9, 1, 0, 0, 0, 10);
    addBlob(lx, lz, 1.35, 0.8, 0.018);
  }

  function buildRoundCoffeeTable(lx, lz) {
    addCyl(M.marble, 0.92, 0.92, 0.05, lx, 0.43, lz, 0, 0, 0, 26);
    addCyl(M.brass, 0.16, 0.18, 0.36, lx, 0.225, lz, 0, 0, 0, 14);
    addCyl(M.brass, 0.46, 0.50, 0.035, lx, 0.018, lz, 0, 0, 0, 22);
    addBookStack(lx - 0.20, 0.456, lz + 0.06, 9911, 2);
    addCyl(M.potWhite, 0.20, 0.10, 0.08, lx + 0.20, 0.495, lz - 0.08, 0, 0, 0, 14);
    addSphere(M.brass, 0.075, lx + 0.20, 0.535, lz - 0.08, 1, 0.85, 1, 0, 0, 0, 10);
    addBlob(lx, lz, 1.15, 0.95, 0.018);
  }

  function buildLounge(lx, lz, gw, style) {
    const ceo = style === 'ceo';
    addGround(rugMaterial(ceo ? 'ceo' : 'lobby'), Math.min(3.05, gw - 0.04), 2.5, lx, 0.012, lz);

    const sofaW = Math.min(ceo ? 2.0 : 2.15, gw - 0.75);
    if (ceo) {
      buildSeating({
        cx: lx, cz: lz + 0.60, yaw: 0, width: sofaW, seats: 2,
        baseMat: M.leatherCognac, seatMat: M.leatherCognac, legMat: M.brass,
        pillowMats: [M.velvetCream, M.velvetTeal]
      });
      buildSeating({
        cx: lx + 0.68, cz: lz - 0.76, yaw: Math.PI, width: 0.80, seats: 1,
        baseMat: M.boucleCream, seatMat: M.boucleCream, legMat: M.woodDark,
        pillowMats: [M.velvetRust]
      });
      buildRoundCoffeeTable(lx - 0.26, lz - 0.08);
      buildPendant(lx - 0.26, lz - 0.08);
    } else {
      buildSeating({
        cx: lx, cz: lz + 0.60, yaw: 0, width: sofaW, seats: 2,
        baseMat: M.clothLinen, seatMat: M.clothLinen, legMat: M.woodDark,
        pillowMats: [M.velvetRust, M.velvetForest]
      });
      buildSeating({
        cx: lx - 0.74, cz: lz - 0.78, yaw: Math.PI, width: 0.80, seats: 1,
        baseMat: M.leatherCognac, seatMat: M.leatherCognac, legMat: M.metalBlack,
        pillowMats: []
      });
      buildSeating({
        cx: lx + 0.74, cz: lz - 0.78, yaw: Math.PI, width: 0.80, seats: 1,
        baseMat: M.leatherCognac, seatMat: M.leatherCognac, legMat: M.metalBlack,
        pillowMats: []
      });
      buildRectCoffeeTable(lx, lz - 0.08);
      buildFloorLamp(lx - (sofaW / 2 + 0.27), lz + 0.60);
    }
    addBlob(lx, lz - 0.02, gw * 0.9, 2.45, 0.021);
    addBlock(lx, lz - 0.02, gw + 0.1, 2.66);
  }

  // ---------------------------------------------------------------------------
  // Storage pieces
  // ---------------------------------------------------------------------------

  function buildReception(cx, cz, rw, seed) {
    const r = makeRng(seed || 551);
    // toe kick + body
    addBox(M.metalBlack, rw - 0.10, 0.08, 0.62, cx, 0.04, cz);
    addBox(M.woodDark, rw, 0.96, 0.70, cx, 0.56, cz);
    addBox(M.woodWarm, 0.04, 0.98, 0.72, cx - rw / 2 + 0.02, 0.57, cz);
    addBox(M.woodWarm, 0.04, 0.98, 0.72, cx + rw / 2 - 0.02, 0.57, cz);
    // fluted walnut battens on visitor face (-Z)
    const battens = Math.max(6, Math.floor(rw / 0.095));
    const inset = 0.09;
    const step = (rw - inset * 2) / Math.max(1, battens - 1);
    for (let i = 0; i < battens; i++) {
      const bx = cx - rw / 2 + inset + i * step;
      addBox(M.woodWarm, 0.044, 0.90, 0.032, bx, 0.565, cz - 0.35 - 0.014);
    }
    // marble top with overhang
    addBox(M.marble, rw + 0.14, 0.06, 0.86, cx, 1.07, cz - 0.04);
    // LED strip under the overhang
    addBox(M.glowWarm, rw + 0.06, 0.014, 0.022, cx, 1.035, cz - 0.435);

    // countertop decor (top surface y = 1.10)
    const topY = 1.10;
    // ceramic vase + olive branches
    addCyl(M.potWhite, 0.10, 0.155, 0.30, cx - rw * 0.30, topY + 0.15, cz + 0.02, 0, 0, 0, 14);
    for (let i = 0; i < 3; i++) {
      const a = (i - 1) * 0.35;
      addCyl(M.woodDark, 0.012, 0.018, 0.38, cx - rw * 0.30 + Math.sin(a) * 0.10, topY + 0.44, cz + 0.02, 0.12, 0, -Math.sin(a) * 0.5, 6);
      addSphere(i % 2 ? M.leafOlive : M.leafMid, 0.10, cx - rw * 0.30 + Math.sin(a) * 0.18, topY + 0.58 + i * 0.03, cz + 0.03, 0.9, 0.16, 0.5, 0.2, a, 0.2, 6);
    }
    // books + card plaque
    addBookStack(cx + rw * 0.02, topY, cz - 0.02, 7702, 2);
    addBox(M.paper, 0.17, 0.12, 0.016, cx - rw * 0.11, topY + 0.066, cz - 0.18, 0.22, 0.12, 0);
    addBox(M.brass, 0.18, 0.014, 0.02, cx - rw * 0.11, topY + 0.008, cz - 0.18, 0.0, 0.12, 0);
    // brass service bell
    addCyl(M.brass, 0.11, 0.115, 0.024, cx + rw * 0.20, topY + 0.012, cz - 0.10, 0, 0, 0, 16);
    addSphere(M.brass, 0.10, cx + rw * 0.20, topY + 0.062, cz - 0.10, 1, 0.82, 1, 0, 0, 0, 12);
    addSphere(M.brass, 0.03, cx + rw * 0.20, topY + 0.112, cz - 0.10, 1, 1, 1, 0, 0, 0, 8);
    // small plant near right end
    buildMiniPlant(cx + rw * 0.39, topY, cz + 0.12, r, 1.15);

    addBlob(cx, cz - 0.02, rw + 0.65, 1.35, 0.0115);
  }

  function buildCredenza(cx, depth, w, style, seed) {
    const r = makeRng(seed || 901);
    const backZ = frontWallBackZ();
    const zc = backZ - depth / 2;
    const frontZ = backZ - depth;
    const bodyH = 0.68;
    const topY = 0.06 + bodyH + 0.04;
    addBox(M.metalBlack, w - 0.12, 0.07, depth - 0.10, cx, 0.035, zc);
    addBox(M.woodDark, w, bodyH, depth, cx, 0.06 + bodyH / 2, zc);
    addBox(style === 'ceo' ? M.marble : M.woodWarm, w + 0.04, 0.04, depth + 0.025, cx, 0.06 + bodyH + 0.02, zc);
    // door panels facing -Z
    const doorsN = Math.max(2, Math.round(w / 0.62));
    const pw = (w - 0.06 - (doorsN - 1) * 0.016) / doorsN;
    for (let i = 0; i < doorsN; i++) {
      const px = cx - w / 2 + 0.03 + pw / 2 + i * (pw + 0.016);
      addBox(M.woodWarm, pw, bodyH - 0.10, 0.018, px, 0.06 + bodyH / 2, frontZ - 0.009);
      addBox(M.brass, 0.014, 0.14, 0.016, px + (i % 2 === 0 ? pw / 2 - 0.045 : -(pw / 2 - 0.045)), 0.06 + bodyH / 2 + 0.04, frontZ - 0.024);
    }
    // decor on top
    const zItem = zc - 0.02;
    addBookRow(cx - w / 2 + 0.14, topY, zItem, Math.min(w * 0.34, 0.62), seed + 17, 0.17, 0.25);
    addBox(M.brass, 0.03, 0.19, 0.15, cx - w / 2 + 0.14 + Math.min(w * 0.34, 0.62) + 0.025, topY + 0.095, zItem);
    buildMiniPlant(cx + 0.06, topY, zItem - 0.01, r, 1.2);
    // framed piece leaning on wall
    addBox(M.woodDark, 0.34, 0.45, 0.025, cx + w * 0.27, topY + 0.22, zItem + 0.10, -0.14, 0, 0);
    addBox(M.paper, 0.29, 0.40, 0.01, cx + w * 0.27, topY + 0.22, zItem + 0.087, -0.14, 0, 0);
    // bowl / sphere object
    addCyl(M.potWhite, 0.19, 0.09, 0.085, cx - w * 0.24, topY + 0.043, zItem - 0.03, 0, 0, 0, 14);
    addSphere(M.brass, 0.075, cx - w * 0.24, topY + 0.09, zItem - 0.03, 1, 0.8, 1, 0, 0, 0, 10);
    addBlob(cx, zc - 0.05, w + 0.4, depth + 0.45, 0.0115);
    addBlock(cx, zc, w + 0.06, depth + 0.06);
  }

  function buildBookcase(cx, backZ, w, d, h, seed) {
    const r = makeRng(seed || 1201);
    const zc = backZ - d / 2;
    const frontZ = backZ - d;
    addBox(M.metalBlack, w - 0.08, 0.08, d - 0.06, cx, 0.04, zc);
    addBox(M.woodWarm, w - 0.08, h - 0.16, 0.022, cx, h / 2, backZ - 0.02);
    addBox(M.woodDark, 0.045, h - 0.06, d, cx - w / 2 + 0.0225, h / 2 + 0.02, zc);
    addBox(M.woodDark, 0.045, h - 0.06, d, cx + w / 2 - 0.0225, h / 2 + 0.02, zc);
    addBox(M.woodDark, w, 0.045, d + 0.02, cx, h - 0.02, zc);
    addBox(M.woodDark, w, 0.05, d, cx, 0.105, zc);
    const compartments = 5;
    const innerBottom = 0.14;
    const innerTop = h - 0.06;
    const levels = [];
    for (let k = 0; k <= compartments; k++) {
      const y = innerBottom + ((innerTop - innerBottom) * k) / compartments;
      levels.push(y);
      if (k > 0) addBox(M.woodDark, w - 0.09, 0.034, d - 0.03, cx, y, zc + 0.006);
    }
    const innerW = w - 0.13;
    const zItem = frontZ + 0.105;
    for (let k = 0; k < compartments; k++) {
      const yBase = levels[k] + 0.018;
      const compH = levels[k + 1] - levels[k] - 0.05;
      const roll = r();
      if (roll < 0.62) {
        const bl = innerW * rr(r, 0.48, 0.74);
        addBookRow(cx - innerW / 2, yBase, zItem, bl, seed * 31 + k * 97, Math.min(0.18, d - 0.13), compH * 0.86);
        addBox(M.brass, 0.024, compH * 0.6, 0.13, cx - innerW / 2 + bl + 0.02, yBase + compH * 0.3, zItem);
        buildShelfDecor(cx + innerW * 0.30, yBase, zItem, seed + k, r);
      } else if (roll < 0.82) {
        addBookRow(cx - innerW / 2, yBase, zItem, innerW * 0.52, seed * 17 + k * 41, Math.min(0.17, d - 0.13), compH * 0.8);
        buildMiniPlant(cx + innerW * 0.22, yBase, zItem - 0.01, r, 0.9);
        addBookStack(cx + innerW * 0.40, yBase, zItem, seed + 500 + k, 2);
      } else {
        buildShelfDecor(cx - innerW * 0.22, yBase, zItem, seed + 70 + k, r);
        addCyl(M.potTerra, 0.18, 0.11, 0.16, cx + innerW * 0.12, yBase + 0.08, zItem, 0, 0, 0, 12);
        addBookStack(cx + innerW * 0.36, yBase, zItem, seed + 800 + k, 2);
      }
    }
    addBlob(cx, zc, w + 0.35, d + 0.4, 0.0115);
    addBlock(cx, zc, w + 0.06, d + 0.08);
  }

  // ---------------------------------------------------------------------------
  // Front wall emblem (lobby / CEO feature, only when the wall is free)
  // ---------------------------------------------------------------------------

  function buildWallEmblem(cx, cy) {
    const panelW = 2.5;
    const panelH = 1.3;
    const zPanel = FRONT_FACE - 0.025;
    addBox(M.woodDark, panelW, panelH, 0.05, cx, cy, zPanel);
    const slats = 22;
    const sw = 0.046;
    const step = (panelW - 0.16) / (slats - 1);
    for (let i = 0; i < slats; i++) {
      addBox(M.woodWarm, sw, panelH - 0.06, 0.028, cx - panelW / 2 + 0.08 + i * step, cy, zPanel - 0.038);
    }
    addBox(M.metalBlack, panelW + 0.08, 0.035, 0.07, cx, cy + panelH / 2 + 0.0175, zPanel - 0.01);
    addBox(M.metalBlack, panelW + 0.08, 0.035, 0.07, cx, cy - panelH / 2 - 0.0175, zPanel - 0.01);
    // backlit ring emblem
    addPlane(M.halo, 1.35, 1.35, cx, cy, zPanel - 0.058, 0, 0, 0);
    addTorus(M.brass, 0.62, 0.052, cx, cy, zPanel - 0.085, Math.PI / 2, 0, 0, 26);
    addCyl(M.glowSoft, 0.30, 0.30, 0.022, cx, cy, zPanel - 0.072, Math.PI / 2, 0, 0, 24);
    addSphere(M.brass, 0.115, cx + 0.205, cy + 0.205, zPanel - 0.11, 1, 1, 1, 0, 0, 0, 12);
    addBox(M.brass, 0.028, 0.5, 0.03, cx, cy, zPanel - 0.09, 0, 0, -0.08);
  }

  // ---------------------------------------------------------------------------
  // Placement passes (kind specific extras)
  // ---------------------------------------------------------------------------

  let accentPos = null;
  const placedArt = [];
  let receptionInfo = null;

  function placeMainFurniture() {
    if (kind === 'lobby') {
      // reception on the left, lounge on the right
      const avail = HW - AISLE - 0.62;
      if (avail >= 2.3) {
        const rw = Math.min(2.8, avail - 0.18);
        const cx = -(AISLE + 0.12 + rw / 2);
        const cz = HD - 1.32;
        if (footprintFree(cx, cz, rw, 0.92, { pad: 0.05, edge: 0.24 })) {
          buildReception(cx, cz, rw, 551);
          addBlock(cx, cz - 0.02, rw + 0.14, 1.0);
          receptionInfo = { cx, rw, cz };
          accentPos = [cx, 1.75, cz - 0.1];
          const ey = H - 1.22;
          if (H >= 3.4 && !boardConflictRect(cx - 1.25, cx + 1.25, ey - 0.67, ey + 0.67, 0.26)) {
            buildWallEmblem(cx, ey);
          }
        }
      }
      // lounge, prefer the right side when wide, otherwise either
      const trySides = [1, -1];
      for (const s of trySides) {
        if (!tryPlaceLounge(s, 'lobby')) continue;
        break;
      }
    } else if (kind === 'ceo') {
      // lounge on whichever side is free (prefer the side with fewer desks)
      const pref = [-1, 1];
      for (const s of pref) {
        if (tryPlaceLounge(s, 'ceo')) break;
      }
      // bookcase + credenza on the front wall
      if (H >= 2.9) {
        const bw = 1.85, bd = 0.36, bh = 2.3;
        const bxList = [-(HW - 1.45), HW - 1.45];
        for (const x of bxList) {
          if (!wallPieceFree(x, bw, bd, bh, 0.1)) continue;
          buildBookcase(x, frontWallBackZ(), bw, bd, bh, 1201);
          break;
        }
      }
      const cw = 1.9;
      const cxList = [HW - 1.45, -(HW - 1.45)];
      for (const x of cxList) {
        if (!wallPieceFree(x, cw, 0.44, 0.86, 0.1)) continue;
        buildCredenza(x, 0.44, cw, 'ceo', 931);
        break;
      }
    } else {
      // office: storage credenzas on free front-wall sides
      const cw = 1.9;
      const cxList = [-(HW - 1.45), HW - 1.45];
      let n = 0;
      for (const x of cxList) {
        if (n >= 2) break;
        if (!wallPieceFree(x, cw, 0.44, 0.86, 0.1)) continue;
        buildCredenza(x, 0.44, cw, 'office', 931 + n * 71);
        n++;
      }
    }
  }

  function tryPlaceLounge(side, style) {
    const gw = 3.2;
    const gd = 2.6;
    const leftBound = AISLE + 0.15;
    const rightBound = HW - 0.42;
    const avail = rightBound - leftBound;
    if (avail < 2.85) return false;
    const wUse = Math.min(gw, avail);
    const lx = side * (leftBound + wUse / 2 + (avail - wUse));
    const lz = HD - 1.9;
    if (!footprintFree(lx, lz - 0.05, wUse, 2.62, { pad: 0.06, edge: 0.16 })) return false;
    buildLounge(lx, lz, wUse, style);
    if (style === 'ceo') accentPos = [lx - 0.26, 1.85, lz - 0.08];
    else accentPos = [lx - ((Math.min(style === 'ceo' ? 2.0 : 2.15, wUse - 0.75)) / 2 + 0.27), 1.9, lz + 0.55];
    return true;
  }

  function placePedestal() {
    if (kind === 'office') return;
    const cands = [
      { x: -(HW - 1.0), z: -HD + 1.55 },
      { x: HW - 1.0, z: -HD + 1.55 },
      { x: -(HW - 1.0), z: HD - 2.75 },
      { x: HW - 1.0, z: HD - 2.75 }
    ];
    for (let i = 0; i < cands.length; i++) {
      const c = cands[i];
      if (!footprintFree(c.x, c.z, 0.62, 0.62, { pad: 0.18, edge: 0.22 })) continue;
      buildPedestal(c.x, c.z, 330 + i * 17);
      addBlock(c.x, c.z, 0.72, 0.72);
      return;
    }
  }

  function placePlants() {
    const cands = [
      { x: -(HW - 0.58), z: HD - 0.60, style: 'fig', s: 101 },
      { x: HW - 0.58, z: HD - 0.60, style: 'olive', s: 102 },
      { x: -(HW - 0.58), z: -HD + 0.80, style: 'olive', s: 103 },
      { x: HW - 0.58, z: -HD + 0.80, style: 'fig', s: 104 },
      { x: HW - 0.58, z: HD - 3.85, style: 'snake', s: 105 },
      { x: -(HW - 0.58), z: HD - 3.85, style: 'snake', s: 106 },
      { x: -(HW - 2.55), z: HD - 0.60, style: 'snake', s: 107 },
      { x: HW - 2.55, z: HD - 0.60, style: 'snake', s: 108 },
      { x: -(HW - 0.60), z: 0.7, style: 'olive', s: 109 },
      { x: HW - 0.60, z: 0.7, style: 'fig', s: 110 },
      { x: -(HW - 0.62), z: -HD + 2.35, style: 'snake', s: 111 },
      { x: HW - 0.62, z: -HD + 2.35, style: 'snake', s: 112 }
    ];
    const maxCount = kind === 'lobby' ? 5 : 4;
    let n = 0;
    for (const c of cands) {
      if (n >= maxCount) break;
      if (!footprintFree(c.x, c.z, 0.66, 0.66, { pad: 0.06, edge: 0.10 })) continue;
      buildTallPlant(c.x, c.z, c.s, c.style);
      addBlock(c.x, c.z, 0.70, 0.70);
      n++;
    }
  }

  function placeWallDecor() {
    // framed art on the back wall (away from doors)
    const target = 2;
    const sizes = [{ w: 0.92, h: 1.22 }, { w: 1.28, h: 0.98 }, { w: 0.95, h: 1.2 }];
    const xs = [-(HW - 1.3), HW - 1.3, -(HW - 3.1), HW - 3.1, -(HW - 4.7), HW - 4.7];
    let n = 0;
    for (const x of xs) {
      if (n >= target) break;
      if (Math.abs(x) > HW - 0.85) continue;
      let bad = false;
      for (const d of doors) if (Math.abs(d.x - x) < 1.15) bad = true;
      if (bad) continue;
      for (const a of placedArt) {
        if (Math.abs(a.x - x) < (a.w + sizes[n % sizes.length].w) / 2 + 0.3) bad = true;
      }
      if (bad) continue;
      const sz = sizes[n % sizes.length];
      const y = Math.min(1.82, H - 0.98);
      if (y - sz.h / 2 < 0.9) continue;
      buildArtwork(x, y, sz.w, sz.h, 300 + n * 37 + (kind === 'ceo' ? 5 : 0), kind === 'ceo' ? n + 1 : n);
      placedArt.push({ x, w: sz.w, h: sz.h });
      n++;
    }

    // vertical architectural light slots on the back wall between doors/art
    for (let side = -1; side <= 1; side += 2) {
      for (let k = 0; k < 2; k++) {
        const x = side * (HW - 2.05 - k * 2.15);
        if (Math.abs(x) > HW - 0.8) continue;
        let skip = false;
        for (const d of doors) if (Math.abs(d.x - x) < 0.95) skip = true;
        for (const a of placedArt) if (Math.abs(a.x - x) < a.w / 2 + 0.45) skip = true;
        if (skip) continue;
        addBox(M.woodDark, 0.085, 1.75, 0.03, x, 1.72, BACK_FACE + 0.015);
        addBox(M.glowSoft, 0.026, 1.55, 0.012, x, 1.72, BACK_FACE + 0.036);
      }
    }

    // vertical light slots on the front wall corners (if clear of boards)
    for (const side of [-1, 1]) {
      const x = side * (HW - 0.44);
      if (boardConflictRect(x - 0.1, x + 0.1, 0.25, H - 0.35, 0.22)) continue;
      const slotH = H - 1.1;
      const sy = 0.35 + slotH / 2;
      addBox(M.woodDark, 0.075, slotH, 0.03, x, sy, FRONT_FACE - 0.015);
      addBox(M.glowSoft, 0.024, slotH - 0.22, 0.012, x, sy, FRONT_FACE - 0.036);
    }
  }

  // ---------------------------------------------------------------------------
  // Lighting
  // ---------------------------------------------------------------------------

  function buildLights() {
    const hemi = new B.HemisphericLight('hq_hemi', new B.Vector3(0.15, 1, -0.12), scene);
    hemi.intensity = 0.46;
    hemi.diffuse = new B.Color3(0.86, 0.92, 1.0);
    hemi.groundColor = new B.Color3(0.30, 0.24, 0.19);
    hemi.specular = new B.Color3(0.02, 0.02, 0.02);

    // golden-hour sun raking in through the left window wall
    const sunL = new B.DirectionalLight('hq_sunlight', new B.Vector3(0.9, -0.35, -0.26), scene);
    sunL.intensity = 0.66;
    sunL.diffuse = new B.Color3(1.0, 0.84, 0.64);
    sunL.specular = new B.Color3(0.42, 0.34, 0.24);

    // cool sky fill from the right windows
    const fillL = new B.DirectionalLight('hq_fill', new B.Vector3(-0.74, -0.42, 0.2), scene);
    fillL.intensity = 0.20;
    fillL.diffuse = new B.Color3(0.62, 0.76, 1.0);
    fillL.specular = new B.Color3(0.10, 0.12, 0.15);

    function pointLight(name, x, y, z, intensity, colorArr, range) {
      const pl = new B.PointLight(name, new B.Vector3(x, y, z), scene);
      pl.intensity = intensity;
      pl.diffuse = new B.Color3(colorArr[0], colorArr[1], colorArr[2]);
      pl.specular = new B.Color3(colorArr[0] * 0.4, colorArr[1] * 0.35, colorArr[2] * 0.28);
      if (range) pl.range = range;
      return pl;
    }

    pointLight('hq_ceil', 0, H - 0.6, 0, 0.48, [1.0, 0.86, 0.68], Math.max(W, D) * 1.2 + 2);

    if (boardLight.count > 0) {
      const bx = boardLight.sumX / boardLight.count;
      pointLight('hq_boardwash', bx, Math.min(H - 0.5, 2.45), HD - 1.35, 0.42, [1.0, 0.92, 0.82], Math.max(10, W * 0.95));
    }
    if (accentPos) {
      pointLight('hq_accent', accentPos[0], accentPos[1], accentPos[2], 0.42, [1.0, 0.80, 0.56], 7.5);
    }
  }

  // ---------------------------------------------------------------------------
  // Build pass
  // ---------------------------------------------------------------------------

  buildShell();
  buildCity();
  buildBoardFrames();

  const persons = [], byMember = new Map();
  actors.set(scene, byMember);
  for (let i = 0; i < desks.length; i++) {
    const desk = desks[i];
    const dx = desk.x, dz = desk.z;
    const dr = makeRng(9100 + i * 271 + (Number.isFinite(desk.index) ? desk.index : 0));
    // block out desk + chair + reach area before any other furniture is placed
    const rect = { x1: dx - 1.45, x2: dx + 1.45, z1: dz - 1.22, z2: dz + 0.62 };
    blocks.push(rect);
    deskRects.push(rect);
    buildDesk(dx, dz, i, dr);
    addBox(M.metalBlack, 1.61, 0.97, 0.085, dx, 1.34, dz + 0.05);
    addBox(M.metalBlack, 0.17, 0.35, 0.1, dx, 0.88, dz + 0.09);
    addBox(M.metalBlack, 0.55, 0.04, 0.29, dx, 0.765, dz);
    buildChair(dx - 0.57, dz - 0.64, i + 1);
    const person = makePerson(desk, i, dx, dz);
    persons.push(person);
    byMember.set(desk.identity, person);
  }

  for (const { x, z, meeting, approval, label } of opt.stations || []) {
    const zone = approval ? 2 : meeting ? 1 : 0;
    sign(label, zone, x, z + 0.45, 2.56);
    addGround(felt[zone], 2.92, 2.48, x, 0.009, z - 0.04);
    addGround(M.brass, 2.8, 0.024, x, 0.01, z - 1.2);
    blocks.push({ x1: x - 1.4, x2: x + 1.4, z1: z - 1.2, z2: z + 1.1 });
    if (meeting) {
      addBox(M.woodWarm, 2.45, 0.08, 1.15, x, 0.72, z);
      for (const side of [-1, 1]) {
        addBox(M.metalBlack, 0.12, 0.68, 0.84, x + side * 0.92, 0.34, z);
        addBox(M.woodDark, 2.1, 0.42, 0.35, x, 0.21, z + side * 0.9);
      }
    } else {
      buildDesk(x, z, 0, makeRng(7331));
      buildChair(x - 0.57, z - 0.64, 1);
    }
    addBox(M.metalBlack, 0.14, 0.26, 0.1, x, 0.85, z + 0.06);
    addBox(M.metalBlack, 1.61, 0.94, 0.06, x, 1.28, z + 0.04);
  }
  placeMainFurniture();
  placePedestal();
  placePlants();
  placeWallDecor();
  buildLights();
  // Reuse the placement footprints for navigation, excluding the door clearances.
  if (opt.obstacles) opt.obstacles.push(...blocks.slice(doors.length));

  // ---------------------------------------------------------------------------
  // Merge static geometry per material (one draw call per material)
  // ---------------------------------------------------------------------------

  // Cache diffuse irradiance on the fixed room shell and matte furnishings.
  // Use independent materials: e.g. plasticDark is also worn by moving people.
  // Keep view-dependent polished metals, glass, people and signs on their own shaders.
  const baked = new Set([M.floor, M.wallFront, M.wallBack, M.ceiling, M.baffle,
    M.woodDark, M.woodWarm, M.plasticDark, M.chairMesh, M.leafDark, M.leafMid, M.leafOlive]);
  function bakeLight(mesh, source) {
    if (desks.length < 16 || !baked.has(source)) return;
    if ([M.wallFront, M.wallBack, M.ceiling].includes(source)) mesh.increaseVertices(12);
    const positions = mesh.getVerticesData('position'), normals = mesh.getVerticesData('normal');
    const colors = new Float32Array(mesh.getTotalVertices() * 4);
    const point = B.Vector3.Zero(), normal = B.Vector3.Zero(), direction = B.Vector3.Zero();
    const tint = source.diffuseColor;
    for (let i = 0, j = 0; i < positions.length; i += 3, j += 4) {
      point.set(positions[i], positions[i+1], positions[i+2]);
      normal.set(normals[i], normals[i+1], normals[i+2]).normalize();
      let r = 0, g = 0, b = 0;
      for (const light of scene.lights) {
        let weight = light.intensity;
        if (light instanceof B.PointLight) {
          light.position.subtractToRef(point, direction);
          weight *= Math.max(0, 1 - direction.length() / light.range);
        } else direction.copyFrom(light.direction);
        const dot = B.Vector3.Dot(normal, direction.normalize());
        if (light instanceof B.HemisphericLight) {
          const sky = 0.5 + dot * 0.5, ground = (1 - sky) * weight;
          r += ground * light.groundColor.r;
          g += ground * light.groundColor.g;
          b += ground * light.groundColor.b;
          weight *= sky;
        } else weight *= Math.max(0, light instanceof B.DirectionalLight ? -dot : dot);
        r += weight * light.diffuse.r;
        g += weight * light.diffuse.g;
        b += weight * light.diffuse.b;
      }
      colors[j] = Math.min(1, r * tint.r);
      colors[j+1] = Math.min(1, g * tint.g);
      colors[j+2] = Math.min(1, b * tint.b);
      colors[j+3] = 1;
    }
    mesh.setVerticesData('color', colors);
    // StandardMaterial multiplies the diffuse texture and vertex colors by emissive white.
    const mat = new B.StandardMaterial(source.name, scene);
    mat.diffuseTexture = source.diffuseTexture;
    mat.emissiveColor = B.Color3.White();
    mat.disableLighting = true;
    mesh.material = mat;
    mat.freeze();
  }
  const collideMats = new Set([M.floor, M.wallFront, M.wallBack, M.glass, M.ceiling]);
  let mergeSeq = 0;
  for (const entry of groups) {
    const mat = entry[0];
    const list = entry[1];
    if (!list || list.length === 0) continue;
    let merged = null;
    if (list.length === 1) {
      merged = list[0];
    } else {
      try {
        merged = B.Mesh.MergeMeshes(list, true, true, undefined, false, false);
      } catch (e) {
        merged = null;
      }
    }
    if (merged) {
      merged.name = 'hq_static_' + (mergeSeq++);
      merged.material = mat;
      bakeLight(merged, mat);
      merged.isPickable = false;
      merged.receiveShadows = false;
      merged.checkCollisions = collideMats.has(mat);
      merged.metadata = { ...merged.metadata, hq: true };
      try { if (typeof merged.freezeWorldMatrix === 'function') merged.freezeWorldMatrix(); } catch (e) { /* ignore */ }
    } else {
      for (const m of list) {
        if (!m) continue;
        m.material = mat;
        m.isPickable = false;
        m.checkCollisions = collideMats.has(mat);
      }
    }
  }

  // Babylon sorts opaque meshes by material ID. Create the sky after the
  // room so depth testing can reject sky fragments behind the walls.
  buildSky();

  // ---------------------------------------------------------------------------
  // Animation state + tick
  // ---------------------------------------------------------------------------

  // Babylon normally checks readiness even for every disabled rig part. Cache
  // candidates, not frames: animated meshes still undergo normal per-frame
  // clipping and world transforms. Picking uses the separate full mesh list.
  let candidates;
  if (desks.length >= 16) {
    // Lights and material parameters are final. Beacons swap entire materials;
    // freezing shader readiness does not freeze animated world matrices.
    for (const mat of allMats) mat.freeze();
    // A seated rig stays within 1.55 units of this point even at full
    // extension (including its desk light). Reject whole seats, never cull
    // by a moving limb's previous-frame bounds. Picking remains independent.
    const seats = new Map();
    for (const {root, beacon, batch} of persons) {
      const center = root.position.clone();
      center.y = 1;
      seats.set(beacon, center);
      for (const part of batch?.parts || root.getChildMeshes()) seats.set(part, center);
    }
    let view, count;
    scene.getActiveMeshCandidates = () => {
      const matrix = scene.getTransformMatrix();
      if (!candidates || count !== scene.meshes.length || !view.equals(matrix)) {
        const planes = scene.frustumPlanes;
        const visible = new Map();
        const data = scene.meshes.filter(m => {
          if (!m.isEnabled() || m.visibility <= 0) return false;
          if (!planes) return true;
          const center = seats.get(m);
          if (!center) return !m.isWorldMatrixFrozen || m.isInFrustum(planes);
          if (!visible.has(center)) visible.set(center, planes.every(p => p.dotCoordinate(center) >= -1.55));
          return visible.get(center);
        });
        candidates = { data, length: data.length };
        count = scene.meshes.length;
        view = matrix.clone();
      }
      return candidates;
    };
    scene.onDisposeObservable.add(() => { candidates = null; });
  }
  function readState() {
    for (const p of persons) {
      const st = p.signal?.() || 'away';
      if (st === p.state) continue;
      candidates = null;
      p.state = st;
      p.root.setEnabled(st !== 'away');
      p.beacon.material = signalMats[st];
      p.beacon.scaling.x = st === 'typing' ? 1 : 0.32;
      if (st !== 'typing') p.blend = 0;
    }
  }
  readState();
  let lastT = null;

  return function tick(seconds) {
    if (scene && scene.isDisposed) return;
    const t = Number.isFinite(seconds) ? seconds : (lastT === null ? 0 : lastT);
    const dt = lastT === null ? 0.016 : clamp(t - lastT, 0, 0.12);
    lastT = t;

    readState();
    const k = Math.min(1, dt * 7);
    for (const p of persons) {
      const target = p.state === 'typing' ? 1 : 0;
      if (p.state === 'away') continue;
      const batch = p.batch;
      if (batch) {
        const eye = scene.activeCamera?.position;
        // Hysteresis prevents repeated rig switches at walking distance.
        const far = !target && !!eye && B.Vector3.DistanceSquared(eye, p.root.position) > (batch.active ? 36 : 49);
        if (far !== batch.active) {
          candidates = null;
          batch.active = far;
          batch.mesh.setEnabled(far);
          for (const part of batch.parts) part.setEnabled(!far);
        }
        if (far) continue;
      }
      if (target) p.beacon.scaling.x = 0.88 + 0.12 * Math.sin(t * 3 + p.phase);
      p.blend += (target - p.blend) * k;
      const w = clamp(p.blend, 0, 1);
      const idle = 1 - w;
      const ph = t + p.phase;
      const ts = 8.6 + (p.seed % 4) * 0.75;

      // typing taps (alternating hands, subtle forearm lift)
      const eL = Math.max(0, Math.sin(ph * ts));
      const eR = Math.max(0, Math.sin(ph * ts * 1.07 + 1.6));
      const liftL = w * eL * eL * 0.085;
      const liftR = w * eR * eR * 0.085;
      p.elbowL.rotation.x = -(liftL + w * 0.022);
      p.elbowR.rotation.x = -(liftR + w * 0.022);
      p.armL.rotation.x = -(w * 0.012 + 0.004 * Math.sin(ph * 0.9));
      p.armR.rotation.x = -(w * 0.012 + 0.004 * Math.sin(ph * 0.9 + 0.8));
      p.armL.rotation.z = 0.012 * Math.sin(ph * 1.1);
      p.armR.rotation.z = -0.012 * Math.sin(ph * 1.1 + 0.5);
      p.armL.rotation.y = p.armR.rotation.y = 0;
      p.handL.position.y = p.handLBaseY + liftL * 0.15;
      p.handR.position.y = p.handRBaseY + liftR * 0.15;

      // torso breathing / lean-in
      p.body.position.y = p.bodyBaseY + (0.0032 + w * 0.0012) * Math.sin(ph * 1.25);
      p.body.rotation.x = w * 0.05 + idle * -0.012 + 0.004 * Math.sin(ph * 1.05);

      // head: focused nods while typing, calm look-around when idle
      p.head.rotation.x = -0.10 + w * 0.018 * Math.sin(ph * 2.1) + idle * 0.02 * Math.sin(ph * 0.55 + 1.1);
      p.head.rotation.y = idle * (0.16 * Math.sin(ph * 0.32) + 0.055 * Math.sin(ph * 0.71 + 2.0))
        + w * 0.022 * Math.sin(ph * 1.35);
      p.head.rotation.z = idle * 0.03 * Math.sin(ph * 0.27 + 0.4) + w * 0.012 * Math.sin(ph * 0.8);
    }
  };
}
