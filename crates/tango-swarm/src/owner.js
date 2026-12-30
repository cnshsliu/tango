// Owner tools for both Dashboard and HQ. No credentials or authority of their own.
function scope(bundle) {
  const id = bundle.swarm.swarmId;
  if (!id || id === 'hq-preview' || bundle.owner?.memberId !== `owner:${id}`) throw Error('Owner unavailable');
  return id;
}

export function directArgs(bundle, recipientMemberId, kind, taskId, text) {
  const args = { swarmId: scope(bundle), recipientMemberId, kind, text: text.trim() };
  if (kind !== 'chat') {
    const task = bundle.tasks.find(t => t.taskId === taskId && t.assigneeMemberId === recipientMemberId);
    if (!task) throw Error('Select an assigned task · 请选择该成员的任务');
    args.taskId = taskId;
  }
  return args;
}

export function gestureArgs(bundle, lock, current) {
  const { swarmId, memberId, taskId, kind, idempotencyKey } = lock;
  if (!current || !taskId || !memberId || !idempotencyKey || !['reward','warning'].includes(kind) ||
      scope(bundle) !== swarmId || current.swarmId !== swarmId || current.memberId !== memberId ||
      current.taskId !== taskId || !bundle.tasks.some(t => t.taskId === taskId &&
        t.assigneeMemberId === memberId && ['assigned','in_progress'].includes(t.status))) {
    throw Error('成员或任务已变更');
  }
  return { swarmId, recipientMemberId: memberId, taskId, kind, idempotencyKey };
}

export function postArgs(bundle, kind, text, { threadId, version, memberIds, taskId }) {
  const args = { swarmId: scope(bundle), goalVersion: bundle.swarm.goalVersion, kind, text: text.trim() };
  if (kind === 'decision') return { ...args, threadId, expectedVersion: version };
  if (taskId) args.taskId = taskId;
  if (kind === 'meeting') args.memberIds = memberIds;
  return args;
}

export function handbackArgs(pack, outcome, note, editorClosed) {
  if (editorClosed !== true || pack.endedAtMs !== null) throw Error('Confirm all writers have stopped first.');
  const { swarmId, taskId, version } = pack;
  return { swarmId, taskId, version, editorClosed, outcome, note };
}

export function ownerRows(bundle, messages) {
  scope(bundle);
  const owner = bundle.owner.memberId;
  const replies = new Map(messages.filter(m => m.intent === 'reply' && m.recipientMemberId === owner)
    .map(m => [JSON.stringify([m.correlationId, m.senderMemberId]), m]));
  return messages.filter(m => m.senderMemberId === owner).sort((a,b) => b.createdAtMs - a.createdAtMs).map(m => {
    const r = replies.get(JSON.stringify([m.messageId, m.recipientMemberId]));
    return m.receipt === 'replied' && r
      ? { ...m, answer: r.payload.text } : m;
  });
}

function el(tag, text = '') {
  const item = document.createElement(tag);
  item.textContent = text;
  return item;
}
function button(label, fn) {
  const b = el('button', label);
  b.onclick = fn;
  return b;
}
function select(entries) {
  const s = el('select');
  for (const [value, label] of entries) s.add(new Option(label, value));
  return s;
}

// Freeze the audience, version and workspace while editing. Only receipt rows poll.
export function openOwner(rpc, refresh, bundle, { memberId, taskId, meeting = false, thread } = {}) {
  const swarmId = scope(bundle);
  const dialog = el('dialog'), controls = el('section'), log = el('section');
  dialog.className = 'owner-tools';
  const status = el('p'), warning = el('p');
  status.setAttribute('role', 'status');
  warning.setAttribute('role', 'alert');
  const names = new Map(bundle.members.map(m => [m.memberId, m.name]));
  const title = meeting ? '会议桌 · Discussions' : memberId ? `私聊 · ${names.get(memberId)}` : '人工工位 · Human desk';
  dialog.append(button('关闭 · Close', () => dialog.close()), el('h3', title),
    el('p', `${bundle.swarm.goal} · goal v${bundle.swarm.goalVersion}`), controls, status, warning, log);
  document.body.append(dialog);
  dialog.showModal();
  let busy = false, last, key, generation = 0;
  async function send(method, build) {
    if (busy || !dialog.open) return;
    busy = true;
    controls.inert = log.inert = true;
    try {
      const args = build();
      if (method.startsWith('message.')) {
        const signature = JSON.stringify(args);
        if (signature !== last) { key = crypto.randomUUID(); last = signature; }
        args.idempotencyKey = key;
      }
      status.textContent = 'Sending…';
      const result = await rpc(method, args);
      if (!dialog.open) return;
      last = null;
      status.textContent = `${method} · ${result.messageId || result.threadId || result.status || result.taskId} · Runtime accepted`;
      refresh();
      if (method.startsWith('message.')) {
        compose();
        receipts();
      } else loadTask(args.taskId);
    } catch (e) { status.textContent = `⚠ ${e.message}`; }
    finally { controls.inert = log.inert = busy = false; }
  }

  function compose(decision) {
    const draft = el('textarea');
    draft.rows = 4;
    draft.maxLength = meeting ? 2048 : 4096;
    draft.placeholder = '不要填写密钥 · Do not include secrets';
    const tasks = bundle.tasks.filter(t => meeting || (t.assigneeMemberId === memberId && ['assigned','in_progress','paused'].includes(t.status)));
    const topic = select([[ '', meeting ? '项目 · Project' : '选择任务 · Task' ], ...tasks.map(t => [t.taskId, `${t.title} · ${t.status}`])]);
    if (tasks.some(t => t.taskId === taskId)) topic.value = taskId;
    const people = el('div');
    controls.replaceChildren(el('p', '下次可用模型请求时投递，不代表审批 · Delivered on an eligible turn, not approval.'));
    if (decision) controls.append(el('strong', `同步原参会者 · ${decision.threadId} v${decision.version}`));
    else controls.append(topic);
    if (meeting && !decision) {
      people.append(el('p', '会议选择 2–8 人 · Broadcast goes to the whole project'));
      for (const m of bundle.members.filter(m => m.status !== 'stopped')) {
        const check = el('input'), label = el('label');
        check.type = 'checkbox'; check.value = m.memberId;
        label.append(check, `${m.name} · ${m.role} `);
        people.append(label);
      }
      controls.append(people);
    }
    controls.append(draft);
    const actions = meeting ? decision ? [['decision','同步决策 · Decision']] : [['meeting','发起会议 · Meeting'],['broadcast','全员广播 · Broadcast']]
      : [['chat','私聊 · Chat'],['supplement','补充 · Supplement'],['steer','纠偏并自动续跑 · Steer']];
    for (const [kind,label] of actions) controls.append(button(label, () => {
      if (kind === 'steer' && !confirm('请求中断此任务并自动续跑？ Interrupt this task and continue?')) return;
      if (kind === 'broadcast' && !confirm('向全项目广播？ Broadcast to all members?')) return;
      send(meeting ? 'message.discuss' : 'message.direct', () => meeting
        ? postArgs(bundle, kind, draft.value, decision || { taskId: topic.value, memberIds: [...people.querySelectorAll(':checked')].map(e => e.value) })
        : directArgs(bundle, memberId, kind, topic.value, draft.value));
    }));
    if (decision) controls.append(button('取消 · Cancel', () => compose()));
    if (memberId) controls.append(button('人工工位 · Task controls', () => openOwner(rpc, refresh, bundle, { taskId: topic.value })));
  }

  let polling = false;
  async function receipts() {
    polling = true;
    const epoch = ++generation;
    try {
      const { messages } = await rpc('message.list', { swarmId });
      if (!dialog.open || generation !== epoch) return;
      warning.textContent = '';
      const rows = ownerRows(bundle, messages).filter(m => meeting ? m.payload.threadId : !m.payload.threadId && m.recipientMemberId === memberId);
      const latest = new Map();
      for (const {payload:p} of rows) if (meeting) latest.set(p.threadId, Math.max(latest.get(p.threadId) || 0, p.version));
      const content = document.createDocumentFragment();
      content.append(el('h4', `回执 · Receipts (${rows.length})`));
      for (const m of rows) {
        const p = m.payload;
        const feedback = p.kind === 'reward' ? '奖励' : p.kind === 'warning' ? '警告' : '';
        const state = { queued:'已入队', delivered:'已投递，未确认消费', read:'已消费', replied:'已回复', expired:'已过期', rejected:'被拒绝' };
        const prefix = meeting ? `${p.threadId} v${p.version} · ` : feedback ?
          `${new Date(m.createdAtMs).toLocaleString()} · ${feedback} ×${p.count} · ${state[m.receipt] || m.status} · ${m.messageId}\n` : '';
        content.append(el('p', `${prefix}${p.kind} → ${names.get(m.recipientMemberId) || m.recipientMemberId} · ${m.receipt} · ${m.taskId || 'project'}\n${p.text}${m.answer ? `\n↳ ${m.answer}` : ''}`));
        if (meeting && latest.get(p.threadId) === p.version && p.goalVersion === bundle.swarm.goalVersion && p.version < 16) {
          latest.delete(p.threadId);
          content.append(button('记录决策 · Decision', () => {
            if (controls.querySelector('textarea').value && !confirm('放弃草稿？ Discard draft?')) return;
            compose(p); dialog.scrollTop = 0;
          }));
        }
      }
      log.replaceChildren(content);
    } catch (e) { if (epoch === generation) warning.textContent = `⚠ Receipts stale · ${e.message}`; }
    finally { if (epoch === generation) polling = false; }
  }

  async function loadTask(id) {
    const epoch = ++generation;
    log.replaceChildren();
    if (!id) return;
    const reload = button('刷新 · Reload', () => loadTask(id));
    try {
      const {task, humanHandoff:pack} = await rpc('task.get', { taskId:id });
      if (epoch !== generation || !dialog.open) return;
      if (task.swarmId !== swarmId) throw Error('Wrong project');
      const args = () => ({swarmId, taskId:id});
      log.append(el('p', `${task.status} · ${task.title} · ${id}`), reload);
      if (pack && pack.endedAtMs === null) {
        const details = el('details'), note = el('textarea'), label = el('label'), closed = el('input');
        details.append(el('summary', `交接包 · v${pack.version}`), el('pre', JSON.stringify(pack,null,2)));
        note.placeholder = '工作结果、剩余工作或计划 · Handback note';
        note.maxLength = 4000;
        closed.type = 'checkbox';
        label.append(closed, ' 已关闭编辑器并停止全部写入 · All writers stopped');
        log.append(el('p', pack.workspace), details, el('p', pack.workspaceKind === 'git' ? 'Commit on assigned branch before review' : 'Save report.md before review'), note, label);
        for (const [outcome,name] of [['review','提交复核'],['partial','部分交还'],['plan','交还计划'],['abandon','放弃并保持暂停']]) {
          log.append(button(`${name} · ${outcome}`, () => send('task.handback', () => handbackArgs(pack,outcome,note.value,closed.checked))));
        }
      } else if (task.status === 'paused') {
        log.append(el('p','暂停不代表写入者已退出 · Wait for writer exit.'),
          button('人工接管 · Take over', () => send('task.humanTakeover', args)),
          button('恢复 · Resume hold', () => send('task.resume', args)));
      } else if (['assigned','in_progress'].includes(task.status)) {
        log.append(button('暂停以接管 · Pause task', () => send('task.pause', args)));
      }
    } catch (e) { if (epoch === generation) log.replaceChildren(el('p',`⚠ ${e.message}`), reload); }
  }
  if (memberId || meeting) {
    compose(thread);
    receipts();
    const timer = setInterval(() => {
      if (dialog.open && !busy && !document.hidden && !polling) receipts();
    }, 3000);
    dialog.onclose = () => { clearInterval(timer); dialog.remove(); };
  } else {
    const picker = select([['','选择任务 · Task'], ...bundle.tasks.map(t => [t.taskId, t.title])]);
    picker.onchange = () => loadTask(picker.value);
    controls.append(picker);
    if (taskId) { picker.value = taskId; loadTask(picker.value); }
    dialog.onclose = () => dialog.remove();
  }
}
