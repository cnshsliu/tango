import * as B from '/hq-engine.js';
import { buildRoom, deskSignal, qualitySampler, officeLayout, canStand, memberTarget, monitorUpload, cacheOpaqueRoom, fitMonitorLine,
  gestureKey, visitorArms, aimedMember } from '/hq-scene.js';
import { team, destinations, cleanText, taskReport, taskStatusLabel, computerReport, auditSummary } from '/hq-data.js';
import { openOwner, gestureArgs } from '/owner.js';
import { openConsole, canRetry, openActivity } from '/hq-console.js';

const $ = (id) => document.getElementById(id),
  canvas = $('world');
const vec = (x, y, z) => new B.Vector3(x, y, z);
const money = (value) => `¥${Number(value || 0).toFixed(2)}`;
const DEMO = 'hq-preview';
const base = (id) => (id === DEMO ? '/hq/demo' : '/hq/swarm/' + encodeURIComponent(id));
const button = (label, action) => {
  const b = document.createElement('button');
  b.textContent = label;
  b.onclick = action;
  return b;
};
function read(key, fallback) {
  try {
    return JSON.parse(localStorage.getItem('hq.' + key)) ?? fallback;
  } catch {
    return fallback;
  }
}
function save(key, value) {
  try {
    localStorage.setItem('hq.' + key, JSON.stringify(value));
  } catch {
    /* optional */
  }
}
let token = '';
try {
  token = sessionStorage.getItem('tango.swarm.token') || '';
} catch {}
async function rpc(method, params = {}) {
  const headers = { 'Content-Type': 'application/json', 'X-Tango-Dashboard': '1' };
  if (token) headers.Authorization = `Bearer ${token}`;
  const res = await fetch('/api/rpc', {
    method: 'POST',
    headers,
    body: JSON.stringify({ method, params }),
    signal: AbortSignal.timeout(12000),
  });
  if (res.status === 401) throw Error('请先登录本机 Swarm Dashboard，再打开 Tango HQ。');
  const data = await res.json();
  if (!data.ok) throw Object.assign(Error(data.error?.message || 'Runtime 不可用'), { rejected: !!data.error });
  return data.result;
}
const keys = new Set(),
  bundles = new Map();
let engine,
  scene,
  camera,
  room,
  roster = [],
  swarms = [],
  entries = [],
  events = [],
  cursor = 0;
let target,
  overhead,
  record,
  lastPath,
  loading = false,
  pending = false,
  staffOnly = false,
  visible = [],
  index = 0;
const pins = new Set(read('stars', []));
let recent = read('recent', []);
$('transition').value = read('transition', 'smooth');
$('transition').onchange = () => save('transition', $('transition').value);
const current = () => location.pathname.replace(/\/$/, '');
function route() {
  const [, , area, id, type, ref] = current().split('/').map(decodeURIComponent);
  if (area === 'demo') return { kind: 'office', id: DEMO, type: id, ref: type };
  return {
    kind: area === 'swarm' ? 'office' : area === 'ceo' ? 'ceo' : 'lobby',
    id: area === 'swarm' ? id : null,
    type,
    ref,
  };
}
function cancelGesture() {
  if (room?.arms.reset()) feedback('动作已取消 · 未发送');
}
function unlock() {
  cancelGesture();
  drag = null;
  keys.clear();
  if (document.pointerLockElement === canvas) document.exitPointerLock();
}
function dismiss() {
  unlock();
  for (const dialog of document.querySelectorAll('dialog[open]')) dialog.close();
}
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
let origin, turn;
function rememberView() {
  unlock();
  clearHover();
  if (compactMap.matches) expandMap(false);
  canvas.focus({ preventScroll: true });
  origin ??= { path: current(), pos: camera.position.clone(), rot: camera.rotation.clone(), overhead };
  $('return-view').hidden = false;
  overhead = null;
  $('view').textContent = '俯视 V';
}
function forgetView() {
  origin = turn = null;
  $('return-view').hidden = true;
}
function restoreView() {
  if (!origin) return;
  unlock();
  const { pos, rot, path } = origin;
  overhead = origin.overhead;
  $('view').textContent = overhead ? '第一人称 V' : '俯视 V';
  camera.position.copyFrom(pos);
  camera.rotation.copyFrom(rot);
  if (current() !== path) history.replaceState(null, '', path);
  lastPath = path;
  forgetView();
  canvas.focus();
}
$('return-view').onclick = restoreView;
function focusStation(x, z, y, action) {
  rememberView();
  // Look across the open aisle rather than landing inside the front row.
  const side = z < 0 || x < 0;
  place(side ? 0 : x, side ? z - 1.65 : z - 2.1, vec(x, y, z));
  action();
}
function go(path) {
  dismiss();
  const focus = room?.id && path.startsWith(base(room.id) + '/');
  if (focus) rememberView();
  if (current() === path) history.replaceState(null, '', path);
  else {
    if (camera)
      history.replaceState(
        {
          pos: (overhead?.pos || camera.position).asArray(),
          rot: (overhead?.rot || camera.rotation).asArray(),
        },
        '',
        current(),
      );
    history.pushState(null, '', path);
  }
  navigate(Boolean(focus));
}
const demoSize = $('demo-size');
demoSize.onchange = () => {
  const { id, type, ref } = route();
  if (id !== DEMO) return;
  // Retain a selected desk without reopening a dismissed monitor or board.
  const path = ['agent', 'screen'].includes(type) && ref
    ? `${base(DEMO)}/agent/${encodeURIComponent(ref)}`
    : base(DEMO);
  history.replaceState(null, '', path);
  for (const key of ['results', 'title', 'details', 'links']) $(key).replaceChildren();
  navigate();
};
function navigate(focus = false) {
  if (focus !== true) forgetView();
  clearHover();
  $('manage').disabled = true;
  demoSize.hidden = route().id !== DEMO;
  dismiss();
  lastPath = null;
  overhead = null;
  $('view').textContent = '俯视 V';
  $('aim').textContent = '';
  target = null;
  const ms = reduced.matches
    ? 0
    : { smooth: 300, cinematic: 1100 }[$('transition').value] || 0;
  if (ms) $('shade').animate([{ opacity: 0.85 }, { opacity: 0 }], ms);
  refresh();
}
window.addEventListener('popstate', navigate);
function showDirectory(staff = false) {
  dismiss();
  staffOnly = staff && Boolean(room?.id);
  index = 0;
  $('query').value = '';
  $('directory').showModal();
  renderDirectory();
  $('query').focus();
  if (!staffOnly) loadDirectory();
}
function directoryEntries() {
  const result = destinations(swarms, bundles);
  result.push({
    label: '演示办公室',
    detail: `DEMO · ${demoSize.value} 人团队示例，不产生费用`,
    path: '/hq/demo',
    alert: false,
  });
  if (room?.id === DEMO) {
    for (const m of roster)
      for (const type of ['agent', 'screen']) {
        result.push({
          label: `演示 · ${m.name} · ${type === 'agent' ? '工位' : '电脑'}`,
          detail: m.role,
          path: `/hq/demo/${type}/${m.memberId}`,
          alert: false,
        });
      }
  }
  return result;
}
function preview(r) {
  // Isolated, explicitly labeled sample. Never added to Runtime data or costs.
  const samples = [
    ['Mika', 'Implementer', '构建项目导航', ['实现快捷传送', '更新工位卡片', '检查键盘导航']],
    ['Kai', 'Tester', '验证移动端布局', ['运行视口测试', '检查溢出与触控区域', '验证语言切换']],
    ['Nora', 'Reviewer', '审阅变更', ['核对修改范围', '等待测试报告']],
  ];
  demoSize.hidden = false;
  const count = Number(demoSize.value);
  for (let i = 4; i <= count; i++) {
    const [, role, title, lines] = samples[(i - 1) % 3];
    samples.push([`A${String(i).padStart(2, '0')}`, role, `${title} · ${i}`, lines]);
  }
  roster = samples.slice(0, count).map(([name, role, title, lines], i) => ({
    name,
    role,
    memberId: String(i + 1),
    active: false,
    online: true,
    signal: 'idle',
    task: { taskId: `demo-${i}`, title, status: i === 2 ? 'review' : 'in_progress', attempt: 1 },
    lines: lines.map((s) => 'DEMO  /  ' + s),
  }));
  bundles.set(DEMO, {
    swarm: { goal: '示例项目 · 创作工作台', state: 'DEMO' },
    tasks: roster.map((m) => m.task),
  });
  // A removed destination may also be revisited through browser history.
  if ((['agent', 'screen'].includes(r.type) && !roster.some((m) => m.memberId === r.ref)) ||
      (r.type === 'task' && !roster.some((m) => m.task.taskId === r.ref))) {
    history.replaceState(null, '', base(DEMO));
    r = route();
  }
  const layout = `demo-${count}`;
  if (room?.layout !== layout) build(r, layout);
  entries = directoryEntries();
  room.update.forEach((update) => update());
  updateDock(r);
  $('live').textContent = 'DEMO · 示例数据';
  $('live').dataset.state = 'offline';
  $('place').textContent = '演示办公室 · 不连接真实任务';
  $('manage').disabled = true;
  $('error').textContent = '';
  $('notice').hidden = true;
  lastPath = current();
  arrive(r);
}
async function loadDirectory() {
  if (room?.id === DEMO) return;
  // Bounded parallelism: don't exhaust Runtime connections in a large HQ.
  const todo = swarms.filter((s) => s.swarmId !== room?.id);
  async function next() {
    while (todo.length && $('directory').open) {
      const id = todo.shift().swarmId;
      try {
        const b = await rpc('swarm.get', { swarmId: id });
        if (room?.id !== id) bundles.set(id, b);
      } catch {}
    }
  }
  await Promise.all([next(), next(), next()]);
  entries = directoryEntries();
  if ($('directory').open) renderDirectory();
}
function updateDock(r) {
  const dock = $('dock');
  const shortcuts = r.id ? [] : swarms.slice(0, 3).map((s) => [s.goal, s.state, base(s.swarmId)]);
  if (r.kind === 'lobby')
    shortcuts.push(['总裁室', 'CEO', '/hq/ceo'], ['演示办公室', 'DEMO', '/hq/demo']);
  if (!r.id && swarms.length > 3) shortcuts.push(['所有办公室', String(swarms.length), null]);
  const key = JSON.stringify(shortcuts);
  if (key === dock.dataset.key) return;
  dock.dataset.key = key;
  dock.hidden = !shortcuts.length;
  dock.replaceChildren(
    ...shortcuts.map(([label, status, path]) => {
      const b = button('', () => (path ? go(path) : showDirectory()));
      const name = document.createElement('span'),
        state = document.createElement('small');
      name.textContent = label;
      state.textContent = status;
      b.append(name, state);
      return b;
    }),
  );
}
function renderDirectory() {
  const q = $('query').value.toLowerCase().trim();
  const rank = (x) => {
    if (q && /^\/hq\/swarm\/[^/]+$/.test(x.path) && x.label.toLowerCase().includes(q)) return -30;
    return pins.has(x.path)
      ? -20
      : x.alert
        ? -10
        : recent.includes(x.path)
          ? recent.indexOf(x.path)
          : 20;
  };
  const projects = new Map(swarms.map((sw) => [base(sw.swarmId), sw.goal]));
  visible = entries
    .filter((x) => {
      if (staffOnly && !x.path.startsWith(base(room.id) + '/agent/')) return false;
      const project = projects.get(x.path.split('/').slice(0, 4).join('/')) || '';
      const haystack = [x.label, x.detail, x.path, project].join(' ').toLowerCase();
      return q.split(/\s+/).every((word) => haystack.includes(word));
    })
    .sort((a, b) => rank(a) - rank(b));
  index = Math.min(index, Math.max(0, visible.length - 1));
  $('results').replaceChildren(
    ...visible.map((x, i) => {
      const row = document.createElement('div');
      row.className = 'item';
      const b = button(x.label, () => go(x.path));
      b.dataset.dest = x.path;
      const project = projects.get(x.path.split('/').slice(0, 4).join('/'));
      const s = document.createElement('small');
      s.textContent =
        (recent.includes(x.path) ? '最近 · ' : '') +
        (project ? project.slice(0, 22) + ' · ' : '') +
        x.detail;
      b.append(s);
      b.classList.toggle('alert', x.alert);
      b.classList.toggle('selected', index === i);
      const star = button(pins.has(x.path) ? '★' : '☆', () => {
        if (pins.has(x.path)) pins.delete(x.path);
        else pins.add(x.path);
        save('stars', [...pins]);
        renderDirectory();
      });
      star.setAttribute('aria-label', '收藏 ' + x.label);
      row.append(b, star);
      return row;
    }),
  );
  if (!visible.length) $('results').textContent = '没有匹配的目的地';
}
$('query').oninput = () => {
  index = 0;
  renderDirectory();
};
$('query').onkeydown = (e) => {
  if (e.key === 'Enter' && !e.isComposing && visible[index]) {
    // Closing the dialog restores focus to the trigger. Do not let Enter
    // activate that button again after navigating to the selected desk.
    e.preventDefault();
    go(visible[index].path);
    return;
  }
  if (['ArrowDown', 'ArrowUp'].includes(e.key) && visible.length) {
    e.preventDefault();
    index = (index + (e.key === 'ArrowDown' ? 1 : -1) + visible.length) % visible.length;
    renderDirectory();
    $('results').querySelector('.selected')?.scrollIntoView({ block: 'nearest' });
  }
};
const approvalDesk = () => manage({ approvals: true });
function activityBoard() {
  const id = route().id;
  if (!id || id === DEMO || room.id !== id) return;
  dismiss();
  openActivity(rpc, id);
}
function manage(station) {
  const path = current(), id = route().id;
  const live = () => current() === path && id !== DEMO && !$('manage').disabled &&
    $('live').dataset.state === 'live' && navigator.onLine;
  if (!live()) return;
  dismiss();
  openConsole({ rpc, refresh, live, enter: sid => go(base(sid)) }, id, station);
}
function collaborate(options) {
  const id = route().id;
  if (!id || id === DEMO || room.id !== id) return;
  const bundle = bundles.get(id);
  if (!bundle?.owner || $('live').dataset.state !== 'live') return alert('Runtime 不可用，请刷新后重试');
  unlock();
  openOwner(rpc, refresh, bundle, options);
}
function openRecord(item) {
  dismiss();
  record = item;
  renderRecord();
  $('record').showModal();
}
async function loadReport(item, bundle) {
  const { swarmId } = bundle.swarm;
  const valid = () => item === record && $('record').open && room.id === swarmId &&
    bundles.get(swarmId) === bundle && $('live').dataset.state === 'live';
  try {
    if (item.mid) {
      const { actions } = await rpc('action.list', { swarmId });
      if (!valid()) return;
      item.actions = actions.filter(a => a.swarmId === swarmId && a.actor === item.mid)
        .slice(-20).map(({ swarmId, actor, actionKind, state, taskId }) => ({ swarmId, actor, actionKind, state, taskId }));
    } else {
      const detail = await rpc('task.get', { taskId: item.tid });
      if (!valid()) return;
      if (detail.task.swarmId !== swarmId || detail.task.taskId !== item.tid) throw Error('目标不匹配');
      item.report = taskReport(detail, bundle.tasks, events);
    }
    item.error = '';
    renderRecord(false);
  } catch {
    if (valid()) {
      item.error = '详情读取失败，正在等待刷新。';
      renderRecord(false);
    }
  }
}
function renderRecord(load = true) {
  const bundle = bundles.get(room.id),
    m = roster.find((a) => a.memberId === record.mid);
  const tasks = (bundle?.tasks || []).filter((t) => !record.tid || t.taskId === record.tid);
  const real = room.id !== DEMO;
  const live = real && $('live').dataset.state === 'live';
  const task = record.tid && tasks[0];
  $('title').textContent = m ? `${cleanText(m.name)} · ${cleanText(m.role)}` : record.tid ? '任务详情' : '项目白板';
  $('details').textContent = m
    ? `${presence(m)} · ${computerReport(room.id, m, record.actions || [])}`
    : `${cleanText(bundle?.swarm.goal)}\n\n${tasks.map(t => `[${taskStatusLabel(t.status)}] ${cleanText(t.title)} · 尝试 ${t.attempt}/${t.maxAttempts ?? bundle.swarm.maxAttempts ?? '—'}`).join('\n') || '暂无任务'}`;
  if (task || m) {
    if (task && record.report) $('details').textContent += '\n' + record.report;
    if (record.error) $('details').textContent += '\n' + record.error;
    if (live && load) loadReport(record, bundle);
  }
  if (!load) return;
  $('links').replaceChildren();
  const visitTask = t => go(base(room.id) + '/task/' + encodeURIComponent(t.taskId));
  if (real && !record.tid && !record.mid) {
    for (const t of tasks) $('links').append(button('查看 · ' + cleanText(t.title), () => visitTask(t)));
  }
  if (real && m?.task) $('links').append(button('任务详情', () => visitTask(m.task)));
  if (live && task && canRetry(bundle.swarm, task))
    $('links').append(button('受控重试', () => manage({ swarm: bundle.swarm, task })));
  if (m)
    $('links').append(
      button('查看工位', () => go(base(room.id) + '/agent/' + encodeURIComponent(m.memberId))),
    );
  if (room.id !== DEMO && bundle?.owner) {
    const taskId = m?.task?.taskId || record.tid;
    if (m) $('links').append(button('私聊 / 补充 / 纠偏', () => collaborate({ memberId: m.memberId, taskId })));
    $('links').append(
      button('人工工位 · 接管 / 交还', () => collaborate({ taskId })),
      button('会议桌 · 讨论 / 决策', () => collaborate({ meeting: true, taskId })),
    );
  }
  if (record.tid && tasks[0]?.assigneeMemberId)
    $('links').append(
      button('传送到电脑', () =>
        go(base(room.id) + '/screen/' + encodeURIComponent(tasks[0].assigneeMemberId)),
      ),
    );
  if (room.id !== DEMO)
    $('links').append(button('管理 / 审批中心', manage));
}
function presence(m) {
  return m.active ? '工作中' : m.online ? '在线 · 等待' : '离线';
}
function display(name, anchor, draw, action, flip = false) {
  const { x, y, z, w, h } = anchor;
  const plane = B.MeshBuilder.CreatePlane(name, { width: w, height: h }, scene);
  plane.position.set(x, y, z);
  if (flip) plane.rotation.y = Math.PI;
  const pixels = name.startsWith('电脑 · ') && (compactMap.matches || roster.length >= 16) ? 512 : 1024;
  const tex = new B.DynamicTexture(
    name,
    { width: pixels, height: Math.round((pixels * h) / w) },
    scene,
    true,
  );
  const material = new B.StandardMaterial(name, scene);
  material.disableLighting = true;
  material.emissiveTexture = tex;
  material.emissiveColor = B.Color3.Black();
  material.backFaceCulling = false;
  plane.material = material;
  plane.metadata = { action, label: name };
  const sign = room.signs.get(name);
  if (sign) {
    sign.metadata = plane.metadata;
    sign.isPickable = true;
  }
  const ctx = tex.getContext(),
    height = tex.getSize().height * 1024 / tex.getSize().width;
  ctx.scale(tex.getSize().width / 1024, tex.getSize().width / 1024);
  plane.freezeWorldMatrix();
  material.freeze();
  const upload = monitorUpload(plane, ([tag, title, lines]) => {
    const accent = tag.startsWith('离线') ? '#a4b7ce' : tag.startsWith('在线') ? '#ffcb86' : '#89ffcd';
    const bg = ctx.createLinearGradient(0, 0, 1024, height);
    const offline = tag.startsWith('离线');
    bg.addColorStop(0, offline ? '#101317' : '#0b222e');
    bg.addColorStop(1, offline ? '#1b2029' : tag.startsWith('在线') ? '#353234' : '#16504c');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, 1024, height);
    ctx.fillStyle = accent;
    ctx.fillRect(0, 0, 1024, 9);
    ctx.fillStyle = '#ffffff0c';
    for (let y = 0; y < height; y += 36) for (let x = 0; x < 1024; x += 36) ctx.fillRect(x, y, 2, 2);
    ctx.fillStyle = '#ffffff28';
    ctx.fillRect(36, 132, 952, 2);
    const line = (text, top, size, color) => {
      ctx.font = `600 ${size}px system-ui,sans-serif`;
      ctx.fillStyle = color;
      ctx.fillText(fitMonitorLine(cleanText(text, 110), s => ctx.measureText(s).width), 36, top);
    };
    line(tag, 53, 27, accent);
    line(title, 114, 49, '#f1fbff');
    const step = Math.max(33, Math.min(60, (height - 172) / Math.max(1, lines.length)));
    lines.forEach((s, i) =>
      line(s, 165 + i * step, Math.min(32, step * 0.73), i === 0 ? '#fff1bf' : '#cef0f4'),
    );
    if (offline) {
      ctx.fillStyle = '#09111d99';
      ctx.fillRect(0, 133, 1024, height - 133);
    }
    tex.update();
  });
  room.update.push(() => upload(draw()));
}
function build(r, layout) {
  forgetView();
  clearHover();
  scene?.dispose();
  target = null;
  overhead = null;
  $('view').textContent = '俯视 V';
  scene = new B.Scene(engine);
  scene.clearColor = new B.Color4(0.53, 0.7, 0.79, 1);
  camera = new B.FreeCamera('visitor', vec(0, 1.66, -4), scene);
  camera.minZ = 0.04;
  camera.fov = 1.04;
  camera.inputs.clear();
  room = { id: r.id, kind: r.kind, layout, update: [], sample: qualitySampler(), arms: visitorArms(B, scene, camera),
    ...officeLayout(roster, i => roster[i]?.signal || 'away') };
  const { desks, depth } = room;
  document.body.classList.toggle('crowded', desks.length >= 16);
  const board = { x: 0, y: 1.94, z: depth / 2 - 0.24, w: 5.2, h: 2.5 };
  room.board = board;
  // Separate furniture, never synthetic roster entries or demo RPC targets.
  const stations = r.id && r.id !== DEMO ? [
    { x: -2.65, z: -depth / 2 + 2.25, label: '人工工位', meeting: false },
    { x: 2.65, z: -depth / 2 + 2.25, label: '会议桌', meeting: true },
    { x: -3.8, z: depth / 2 - 2, label: '审批桌', approval: true },
  ] : [];
  const auditBoard = { x: 4.45, y: board.y, z: board.z, w: 3.2, h: 2 };
  room.tick = buildRoom(B, scene, { ...room, desks, stations, compact: compactMap.matches,
    boards: stations.length ? [board, auditBoard] : [board], doors: [{ x: 0, z: -depth / 2 }] });
  room.signs = new Map(scene.meshes.filter(m => m.metadata?.destination).map(m => [m.metadata.destination, m]));
  // The HQ pointer handlers already pick once per changed view, not per raw mouse event.
  scene.skipPointerMovePicking = true;
  for (const { x, z, label, meeting, approval } of stations) {
    const action = () => focusStation(x, z, 1.28, approval ? approvalDesk : () => collaborate({ meeting }));
    if (approval) room.approval = action;
    else if (meeting) room.meeting = action;
    else room.owner = action;
    display(label, { x, z, y: 1.28, w: 1.55, h: 0.88 },
      () => ['OWNER', label, [approval ? '详情 / 批准 / 拒绝' : meeting ? '会议 / 广播 / 决策' : '暂停 / 接管 / 交还']], action);
    const hit = B.MeshBuilder.CreateBox('station', { width: 2.3, height: 0.8, depth: 1 }, scene);
    hit.position.set(x, 0.4, z);
    hit.visibility = 0;
    hit.metadata = { label, action };
  }
  if (stations.length) {
    room.audit = () => focusStation(auditBoard.x, auditBoard.z, auditBoard.y, activityBoard);
    display('活动大屏', auditBoard, () => {
      const lines = events.slice(-4).reverse().map(e => `#${e.seq} ${auditSummary(e)}`);
      return ['AUDIT', '活动大屏 · 点击查看历史', lines.length ? lines : ['暂无项目活动']];
    }, room.audit);
  }
  floorPlan();
  desks.forEach(({ x, z }, i) => {
    const mid = roster[i].memberId;
    display(
      '电脑 · ' + roster[i].name,
      { x, y: 1.34, z, w: 1.55, h: 0.91 },
      () => {
        const m = roster[i];
        return [
          `${presence(m)}    /    ${money(m.spentCny)}     •     STATION ${String(i + 1).padStart(2, '0')}`,
          m.name || m.role,
          [m.task?.title || m.model || '没有执行中的任务',
            ...(m.active ? m.lines : ['最近记录 · 非实时执行', ...m.lines])],
        ];
      },
      () => go(base(room.id) + '/screen/' + encodeURIComponent(mid)),
    );
    const hit = memberTarget(B, scene, x, z);
    room.update.push(() => {
      const enabled = roster[i].signal !== 'away';
      if (hit.isPickable === enabled) return;
      hit.isPickable = enabled;
      lastPick = '';
    });
    hit.metadata = { label: '成员 · ' + roster[i].name, action: () => {
      rememberView();
      place(x + 0.6, z - 1.78, vec(x - 0.57, 1.15, z - 0.64));
      openRecord({ mid });
    } };
  });
  display(
    r.id ? '项目白板' : r.kind === 'ceo' ? '项目控制台' : '项目传送台',
    board,
    () => {
      const sw = bundles.get(r.id);
      return sw
        ? [
            `PROJECT    /    ${sw.swarm.state}    /    ${money(sw.swarm.spentCny)}`,
            sw.swarm.goal,
            sw.tasks.slice(0, 6).map((t) => `${t.status}   ·   ${t.title}`),
          ]
        : [
            `TANGO HQ     /     ${swarms.length} PROJECTS     /     ${money(swarms.reduce((v, s) => v + s.spentCny, 0))}`,
            r.kind === 'ceo' ? '总裁室   /   指挥中心' : '项目大厅   /   欢迎回来',
            swarms.length
              ? swarms.slice(0, 5).map((s) => `${s.state}    ${s.goal}`)
              : ['按 C 创建首个项目'],
          ];
    },
    () => (r.id ? go(base(r.id) + '/board') : r.kind === 'ceo' ? manage() : showDirectory()),
  );
  display(
    '传送门',
    { x: 0, y: 1.26, z: -depth / 2 + 0.2, w: 1.55, h: 2.47 },
    () => ['TANGO HQ', '传送门', ['E   /   打开地图', 'M   /   快速传送']],
    () => showDirectory(),
    true,
  );
  if (desks.length >= 16) cacheOpaqueRoom(scene);
}
const compactMap = matchMedia('(max-width:800px), (max-height:550px)');
function expandMap(open) {
  $('floor-toggle').setAttribute('aria-expanded', String(open));
  $('floor-grid').hidden = !open;
}
$('floor-toggle').onclick = () => expandMap($('floor-grid').hidden);
compactMap.onchange = () => expandMap(!compactMap.matches);
expandMap(!compactMap.matches);
function floorPlan() {
  const grid = $('floor-grid');
  $('floor').hidden = !room.id;
  grid.replaceChildren();
  if (!room.id) return;
  const board = button('任务白板', () => go(base(room.id) + '/board'));
  board.id = 'floor-board';
  const door = button('入口', () => {
    if (compactMap.matches) expandMap(false);
    canvas.focus();
    go(base(room.id));
  });
  door.id = 'floor-door';
  // Keep the end buttons in the margins as the demo gains desk rows.
  if (room.id === DEMO) {
    board.style.top = '20px';
    door.style.top = 'calc(100% - 20px)';
  } else {
    const desk = button('审批桌', room.approval);
    desk.id = 'floor-approval';
    Object.assign(desk.style, { left: '15%', top: '24px', width: '28%' });
    const activity = button('活动大屏', room.audit);
    Object.assign(activity.style, { left: '85%', top: '24px', width: '29%' });
    grid.append(desk, activity);
    for (const meeting of [false, true]) {
      const station = button(meeting ? '会议桌' : '人工工位', meeting ? room.meeting : room.owner);
      station.style.left = meeting ? '83%' : '17%';
      station.style.top = 'calc(100% - 24px)';
      station.style.width = '31%';
      grid.append(station);
    }
  }
  const marker = document.createElement('span');
  marker.id = 'locator';
  grid.append(board, door, marker);
  const rows = new Set(room.desks.map((d) => d.z)).size;
  grid.style.height = `${Math.max(152, rows * 46 + 100)}px`;
  room.desks.forEach(({ x, z }, i) => {
    const id = roster[i].memberId;
    const seat = button('', () => {
      if (compactMap.matches) expandMap(false);
      go(base(room.id) + '/agent/' + encodeURIComponent(id));
    });
    seat.dataset.seat = id;
    seat.style.left = `${(0.5 + x / room.width) * 100}%`;
    seat.style.top = `${0.5 * parseFloat(grid.style.height) - z * 46 / 3.6}px`;
    seat.style.width = `${Math.min(31, 310 / room.width)}%`;
    grid.append(seat);
    room.update.push(() => {
      const m = roster[i];
      const title = `${m.name} · ${m.role} · ${presence(m)}`;
      if (seat.title === title) return;
      seat.textContent = m.name || m.role;
      seat.title = title;
      seat.setAttribute('aria-label', `传送到 ${seat.title}`);
      seat.dataset.signal = m.active ? 'live' : m.online ? 'idle' : 'away';
    });
  });
  let lastX, lastZ, lastYaw;
  room.locate = () => {
    if (grid.hidden) return;
    const pos = overhead?.pos || camera.position,
      yaw = (overhead?.rot || camera.rotation).y;
    if (pos.x === lastX && pos.z === lastZ && yaw === lastYaw) return;
    lastX = pos.x; lastZ = pos.z; lastYaw = yaw;
    marker.style.left = `${(0.5 + pos.x / room.width) * 100}%`;
    marker.style.top = `${(0.5 - pos.z / room.depth) * 100}%`;
    marker.style.transform = `translate(-50%,-50%) rotate(${yaw}rad)`;
  };
}
function safe(x, z) { return canStand(room, x, z); }
function place(x, z, look) {
  if (!safe(x, z)) {
    outer: for (let radius = 0.25; radius < room.depth; radius += 0.25)
      for (let a = 0; a < 32; a++) {
        const dx = x + radius * Math.sin((a * Math.PI) / 16),
          dz = z + radius * Math.cos((a * Math.PI) / 16);
        if (safe(dx, dz)) {
          x = dx;
          z = dz;
          break outer;
        }
      }
  }
  // Never interpolate through furniture. Ease only the shortest turn at the safe endpoint.
  const from = camera.rotation.clone();
  camera.position.set(x, 1.66, z);
  camera.setTarget(look);
  turn = null;
  if (origin && !reduced.matches && $('transition').value !== 'instant') {
    const to = camera.rotation.clone();
    const delta = to.y - from.y;
    from.y = to.y - Math.atan2(Math.sin(delta), Math.cos(delta));
    turn = { from, to, start: performance.now() };
    camera.rotation.copyFrom(from);
  }
}
function arrive(r, positionOnly = false) {
  const task = r.type === 'task' ? bundles.get(r.id)?.tasks.find((t) => t.taskId === r.ref) : null;
  const mid = r.type === 'task' ? task?.assigneeMemberId : r.ref;
  const desk = room.desks[roster.findIndex((m) => m.memberId === mid)];
  if (history.state?.pos && safe(history.state.pos[0], history.state.pos[2])) {
    camera.position.copyFromFloats(...history.state.pos);
    camera.rotation.copyFromFloats(...history.state.rot);
  } else if (desk) place(desk.x + 0.6, desk.z - 1.78, vec(desk.x, 1.3, desk.z));
  else if (r.type === 'board' || r.type === 'task' || !r.id)
    place(0, room.depth / 2 - 5.3, vec(0, 1.87, room.board.z));
  else place(0, -room.depth / 2 + 0.85, vec(0, 1.23, 0));
  if (positionOnly) return;
  if (r.type === 'screen' && desk) openRecord({ mid });
  if (r.type === 'board' || task) openRecord({ tid: task?.taskId });
  if ((r.type === 'task' && !task) || (['screen', 'agent'].includes(r.type) && !desk)) {
    history.replaceState(null, '', base(r.id));
    showDirectory();
    return;
  }
  recent = [current(), ...recent.filter((x) => x !== current())].slice(0, 7);
  save('recent', recent);
  if (new URLSearchParams(location.search).has('map')) {
    history.replaceState(null, '', current());
    showDirectory();
  }
}
// Re-evaluate deadlines even when an RPC stalls. Only redraw when a signal changes.
function syncSignals(connected, now = Date.now()) {
  let changed = false;
  for (const m of roster) {
    const signal = connected ? deskSignal(m, now) : 'away';
    if (signal === m.signal) continue;
    changed = true;
    m.signal = signal;
    m.active = signal === 'typing';
    m.online = signal !== 'away';
  }
  return changed;
}
function liveCount() {
  return `${roster.filter(m => m.active).length}/${roster.length} 工作中`;
}
async function refresh() {
  if (loading) {
    pending = true;
    return;
  }
  loading = true;
  const path = current();
  try {
    const r = route();
    if (r.id === DEMO) {
      if (lastPath !== path) preview(r);
      return;
    }
    const [list, rt, approvals] = await Promise.all([
      rpc('swarm.list'),
      rpc('runtime.status'),
      r.id ? rpc('approval.list', { swarmId: r.id }) : null,
    ]);
    if (current() !== path) return;
    swarms = list.swarms;
    for (const id of bundles.keys()) if (!swarms.some((s) => s.swarmId === id)) bundles.delete(id);
    if (r.id && !swarms.some((s) => s.swarmId === r.id)) {
      entries = destinations(swarms, bundles);
      throw Error('该项目不存在或已归档。');
    }
    if (r.id) {
      const same = room?.id === r.id && cursor <= rt.lastEventSeq;
      const after = same ? cursor : 0;
      const [bundle, audit] = await Promise.all([
        rpc('swarm.get', { swarmId: r.id }),
        rpc('audit.query', { swarmId: r.id, strictScope: true, newestFirst: true, afterSeq: after, limit: 500 }),
      ]);
      if (current() !== path) return;
      bundles.set(r.id, bundle);
      const fresh = audit.events.filter(e => e.payload?.swarmId === r.id && e.seq > after).reverse();
      events = (same ? events : []).concat(fresh).slice(-500);
      cursor = Math.max(rt.lastEventSeq, fresh.at(-1)?.seq || after);
      roster = team(bundle, events);
      syncSignals(navigator.onLine);
    } else {
      roster = [];
      events = [];
      cursor = 0;
    }
    const layout = JSON.stringify([r.kind, r.id, ...roster.map((m) => m.memberId)]);
    if (layout !== room?.layout) {
      build(r, layout);
      // A roster change rebuilds furniture, not the operator's open confirmation.
      if (lastPath === path && document.querySelector('dialog[open]:not(#record)')) arrive(r, true);
      else lastPath = null;
    }
    entries = directoryEntries();
    room.update.forEach((update) => update());
    $('error').textContent = '';
    $('live').dataset.state = 'live';
    updateDock(r);
    $('place').textContent =
      bundles.get(r.id)?.swarm.goal || (r.kind === 'ceo' ? '总裁室 · 指挥中心' : '项目大厅');
    $('live').textContent = r.id
      ? liveCount()
      : `${swarms.length} PROJECTS`;
    $('manage').disabled = false;
    const alert =
      entries.find((x) => x.alert && x.path.includes('/task/')) ||
      entries.find((x) => x.alert && /^\/hq\/swarm\/[^/]+$/.test(x.path));
    $('notice').hidden = !alert;
    if (alert) {
      $('notice').textContent = '⚠ ' + alert.label + ' · 传送';
      $('notice').onclick = () => go(alert.path);
    }
    const waiting = approvals?.approvals?.filter((a) => a.status === 'pending').length;
    if (waiting) {
      $('notice').hidden = false;
      $('notice').textContent = `${waiting} 项待审批 · 打开审批中心`;
      $('notice').onclick = approvalDesk;
    }
    if (lastPath !== path) {
      lastPath = path;
      arrive(r);
    } else if ($('record').open) renderRecord();
  } catch (e) {
    if (current() !== path) return;
    $('error').textContent = e.message;
    $('error').append(button('返回大厅', () => go('/hq')));
    $('live').dataset.state = 'offline';
    $('manage').disabled = true;
    document.querySelector('.hq-panel[open]')?.close();
    $('live').textContent = 'OFFLINE';
    syncSignals(false);
    room?.update.forEach((update) => update());
    if ($('record').open) renderRecord();
  } finally {
    loading = false;
    if (pending) {
      pending = false;
      refresh();
    }
  }
}
function toggleView() {
  if (!camera) return;
  unlock();
  if (turn) camera.rotation.copyFrom(turn.to);
  turn = null;
  if (overhead) {
    camera.position.copyFrom(overhead.pos);
    camera.rotation.copyFrom(overhead.rot);
    overhead = null;
  } else {
    overhead = { pos: camera.position.clone(), rot: camera.rotation.clone() };
    camera.position.set(0, 3.25, -room.depth / 2 + 0.6);
    camera.setTarget(vec(0, 0.7, 0));
  }
  $('view').textContent = overhead ? '第一人称 V' : '俯视 V';
}
function look(dx, dy) {
  if (!camera || overhead) return;
  turn = null;
  camera.rotation.y += dx * 0.0025;
  camera.rotation.x = Math.max(-1.4, Math.min(1.4, camera.rotation.x + dy * 0.0025));
}
function walk() {
  if (overhead) toggleView();
  canvas.focus();
  canvas.requestPointerLock?.()?.catch(() => {
    $('walk').textContent = '拖动环顾';
  });
}
let drag, hover, lastPick = '';
function clearHover() {
  hover = null;
  lastPick = '';
  $('hover').hidden = true;
  canvas.style.cursor = '';
}
function pick(x, y) {
  if (!scene || turn || lastPath !== current()) return null;
  return scene.pick(x, y)?.pickedMesh || null;
}
canvas.onpointerleave = clearHover;
canvas.onpointerdown = e => {
  clearHover();
  if (!e.isPrimary || e.button !== 0) { drag = null; return; }
  if (document.pointerLockElement === canvas) return;
  canvas.setPointerCapture(e.pointerId);
  drag = { id: e.pointerId, x: e.clientX, y: e.clientY, hit: pick(e.clientX, e.clientY) };
};
canvas.onpointercancel = () => { drag = null; };
canvas.onpointermove = e => {
  if (document.pointerLockElement === canvas) look(e.movementX, e.movementY);
  else if (drag?.id === e.pointerId) {
    const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
    if (!drag.moved && Math.hypot(dx, dy) < 7) return;
    drag.moved = true;
    drag.x = e.clientX;
    drag.y = e.clientY;
    look(dx, dy);
  } else if (e.pointerType === 'mouse' && !e.buttons) hover = [e.clientX, e.clientY];
};
for (const pad of document.querySelectorAll('[data-key]')) {
  pad.onpointerdown = (e) => {
    pad.setPointerCapture(e.pointerId);
    keys.add(pad.dataset.key);
  };
  pad.onlostpointercapture = () => keys.delete(pad.dataset.key);
}
canvas.onpointerup = e => {
  if (e.button !== 0) return;
  if (document.pointerLockElement === canvas) return interact();
  const down = drag;
  drag = null;
  if (down?.id !== e.pointerId || down.moved || Math.hypot(e.clientX-down.x, e.clientY-down.y) >= 7) return;
  if (down.hit && down.hit === pick(e.clientX, e.clientY)) down.hit.metadata.action();
};
function interact() {
  pick(canvas.clientWidth / 2, canvas.clientHeight / 2)?.metadata?.action();
}
$('aim').onclick = interact;
$('walk').onclick = walk;
$('home').onclick = () => go('/hq');
$('view').onclick = toggleView;
$('staff').onclick = () => showDirectory(true);
$('map').onclick = () => showDirectory();
$('manage').onclick = manage;
document
  .querySelectorAll('[data-dismiss]')
  .forEach((b) => (b.onclick = () => b.closest('dialog').close()));
let feedbackTimer, sending = false, muted = false;
function feedback(text) {
  clearTimeout(feedbackTimer);
  $('gesture').textContent = text;
  feedbackTimer = setTimeout(() => { $('gesture').textContent = ''; }, 4500);
}
function gestureTarget() {
  if (!room || overhead || turn || lastPath !== current() || document.hidden ||
      document.activeElement !== canvas || document.querySelector('dialog[open]')) return null;
  const lock = aimedMember(scene, camera, room.id);
  const m = lock && roster.find(m => m.memberId === lock.memberId);
  if (!m || m.signal === 'away') return null;
  if (room.id !== DEMO && ($('live').dataset.state !== 'live' || !navigator.onLine ||
      !m.active || !m.task?.taskId || deskSignal(m, Date.now()) === 'away')) return null;
  return { ...lock, taskId: m.task?.taskId };
}
async function deliverGesture(action) {
  const { swarmId, memberId, kind } = action;
  const label = kind === 'reward' ? '奖励' : '警告';
  const name = roster.find(m => m.memberId === memberId).name;
  if (swarmId === DEMO) return feedback(`演示 · ${label} ${name} · 未发送`);
  const source = room;
  let args;
  try {
    args = gestureArgs(bundles.get(swarmId), action, gestureTarget());
  } catch (e) { return feedback(`未发送 · ${e.message}`); }
  sending = true;
  try {
    feedback(`${label} ${name} · 动作完成，发送中`);
    const result = await rpc('message.direct', args);
    if (!result?.messageId) throw Error('缺少消息 ID');
    const status = result.duplicate ? '重复请求，未重发' : result.count > 1 ? `已合并 ×${result.count}` : '已入队';
    if (room === source) feedback(`${label} ${name} · ${status} ${result.messageId} · 私聊查看回执`);
  } catch (e) {
    if (room === source) feedback(`${label} ${name} · ${e.rejected ? '发送失败' : '未确认发送，请核对私聊记录'} · ${e.message}`);
  } finally {
    sending = false;
  }
}
canvas.onblur = cancelGesture;
document.addEventListener('visibilitychange', () => { if (document.hidden) cancelGesture(); });
document.onpointerlockchange = () => {
  if (!document.pointerLockElement) cancelGesture();
  $('walk').textContent = document.pointerLockElement ? '漫游中' : '进入漫游';
  keys.clear();
};
window.onblur = () => {
  cancelGesture();
  drag = null;
  keys.clear();
  clearHover();
};
window.onkeyup = (e) => keys.delete(e.code);
window.onkeydown = (e) => {
  if (e.defaultPrevented || e.isComposing) return;
  if (e.altKey && ['ArrowLeft', 'ArrowRight'].includes(e.key)) {
    e.preventDefault();
    history.go(e.key === 'ArrowLeft' ? -1 : 1);
    return;
  }
  if (document.querySelector('dialog[open]')) return;
  if ((e.ctrlKey || e.metaKey) && e.code === 'KeyK') {
    e.preventDefault();
    showDirectory();
    return;
  }
  if (e.ctrlKey || e.altKey || e.metaKey || e.repeat) return;
  if (e.target.matches?.('input, textarea, select, [contenteditable]') && e.code !== 'Escape') return;
  if (e.code === 'Tab' && (e.target === canvas || document.pointerLockElement === canvas)) {
    e.preventDefault();
    if (e.shiftKey) {
      unlock();
      $('map').focus();
    } else showDirectory(true);
    return;
  }
  if (e.code === 'KeyB' && !e.shiftKey && e.target === canvas && room) {
    muted = !muted;
    if (muted) room.arms.sounds.dispose();
    else room.arms.sounds.unlock();
    return feedback(muted ? '动作音效已静音 · B 恢复' : '动作音效已开启 · B 静音');
  }
  const kind = gestureKey(e, canvas, document.activeElement);
  if (kind && room && !overhead && !turn && !sending) {
    const lock = gestureTarget();
    if (!lock) return feedback('请对准 2.5 米内无遮挡、有当前任务的在线成员');
    if (lock.swarmId !== DEMO) lock.idempotencyKey = crypto.randomUUID();
    if (!room.arms.start(kind, lock)) return;
    if (!muted) room.arms.sounds.unlock();
    const name = roster.find(m => m.memberId === lock.memberId).name;
    feedback(`${kind === 'reward' ? '奖励' : '警告'} ${name} · 保持瞄准 · Esc 取消`);
    return;
  }
  if (e.code === 'KeyM') {
    e.preventDefault();
    showDirectory();
    return;
  }
  if (e.code === 'KeyC') return manage();
  if (e.code === 'Home') go('/hq');
  if (e.code === 'KeyV') toggleView();
  if (e.code === 'Escape') {
    unlock();
    if (compactMap.matches && !$('floor-grid').hidden) {
      expandMap(false);
      $('floor-toggle').focus();
    } else if (overhead) toggleView();
    else restoreView();
    return;
  }
  if (e.code === 'KeyF' || e.code === 'KeyE') return interact();
  keys.add(e.code);
};
let nextSignal = 0;
function frame() {
  if (!scene || document.hidden) return;
  const now = performance.now();
  if (now >= nextSignal) {
    nextSignal = now + 200;
    if (room.id && room.id !== DEMO && syncSignals(navigator.onLine)) {
      room.update.forEach(update => update());
      if ($('live').dataset.state === 'live') $('live').textContent = liveCount();
      if ($('record').open) renderRecord();
    }
  }
  const scale = engine.getHardwareScalingLevel();
  const next = room.sample(now, scale);
  if (next !== scale) engine.setHardwareScalingLevel(next);
  const dt = Math.min(0.06, engine.getDeltaTime() / 1000),
    p = camera.position, oldX = p.x, oldZ = p.z;
  if (turn) {
    const t = reduced.matches ? 1 : Math.min(1, (now - turn.start) / 300);
    B.Vector3.LerpToRef(turn.from, turn.to, 1 - (1 - t) ** 3, camera.rotation);
    if (t === 1) turn = null;
  }
  if (!turn && !overhead && !document.querySelector('dialog[open]')) {
    const f = Number(keys.has('KeyW')) - Number(keys.has('KeyS')),
      s = Number(keys.has('KeyD')) - Number(keys.has('KeyA'));
    const step =
      (dt * (keys.has('ShiftLeft') || keys.has('ShiftRight') ? 5 : 2.7)) / Math.max(1, Math.hypot(f, s));
    const sin = Math.sin(camera.rotation.y),
      cos = Math.cos(camera.rotation.y);
    const x = p.x + step * (sin * f + cos * s),
      z = p.z + step * (cos * f - sin * s);
    if (safe(x, p.z)) p.x = x;
    if (safe(p.x, z)) p.z = z;
  }
  room.locate?.();
  room.tick(reduced.matches ? 0 : now / 1000);
  room.arms.visible(!overhead);
  if (!overhead) {
    const action = room.arms.tick(dt, engine.getAspectRatio(camera), oldX !== p.x || oldZ !== p.z,
      reduced.matches, gestureTarget);
    if (action) deliverGesture(action);
    else if (action === null) feedback('目标已改变 · 未发送');
  }
  scene.render();
  // Static hit volumes: re-pick only when the view, signal or pointer changes.
  const key = [p.x, p.y, p.z, camera.rotation.x, camera.rotation.y, hover, !!turn, lastPath].join('/');
  if (lastPick === key) return;
  lastPick = key;
  if (hover) {
    const label = pick(...hover)?.metadata?.label;
    const hint = $('hover');
    hint.hidden = !label;
    canvas.style.cursor = label ? 'pointer' : '';
    if (label) {
      hint.textContent = '点击查看 · ' + label;
      hint.style.left = `${Math.max(4, Math.min(hover[0]+14, innerWidth-hint.offsetWidth-8))}px`;
      hint.style.top = `${Math.min(hover[1]+18, innerHeight-50)}px`;
    }
  }
  const hit = pick(canvas.clientWidth / 2, canvas.clientHeight / 2);
  if (hit !== target) {
    target = hit;
    $('aim').textContent = hit?.metadata?.label
      ? (matchMedia('(pointer: coarse)').matches ? '轻触 · ' : 'E · ') + hit.metadata.label : '';
  }
}
try {
  engine = new B.Engine(canvas, true);
  engine.runRenderLoop(frame);
  window.onresize = () => {
    clearHover();
    engine.resize();
  };
  refresh();
  setInterval(() => {
    if (!document.hidden) refresh();
  }, 3000);
} catch {
  $('error').textContent = '无法启动 WebGL，请启用硬件加速或返回 Dashboard。';
}
