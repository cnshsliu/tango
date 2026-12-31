import test from 'node:test';
import assert from 'node:assert/strict';
import { auditPage, openActivity } from '../src/hq-console.js';
import { auditSummary } from '../src/hq-data.js';

test('feedback audit links counts, consumption and explicit answers without private text', () => {
  const summary = (kind, extra) => auditSummary({kind, payload:{messageId:'msg-1', text:'private', ...extra}});
  assert.match(summary('message.merged',{kind:'warning',count:3}), /警告.*3.*msg-1/);
  assert.match(summary('message.sent',{kind:'reward'}), /奖励.*入队.*msg-1/);
  assert.match(summary('message.read'), /已消费.*msg-1/);
  assert.match(summary('message.sent',{intent:'reply',correlationId:'orig'}), /回复.*orig/);
  assert.doesNotMatch(summary('message.delivered'), /已消费|private/);
});

test('32-member board ignores stale replies, retries, masks raw data and stops when closed', async t => {
  const node = () => ({ children: [], setAttribute() {}, showModal() { this.open = true; },
    append(...items) { this.children.push(...items); }, replaceChildren(...items) { this.children = items; },
    prepend(...items) { this.children.unshift(...items); },
    removeChild(item) { this.children.splice(this.children.indexOf(item), 1); }, get lastChild() { return this.children.at(-1); },
    remove() {}, close() { this.open = false; this.onclose(); } });
  globalThis.document = { body: node(), createElement: node };
  globalThis.Option = class { constructor(label, value) { this.value = value; } };
  t.after(() => { delete globalThis.document; delete globalThis.Option; });
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const flush = () => new Promise(resolve => setImmediate(resolve));
  const calls = [];
  let stale;
  openActivity(async (method, params) => {
    if (method === 'swarm.get') return { swarm: {swarmId:'s'}, tasks: [{taskId:'t'}],
      members: Array.from({length:32}, (_,i) => ({memberId:'m'+i})) };
    calls.push(params);
    if (calls.length === 1) return new Promise(resolve => { stale = resolve; });
    if (calls.length === 2) throw Error('offline');
    if (calls.length === 6) return {events:[]};
    if (calls.length > 3) return {events: Array.from({length:32}, (_,i)=>event(params.afterSeq+32-i))};
    return { events: [{...event(5), token:'SENSITIVE'}] };
  }, 's');
  await flush();
  const [dialog] = document.body.children;
  const [close,,,member,task,denied,raw,,,status,list] = dialog.children;
  assert.equal(member.children.length, 33);
  member.value = 'm31'; task.value = 't'; denied.onclick();
  await flush();
  assert.match(status.textContent, /重试/);
  t.mock.timers.tick(3000);
  await flush();
  stale({events:[event(9)]});
  await flush();
  assert.equal(calls[2].memberId, 'm31');
  assert.equal(calls[2].taskId, 't');
  assert.equal(calls[2].deniedOnly, true);
  assert.match(list.children[0].textContent, /^#5/);
  raw.onclick();
  assert.doesNotMatch(list.children[1].textContent, /SENSITIVE/);
  assert.match(list.children[1].textContent, /已隐藏/);
  const retained = list.children[1];
  let controlWrites = 0;
  for (const control of [raw, denied]) {
    const value = control.textContent;
    Object.defineProperty(control, 'textContent', {get:()=>value,set:()=>controlWrites++});
  }
  t.mock.timers.tick(1000);
  await flush();
  assert.equal(calls.length, 4);
  assert.equal(calls[3].afterSeq, 5);
  assert.equal(list.children.length, 66);
  assert.equal(list.children[65], retained);
  assert.match(list.children[0].textContent, /^#37/);
  t.mock.timers.tick(1000);
  await flush();
  assert.equal(list.children.length, 100);
  assert.match(list.children[98].textContent, /^#20/);
  const first = list.children[0];
  t.mock.timers.tick(1000);
  await flush();
  assert.equal(list.children[0], first);
  assert.equal(controlWrites, 0, 'live inserts must not rebuild unchanged controls');
  close.onclick();
  t.mock.timers.tick(3000);
  assert.equal(calls.length, 6);
  const page = {rows:[event(10)],more:true};
  assert.equal(await auditPage(async()=>({events:[]}),{swarmId:'s'},page),page);
});

const event = seq => ({ seq, kind: 'task.progress', payload: { swarmId: 's', taskId: 't', message: '正在验证' } });
test('project tail resumes after disconnect; deduplicates, bounds and pages by exclusive seq', async () => {
  const filter = { swarmId: 's', memberId: 'm', taskId: 't', deniedOnly: true };
  let offline = false, latest = 60;
  const rpc = async (method, params) => {
    assert.equal(method, 'audit.query');
    assert.deepEqual(params, { ...filter, strictScope: true, newestFirst: true, limit: 51,
      ...(params.beforeSeq ? { beforeSeq: params.beforeSeq } : { afterSeq: params.afterSeq }) });
    if (offline) throw Error('offline');
    const rows = Array.from({ length: latest }, (_, i) => event(latest - i))
      .filter(e => e.seq > (params.afterSeq || 0) && e.seq < (params.beforeSeq || Infinity));
    return { events: [...rows.slice(0, params.limit), rows[0], { seq: 1000, payload: { swarmId: 'other' } }] };
  };
  let page = await auditPage(rpc, filter);
  assert.equal(page.rows.length, 50);
  assert.equal(page.more, true);
  offline = true;
  await assert.rejects(auditPage(rpc, filter, page), /offline/);
  offline = false;
  latest = 62;
  page = await auditPage(rpc, filter, page);
  assert.deepEqual(page.rows.map(e => e.seq), Array.from({length:50}, (_, i) => 62-i));
  const history = await auditPage(rpc, filter, null, page.rows.at(-1).seq);
  assert.equal(history.rows.length, 12);
  assert.equal(history.more, false);
});
test('Chinese summary includes task, denial and pause provenance without secrets', () => {
  const tasks = new Map([['t', { title: '回归' }]]);
  assert.match(auditSummary(event(1), tasks), /回归.*正在验证/);
  assert.match(auditSummary({kind:'agent.denied', payload:{action:'bash', message:'无权限'}}, tasks), /拒绝.*bash.*无权限/);
  const text = auditSummary({kind:'swarm.paused', payload:{source:'hq', reason:'检查', requestedBy:'owner', pauseId:'p1', sessionId:'hidden', exhaustedTaskIds:['t1']}}, tasks);
  for (const word of ['hq','检查','owner','p1','t1']) assert.ok(text.includes(word));
  assert.ok(!text.includes('hidden'));
});
