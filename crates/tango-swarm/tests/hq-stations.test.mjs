import test from 'node:test';
import assert from 'node:assert/strict';
import { retryAction, approvalAction, submit, openConsole } from '../src/hq-console.js';
import { taskReport, computerReport, safeJson } from '../src/hq-data.js';

const swarm = { swarmId: 's', state: 'paused', maxAttempts: 2 };
const task = { swarmId: 's', taskId: 't', attempt: 2, maxAttempts: null, status: 'paused' };

test('retry grants one exhausted task only; revalidate attempt, scope and status', async () => {
  const writes = [];
  let current = task;
  const rpc = async (method, params) => method === 'swarm.get' ? { swarm, tasks: [current] } : writes.push([method, params]);
  assert.throws(() => retryAction(swarm, task, ' '));
  const action = retryAction(swarm, task, ' 已修复 ');
  for (const change of [{ status: 'running' }, { attempt: 1 }, { swarmId: 'x' }, { maxAttempts: 3 }]) {
    current = { ...task, ...change };
    assert.throws(() => retryAction(swarm, current, '理由'));
    await assert.rejects(submit(action, rpc, () => true));
  }
  current = { ...task, attempt: 3, maxAttempts: 3 };
  await assert.rejects(submit(action, rpc, () => true));
  current = task;
  await submit(action, rpc, () => true);
  assert.deepEqual(writes, [['task.retry', { taskId: 't', reason: '已修复', changedBy: 'dashboard-user' }]]);
});

test('approval locks reviewed subject even when pending list changes', async () => {
  const row = { swarmId: 's', approvalId: 'a', status: 'pending', subject: { op: 'read' } };
  const action = approvalAction(swarm, row, false, '不允许');
  assert.throws(() => approvalAction(swarm, row, true, ''));
  const writes = [];
  const rpc = async (method, params) => method === 'swarm.get' ? { swarm } : method === 'approval.list' ?
    { approvals: [{ ...row, approvalId: 'b' }, row] } : writes.push(params);
  row.subject.op = 'deploy';
  await assert.rejects(submit(action, rpc, () => true));
  row.subject.op = 'read';
  await submit(action, rpc, () => true);
  assert.deepEqual(writes, [{ approvalId: 'a', approved: false, decidedBy: 'dashboard-user', reason: '不允许' }]);
});

function installDialog(t) {
  const node = () => ({ children: [], setAttribute() {}, showModal() { this.open = true; },
    append(...items) { this.children.push(...items); }, replaceChildren(...items) { this.children = items; } });
  globalThis.document = { body: node(), createElement: node };
  t.after(() => delete globalThis.document);
}

test('deny: back, close during preflight, double click and lost acknowledgement never replay', async t => {
  installDialog(t);
  const row = { swarmId: 's', approvalId: 'a', status: 'pending' };
  const writes = [];
  for (const close of [true, false]) {
    let release;
    const gate = new Promise(resolve => { release = resolve; });
    let reads = 0;
    const rpc = async (method, params) => {
      if (method === 'swarm.get') return { swarm };
      if (method === 'approval.list') {
        if (++reads === 2) await gate;
        return { approvals: [row] };
      }
      writes.push([method, params]);
      throw Error('响应丢失');
    };
    openConsole({ rpc, live: () => true, refresh() {} }, 's', { approvals: true });
    await new Promise(resolve => setImmediate(resolve));
    const dialog = document.body.children.at(-1), body = dialog.children.at(-1);
    const click = label => body.children.find(n => n.textContent === label).onclick;
    const review = async () => {
      body.children.find(n => n.placeholder === '审批理由').value = '证据不足';
      await click('拒绝')();
    };
    await review();
    await click('返回修改')();
    await review();
    assert.equal(writes.length, 0);
    const confirm = click('确认拒绝');
    const pending = confirm();
    await confirm();
    assert.equal(reads, 2);
    if (close) dialog.open = false;
    release();
    await pending;
    if (close) assert.deepEqual(writes, []);
    else {
      assert.match(dialog.children[2].textContent, /响应丢失.*刷新核对/);
      assert.deepEqual(writes, [['approval.decide', { approvalId: 'a', approved: false,
        decidedBy: 'dashboard-user', reason: '证据不足' }]]);
    }
  }
});

test('desk confirmation stays on the reviewed request across async list reorder', async t => {
  installDialog(t);
  const approvals = ['a', 'b'].map(approvalId => ({ approvalId, swarmId: 's', status: 'pending', subject: { approvalId } }));
  const writes = [];
  const rpc = async (method, params) => {
    if (method === 'swarm.get') return { swarm };
    if (method === 'approval.list') return { approvals };
    writes.push([method, params]);
    return { status: 'approved' };
  };
  openConsole({ rpc, live: () => true, refresh() {} }, 's', { approvals: true });
  await new Promise(resolve => setImmediate(resolve));
  const body = document.body.children[0].children.at(-1);
  const click = label => body.children.find(n => n.textContent === label).onclick();
  body.children.find(n => n.placeholder === '审批理由').value = '已检查';
  await click('批准');
  approvals.reverse();
  assert.equal(writes.length, 0);
  await click('确认批准');
  assert.deepEqual(writes, [['approval.decide', { approvalId: 'a', approved: true, decidedBy: 'dashboard-user', reason: '已检查' }]]);
});

test('station reports whitelist fields, isolate actor/project and mask sensitive text', () => {
  const detail = { task, dependencies: ['dep'], attempts: [{ attempt: 2, reason: '超时 password=PRIVATE' }],
    deliverables: [{ summary: '报告', evidence: 'PRIVATE' }] };
  const report = taskReport(detail, [{ taskId: 'dep', title: '准备', status: 'completed' }], [
    { kind: 'task.progress', payload: { swarmId: 's', taskId: 't', message: '正在测试' } },
    { kind: 'task.progress', payload: { swarmId: 'x', taskId: 't', message: 'PRIVATE' } },
  ]);
  for (const word of ['准备', '超时', '报告', '正在测试']) assert.ok(report.includes(word));
  const action = { actor: 'm', swarmId: 's', actionKind: 'tool.read', state: 'completed', result: 'PRIVATE' };
  const computer = computerReport('s', { memberId: 'm', model: 'model1', spentCny: 1, lines: [] }, [action,
    { ...action, actor: 'x', actionKind: 'PRIVATE' }, { ...action, swarmId: 'x', actionKind: 'PRIVATE' }]);
  for (const word of ['tool.read', 'model1', '¥1']) assert.ok(computer.includes(word));
  assert.doesNotMatch(report + computer + safeJson({ auth: { accessToken: 'PRIVATE', api_key: 'PRIVATE' }, note: 'Bearer PRIVATE' }), /PRIVATE/);
});
