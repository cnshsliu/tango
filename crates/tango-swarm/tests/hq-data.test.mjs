import test from 'node:test';
import assert from 'node:assert/strict';

import { team, destinations } from '../src/hq-data.js';

const NOW = Date.parse('2026-12-29T12:00:00Z');

function member(overrides = {}) {
  return {
    memberId: 'm-1',
    role: 'implementer',
    kind: 'worker',
    name: 'Alice',
    capabilities: ['code'],
    allowedDirs: ['/Users/lucas/secret-repo'],
    allowedTools: ['bash'],
    model: 'deepseek',
    status: 'busy',
    lastHeartbeatMs: NOW - 3_000,
    budgetCny: 10,
    spentCny: 0.5,
    ...overrides,
  };
}

function task(overrides = {}) {
  return {
    taskId: 't-1',
    title: '实现登录页',
    status: 'in_progress',
    risk: 'low',
    priority: 1,
    assigneeMemberId: 'm-1',
    attempt: 1,
    maxAttempts: 3,
    branch: 'feat/login',
    reviewPassed: false,
    reviewedBy: null,
    leaseId: 'lease-1',
    ...overrides,
  };
}

function event(seq, occurredAtMs, kind, payload) {
  return { seq, eventId: `e-${seq}`, occurredAtMs, kind, actor: { kind: 'runtime' }, payload };
}

test('takeover changes event ownership; a last live attempt is not exhausted', () => {
  const swarm = { swarmId: 'sw-1', state: 'running', goal: 'Studio', budgetCny: 0 };
  const bundle = {
    swarm,
    members: [member(), member({ memberId: 'm-2' })],
    tasks: [task({ assigneeMemberId: 'm-2', attempt: 3 })],
  };
  const p = { swarmId: 'sw-1', taskId: 't-1' };
  const [a, b] = team(
    bundle,
    [
      event(1, NOW - 500, 'task.assigned', { ...p, memberId: 'm-1' }),
      event(2, NOW - 400, 'task.takeover', { ...p, fromMemberId: 'm-1', toMemberId: 'm-2' }),
      event(3, NOW, 'task.progress', { ...p, message: 'NEW_OWNER' }),
    ],
    NOW,
  );
  assert.ok(!a.lines.join('').includes('NEW_OWNER') && b.lines.join('').includes('NEW_OWNER'));
  const list = destinations([swarm], new Map([['sw-1', bundle]]), NOW);
  assert.ok(list.every((x) => !x.alert));
  assert.match(list.find((x) => x.path === '/hq/swarm/sw-1').detail, /∞/);
});

test('team keeps original member fields and adds online/active/task/lines', () => {
  const t1 = task();
  const bundle = {
    swarm: { swarmId: 'sw-1', state: 'running', goal: 'ship login' },
    members: [member({ customField: 'keep-me' })],
    tasks: [t1],
    acceptanceStates: [],
  };
  const events = [
    event(1, NOW - 10_000, 'task.assigned', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      leaseId: 'lease-1',
      attempt: 1,
    }),
    event(2, NOW - 9_000, 'model.request_completed', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      actionId: 'a-1',
      model: 'deepseek',
      status: 200,
      costCny: 0.12,
      inputTokens: 100,
      outputTokens: 20,
    }),
    event(3, NOW - 8_000, 'task.progress', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      stage: 'progress',
      message: '完成表单校验',
    }),
  ];

  const rows = team(bundle, events, NOW);
  assert.equal(rows.length, 1);
  const row = rows[0];
  assert.equal(row.memberId, 'm-1');
  assert.equal(row.name, 'Alice');
  assert.equal(row.role, 'implementer');
  assert.deepEqual(row.capabilities, ['code']);
  assert.deepEqual(row.allowedDirs, ['/Users/lucas/secret-repo']);
  assert.equal(row.model, 'deepseek');
  assert.equal(row.lastHeartbeatMs, NOW - 3_000);
  assert.equal(row.customField, 'keep-me');

  assert.equal(row.online, true);
  assert.equal(row.active, true);
  assert.deepEqual(row.task, t1);
  assert.equal(row.lines.length, 3);

  // Latest first, each line starts with a UTC clock time.
  assert.match(row.lines[0], /^11:59:52Z\s+/);
  assert.ok(row.lines[0].includes('完成表单校验'));
  assert.ok(row.lines[0].includes('实现登录页'));
  assert.ok(row.lines[1].includes('¥0.12'));
  assert.ok(row.lines[1].includes('deepseek'));
  assert.ok(row.lines[2].includes('接手'));
  assert.ok(row.lines[2].includes('第 1 次尝试'));
  assert.equal(row.lines.join('\n').includes('"memberId"'), false);
});

test('team strictly scopes to bundle.swarm.swarmId and attributes by explicit fields', () => {
  const bundle = {
    swarm: { swarmId: 'sw-A' },
    members: [member({ memberId: 'm-A', name: 'A' }), member({ memberId: 'm-B', name: 'B' })],
    tasks: [],
  };
  const events = [
    event(1, NOW - 9_000, 'task.progress', {
      swarmId: 'sw-OTHER',
      taskId: 't-X',
      memberId: 'm-A',
      message: 'other swarm secret',
    }),
    event(2, NOW - 8_000, 'task.progress', {
      swarmId: 'sw-A',
      taskId: 't-X',
      memberId: 'm-A',
      message: 'A own work',
    }),
    event(3, NOW - 7_000, 'task.progress', {
      taskId: 't-X',
      memberId: 'm-A',
      message: 'missing swarm id',
    }),
    event(4, NOW - 6_000, 'task.reviewed', {
      swarmId: 'sw-A',
      taskId: 't-X',
      reviewerMemberId: 'm-B',
      approved: true,
    }),
    event(5, NOW - 5_000, 'task.progress', {
      swarmId: 'sw-A',
      taskId: 't-X',
      memberId: 'm-Z',
      message: 'non-member noise',
    }),
  ];

  const [a, b] = team(bundle, events, NOW);
  assert.equal(a.lines.length, 1);
  assert.ok(a.lines[0].includes('A own work'));
  assert.ok(!a.lines.join('\n').includes('other swarm secret'));
  assert.ok(!a.lines.join('\n').includes('missing swarm id'));
  assert.ok(!a.lines.join('\n').includes('审核通过'));

  assert.equal(b.lines.length, 1);
  assert.ok(b.lines[0].includes('审核通过'));
  assert.ok(!b.lines.join('\n').includes('A own work'));
  assert.ok(!b.lines.join('\n').includes('non-member noise'));
});

test('team follows explicit historical task assignment across reassignment', () => {
  const bundle = {
    swarm: { swarmId: 'sw-A' },
    members: [member({ memberId: 'm-A', name: 'A' }), member({ memberId: 'm-B', name: 'B' })],
    tasks: [task({ taskId: 't-A', assigneeMemberId: 'm-B', status: 'in_progress' })],
  };
  const events = [
    event(1, NOW - 9_000, 'task.assigned', {
      swarmId: 'sw-A',
      taskId: 't-A',
      memberId: 'm-A',
      attempt: 1,
    }),
    event(2, NOW - 8_000, 'task.progress', {
      swarmId: 'sw-A',
      taskId: 't-A',
      message: 'work while owned by A',
    }),
    event(3, NOW - 7_000, 'task.assigned', {
      swarmId: 'sw-A',
      taskId: 't-A',
      memberId: 'm-B',
      attempt: 2,
    }),
    event(4, NOW - 6_000, 'integration.queued', {
      swarmId: 'sw-A',
      taskId: 't-A',
      branch: 'feat/x',
    }),
    event(5, NOW - 5_000, 'task.progress', {
      swarmId: 'sw-A',
      taskId: 't-A',
      memberId: 'm-B',
      message: 'work while owned by B',
    }),
  ];

  const [a, b] = team(bundle, events, NOW);
  const aLines = a.lines.join('\n');
  const bLines = b.lines.join('\n');

  assert.ok(aLines.includes('work while owned by A'));
  assert.ok(!aLines.includes('work while owned by B'));
  assert.ok(!aLines.includes('进入集成队列'));

  assert.ok(bLines.includes('work while owned by B'));
  assert.ok(bLines.includes('进入集成队列'));
  assert.ok(!bLines.includes('work while owned by A'));
  assert.deepEqual(b.task, bundle.tasks[0]);
  assert.equal(a.task, null);
});

test('team falls back to snapshot assignee only when no assignment event exists', () => {
  const bundle = {
    swarm: { swarmId: 'sw-A' },
    members: [member({ memberId: 'm-A', name: 'A' })],
    tasks: [task({ taskId: 't-A', assigneeMemberId: 'm-A', status: 'review' })],
  };
  const events = [
    event(1, NOW - 2_000, 'task.completed', { swarmId: 'sw-A', taskId: 't-A', attempt: 1 }),
  ];
  const [a] = team(bundle, events, NOW);
  assert.equal(a.lines.length, 1);
  assert.ok(a.lines[0].includes('完成'));
  // review task is not actively worked on
  assert.equal(a.online, true);
  assert.equal(a.active, false);
  assert.equal(a.task.status, 'review');
});

test('team caps lines at 8 latest-first and redacts private data', () => {
  const bundle = {
    swarm: { swarmId: 'sw-1' },
    members: [member({ allowedDirs: ['/Users/lucas/private-key-dir'] })],
    tasks: [task()],
  };
  const events = [];
  for (let i = 1; i <= 10; i += 1) {
    events.push(
      event(i, NOW - (20 - i) * 1_000, 'task.progress', {
        swarmId: 'sw-1',
        taskId: 't-1',
        memberId: 'm-1',
        stage: 'progress',
        message: `进度 ${i}`,
      }),
    );
  }
  events.push(
    event(11, NOW - 1_000, 'task.progress', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      message: 'token=abc123secret /Users/lucas/private/file.txt',
    }),
  );
  events.push(
    event(12, NOW - 900, 'message.sent', {
      swarmId: 'sw-1',
      messageId: 'msg-1',
      senderMemberId: 'm-1',
      recipientMemberId: 'm-2',
      intent: 'handoff',
      payload: { body: 'TOP SECRET MESSAGE BODY' },
    }),
  );
  events.push(
    event(13, NOW - 800, 'secret.registered', {
      swarmId: 'sw-1',
      secretId: 'sec-1',
      name: 'prod-db-password',
      variable: 'DB_PASSWORD',
      allowedHosts: ['db.internal'],
    }),
  );
  events.push(
    event(14, NOW - 700, 'cost.recorded', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      kind: 'tool',
      amountCny: 1.5,
    }),
  );

  const [row] = team(bundle, events, NOW);
  assert.equal(row.lines.length, 8);
  const joined = row.lines.join('\n');
  assert.ok(joined.includes('¥1.50'));
  assert.ok(joined.includes('工具'));
  assert.ok(joined.includes('发送消息'));
  assert.ok(joined.includes('[已隐藏]'));
  assert.ok(!joined.includes('abc123secret'));
  assert.ok(!joined.includes('/Users/lucas/private/file.txt'));
  assert.ok(!joined.includes('/Users/lucas/private-key-dir'));
  assert.ok(!joined.includes('TOP SECRET MESSAGE BODY'));
  assert.ok(!joined.includes('prod-db-password'));
  assert.ok(!joined.includes('DB_PASSWORD'));
  // latest activity is first, and only the newest 8 survive
  assert.ok(row.lines[0].includes('费用 ¥1.50'));
  assert.ok(row.lines[1].includes('发送消息'));
  assert.ok(row.lines[2].includes('[路径]'));
  assert.ok(row.lines[3].includes('进度 10'));
  assert.ok(row.lines[7].includes('进度 6'));
  assert.ok(!joined.includes('进度 5'));
});

test('team includes model cost/error lines and dedupes duplicate model cost', () => {
  const bundle = {
    swarm: { swarmId: 'sw-1' },
    members: [member({ lastHeartbeatMs: null })],
    tasks: [task()],
  };
  const events = [
    event(1, NOW - 5_000, 'model.request_completed', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      actionId: 'a-1',
      model: 'claude',
      status: 200,
      costCny: 0.25,
      inputTokens: 1000,
      outputTokens: 250,
    }),
    event(2, NOW - 4_900, 'cost.recorded', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      kind: 'model',
      amountCny: 0.25,
    }),
    event(3, NOW - 4_000, 'model.request_failed', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      actionId: 'a-2',
      model: 'claude',
    }),
    event(4, NOW - 3_000, 'task.failed', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      attempt: 1,
      reason: '测试失败：断言不成立',
    }),
    event(5, NOW - 2_000, 'task.assigned', {
      swarmId: 'sw-1',
      taskId: 't-1',
      memberId: 'm-1',
      attempt: 2,
    }),
  ];
  const [row] = team(bundle, events, NOW);
  const joined = row.lines.join('\n');
  assert.ok(joined.includes('调用 claude 完成 · 1250 tokens · ¥0.25'));
  assert.ok(joined.includes('调用 claude 失败'));
  assert.ok(joined.includes('测试失败：断言不成立'));
  assert.equal((joined.match(/¥0\.25/g) || []).length, 1);
  assert.ok(!joined.includes('费用 ¥0.25（模型）'));
});

test('team online and active require heartbeat or real evidence', () => {
  const advance = { swarmId: 'sw-1' };
  const bundle = {
    swarm: { swarmId: 'sw-1' },
    members: [
      member({ memberId: 'm-idle', name: 'Idle', lastHeartbeatMs: NOW - 1_000, status: 'idle' }),
      member({
        memberId: 'm-stale',
        name: 'Stale',
        role: 'implementer',
        lastHeartbeatMs: NOW - 120_000,
        status: 'busy',
      }),
      member({
        memberId: 'm-none',
        name: 'NoBeat',
        role: 'implementer',
        lastHeartbeatMs: null,
        status: 'busy',
      }),
      member({
        memberId: 'm-evidence',
        name: 'Evidence',
        role: 'implementer',
        lastHeartbeatMs: null,
        status: 'busy',
      }),
      member({
        memberId: 'm-paused',
        name: 'Paused',
        role: 'implementer',
        lastHeartbeatMs: NOW - 1_000,
        status: 'paused',
      }),
    ],
    tasks: [
      task({ taskId: 't-stale', assigneeMemberId: 'm-stale', status: 'in_progress' }),
      task({ taskId: 't-none', assigneeMemberId: 'm-none', status: 'assigned' }),
      task({ taskId: 't-evidence', assigneeMemberId: 'm-evidence', status: 'in_progress' }),
      task({ taskId: 't-paused', assigneeMemberId: 'm-paused', status: 'in_progress' }),
      task({ taskId: 't-done', assigneeMemberId: 'm-idle', status: 'completed' }),
    ],
  };
  const events = [
    event(0, NOW - 3_000, 'task.assigned', {
      ...advance,
      taskId: 't-none',
      memberId: 'm-none',
    }),
    event(1, NOW - 2_000, 'task.progress', {
      ...advance,
      taskId: 't-evidence',
      memberId: 'm-evidence',
      message: 'still working',
    }),
    event(2, NOW - 2_000, 'task.progress', {
      ...advance,
      taskId: 't-paused',
      memberId: 'm-paused',
      message: 'worked before pause',
    }),
  ];

  const rows = team(bundle, events, NOW);
  const byId = Object.fromEntries(rows.map((row) => [row.memberId, row]));

  assert.equal(byId['m-idle'].online, true);
  assert.equal(byId['m-idle'].active, false);
  assert.equal(byId['m-idle'].task, null);

  assert.equal(byId['m-stale'].online, false);
  assert.equal(byId['m-stale'].active, false);
  assert.equal(byId['m-stale'].task.taskId, 't-stale');

  assert.equal(byId['m-none'].online, false);
  assert.equal(byId['m-none'].active, false);
  assert.equal(byId['m-none'].task.taskId, 't-none');

  // No heartbeat, but a recent attributed progress event proves the work is live.
  assert.equal(byId['m-evidence'].online, false);
  assert.equal(byId['m-evidence'].active, true);

  assert.equal(byId['m-paused'].online, true);
  assert.equal(byId['m-paused'].active, false);
});

test('destinations lists hall, ceo, swarm, board, agent, screen and task destinations', () => {
  const cases = [
    {
      swarmId: 'sw-ok',
      goal: 'Health check',
      state: 'running',
      budgetCny: 10,
      spentCny: 2,
      bundle: {
        swarm: { swarmId: 'sw-ok', goal: 'Health check', state: 'running', budgetCny: 10, spentCny: 2 },
        members: [
          member({ memberId: 'm-ok', name: 'Alice', lastHeartbeatMs: NOW - 2_000, status: 'busy' }),
        ],
        tasks: [task({ taskId: 't-ok', assigneeMemberId: 'm-ok', status: 'in_progress' })],
        acceptanceStates: [{ criterionId: 'c-1', status: 'satisfied' }],
      },
    },
    {
      swarmId: 'sw bad/2',
      goal: '出问题的项目',
      state: 'paused',
      pauseReason: 'attempts_exhausted',
      blockedReason: 'no progressable tasks remain',
      budgetCny: 5,
      spentCny: 5,
      bundle: {
        swarm: {
          swarmId: 'sw bad/2',
          goal: '出问题的项目',
          state: 'paused',
          pauseReason: 'attempts_exhausted',
          blockedReason: 'no progressable tasks remain',
          budgetCny: 5,
          spentCny: 5,
        },
        members: [
          member({
            memberId: 'm 2/β',
            name: 'Bob',
            role: 'reviewer',
            status: 'busy',
            lastHeartbeatMs: NOW - 600_000,
            allowedDirs: ['/Users/lucas/top-secret-dir'],
          }),
        ],
        tasks: [
          task({
            taskId: 't#3?x',
            title: '坏掉的任务',
            status: 'blocked',
            assigneeMemberId: 'm 2/β',
            attempt: 3,
            maxAttempts: 3,
            worktreePath: '/private/tmp/secret-worktree',
            description: 'SECRET TASK DESCRIPTION',
          }),
        ],
        acceptanceStates: [{ criterionId: 'c-bad', status: 'failed' }],
      },
    },
  ];
  const bundles = new Map(cases.map((item) => [item.swarmId, item.bundle]));
  const swarms = cases.map(({ bundle, ...summary }) => summary);

  const list = destinations(swarms, bundles, NOW);
  assert.ok(Array.isArray(list));

  for (const entry of list) {
    assert.deepEqual(Object.keys(entry).sort(), ['alert', 'detail', 'label', 'path']);
    assert.equal(typeof entry.label, 'string');
    assert.equal(typeof entry.detail, 'string');
    assert.equal(typeof entry.path, 'string');
    assert.equal(typeof entry.alert, 'boolean');
    assert.ok(entry.label.length > 0 && entry.detail.length > 0);
  }

  const paths = list.map((entry) => entry.path);
  assert.equal(paths[0], '/hq');
  assert.equal(paths[1], '/hq/ceo');
  assert.ok(paths.includes('/hq/swarm/sw-ok'));
  assert.ok(paths.includes('/hq/swarm/sw-ok/board'));
  assert.ok(paths.includes('/hq/swarm/sw-ok/agent/m-ok'));
  assert.ok(paths.includes('/hq/swarm/sw-ok/screen/m-ok'));
  assert.ok(paths.includes('/hq/swarm/sw-ok/task/t-ok'));
  assert.ok(paths.includes('/hq/swarm/sw%20bad%2F2'));
  assert.ok(paths.includes('/hq/swarm/sw%20bad%2F2/board'));
  assert.ok(paths.includes('/hq/swarm/sw%20bad%2F2/agent/m%202%2F%CE%B2'));
  assert.ok(paths.includes('/hq/swarm/sw%20bad%2F2/screen/m%202%2F%CE%B2'));
  assert.ok(paths.includes('/hq/swarm/sw%20bad%2F2/task/t%233%3Fx'));

  const byPath = new Map(list.map((entry) => [entry.path, entry]));
  assert.equal(byPath.get('/hq').label, '大厅');
  assert.equal(byPath.get('/hq/ceo').label, '总裁室');
  assert.match(byPath.get('/hq/swarm/sw-ok').label, /^项目·/);
  assert.match(byPath.get('/hq/swarm/sw-ok/board').label, /^白板·/);
  assert.match(byPath.get('/hq/swarm/sw-ok/agent/m-ok').label, /^成员·/);
  assert.match(byPath.get('/hq/swarm/sw-ok/screen/m-ok').label, /^电脑·/);
  assert.match(byPath.get('/hq/swarm/sw-ok/task/t-ok').label, /^任务·/);

  // Healthy swarm entries report normal state without alerting.
  assert.equal(byPath.get('/hq/swarm/sw-ok').alert, false);
  assert.equal(byPath.get('/hq/swarm/sw-ok/board').alert, false);
  assert.equal(byPath.get('/hq/swarm/sw-ok/agent/m-ok').alert, false);
  assert.equal(byPath.get('/hq/swarm/sw-ok/screen/m-ok').alert, false);
  assert.equal(byPath.get('/hq/swarm/sw-ok/task/t-ok').alert, false);
  assert.ok(byPath.get('/hq/swarm/sw-ok').detail.includes('运行中'));
  assert.ok(byPath.get('/hq/swarm/sw-ok/agent/m-ok').detail.includes('在线'));
  assert.ok(byPath.get('/hq/swarm/sw-ok/screen/m-ok').detail.includes('心跳'));

  // Broken swarm entries surface status and anomalies.
  assert.equal(byPath.get('/hq/swarm/sw%20bad%2F2').alert, true);
  assert.equal(byPath.get('/hq/swarm/sw%20bad%2F2/board').alert, true);
  assert.equal(byPath.get('/hq/swarm/sw%20bad%2F2/agent/m%202%2F%CE%B2').alert, true);
  assert.equal(byPath.get('/hq/swarm/sw%20bad%2F2/screen/m%202%2F%CE%B2').alert, true);
  assert.equal(byPath.get('/hq/swarm/sw%20bad%2F2/task/t%233%3Fx').alert, true);

  const badProject = byPath.get('/hq/swarm/sw%20bad%2F2');
  assert.ok(badProject.detail.includes('已暂停'));
  assert.ok(badProject.detail.includes('重试耗尽'));
  assert.ok(badProject.detail.includes('预算耗尽'));
  assert.ok(badProject.detail.includes('异常'));

  const badBoard = byPath.get('/hq/swarm/sw%20bad%2F2/board');
  assert.ok(badBoard.detail.includes('阻塞'));
  assert.ok(badBoard.detail.includes('验收 0/1'));

  const badAgent = byPath.get('/hq/swarm/sw%20bad%2F2/agent/m%202%2F%CE%B2');
  assert.ok(badAgent.detail.includes('离线'));
  assert.ok(badAgent.detail.includes('任务受阻'));

  const badScreen = byPath.get('/hq/swarm/sw%20bad%2F2/screen/m%202%2F%CE%B2');
  assert.ok(badScreen.detail.includes('离线'));
  assert.ok(badScreen.detail.includes('无动作'));
  assert.ok(badScreen.detail.includes('心跳 10 分钟前'));

  const badTask = byPath.get('/hq/swarm/sw%20bad%2F2/task/t%233%3Fx');
  assert.ok(badTask.detail.includes('阻塞'));
  assert.ok(badTask.detail.includes('尝试次数耗尽'));
  assert.ok(badTask.detail.includes('第 3/3 次'));

  // Hall and CEO aggregate anomalies.
  assert.equal(byPath.get('/hq').alert, true);
  assert.ok(byPath.get('/hq').detail.includes('2 个项目'));
  assert.ok(byPath.get('/hq').detail.includes('1 运行中'));
  assert.ok(byPath.get('/hq').detail.includes('1 已暂停'));
  assert.ok(byPath.get('/hq').detail.includes('1 项异常'));
  assert.equal(byPath.get('/hq/ceo').alert, true);
  assert.ok(byPath.get('/hq/ceo').detail.includes('需关注 1 项'));
  assert.ok(byPath.get('/hq/ceo').detail.includes('重试耗尽'));

  // No private paths or descriptions leak into destination details/labels.
  const serialized = JSON.stringify(list);
  assert.ok(!serialized.includes('top-secret-dir'));
  assert.ok(!serialized.includes('secret-worktree'));
  assert.ok(!serialized.includes('SECRET TASK DESCRIPTION'));
  assert.ok(!serialized.includes('allowedDirs'));
});

test('destinations stays quiet for healthy swarms and tolerates missing bundles', () => {
  const swarms = {
    swarms: [{ swarmId: 'sw-1', goal: '正常项目', state: 'running', budgetCny: 10, spentCny: 1 }],
  };
  const healthyBundle = {
    swarm: { swarmId: 'sw-1', goal: '正常项目', state: 'running', budgetCny: 10, spentCny: 1 },
    members: [member({ memberId: 'm-1', status: 'idle', lastHeartbeatMs: Date.now() })],
    tasks: [task({ taskId: 't-1', status: 'in_progress', assigneeMemberId: 'm-1' })],
    acceptanceStates: [],
  };
  const list = destinations(swarms, new Map([['sw-1', healthyBundle]]));
  assert.ok(list.every((entry) => entry.alert === false));
  assert.ok(list.find((e) => e.path === '/hq').detail.includes('1 运行中'));
  assert.ok(list.find((e) => e.path === '/hq/ceo').detail.includes('一切正常'));

  // Missing bundle: still produces hall/ceo/project/board without throwing.
  const sparse = destinations([{ swarmId: 'sw-2', goal: '无数据', state: 'running' }], new Map(), NOW);
  const sparsePaths = sparse.map((entry) => entry.path);
  assert.deepEqual(sparsePaths, ['/hq', '/hq/ceo', '/hq/swarm/sw-2', '/hq/swarm/sw-2/board']);
  assert.equal(sparse.find((e) => e.path === '/hq/swarm/sw-2').alert, false);
  assert.equal(sparse.find((e) => e.path === '/hq/ceo').alert, false);

  // Empty input.
  const empty = destinations([], new Map(), NOW);
  assert.deepEqual(
    empty.map((e) => e.path),
    ['/hq', '/hq/ceo'],
  );
  assert.ok(empty.every((entry) => entry.alert === false));
  assert.ok(empty.every((entry) => entry.detail === '暂无项目'));
});
