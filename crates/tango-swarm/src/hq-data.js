// Pure data adapters for the local Swarm HQ view.
//
// No DOM, no framework, no dependencies. Every function takes plain JSON as
// returned by the swarm runtime RPCs (`swarm.list`, `swarm.get`, `audit.query`)
// and returns plain serialisable objects for the HQ renderer to consume.

const ONLINE_WINDOW_MS = 30_000; // default lease TTL; heartbeats arrive every ~5s
const EVIDENCE_WINDOW_MS = 120_000; // recent attributed activity is proof of work
const FUTURE_SKEW_MS = 5_000;
const MAX_LINES = 8;

const TERMINAL_TASK_STATUSES = new Set(['completed', 'cancelled']);
const WORKING_TASK_STATUSES = new Set(['assigned', 'in_progress']);
const TASK_RANK = {
  in_progress: 0,
  assigned: 1,
  blocked: 2,
  review: 3,
  rework: 4,
  paused: 5,
};

const SKIP_EVENT_KINDS = new Set([
  'lease.granted',
  'lease.renewed',
  'lease.pause_acknowledged',
  'lease.invalidated_on_restart',
  'lease.transferred',
  'action.intended',
  'task.quality_gates',
  'worker.writer_registered',
  'worker.writer_ended',
  'member.session_created',
  'member.session_revoked',
  'resource.pressure',
  'resource.quota_changed',
  'resource.concurrency_changed',
  'swarm.concurrency_changed',
  'swarm.attempts_changed',
  'task.attempts_changed',
  'task.budget_changed',
  'swarm.budget_changed',
  'runtime.epoch_changed',
  'archive.pruned',
  'archive.restored',
]);

const SWARM_STATE_LABELS = {
  created: '已创建',
  planning: '规划中',
  running: '运行中',
  paused: '已暂停',
  completed: '已完成',
  cancelled: '已取消',
  failed: '失败',
};

const TASK_STATUS_LABELS = {
  pending: '待调度',
  ready: '就绪',
  assigned: '已分配',
  in_progress: '进行中',
  blocked: '阻塞',
  review: '待审核',
  rework: '需返工',
  paused: '已暂停',
  completed: '已完成',
  cancelled: '已取消',
  failed: '失败',
};

const MEMBER_STATUS_LABELS = {
  idle: '空闲',
  busy: '忙碌',
  paused: '已暂停',
  stopped: '已停止',
};

const PAUSE_REASON_LABELS = {
  attempts_exhausted: '重试耗尽',
  budget_exhausted: '预算耗尽',
  pause_requested: '收到暂停请求',
  cooperative_pause: '协作暂停',
  pause_timeout: '暂停超时',
  user_paused: '手动暂停',
};

const RISK_LABELS = {
  low: '低风险',
  medium: '中风险',
  high: '高风险',
  irreversible: '不可逆风险',
};

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function asArray(value) {
  return Array.isArray(value) ? value : [];
}

function str(value) {
  return typeof value === 'string' ? value : '';
}

function num(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function eventsList(events) {
  if (Array.isArray(events)) return events;
  if (events && Array.isArray(events.events)) return events.events;
  return [];
}

function fresh(ms, now, windowMs) {
  if (ms === null) return false;
  const age = now - ms;
  return age >= -FUTURE_SKEW_MS && age <= windowMs;
}

function fmtClock(ms) {
  if (ms === null) return '#?';
  const date = new Date(ms);
  const pad = (value) => String(value).padStart(2, '0');
  return `${pad(date.getUTCHours())}:${pad(date.getUTCMinutes())}:${pad(date.getUTCSeconds())}Z`;
}

export function cleanText(value, max = 80) {
  if (typeof value !== 'string' && typeof value !== 'number') return '';
  let text = String(value)
    .replace(/[\u0000-\u001f\u007f]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  // Never let incidental credentials or absolute home paths leak into a line.
  text = text
    .replace(/\bBearer\s+[A-Za-z0-9._~+/-]+=*/gi, 'Bearer [已隐藏]')
    .replace(/\b(?:sk|pk|rk|ghp|gho|xox[baprs])[-_][A-Za-z0-9_-]{6,}\b/g, '[已隐藏]')
    .replace(
      /([\w-]*(?:token|secret|password|passwd|api[_-]?key|authorization|cookie|credential))["']?\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)/gi,
      '$1=[已隐藏]',
    )
    .replace(
      /\/Users\/[^\s"']+|\/home\/[^\s"']+|\/private\/[^\s"']+|\/var\/folders\/[^\s"']+/g,
      '[路径]',
    )
    .trim();
  const chars = Array.from(text);
  if (chars.length > max) return `${chars.slice(0, Math.max(0, max - 1)).join('')}…`;
  return text;
}

export function safeJson(value) {
  return JSON.stringify(value, (key, v) => {
    if (/token|secret|passw|api[_-]?key|authorization|cookie|credential|privateKey|sessionId|headers|environment|^env$/i.test(key)) return '[已隐藏]';
    return typeof v === 'string' ? cleanText(v, Infinity) : v;
  }, 2);
}

export function taskReport({ task, dependencies, attempts, deliverables }, tasks, events) {
  const deps = dependencies.map(id => {
    const dep = tasks.find(t => t.taskId === id);
    return dep ? `${cleanText(dep.title)}（${taskStatusLabel(dep.status)}）` : id;
  });
  const updates = events.filter(({ kind, payload: p }) => p?.swarmId === task.swarmId && p.taskId === task.taskId &&
    ['task.progress', 'task.blocked', 'task.failed'].includes(kind)).slice(-8).map(({ kind, payload: p }) =>
      `${kind === 'task.failed' ? '失败' : kind === 'task.blocked' ? '受阻' : '进度'}：${cleanText(p.reason || p.message || p.stage, 240)}`);
  return [`依赖：${deps.join('、') || '无'}`, ...updates,
    `执行记录 · ${attempts.length} 次`, ...attempts.map(a =>
      `#${a.attempt} ${cleanText(a.memberId)} ${cleanText(a.model)} ${cleanText(a.result) || '执行中'} ${cleanText(a.evidence?.reason || a.reason, 300)}`),
    `交付物 · ${deliverables.length} 项`, ...deliverables.map(d =>
      `${cleanText(d.kind)} ${cleanText(d.deliverableId)} · ${cleanText(d.summary, 300)}`)].join('\n');
}

export function computerReport(swarmId, m, actions) {
  const rows = actions.filter(a => a.swarmId === swarmId && a.actor === m.memberId).slice(-20).reverse();
  return [`模型 ${cleanText(m.model) || '未指定'} · 累计费用 ${money(m.spentCny) || '—'}`,
    `执行：${cleanText(m.task?.title) || '当前没有分配任务'}`, ...m.lines,
    `允许工具：${asArray(m.allowedTools).map(t => cleanText(t)).join('、') || '未列出'}`,
    '近期工具与动作（最多 20 条）', ...rows.map(a => `${cleanText(a.actionKind)} · ${cleanText(a.state)} · ${cleanText(a.taskId)}`),
    rows.length ? '' : '暂无动作记录'].join('\n');
}

function money(value) {
  const amount = num(value);
  return amount === null ? '' : `¥${amount.toFixed(2)}`;
}

function stateLabel(state) {
  return SWARM_STATE_LABELS[state] || state || '未知';
}

export function taskStatusLabel(status) {
  return TASK_STATUS_LABELS[status] || status || '未知';
}

function memberStatusLabel(status) {
  return MEMBER_STATUS_LABELS[status] || status || '未知';
}

function pauseReasonLabel(reason) {
  return PAUSE_REASON_LABELS[reason] || (reason ? cleanText(reason, 24) : '');
}

function taskExhausted(task) {
  if (!isObject(task)) return false;
  if (!['paused', 'blocked', 'failed'].includes(task.status)) return false;
  const attempt = num(task.attempt);
  const max = num(task.maxAttempts);
  return attempt !== null && max !== null && max > 0 && attempt >= max;
}

function memberName(member) {
  if (!isObject(member)) return '';
  return (
    cleanText(str(member.name), 24) ||
    cleanText(str(member.role), 24) ||
    cleanText(str(member.memberId), 24)
  );
}

function shortLabel(value, max = 14) {
  const text = cleanText(value, max);
  return text || '未命名';
}

function canUseHistoricalAssignment(kind) {
  return (
    kind.startsWith('task.') ||
    kind.startsWith('model.') ||
    kind.startsWith('cost.') ||
    kind.startsWith('deliverable.') ||
    kind.startsWith('integration.') ||
    kind.startsWith('acceptance.') ||
    kind.startsWith('dispute.') ||
    kind === 'budget.exhausted' ||
    kind === 'swarm.budget_exhausted'
  );
}

function isEvidenceKind(kind) {
  // Scheduler assignments and lease renewals alone are not proof of work.
  return [
    'task.progress',
    'model.request_dispatched',
    'model.request_completed',
    'deliverable.added',
    'agent.called',
  ].includes(kind);
}

function explicitMemberIds(event, memberIdSet) {
  const payload = isObject(event.payload) ? event.payload : {};
  const kind = str(event.kind);
  const found = new Set();
  const add = (value) => {
    if (typeof value === 'string' && memberIdSet.has(value)) found.add(value);
  };

  if (kind === 'task.takeover') {
    add(payload.toMemberId);
    add(payload.fromMemberId);
  } else if (kind === 'handoff.created') {
    add(payload.fromMemberId);
  } else if (kind === 'handoff.acknowledged') {
    add(payload.memberId);
  } else if (kind === 'message.sent') {
    add(payload.senderMemberId);
  } else if (kind === 'message.delivered') {
    add(payload.recipientMemberId);
  } else if (kind === 'approval.decided') {
    add(payload.decidedBy);
  } else if (kind === 'approval.requested') {
    add(payload.requestedBy);
  } else {
    add(payload.memberId);
    add(payload.reviewerMemberId);
    add(payload.reviewedBy);
    add(payload.evaluatedBy);
    add(payload.updatedBy);
    add(payload.authorMemberId);
    add(payload.collectedBy);
    add(payload.fromMemberId);
    add(payload.toMemberId);
    if (isObject(event.actor) && event.actor.kind === 'member') add(event.actor.id);
  }
  return found;
}

function pickMemberTask(memberId, tasks, assignmentTimes) {
  let best = null;
  let bestRank = Infinity;
  let bestTime = -Infinity;
  let bestIndex = Infinity;

  tasks.forEach((task, index) => {
    if (!isObject(task)) return;
    if (task.assigneeMemberId !== memberId) return;
    if (TERMINAL_TASK_STATUSES.has(task.status)) return;
    const rank = task.status in TASK_RANK ? TASK_RANK[task.status] : 6;
    const assignedAt = assignmentTimes.get(task.taskId) ?? -Infinity;
    const better =
      rank < bestRank ||
      (rank === bestRank && (assignedAt > bestTime || (assignedAt === bestTime && index < bestIndex)));
    if (better) {
      best = task;
      bestRank = rank;
      bestTime = assignedAt;
      bestIndex = index;
    }
  });
  return best;
}

export function auditSummary(event, taskById = new Map()) {
  const p = event.payload || {};
  const labels = {
    'agent.denied': '代理调用被拒绝', 'swarm.pause_requested': '已请求暂停',
    'swarm.pause_timeout': '暂停超时', 'swarm.created': '已创建项目', 'swarm.started': '项目启动',
    'task.created': '已创建任务', 'action.intended': '准备执行动作', 'lease.renewed': '租约续期',
    'member.heartbeat': '成员心跳', 'lease.pause_acknowledged': '已确认暂停',
  };
  const title = labels[event.kind] || describeEvent(event, p.memberId, {
    taskById, finishedActions: new Set(), modelCostKeys: new Set(),
  }) || `项目事件 · ${event.kind}`;
  const parts = [title, p.actionKind || p.action, p.rule, p.code];
  if (event.kind === 'agent.denied') parts.push(p.message);
  for (const [key, label] of Object.entries({ source: '来源', transport: '通道', requestedBy: '发起人',
    reason: '原因', blockedReason: '阻塞', cascadedFrom: '级联自', pauseId: '暂停 ID',
    messageId: '消息 ID', actionId: '动作 ID', approvalId: '审批 ID', leaseId: '租约 ID', correlationId: '关联 ID' })) {
    if (p[key]) parts.push(`${label}：${cleanText(p[key], 512)}`);
  }
  if (Array.isArray(p.exhaustedTaskIds)) parts.push(`耗尽任务：${p.exhaustedTaskIds.join('、')}`);
  return cleanText(parts.filter(Boolean).join(' · '), 1600);
}

function describeEvent(event, memberId, ctx) {
  const payload = isObject(event.payload) ? event.payload : {};
  const kind = str(event.kind);
  if (!kind) return null;
  if (SKIP_EVENT_KINDS.has(kind)) return null;
  if (kind.startsWith('secret.') || kind.startsWith('template.') || kind.startsWith('team.')) {
    return null;
  }

  const task =
    payload.taskId && ctx.taskById.has(payload.taskId) ? ctx.taskById.get(payload.taskId) : null;
  const title = task ? shortLabel(task.title || task.taskId, 18) : '';
  const taskLabel = title ? `任务「${title}」` : '任务';

  switch (kind) {
    case 'task.assigned': {
      const attempt = num(payload.attempt);
      return `接手${taskLabel}${attempt !== null ? ` · 第 ${attempt} 次尝试` : ''}`;
    }
    case 'task.progress': {
      const message = cleanText(payload.message, 80);
      const stage = payload.stage === 'started' ? '开始执行' : '更新进展';
      return `${taskLabel}${stage}${message ? `：${message}` : ''}`;
    }
    case 'task.blocked': {
      const message = cleanText(payload.message, 70);
      return `${taskLabel}受阻${message ? `：${message}` : ''}`;
    }
    case 'task.review_required':
      return `${taskLabel}提交审核`;
    case 'task.reviewed':
      return `审核通过${title ? ` · ${taskLabel}` : ''}`;
    case 'task.rework_required':
      return `要求返工${title ? ` · ${taskLabel}` : ''}`;
    case 'task.completed':
      return `${taskLabel}完成`;
    case 'task.failed': {
      const reason = cleanText(payload.reason, 70);
      return `${taskLabel}失败${reason ? `：${reason}` : ''}`;
    }
    case 'task.attempts_exhausted': {
      const attempts = num(payload.attempts);
      const max = num(payload.maxAttempts);
      const detail = attempts !== null && max !== null ? `（${attempts}/${max}）` : '';
      return `${taskLabel}重试耗尽${detail}`;
    }
    case 'task.retry': {
      const reason = cleanText(payload.reason, 50);
      return `${taskLabel}获准重试${reason ? `：${reason}` : ''}`;
    }
    case 'task.stalled': {
      const stalledMs = num(payload.stalledForMs);
      const minutes = stalledMs !== null ? Math.max(1, Math.round(stalledMs / 60_000)) : null;
      return `${taskLabel}停滞${minutes !== null ? ` ${minutes} 分钟` : ''}无新进展`;
    }
    case 'task.stalled_escalated':
      return `${taskLabel}停滞升级，需要介入`;
    case 'task.takeover':
      return payload.toMemberId === memberId
        ? `接管${taskLabel}`
        : `任务被接管${title ? ` · ${taskLabel}` : ''}`;
    case 'task.released':
      return `${taskLabel}已释放`;
    case 'task.cancelled':
      return `${taskLabel}已取消`;
    case 'task.paused':
      return `${taskLabel}暂停`;
    case 'task.unblocked':
      return `${taskLabel}解除阻塞`;
    case 'task.capability_revoked':
      return `${taskLabel}权限收回，已中断`;
    case 'task.budget_exhausted':
      return `${taskLabel}预算耗尽`;
    case 'task.dispatch_waiting':
      return `${taskLabel}等待调度`;
    case 'model.request_dispatched': {
      if (payload.actionId && ctx.finishedActions.has(payload.actionId)) return null;
      const model = cleanText(payload.model, 32) || '模型';
      return `请求模型 ${model}`;
    }
    case 'model.request_completed': {
      const model = cleanText(payload.model, 32) || '模型';
      const status = num(payload.status);
      const cost = money(payload.costCny);
      const input = num(payload.inputTokens);
      const output = num(payload.outputTokens);
      const tokens = input !== null || output !== null ? `${(input ?? 0) + (output ?? 0)} tokens` : '';
      if (status !== null && (status < 200 || status >= 300)) {
        return `模型 ${model} 返回 HTTP ${status}（错误）${cost ? ` · ${cost}` : ''}`;
      }
      const extras = [tokens, cost].filter(Boolean).join(' · ');
      return `调用 ${model} 完成${extras ? ` · ${extras}` : ''}`;
    }
    case 'model.request_failed': {
      const model = cleanText(payload.model, 32) || '模型';
      const status = num(payload.status);
      const reason = cleanText(payload.error || payload.reason || payload.message, 40);
      const extras = [status !== null ? `HTTP ${status}` : '', reason].filter(Boolean).join(' · ');
      return `调用 ${model} 失败${extras ? ` · ${extras}` : ''}`;
    }
    case 'cost.recorded': {
      if (
        payload.kind === 'model' &&
        payload.memberId &&
        ctx.modelCostKeys.has(`${payload.memberId}|${payload.taskId ?? ''}`)
      ) {
        return null;
      }
      const amount = money(payload.amountCny ?? payload.costCny);
      const kindLabel =
        payload.kind === 'model'
          ? '模型'
          : payload.kind === 'tool'
            ? '工具'
            : cleanText(payload.kind, 16);
      if (!amount && !kindLabel) return null;
      return `费用 ${amount}${kindLabel ? `（${kindLabel}）` : ''}`.trim();
    }
    case 'deliverable.added': {
      const deliverableKind = cleanText(payload.kind, 24);
      return `提交交付物${deliverableKind ? `（${deliverableKind}）` : ''}`;
    }
    case 'approval.requested': {
      const approvalKind = cleanText(payload.kind, 32);
      return `申请审批${approvalKind ? `：${approvalKind}` : ''}`;
    }
    case 'approval.decided': {
      const verdict =
        payload.approved === true
          ? '通过'
          : payload.approved === false
            ? '驳回'
            : cleanText(payload.status, 12) || '已决定';
      return `审批${verdict}`;
    }
    case 'handoff.created':
      return `发起任务交接${title ? ` · ${taskLabel}` : ''}`;
    case 'handoff.acknowledged':
      return `确认任务交接${title ? ` · ${taskLabel}` : ''}`;
    case 'acceptance.updated': {
      const criterion = cleanText(payload.criterionId, 24);
      const status = cleanText(payload.status, 16);
      return `更新验收${criterion ? ` ${criterion}` : ''}${status ? ` → ${status}` : ''}`;
    }
    case 'acceptance.invalidated': {
      const reason = cleanText(payload.reason, 30);
      return `验收结果失效${reason ? `：${reason}` : ''}`;
    }
    case 'member.added': {
      const role = cleanText(payload.role, 16);
      return `加入蜂群${role ? `（${role}）` : ''}`;
    }
    case 'member.attached':
      return '接入会话';
    case 'member.grants_changed':
      return '权限变更';
    case 'member.status_changed':
      return `状态变为 ${memberStatusLabel(str(payload.status))}`;
    case 'member.heartbeat_lost': {
      const ageMs = num(payload.heartbeatAgeMs);
      const seconds = ageMs !== null ? Math.max(1, Math.round(ageMs / 1000)) : null;
      return `心跳丢失${seconds !== null ? `（${seconds} 秒无响应）` : ''}`;
    }
    case 'lease.expired':
      return `${taskLabel}租约过期`;
    case 'lease.granted':
    case 'lease.renewed':
      return `${taskLabel}租约更新`;
    case 'budget.exhausted':
    case 'swarm.budget_exhausted':
      return '预算耗尽（错误）';
    case 'swarm.paused': {
      const reason = pauseReasonLabel(str(payload.reason));
      return `蜂群暂停${reason ? `：${reason}` : ''}`;
    }
    case 'swarm.resumed':
      return '蜂群恢复运行';
    case 'swarm.completed':
      return '蜂群完成';
    case 'swarm.cancelled':
      return '蜂群取消';
    case 'swarm.goal_updated': {
      const reason = cleanText(payload.reason, 40);
      return `目标更新${reason ? `：${reason}` : ''}`;
    }
    case 'swarm.planned':
      return '计划已更新';
    case 'integration.queued':
      return `${taskLabel}进入集成队列`;
    case 'action.denied':
      return '动作被拒绝（错误）';
    case 'action.updated':
      return '动作状态更新';
    case 'agent.called': {
      const action = cleanText(payload.action, 24);
      return `调用代理能力${action ? `：${action}` : ''}`;
    }
    case 'dispute.opened':
      return '提出争议';
    case 'dispute.resolved':
      return '争议已解决';
    case 'dispute.reopened':
      return '争议重新打开';
    case 'dispute.evidence_added':
      return '补充争议证据';
    case 'dispute.negotiated':
      return '争议协商更新';
    case 'message.read': return 'Owner 消息已消费';
    case 'message.merged':
    case 'message.sent': {
      if (payload.kind === 'reward' || payload.kind === 'warning') {
        return `Owner ${payload.kind === 'reward' ? '奖励' : '警告'} ×${payload.count || 1} · ${kind === 'message.merged' ? '已合并' : '已入队'}`;
      }
      if (payload.intent === 'reply' && payload.correlationId) return '成员回复';
      const intent = cleanText(payload.intent, 20);
      return `发送消息${intent ? `（${intent}）` : ''}`;
    }
    case 'message.delivered':
      return '收到消息';
    default: {
      if (kind === 'cost.recorded') return null;
      const readable = kind.replace(/[._]/g, ' ');
      const reason = cleanText(payload.reason, 40);
      return reason ? `${readable}：${reason}` : readable;
    }
  }
}

/**
 * Decorate `swarm.get` members with live status and human-readable activity.
 *
 * @param {object} bundle result of `swarm.get` ({swarm, members, tasks, acceptanceStates})
 * @param {Array<object>} events result of `audit.query` (`events`, ascending by time)
 * @param {number} now current epoch milliseconds
 * @returns {Array<object>} members with original fields plus online, active, task, lines
 */
export function team(bundle, events, now = Date.now()) {
  const safeBundle = isObject(bundle) ? bundle : {};
  const swarm = isObject(safeBundle.swarm) ? safeBundle.swarm : {};
  const swarmId = str(swarm.swarmId);
  const members = asArray(safeBundle.members).filter(isObject);
  const tasks = asArray(safeBundle.tasks).filter(isObject);
  const nowMs = num(now) ?? Date.now();

  const memberIdSet = new Set(members.map((m) => str(m.memberId)).filter(Boolean));
  const taskById = new Map();
  for (const task of tasks) {
    const taskId = str(task.taskId);
    if (taskId) taskById.set(taskId, task);
  }

  // Strictly this swarm only: an event must carry this swarmId in its payload.
  const scoped = swarmId
    ? eventsList(events)
        .filter(
          (event) => isObject(event) && isObject(event.payload) && event.payload.swarmId === swarmId,
        )
        .slice()
        .sort((a, b) => {
          const at = num(a.occurredAtMs) ?? 0;
          const bt = num(b.occurredAtMs) ?? 0;
          if (at !== bt) return at - bt;
          return (num(a.seq) ?? 0) - (num(b.seq) ?? 0);
        })
    : [];

  const finishedActions = new Set();
  const modelCostKeys = new Set();
  const taskIdsWithAssignmentEvents = new Set();

  for (const event of scoped) {
    const payload = event.payload;
    const kind = str(event.kind);
    const actionId = str(payload.actionId);
    if ((kind === 'model.request_completed' || kind === 'model.request_failed') && actionId) {
      finishedActions.add(actionId);
    }
    if (kind === 'model.request_completed' && num(payload.costCny) !== null && payload.memberId) {
      modelCostKeys.add(`${payload.memberId}|${payload.taskId ?? ''}`);
    }
    if (['task.assigned', 'task.takeover', 'lease.transferred'].includes(kind) && str(payload.taskId)) {
      taskIdsWithAssignmentEvents.add(payload.taskId);
    }
  }

  // Historical task assignment map: explicit `task.assigned` events drive it;
  // only tasks with no assignment event in the log fall back to the snapshot.
  const currentAssignee = new Map();
  for (const task of tasks) {
    const taskId = str(task.taskId);
    if (taskId && !taskIdsWithAssignmentEvents.has(taskId) && str(task.assigneeMemberId)) {
      currentAssignee.set(taskId, task.assigneeMemberId);
    }
  }
  const assignmentTimes = new Map();
  const lastEvidenceMs = new Map();
  const rawLines = new Map();

  const ctx = { taskById, finishedActions, modelCostKeys };

  for (const event of scoped) {
    const payload = event.payload;
    const kind = str(event.kind);
    const occurredAtMs = num(event.occurredAtMs);

    const owner =
      kind === 'task.assigned'
        ? payload.memberId
        : kind === 'task.takeover' || kind === 'lease.transferred'
          ? payload.toMemberId
          : null;
    if (str(payload.taskId) && str(owner)) {
      currentAssignee.set(payload.taskId, owner);
      if (occurredAtMs !== null) assignmentTimes.set(payload.taskId, occurredAtMs);
    }

    const attributed = explicitMemberIds(event, memberIdSet);
    if (attributed.size === 0 && str(payload.taskId) && canUseHistoricalAssignment(kind)) {
      const candidate = currentAssignee.get(payload.taskId);
      if (candidate && memberIdSet.has(candidate)) attributed.add(candidate);
    }
    if (attributed.size === 0) continue;

    for (const memberId of attributed) {
      if (isEvidenceKind(kind) && occurredAtMs !== null) {
        const key = JSON.stringify([memberId, payload.taskId]);
        const previous = lastEvidenceMs.get(key);
        if (previous === undefined || occurredAtMs > previous) {
          lastEvidenceMs.set(key, occurredAtMs);
        }
      }
      const text = describeEvent(event, memberId, ctx);
      if (!text) continue;
      if (!rawLines.has(memberId)) rawLines.set(memberId, []);
      rawLines.get(memberId).push({
        at: occurredAtMs,
        seq: num(event.seq),
        text,
      });
    }
  }

  return members.map((member) => {
    const memberId = str(member.memberId);
    const task = memberId ? pickMemberTask(memberId, tasks, assignmentTimes) : null;
    const online = fresh(num(member.lastHeartbeatMs), nowMs, ONLINE_WINDOW_MS);
    const statusStopped = member.status === 'paused' || member.status === 'stopped';
    const evidenceAt = lastEvidenceMs.get(JSON.stringify([memberId, task?.taskId])) ?? null;
    const evidenceRecent = fresh(evidenceAt, nowMs, EVIDENCE_WINDOW_MS);
    const active =
      Boolean(task) &&
      WORKING_TASK_STATUSES.has(task.status) &&
      !statusStopped &&
      (online || evidenceRecent);

    const lines = asArray(rawLines.get(memberId))
      .slice()
      .sort((a, b) => {
        const atA = a.at ?? -Infinity;
        const atB = b.at ?? -Infinity;
        if (atA !== atB) return atB - atA;
        return (b.seq ?? -Infinity) - (a.seq ?? -Infinity);
      })
      .slice(0, MAX_LINES)
      .map((entry) => `${fmtClock(entry.at)}  ${entry.text}`);

    return {
      ...member,
      online,
      active,
      // A heartbeat can keep the task report active, but cannot animate a desk.
      motionUntil: active && online && evidenceRecent && member.status === 'busy' &&
        swarm.state === 'running' && task.status === 'in_progress' &&
        evidenceAt >= (assignmentTimes.get(task.taskId) ?? 0) ? Math.min(evidenceAt, nowMs) + 8000 : 0,
      task,
      lines,
    };
  });
}

function normalizeSwarms(swarms) {
  if (Array.isArray(swarms)) return swarms.filter(isObject);
  if (isObject(swarms) && Array.isArray(swarms.swarms)) {
    return swarms.swarms.filter(isObject);
  }
  return [];
}

function getBundle(bundles, swarmId) {
  if (bundles instanceof Map) {
    const found = bundles.get(swarmId);
    return isObject(found) ? found : null;
  }
  if (isObject(bundles)) {
    const found = bundles[swarmId];
    return isObject(found) ? found : null;
  }
  return null;
}

function memberIssues(view) {
  const issues = [];
  if (!isObject(view)) return issues;
  if (view.status === 'paused' || view.status === 'stopped') {
    issues.push(`状态${memberStatusLabel(view.status)}`);
  }
  if (isObject(view.task)) {
    if (view.task.status === 'blocked') issues.push('任务受阻');
    else if (WORKING_TASK_STATUSES.has(view.task.status) && !view.online) {
      issues.push('离线但任务未结束');
    }
    if (taskExhausted(view.task)) issues.push('尝试次数耗尽');
  }
  return issues;
}

function taskIssues(task) {
  const issues = [];
  if (!isObject(task)) return issues;
  if (task.status === 'failed' || task.status === 'blocked' || task.status === 'paused') {
    issues.push(taskStatusLabel(task.status));
  }
  if (taskExhausted(task)) issues.push('尝试次数耗尽');
  return issues;
}

function heartbeatText(view, now) {
  const last = num(view.lastHeartbeatMs);
  if (last === null) return '无心跳';
  const age = Math.max(0, now - last);
  if (age < 1000) return '心跳刚刚';
  if (age < 60_000) return `心跳 ${Math.round(age / 1000)} 秒前`;
  if (age < 3_600_000) return `心跳 ${Math.round(age / 60_000)} 分钟前`;
  return `心跳 ${Math.round(age / 3_600_000)} 小时前`;
}

function taskBrief(task) {
  if (!isObject(task)) return '';
  return `${taskStatusLabel(task.status)}·${shortLabel(task.title || task.taskId, 14)}`;
}

/**
 * Build the HQ navigation destination list.
 *
 * @param {Array<object>|{swarms: Array<object>}} swarms result of `swarm.list`
 * @param {Map<string, object>} bundles Map<swarmId, swarm.get result>
 * @param {number} now current epoch milliseconds
 * @returns {Array<{label: string, detail: string, path: string, alert: boolean}>}
 */
export function destinations(swarms, bundles, now = Date.now()) {
  const nowMs = num(now) ?? Date.now();
  const swarmList = normalizeSwarms(swarms);
  const entries = [];
  const infos = [];

  for (const summary of swarmList) {
    const sid = str(summary.swarmId);
    if (!sid) continue;
    const bundle = getBundle(bundles, sid);
    const detailSwarm = bundle && isObject(bundle.swarm) ? bundle.swarm : null;
    const sw = { ...summary, ...(detailSwarm || {}) };
    const base = `/hq/swarm/${encodeURIComponent(sid)}`;
    const name = shortLabel(sw.goal || sid, 14);
    const state = str(sw.state);
    const rawPauseReason = str(sw.pauseReason);
    const pauseReason = pauseReasonLabel(rawPauseReason);
    const members = bundle ? team(bundle, [], nowMs) : [];
    const tasks = asArray(bundle?.tasks).filter(isObject);
    const memberById = new Map(members.map((m) => [str(m.memberId), m]));
    const acceptance = asArray(bundle?.acceptanceStates).filter(isObject);

    const stateText =
      state === 'paused' ? `已暂停${pauseReason ? `（${pauseReason}）` : ''}` : stateLabel(state);

    const anomalies = [];
    let alert = state === 'paused' || state === 'failed';

    if (state !== 'paused' && str(sw.blockedReason)) {
      anomalies.push(`阻塞：${cleanText(sw.blockedReason, 30)}`);
      alert = true;
    }

    const budget = num(sw.budgetCny);
    const spent = num(sw.spentCny);
    if (budget !== null && budget > 0 && spent !== null && spent >= budget - 1e-9) {
      anomalies.push('预算耗尽');
      alert = true;
    }

    const badTasks = tasks.filter((task) => taskIssues(task).length > 0);
    if (badTasks.length > 0) {
      anomalies.push(`${badTasks.length} 个任务异常`);
      alert = true;
    }

    const badAcceptance = acceptance.filter(
      (item) => item.status === 'failed' || item.status === 'blocked',
    );
    if (badAcceptance.length > 0) {
      anomalies.push(`${badAcceptance.length} 项验收异常`);
      alert = true;
    }

    const memberProblemIds = [];
    for (const view of members) {
      const issues = memberIssues(view);
      if (issues.length > 0) {
        memberProblemIds.push(str(view.memberId));
        alert = true;
      }
    }
    if (memberProblemIds.length > 0) {
      anomalies.push(`${memberProblemIds.length} 名成员异常`);
    }

    const counts = [];
    if (members.length > 0) counts.push(`${members.length} 成员`);
    if (tasks.length > 0) counts.push(`${tasks.length} 任务`);
    if (budget !== null) {
      counts.push(`${money(spent ?? 0)}/${budget > 0 ? money(budget) : '∞'}`);
    }
    const projectDetail =
      [stateText, ...counts].join(' · ') +
      (anomalies.length > 0 ? ` · 异常：${anomalies.join('，')}` : '');

    entries.push({
      label: `项目·${name}`,
      detail: projectDetail,
      path: base,
      alert,
    });

    // Whiteboard: task flow + acceptance state for the swarm.
    const taskCounts = new Map();
    for (const task of tasks) {
      const key = taskStatusLabel(task.status);
      taskCounts.set(key, (taskCounts.get(key) || 0) + 1);
    }
    const boardParts = [];
    if (tasks.length === 0) boardParts.push('暂无任务');
    else {
      boardParts.push(`任务 ${tasks.length}`);
      for (const status of [
        'in_progress',
        'assigned',
        'review',
        'rework',
        'blocked',
        'paused',
        'completed',
      ]) {
        const count = taskCounts.get(taskStatusLabel(status));
        if (count) boardParts.push(`${taskStatusLabel(status)} ${count}`);
      }
      for (const [label, count] of taskCounts) {
        if (
          !['in_progress', 'assigned', 'review', 'rework', 'blocked', 'paused', 'completed'].some(
            (s) => taskStatusLabel(s) === label,
          )
        ) {
          boardParts.push(`${label} ${count}`);
        }
      }
    }
    if (acceptance.length > 0) {
      const settled = acceptance.filter((item) => item.status === 'satisfied').length;
      boardParts.push(`验收 ${settled}/${acceptance.length}`);
    }
    const boardIssues = [];
    if (badTasks.length > 0) boardIssues.push(`${badTasks.length} 个任务异常`);
    if (badAcceptance.length > 0) boardIssues.push(`${badAcceptance.length} 项验收异常`);
    entries.push({
      label: `白板·${name}`,
      detail:
        boardParts.join(' · ') + (boardIssues.length > 0 ? ` · 异常：${boardIssues.join('，')}` : ''),
      path: `${base}/board`,
      alert: state === 'paused' || boardIssues.length > 0,
    });

    for (const view of members) {
      const mid = str(view.memberId);
      if (!mid) continue;
      const display = memberName(view) || cleanText(mid, 12);
      const issues = memberIssues(view);
      const agentParts = [
        cleanText(str(view.role), 20) || '成员',
        memberStatusLabel(view.status),
        view.online ? '在线' : '离线',
        view.active ? '忙碌' : '空闲',
      ];
      if (view.task) agentParts.push(`任务：${taskBrief(view.task)}`);
      entries.push({
        label: `成员·${display}`,
        detail: agentParts.join(' · ') + (issues.length > 0 ? ` · 异常：${issues.join('，')}` : ''),
        path: `${base}/agent/${encodeURIComponent(mid)}`,
        alert: issues.length > 0,
      });

      const screenParts = [
        view.online ? '在线' : '离线',
        heartbeatText(view, nowMs),
        view.active ? '工作中有动作' : '无动作',
      ];
      if (view.task) screenParts.push(`任务：${taskBrief(view.task)}`);
      else screenParts.push('无任务');
      entries.push({
        label: `电脑·${display}`,
        detail: screenParts.join(' · ') + (issues.length > 0 ? ` · 异常：${issues.join('，')}` : ''),
        path: `${base}/screen/${encodeURIComponent(mid)}`,
        alert: issues.length > 0,
      });
    }

    for (const task of tasks) {
      const tid = str(task.taskId);
      if (!tid) continue;
      const issues = taskIssues(task);
      const extraIssues = issues.filter((issue) => issue !== taskStatusLabel(task.status));
      const owner = str(task.assigneeMemberId);
      const ownerView = owner ? memberById.get(owner) : null;
      const ownerLabel = ownerView
        ? memberName(ownerView) || cleanText(owner, 12)
        : cleanText(owner, 12);
      const parts = [taskStatusLabel(task.status)];
      if (ownerLabel) parts.push(`负责人 ${ownerLabel}`);
      const attempt = num(task.attempt);
      const maxAttempts = num(task.maxAttempts);
      if (attempt !== null && attempt > 0) {
        parts.push(
          maxAttempts !== null && maxAttempts > 0
            ? `第 ${attempt}/${maxAttempts} 次`
            : `第 ${attempt} 次`,
        );
      }
      const risk = str(task.risk);
      if (risk) parts.push(RISK_LABELS[risk] || cleanText(risk, 12));
      entries.push({
        label: `任务·${shortLabel(task.title || tid, 14)}`,
        detail: parts.join(' · ') + (extraIssues.length > 0 ? ` · 异常：${extraIssues.join('，')}` : ''),
        path: `${base}/task/${encodeURIComponent(tid)}`,
        alert: issues.length > 0,
      });
    }

    infos.push({
      id: sid,
      name,
      state,
      stateText,
      detail: projectDetail,
      anomalies,
      alert,
    });
  }

  const alertInfos = infos.filter((info) => info.alert);
  const total = infos.length;
  let hallDetail;
  if (total === 0) {
    hallDetail = '暂无项目';
  } else {
    const parts = [`${total} 个项目`];
    for (const state of ['running', 'paused', 'completed', 'cancelled']) {
      const count = infos.filter((info) => info.state === state).length;
      if (count > 0) parts.push(`${count} ${stateLabel(state)}`);
    }
    const otherStates = infos.filter(
      (info) => !['running', 'paused', 'completed', 'cancelled'].includes(info.state),
    ).length;
    if (otherStates > 0) parts.push(`${otherStates} 其他状态`);
    if (alertInfos.length > 0) parts.push(`${alertInfos.length} 项异常`);
    hallDetail = parts.join(' · ');
  }

  let ceoDetail;
  if (total === 0) {
    ceoDetail = '暂无项目';
  } else if (alertInfos.length === 0) {
    ceoDetail = `${total} 个项目一切正常`;
  } else {
    const highlights = alertInfos.slice(0, 3).map((info) => {
      const issue = info.state === 'paused' ? info.stateText : info.anomalies[0] || info.stateText;
      return `${info.name} ${issue}`;
    });
    ceoDetail = `需关注 ${alertInfos.length} 项：${highlights.join('；')}${
      alertInfos.length > 3 ? ' 等' : ''
    }`;
  }

  const result = [
    {
      label: '大厅',
      detail: hallDetail,
      path: '/hq',
      alert: alertInfos.length > 0,
    },
    {
      label: '总裁室',
      detail: ceoDetail,
      path: '/hq/ceo',
      alert: alertInfos.length > 0,
    },
  ];
  return result.concat(entries);
}
