/**
 * /goal auto-continuation decisions, kept pure so they can be unit-tested.
 *
 * The check ask ("目标是否已达成？只回答 YES 或 NO") is answered by a model that may wrap its
 * verdict in prose — and a negation ("NO，尚未完成") contains the very words an affirmative
 * substring match looks for. The old keyword-anywhere test therefore cleared standing goals
 * mid-migration and the session sat idle until the user typed 继续. Only an explicit,
 * non-negated affirmative at the start of the answer counts as done; anything else continues.
 */

/** True only for an explicit, non-negated "yes/done" verdict. */
export function goalAchieved(ans: string): boolean {
  const s = ans.trim();
  if (!s) return false;
  // any negation anywhere means "not done", even if the sentence also says 完成/达成
  if (/\bNO\b|\bNOT\b|否|尚未|未完成|没有|还没|未能|无法|not yet|not done|incomplete/i.test(s)) return false;
  // affirmative must lead the answer (YES / DONE / 是 / 已达成 / 已完成 / 达成)
  return /^(YES|DONE)\b/i.test(s) || /^(是|已达成|已完成|达成|目标完成|目标已达成)/.test(s);
}

/** The synthetic prompt each auto-continuation round runs. */
export function goalPrompt(text: string): string {
  return `继续推进目标：${text}。全程 autopilot：不要停下来询问或等待确认，一直做到目标达成；完成后明确说明。`;
}
