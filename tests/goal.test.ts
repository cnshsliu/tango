import test from 'node:test';
import assert from 'node:assert/strict';
import { goalAchieved, goalPrompt } from '../src/core/goal.js';

test('goalAchieved: only explicit non-negated affirmatives clear the goal', () => {
  for (const yes of ['YES', 'yes', 'YES.', 'DONE', '是', '是，已完成', '已达成', '已完成', '达成', '目标完成']) assert.equal(goalAchieved(yes), true, yes);
  // the regression: negations contain the affirmative keywords and used to clear standing goals
  for (const no of ['NO', 'no', 'NO，尚未完成', '否，未完成', '还没有完成', 'NOT YET', 'not done', '未完成', '无法达成', 'NO - migration still has M5/M6 left', '目标未达成'])
    assert.equal(goalAchieved(no), false, no);
  // prose that neither affirms nor negates keeps working (safe side)
  for (const other of ['', '   ', '剩余 M5/M6 未动', 'The migration continues', '继续推进']) assert.equal(goalAchieved(other), false, other);
});

test('goalPrompt carries the autopilot directive', () => {
  const p = goalPrompt('把迁移做完');
  assert.ok(p.includes('把迁移做完'));
  assert.ok(p.includes('autopilot'));
  assert.ok(p.includes('不要停下来'));
});
