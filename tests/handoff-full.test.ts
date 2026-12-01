import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fullTranscript } from '../src/core/handoff.js';
import type { Message } from '../src/core/types.js';

const user = (text: string): Message => ({ role: 'user', content: [{ type: 'text', text }] });
const asst = (text: string): Message => ({ role: 'assistant', content: [{ type: 'text', text }] });

test('handoff --full: text in full, one line per tool call, no tool output, images as a placeholder', () => {
  const msgs: Message[] = [
    user('fix the login bug'),
    {
      role: 'assistant',
      content: [
        { type: 'thinking', text: 'SECRET-THOUGHT' },
        { type: 'text', text: 'Looking at the tests.' },
        { type: 'tool_call', id: 't1', name: 'bash', input: { command: 'npm test -- login' } }
      ]
    },
    { role: 'user', content: [{ type: 'tool_result', toolCallId: 't1', content: [{ type: 'text', text: 'HUGE-TOOL-OUTPUT' }] }] },
    { role: 'assistant', content: [{ type: 'tool_call', id: 't2', name: 'edit', input: { path: 'src/login.ts', old: 'a', new: 'b' } }] },
    { role: 'user', content: [{ type: 'tool_result', toolCallId: 't2', content: [{ type: 'text', text: 'ok' }] }] },
    asst('Fixed: the token check was inverted.'),
    { role: 'user', content: [{ type: 'text', text: 'look at this' }, { type: 'image', mimeType: 'image/png', data: 'AAAA' }] }
  ];
  const t = fullTranscript(msgs);
  assert.match(t, /^user: fix the login bug/);
  assert.match(t, /assistant: Looking at the tests\./);
  assert.match(t, / {2}→ bash: npm test -- login/);
  assert.match(t, / {2}→ edit: src\/login\.ts/);
  assert.match(t, /assistant: Fixed: the token check was inverted\./);
  assert.match(t, /user: look at this\nuser: \[image\]/);
  assert.ok(!t.includes('HUGE-TOOL-OUTPUT'), 'tool output is left out');
  assert.ok(!t.includes('SECRET-THOUGHT'), 'thinking is left out');
  assert.ok(!t.includes('AAAA'), 'no image data');
});

test('handoff --full: over budget the oldest turns go first, the compaction summary stays, a line counts them', () => {
  const big = 'x'.repeat(3500); // ≈1000 tokens
  const msgs: Message[] = [user('<summary of earlier conversation>\nEARLY-GOAL\n</summary>')];
  for (let i = 0; i < 10; i++) msgs.push(user(`TURN-${i} ${big}`), asst(`reply ${i}`));
  const t = fullTranscript(msgs, 3000);
  assert.ok(t.startsWith('<summary of earlier conversation>\nEARLY-GOAL'), 'summary kept at the head');
  assert.ok(t.includes('TURN-9') && t.includes('TURN-8'), 'newest turns kept');
  assert.ok(!t.includes('TURN-0 '), 'oldest turn dropped');
  const m = t.match(/\[… (\d+) earlier turns omitted to stay under ~3k tokens\]/);
  assert.ok(m, t.slice(0, 300));
  assert.ok(t.length <= 3000 * 3.5 + 200, `size ${t.length}`);
  // the omitted count plus what is left adds up to the 10 turns
  const left = (t.match(/user: TURN-/g) ?? []).length;
  assert.equal(Number(m![1]) + left, 10);
});

test('handoff --full: a single turn over budget is cut from its start; nothing to copy is empty', () => {
  const t = fullTranscript([user('START ' + 'y'.repeat(20_000) + ' END')], 1000);
  assert.ok(t.startsWith('…') && t.endsWith('END') && !t.includes('START'));
  assert.equal(fullTranscript([]), '');
  assert.equal(fullTranscript([{ role: 'user', content: [{ type: 'tool_result', toolCallId: 'x', content: [] }] }]), '');
});
