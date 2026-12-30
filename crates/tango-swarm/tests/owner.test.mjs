import test from 'node:test';
import assert from 'node:assert/strict';
import { gestureArgs, ownerRows, directArgs, postArgs, handbackArgs } from '../src/owner.js';

const bundle = { swarm: { swarmId: 's', goalVersion: 3 }, owner: { memberId: 'owner:s' },
  tasks: [{ taskId: 't', assigneeMemberId: 'm', status: 'in_progress' }] };

test('HQ impact must still match the active task, recipient and project', () => {
  const lock = { swarmId:'s', memberId:'m', taskId:'t', kind:'warning', idempotencyKey:'one' };
  assert.deepEqual(gestureArgs(bundle, lock, lock), { swarmId:'s', recipientMemberId:'m', taskId:'t', kind:'warning', idempotencyKey:'one' });
  for (const change of [{taskId:'other'}, {memberId:'other'}, {swarmId:'other'}]) {
    assert.throws(() => gestureArgs(bundle, lock, {...lock, ...change}));
  }
  assert.throws(() => gestureArgs(bundle, lock, null));
  assert.throws(() => gestureArgs(bundle, {...lock,kind:'steer'}, lock));
  assert.throws(() => gestureArgs({...bundle,tasks:[]}, lock, lock));
});

test('direct mail pins recipient and assigned task, never demo', () => {
  assert.deepEqual(directArgs(bundle, 'm', 'steer', 't', ' fix '),
    { swarmId: 's', recipientMemberId: 'm', kind: 'steer', taskId: 't', text: 'fix' });
  assert.throws(() => directArgs(bundle, 'other', 'supplement', 't', 'x'));
  assert.throws(() => directArgs(bundle, 'm', 'steer', '', 'x'));
  assert.throws(() => directArgs({ swarm: { swarmId: 'hq-preview' } }, 'm', 'chat', '', 'x'));
});
test('receipt and answer require the actual owner row and matching recipient', () => {
  const row = { messageId: 'id', senderMemberId: 'owner:s', recipientMemberId: 'm', receipt: 'queued', payload: {} };
  const answer = { correlationId: 'id', intent: 'reply', senderMemberId: 'm', recipientMemberId: 'owner:s', payload: { text: 'done' } };
  assert.deepEqual(ownerRows(bundle, [row, answer]), [row]);
  row.receipt = 'replied';
  assert.deepEqual(ownerRows(bundle, [row, { ...answer, senderMemberId: 'other' }]), [row]);
  assert.equal(ownerRows(bundle, [row, answer])[0].answer, 'done');
  assert.equal(ownerRows(bundle, [row, answer, { ...answer, senderMemberId: 'other' }])[0].answer, 'done');
  assert.throws(() => ownerRows({ ...bundle, swarm: { swarmId: 'other' } }, [row]));
});
test('decision pins thread and version; handback requires explicit writer confirmation', () => {
  assert.deepEqual(postArgs(bundle, 'decision', 'yes', { threadId: 'th', version: 2 }),
    { swarmId: 's', goalVersion: 3, kind: 'decision', text: 'yes', threadId: 'th', expectedVersion: 2 });
  const pack = { swarmId: 's', taskId: 't', version: 2, endedAtMs: null };
  assert.throws(() => handbackArgs(pack, 'plan', 'note', false));
  assert.throws(() => handbackArgs(pack, 'abandon', '', 'true'));
  assert.throws(() => handbackArgs({ ...pack, endedAtMs: 42 }, 'partial', 'note', true));
  const withLocalDetails = { ...pack, workspace: '/local', editorArgv: ['code'], owner: 'owner:s' };
  assert.deepEqual(handbackArgs(withLocalDetails, 'plan', 'note', true), {
    swarmId: 's', taskId: 't', version: 2, outcome: 'plan', note: 'note', editorClosed: true
  });
});
