import test from 'node:test';
import assert from 'node:assert/strict';
import { createArgs, projectAction, submit } from '../src/hq-console.js';

test('approvals are locked to a pending item in the selected project', async () => {
  const target = { swarmId: 's1', state: 'running' };
  const action = { target, method: 'approval.decide', params: { approvalId: 'a1', approved: true } };
  const item = { approvalId: 'a1', swarmId: 's2', status: 'pending' };
  let writes = 0;
  const rpc = async method => {
    if (method === 'swarm.get') return { swarm: target };
    if (method === 'approval.list') return { approvals: [item] };
    writes++;
  };
  await assert.rejects(submit(action, rpc, () => true));
  item.swarmId = 's1';
  item.status = 'approved';
  await assert.rejects(submit(action, rpc, () => true));
  assert.equal(writes, 0);
  item.status = 'pending';
  await submit(action, rpc, () => true);
  assert.equal(writes, 1);
});

const draft = { goal: '测试', autoTeam: true, acceptance: [{ text: '通过' }], allowedTools: ['bash'] };
test('preview requires explicit authority and positive finite budget; no implicit grants', () => {
  for (const mode of ['', 'admin', undefined]) assert.throws(() => createArgs(draft, mode, '5'));
  for (const n of ['', '0', '-2', 'Infinity', 'NaN']) assert.throws(() => createArgs(draft, 'guarded', n));
  const args = createArgs(draft, 'supervised', '5');
  assert.equal(args.budgetCny, 5);
  assert.equal(args.autonomy, 'supervised');
  assert.equal(args.allowedTools, undefined);
  assert.deepEqual(args.acceptance, draft.acceptance);
});
test('locked target, audit reason, no stale or offline dispatch', async () => {
  const swarm = { swarmId: 's1', state: 'running', budgetCny: 4, spentCny: 2 };
  assert.throws(() => projectAction(swarm, 'pause', '  '));
  assert.throws(() => projectAction(swarm, 'setBudget', '1', '降价'));
  assert.throws(() => projectAction({ ...swarm, swarmId: 'hq-preview' }, 'cancel'));
  const action = projectAction(swarm, 'pause', ' 维护 ');
  swarm.swarmId = 's2';
  const writes = [];
  const rpc = async (method, params) => method === 'swarm.get' ? { swarm } : writes.push([method, params]);
  await assert.rejects(submit(action, rpc, () => true));
  swarm.swarmId = 's1';
  await assert.rejects(submit(action, rpc, () => false));
  let calls = 0;
  await assert.rejects(submit(action, rpc, () => ++calls === 1));
  assert.deepEqual(writes, []);
  await submit(action, rpc, () => true);
  assert.deepEqual(writes, [['swarm.pause', { swarmId: 's1', reason: '维护' }]]);
});
