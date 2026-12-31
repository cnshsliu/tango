// HQ panels share the existing authenticated transport, never a separate RPC bridge.
import { auditSummary, cleanText, safeJson } from './hq-data.js';
const modes = { guarded: '防护', supervised: '监督', autonomous: '自主' };
const states = { running: '运行中', paused: '已暂停', pause_requested: '暂停中', completed: '已完成', cancelled: '已取消' };
const state = s => states[s.state] || s.state;
const json = value => JSON.stringify(value, null, 2);
const money = n => n === 0 ? '不限额' : `¥${n}`;
function budget(value) {
  const n = Number(value);
  if (!Number.isFinite(n) || n <= 0) throw Error('请填写正数硬预算（元）');
  return n;
}
function reason(value) {
  const text = value?.trim();
  if (!text || /[\x00-\x1f\x7f]/.test(text) || [...text].length > 512) throw Error('请填写单行原因，最多 512 字');
  return text;
}
export function createArgs(definition, autonomy, value) {
  if (!Object.hasOwn(modes, autonomy)) throw Error('请明确选择权限模式');
  if (!definition?.goal || !definition.acceptance?.length) throw Error('缺少目标或验收标准，请重新预览');
  const args = { autonomy, budgetCny: budget(value), creationSource: 'hq' };
  // Copy the reviewed plan, not grants or arbitrary fields from declarative inputs.
  for (const key of ['goal', 'acceptance', 'projectRoot', 'baseRef', 'templateId', 'templateVersion',
    'topology', 'maxMembers', 'maxConcurrency', 'maxAttempts', 'autoPlan', 'autoTeam', 'mode', 'tasks']) {
    if (Object.hasOwn(definition, key)) args[key] = definition[key];
  }
  return args;
}
function snapshot({ swarmId, state, goalVersion, budgetCny }) {
  if (!swarmId || swarmId === 'hq-preview') throw Error('演示或无效项目不可写');
  return { swarmId, state, goalVersion, budgetCny };
}
export function projectAction(s, kind, value, note) {
  const target = snapshot(s);
  const params = { swarmId: target.swarmId };
  switch (kind) {
    case 'pause': params.reason = reason(value); break;
    case 'resume': case 'cancel': break;
    case 'setBudget':
      params.budgetCny = budget(value);
      if (params.budgetCny < s.spentCny) throw Error('预算不能低于已花费金额');
      params.changedBy = 'dashboard-user';
      params.reason = reason(note);
      break;
    default: throw Error('未知项目操作');
  }
  return { target, method: `swarm.${kind}`, params };
}
export function canRetry(s, t) {
  const max = t?.maxAttempts ?? s.maxAttempts;
  return t?.taskId && (!t.swarmId || t.swarmId === s.swarmId) && ['running', 'paused', 'created'].includes(s.state) &&
    t.status === 'paused' && !t.leaseId && max > 0 && max < 10000 && t.attempt >= max;
}
function retryKey(s, t) {
  if (!canRetry(s, t)) throw Error('仅可重试已暂停且次数耗尽的任务');
  return json([t.taskId, t.title, t.attempt, t.maxAttempts ?? s.maxAttempts, s.pauseReason]);
}
export function retryAction(s, t, note) {
  return { target: snapshot(s), reviewed: retryKey(s, t), method: 'task.retry',
    params: { taskId: t.taskId, changedBy: 'dashboard-user', reason: reason(note) } };
}
export function approvalAction(s, a, approved, note) {
  if (!a.approvalId || a.swarmId !== s.swarmId || a.status !== 'pending') throw Error('审批目标无效');
  return { target: snapshot(s), reviewed: json(a), method: 'approval.decide',
    params: { approvalId: a.approvalId, approved, decidedBy: 'dashboard-user', reason: reason(note) } };
}
export async function submit(action, rpc, live) {
  const { target, method, params } = action;
  const check = () => { if (!live()) throw Error('连接或场景已改变，请重新打开控制台'); };
  check();
  if (target) {
    const scope = { swarmId: target.swarmId };
    const { swarm, tasks } = await rpc('swarm.get', scope);
    if (method === 'task.retry' && retryKey(swarm, tasks.find(t => t.taskId === params.taskId)) !== action.reviewed)
      throw Error('任务已变更，请刷新后重新确认');
    if (json(snapshot(swarm)) !== json(target)) throw Error('项目已变更，请刷新后重新确认');
    if (method === 'approval.decide') {
      const { approvals } = await rpc('approval.list', scope);
      if (!approvals.some(a => a.swarmId === target.swarmId && a.approvalId === params.approvalId && a.status === 'pending' &&
        json(a) === action.reviewed))
        throw Error('审批已变更，请刷新');
    }
  } else await rpc('runtime.status');
  check();
  return rpc(method, params);
}

function el(tag, text = '') {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}
function field(label, type = 'text') {
  const node = el(type === 'textarea' ? type : 'input');
  if (type !== 'textarea') node.type = type;
  if (type === 'number') node.step = 'any';
  node.placeholder = label;
  node.setAttribute('aria-label', label);
  return node;
}
const PAGE = 50;
export async function auditPage(rpc, filter, previous, beforeSeq) {
  const cursor = beforeSeq ? { beforeSeq } : { afterSeq: previous?.rows[0]?.seq || 0 };
  const { events } = await rpc('audit.query', { ...filter, strictScope: true, newestFirst: true, limit: PAGE + 1, ...cursor });
  if (previous && !events.length) return previous;
  const unique = new Map((previous?.rows || []).map(e => [e.seq, e]));
  for (const e of events) {
    if (e.payload?.swarmId === filter.swarmId && Number.isSafeInteger(e.seq) && (!beforeSeq || e.seq < beforeSeq))
      unique.set(e.seq, e);
  }
  const rows = [...unique.values()].sort((a, b) => b.seq - a.seq);
  return { rows: rows.slice(0, PAGE), more: rows.length > PAGE || !!previous?.more };
}

// Read-only: unlike write confirmations, this dialog can safely survive an outage.
export function openActivity(rpc, id) {
  const dialog = el('dialog'), close = el('button', '关闭'), status = el('p'), list = el('section');
  dialog.className = 'owner-tools hq-activity';
  dialog.setAttribute('aria-label', '项目活动大屏');
  close.onclick = () => dialog.close();
  status.setAttribute('role', 'status');
  const member = el('select'), task = el('select'), denied = el('button'), raw = el('button');
  const latest = el('button', '回到实时'), older = el('button', '更早记录');
  const members = new Map(), tasks = new Map();
  const clock = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'medium' });
  function options(select, label, values, key) {
    select.setAttribute('aria-label', label);
    select.append(new Option(label, ''));
    for (const [id, row] of values) select.append(new Option(`${cleanText(row[key])} · ${id}`, id));
  }
  let page, before, timer, generation = 0, ready = false, deniedOnly = false, verbose = false;
  function paint(previous) {
    if (!previous) {
      raw.textContent = verbose ? '切换到摘要' : '查看原始事件';
      denied.textContent = deniedOnly ? '仅拒绝：开' : '仅拒绝：关';
      denied.setAttribute('aria-pressed', String(deniedOnly));
    }
    if (older.disabled !== !page?.more) older.disabled = !page?.more;
    // A live page is a descending sequence: prepend the new prefix and
    // evict only the overflow. Resets and format changes start from scratch.
    const head = previous?.rows[0]?.seq;
    if (!head) list.replaceChildren();
    if (!page) return;
    if (!page.rows.length) list.append(el('p', '暂无匹配的活动'));
    const added = [];
    for (const e of page.rows) {
      if (head && e.seq <= head) break;
      const p = e.payload, mid = p.memberId || (p.intent === 'reply' ? p.senderMemberId : p.recipientMemberId) || p.actor?.id || e.actor?.id;
      const time = new Date(e.occurredAtMs);
      const meta = [`#${e.seq}`, Number.isFinite(+time) ? clock.format(time) : '时间未知', e.kind,
        members.get(mid)?.name, mid, tasks.get(p.taskId)?.title, p.taskId, e.eventId];
      added.push(el('small', cleanText(meta.filter(Boolean).join(' · '), 600)),
        verbose ? el('pre', safeJson(e)) : el('p', auditSummary(e, tasks)));
    }
    list.prepend(...added);
    while (list.children.length > PAGE * 2) list.removeChild(list.lastChild);
  }
  async function load() {
    const token = ++generation;
    const valid = () => dialog.open && generation === token;
    clearTimeout(timer);
    if (!page) status.textContent = '正在读取活动…';
    try {
      if (!ready) {
        const bundle = await rpc('swarm.get', { swarmId: id });
        if (!valid()) return;
        if (bundle.swarm.swarmId !== id) throw Error('项目不匹配');
        for (const m of bundle.members) members.set(m.memberId, m);
        for (const t of bundle.tasks) tasks.set(t.taskId, t);
        options(member, '全部成员', members, 'name');
        options(task, '全部任务', tasks, 'title');
        ready = true;
      }
      const next = await auditPage(rpc, { swarmId: id, deniedOnly,
        memberId: member.value || undefined, taskId: task.value || undefined }, page, before);
      if (!valid()) return;
      const previous = page;
      page = next;
      const label = `${before ? '历史 · 已停止跟随' : '实时 · 每秒更新'} · ${page.rows.length} 条`;
      if (status.textContent !== label) status.textContent = label;
      if (!previous || page.rows[0]?.seq !== previous.rows[0]?.seq) paint(previous);
      if (!before) timer = setTimeout(load, 1000);
      return;
    } catch (e) {
      if (!valid()) return;
      status.textContent = `活动连接中断，自动重试中：${cleanText(e.message)}`;
    }
    timer = setTimeout(load, 3000);
  }
  function reset(cursor) {
    before = cursor;
    page = null;
    paint();
    load();
  }
  member.onchange = task.onchange = latest.onclick = () => reset();
  denied.onclick = () => { deniedOnly = !deniedOnly; reset(); };
  raw.onclick = () => { verbose = !verbose; paint(); };
  older.onclick = () => reset(page.rows.at(-1).seq);
  dialog.onclose = () => { clearTimeout(timer); dialog.remove(); };
  dialog.append(close, el('h2', '项目活动大屏'), el('small', id), member, task, denied, raw, older, latest, status, list);
  document.body.append(dialog);
  dialog.showModal();
  reset();
}

// One scene-local modal. Async transitions disable all actions until completion;
// closing/navigating invalidates pending checks before they can dispatch a write.
export function managementPanel(title, live) {
  const dialog = el('dialog'), body = el('div'), error = el('p'), close = el('button', '关闭');
  dialog.className = 'owner-tools hq-panel';
  dialog.setAttribute('aria-label', title);
  error.setAttribute('role', 'alert');
  dialog.append(close, el('h2', title), error, body);
  document.body.append(dialog);
  close.onclick = () => dialog.close();
  dialog.onclose = () => dialog.remove();
  dialog.showModal();
  const active = () => dialog.open && live();
  async function run(fn) {
    if (body.inert) return;
    if (!active()) {
      error.textContent = '已断线或切换场景，请重新打开。';
      return;
    }
    error.textContent = '正在请求 Runtime…';
    body.inert = true;
    try {
      await fn();
      error.textContent = '';
    } catch (e) {
      error.textContent = `操作失败：${e.message}。若连接中断，请刷新核对结果后再操作。`;
    } finally {
      body.inert = false;
      if (!active()) {
        body.inert = true;
        error.textContent = '已断线或切换场景，请重新打开。';
      }
      dialog.scrollTop = 0;
    }
  }
  function button(label, fn) {
    const b = el('button', label);
    b.onclick = () => run(fn);
    return b;
  }
  return { body, active, button, run, show: (...nodes) => body.replaceChildren(...nodes) };
}

export function openConsole({ rpc, refresh, live, enter }, id, station) {
  const title = station?.task ? '项目白板 · 受控重试' : station?.approvals ? '审批桌' : '总裁室 · 项目控制台';
  const { body, active, button, run, show } = managementPanel(title, live);
  const p = text => el('p', text);
  const home = () => button('全部项目', overview);
  const visit = id => button('进入办公室', () => enter(id));
  async function overview() {
    const [{ swarms }, g, rt] = await Promise.all([rpc('swarm.list'), rpc('resource.status'), rpc('runtime.status')]);
    const local = g.localResources;
    show(button('刷新', overview), button('新建项目', create), el('h3', `全局资源 · ${swarms.length} 个项目`),
      p(`进程 ${rt.activeProcesses} · 租约 ${g.activeLeases}/${g.globalMaxConcurrency || '∞'} · 排队 ${g.queuedTasks}${g.globalCapacityReached ? ' · 并发已满' : ''}`));
    if (local) body.append(p([['CPU 核', local.cpuCores], ['内存 MB', local.memoryMb], ['GPU', local.gpuCount]]
      .map(([name, d]) => `${name} ${d.reserved}/${d.quota || '∞'}`).join(' · ') + (local.quotaLimited ? ' · 配额已满' : '')));
    for (const s of swarms) body.append(el('hr'), p(`${s.goal}\n${s.swarmId} · ${state(s)} · 已用 ¥${s.spentCny} / ${money(s.budgetCny)}`),
      button('管理与诊断', () => project(s.swarmId)), visit(s.swarmId));
  }
  function confirm(action, title, summary, back) {
    show(el('h3', `确认${title}？`), p(summary), p(`提交参数\n${action.reviewed ? safeJson(action.params) : json(action.params)}`),
      button('返回修改', back), button(`确认${title}`, async () => {
        // Never replay an ambiguous write (e.g. response lost after creation).
        show(home(), p('正在核对目标并提交，请勿重复操作。'));
        let result;
        try {
          result = await submit(action, rpc, active);
        } catch (e) {
          show(home(), p(`${title} · ${summary}`));
          if (action.target) body.append(button('重新读取项目', () => project(action.target.swarmId)));
          throw e;
        }
        refresh();
        const sid = action.target?.swarmId || result.swarmId;
        show(el('h3', `已提交：${title}`), p(`${sid} · ${result.state ? state(result) : result.status || money(result.budgetCny)}`),
          home(), button('查看项目', () => project(sid)), visit(sid));
        if (result.requiresSwarmResume) body.append(p('已增加一次机会，项目仍暂停，需手动恢复。'));
        if (result.swarmResumed) body.append(p('项目已自动恢复调度。'));
        if (result.workerAction) body.append(p('项目已启动，工作进程尚需独立授权启动；本面板不启动进程。'));
      }));
  }
  function create() {
    const goal = field('项目目标', 'textarea'), criteria = field('验收标准（一行一项）', 'textarea');
    const root = field('项目根目录（可选）'), base = field('基准引用（可选）'), template = field('模板 ID（留空自动推荐）');
    const edit = () => show(home(), el('h3', '新建项目'), goal, criteria, root, base, template, button('只读预览', async () => {
      const args = { goal: goal.value.trim(), acceptance: criteria.value.split('\n').map(s => s.trim()).filter(Boolean).map(text => ({ text })) };
      if (!args.goal) throw Error('请填写目标');
      for (const [k, input] of Object.entries({ projectRoot: root, baseRef: base, templateId: template }))
        if (input.value.trim()) args[k] = input.value.trim();
      const preview = await rpc('swarm.define', args);
      const mode = el('select'), amount = field('硬预算（元）', 'number');
      mode.setAttribute('aria-label', '权限模式');
      mode.add(new Option('请选择权限模式', ''));
      for (const [key, name] of Object.entries(modes)) mode.add(new Option(`${name} · ${key}`, key));
      const review = () => show(button('修改目标', edit), el('h3', '只读预览 · 尚未创建'),
        p(`团队：${preview.template?.roles?.map(r => r.role).join('、') || '需手动添加成员'}\n建议预算 ¥${preview.suggestedBudgetCny}`),
        p(preview.warnings.join('\n')), p(`目标、验收、限制与计划\n${json(preview.definition)}`),
        p('权限与硬预算须明确指定。不会额外授予工具权限、跳过审批或启动工作进程。'), mode, amount,
        button('创建并启动', () => confirm({ method: 'swarm.create', params: createArgs(preview.definition, mode.value, amount.value) },
          '创建并启动', '项目将进入运行态，可能开始调度并消耗预算。', review)));
      review();
    }));
    edit();
  }
  async function project(swarmId) {
    const scope = { swarmId };
    const [{ swarm: s, tasks }, b, c, { approvals }] = await Promise.all(
      ['swarm.get', 'budget.status', 'coordinator.status', 'approval.list'].map(method => rpc(method, scope)));
    if ([s, b, c].some(row => row.swarmId !== swarmId)) throw Error('项目不匹配');
    const summary = `${s.goal}\n${swarmId} · ${state(s)} · ${s.autonomy} · 已用 ¥${b.spentCny} / ${money(b.budgetCny)}`;
    const note = field('暂停或调整预算原因'), amount = field('新硬预算（元）', 'number');
    const review = (action, title) => confirm(action, title, summary, render);
    const activity = () => openActivity(rpc, swarmId);
    const render = () => {
      show(home(), button('刷新', () => project(swarmId)), visit(swarmId), button('活动大屏 · 审计', activity), el('h3', '项目诊断'), p(summary),
        p(`预留 ¥${b.reservedBudgetCny} · 剩余 ${b.remainingCny < 0 ? '不限额' : `¥${b.remainingCny}`} · 租约 ${c.activeLeases}/${s.maxConcurrency}\n待调度 ${c.pendingTasks} · 活跃 ${c.activeTasks} · 完成 ${c.completedTasks} · 失败或暂停 ${c.failedTasks}`),
        p([s.pauseReason, s.blockedReason, ...(s.pauseDetail?.exhaustedTaskIds || []),
          ...tasks.filter(t => ['blocked', 'failed', 'paused'].includes(t.status)).map(t => `${t.status} · ${t.title} · ${t.taskId}`)].filter(Boolean).join('\n')));
      if (!['completed', 'cancelled'].includes(s.state)) {
        body.append(note);
        if (s.state === 'running') body.append(button('暂停', () => review(projectAction(s, 'pause', note.value), '暂停')));
        if (['paused', 'pause_requested'].includes(s.state)) body.append(button('恢复', () => review(projectAction(s, 'resume'), '恢复调度')));
        body.append(button('取消项目', () => review(projectAction(s, 'cancel'), '取消项目并撤销租约（不可恢复）')),
          amount, button('调整预算', () => review(projectAction(s, 'setBudget', amount.value, note.value), '调整预算')));
      }
      approvalRows(s, approvals, render);
    };
    render();
  }
  function approvalRows(s, rows, render) {
      const approvals = rows.filter(a => a.swarmId === s.swarmId);
      body.append(el('h3', `审批中心 · ${approvals.length} 项`));
      for (const a of approvals) {
        const detail = `${s.swarmId} · ${a.kind} · ${a.status} · ${a.approvalId}\n申请人 ${cleanText(a.requestedBy) || '—'} · 任务 ${a.taskId || '—'}\n${safeJson(a.subject)}\n决定人 ${cleanText(a.decidedBy) || '—'} · 理由 ${cleanText(a.reason, 512) || '—'}`;
        body.append(p(detail));
        if (a.status !== 'pending') continue;
        const why = field('审批理由');
        body.append(why, ...[true, false].map(approved => {
          const label = approved ? '批准' : '拒绝';
          return button(label, () => confirm(approvalAction(s, a, approved, why.value), label, detail, render));
        }));
      }
  }
  async function desk() {
    const [{ swarm }, { approvals }] = await Promise.all(['swarm.get', 'approval.list'].map(method => rpc(method, { swarmId: id })));
    if (swarm.swarmId !== id) throw Error('项目不匹配');
    const render = () => {
      show(button('刷新审批', desk), p(`${cleanText(swarm.goal)} · ${id}`));
      approvalRows(swarm, approvals, render);
    };
    render();
  }
  function retry() {
    const { swarm, task } = station;
    const note = field('重试理由（请先修复失败原因）');
    const summary = `${id} · ${task.taskId} · ${cleanText(task.title)}\n已尝试 ${task.attempt} 次。仅增加一次机会，不重置费用或历史。因耗尽暂停的项目可能自动恢复调度并消耗预算。`;
    const render = () => show(p(summary), note, button('授权重试', () =>
      confirm(retryAction(swarm, task, note.value), '授权重试', summary, render)));
    render();
  }
  show(home());
  run(station?.task ? retry : station?.approvals ? desk : id ? () => project(id) : overview);
}
