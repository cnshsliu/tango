// The frontend's two pure pieces, tested without a window: `node --test ui/tests/`.
// The renderer must never let model output become markup, and the view model must land every
// frame where the TUI would.
import test from 'node:test';
import assert from 'node:assert/strict';
import { escapeHtml, renderMarkdown } from '../markdown.js';
import { Session, BackgroundReconciler, toolKind, tokens, cost, briefOf, parseBrief, commit, updateCard } from '../view.js';

// ---- markdown: escaping first, formatting second

test('html in a reply is escaped, never rendered', () => {
  const html = renderMarkdown('<img src=x onerror="alert(1)">');
  assert.ok(!html.includes('<img'), html);
  assert.ok(html.includes('&lt;img'), html);
  const link = renderMarkdown('[x](javascript:alert(1))');
  assert.ok(!link.includes('<a '), 'only http(s) links become anchors');
});

test('a fenced block keeps its text and is not formatted', () => {
  const html = renderMarkdown('before\n```js\nconst a = **b** <c>;\n```\nafter');
  assert.ok(html.includes('<pre><code class="lang-js">'), html);
  assert.ok(html.includes('**b** &lt;c&gt;'), html);
  assert.ok(html.includes('<p>before</p>') && html.includes('<p>after</p>'), html);
});

test('bold, code and links work and stay escaped', () => {
  const html = renderMarkdown('**粗体** and `a<b` and [x](https://e.dev/?a="b")');
  assert.ok(html.includes('<strong>粗体</strong>'), html);
  assert.ok(html.includes('<code>a&lt;b</code>'), html);
  // quotes in a URL are already escaped, so they cannot close the attribute
  assert.ok(html.includes('href="https://e.dev/?a=&quot;b&quot;"'), html);
});

test('lists, headings, tables and quotes', () => {
  const html = renderMarkdown('# 标题\n\n- 一\n- 二\n\n1. a\n2. b\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> 引用');
  assert.ok(html.includes('<h3>标题</h3>'), html);
  assert.ok(html.includes('<ul><li>一</li><li>二</li></ul>'), html);
  assert.ok(html.includes('<ol><li>a</li><li>b</li></ol>'), html);
  assert.ok(html.includes('<table>') && html.includes('<td>1</td>'), html);
  assert.ok(html.includes('<blockquote>引用</blockquote>'), html);
});

test('a newline inside a paragraph is a line break, and blocks do not run together', () => {
  assert.equal(renderMarkdown('a\nb'), '<p>a<br>b</p>');
  assert.equal(renderMarkdown('a\n\nb'), '<p>a</p>\n<p>b</p>');
  assert.equal(renderMarkdown(''), '');
});

test('escape_html_covers_the_five', () => {
  assert.equal(escapeHtml(`<&>"'`), '&lt;&amp;&gt;&quot;&#39;');
});

// ---- the view model

test('text deltas stream into one turn and tools land by id', () => {
  const s = new Session();
  s.promptSent(1, 'run it');
  s.apply({ type: 'stream', event: { type: 'text', delta: 'Hel' } });
  s.apply({ type: 'stream', event: { type: 'text', delta: 'lo' } });
  assert.equal(s.stream.text, 'Hello');
  s.apply({ type: 'stream', event: { type: 'tool_call_start', id: 'c1', name: 'bash' } });
  const tool = s.lines.at(-1);
  assert.equal(tool.kind, 'tool');
  assert.equal(tool.tool, 'run');
  s.apply({ type: 'stream', event: { type: 'tool_call_delta', id: 'c1', delta: '{"comm' } });
  assert.equal(s.tool('c1').text, '', 'half an argument is not a command');
  s.apply({ type: 'stream', event: { type: 'tool_call_delta', id: 'c1', delta: 'and":"ls"}' } });
  assert.equal(s.tool('c1').text, 'ls');
  s.apply({ type: 'tool_result', call: { id: 'c1', name: 'bash', input: { command: 'ls' } }, ms: 7, isError: false, output: 'a' });
  assert.equal(s.tool('c1').status, 'done');
  assert.equal(s.tool('c1').output, 'a');
});

test('a result without a started line still appends one (a resumed session)', () => {
  const s = new Session();
  s.apply({ type: 'tool_result', call: { id: 'x', name: 'read', input: { path: '/a' } }, ms: 1, isError: true, output: 'no' });
  assert.equal(s.lines.length, 1);
  assert.equal(s.lines[0].status, 'failed');
});

test('background task progress never rewrites a foreground task row', () => {
  const s = new Session();
  s.apply({ type: 'stream', event: { type: 'tool_call_start', id: 'c9', name: 'task' } });
  s.apply({ type: 'task_progress', callId: 'c9', agent: 'general', step: 2, tool: 'bash', detail: 'ls' });
  assert.equal(s.tool('c9').text, 'task general · 2 · bash ls');
  s.apply({
    type: 'task_progress',
    callId: 'c9',
    taskId: 't1',
    agent: 'general',
    step: 3,
    tool: 'bash',
    detail: 'cargo test',
    background: true,
    sessionId: 'sub-9',
  });
  assert.equal(s.tool('c9').text, 'task general · 2 · bash ls', 'background progress is ignored here');
});

test('turn_end carries cost and context, notice and error become lines', () => {
  const s = new Session();
  s.apply({ type: 'turn_end', totalCostUsd: 0.25, contextTokens: 900, contextWindow: 200000 });
  assert.deepEqual([s.cost, s.contextTokens, s.contextWindow], [0.25, 900, 200000]);
  s.apply({ type: 'notice', text: 'hi' });
  s.apply({ type: 'error', message: 'boom' });
  assert.deepEqual(s.lines.map((l) => l.kind), ['notice', 'error']);
  assert.equal(s.lastError, 'boom');
});

test('a reset throws the discarded partial and the unfinished tool rows away', () => {
  const s = new Session();
  s.promptSent(1, 'run it');
  s.apply({ type: 'stream', event: { type: 'text', delta: 'half an answer' } });
  s.apply({ type: 'stream', event: { type: 'thinking', delta: 'hm' } });
  s.apply({ type: 'stream', event: { type: 'tool_call_start', id: 'c1', name: 'bash' } });
  s.apply({ type: 'tool_result', call: { id: 'c1', name: 'bash', input: { command: 'ls' } }, ms: 7, isError: false, output: 'a' });
  s.apply({ type: 'stream', event: { type: 'tool_call_start', id: 'c2', name: 'read' } });
  s.apply({ type: 'stream', event: { type: 'reset', reason: 'api_error: temporarily unavailable' } });
  assert.deepEqual(s.stream, { text: '', thinking: '' }, 'nothing of the discarded attempt is left');
  assert.equal(s.tool('c1').status, 'done', 'a call that finished is history');
  assert.equal(s.tool('c2'), null, 'the row of a call that never ran is gone');
  s.apply({ type: 'stream', event: { type: 'text', delta: 'fresh' } });
  assert.equal(s.stream.text, 'fresh', 'the retry writes over a clean screen');
});

test('steering keeps the answer so far and adds the new sentence', () => {
  const s = new Session();
  s.promptSent(1, 'first');
  s.apply({ type: 'stream', event: { type: 'text', delta: 'half an answer' } });
  s.apply({ type: 'steered', text: 'in English please' });
  assert.deepEqual(s.lines.map((l) => l.text), ['first', 'half an answer', 'in English please']);
  assert.equal(s.stream.text, '');
});

test('a brief is the command, path, url, query or pattern — nothing else', () => {
  assert.equal(briefOf({ command: 'cargo test' }), 'cargo test');
  assert.equal(briefOf({ path: '/a/b.rs' }), '/a/b.rs');
  assert.equal(briefOf({ url: 'https://x.dev' }), 'https://x.dev');
  assert.equal(briefOf({ query: 'auth' }), 'auth');
  assert.equal(briefOf({ pattern: 'TODO' }), 'TODO');
  assert.equal(briefOf({}), '');
  assert.equal(parseBrief('{"command":"ls"}'), 'ls');
  assert.equal(parseBrief('{"comm'), '');
});

test('what Rust says a message asks is what the window shows', () => {
  // the shape tango_desktop::markers returns
  const c = commit({ text: '要改吗？', choices: [{ label: '改', note: 'now' }], preview: [], todos: ['补测试'], suggests: [], done: true });
  assert.equal(c.text, '要改吗？');
  assert.equal(c.choices[0].label, '改');
  assert.deepEqual(c.todos, ['补测试']);
  assert.equal(c.done, true);
});

test('counts read like a status line', () => {
  assert.equal(tokens(999), '999');
  assert.equal(tokens(1200), '1.2k');
  assert.equal(tokens(12000), '12k');
  assert.equal(cost(0), '$0.00');
  assert.equal(cost(0.0043), '$0.0043');
  assert.equal(cost(1.5), '$1.50');
});

// ---- background result continuation (same handshake as the TUI)

test('background reconciler batches continue finishes after a prompt at a safe boundary once', () => {
  const r = new BackgroundReconciler();
  assert.equal(r.poll(0, true), null, 'no prompt yet: a restart never starts a turn');
  r.noteUserPrompt();
  r.onBackground({ event: 'started', item: { uid: 'process:a' } });
  assert.equal(r.poll(0, true), null, 'still running');
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:a', status: 'done', onComplete: 'continue' },
    pendingReconcile: true,
  });
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:b', status: 'failed', onComplete: 'continue' },
    pendingReconcile: true,
  });
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:n', status: 'done', onComplete: 'notify' },
    pendingReconcile: false,
  });
  assert.equal(r.poll(1000, false), null, 'unsafe UI waits');
  const action = r.poll(1000, true);
  assert.deepEqual(action.uids, ['process:a', 'process:b']);
  assert.equal(r.poll(1100, true), null, 'the in-flight batch is not sent twice');
  const done = r.onResult(
    true,
    { started: true, batch: ['process:a', 'process:b'], completed: true, interrupted: false },
    1200,
  );
  assert.match(done.notice.text, /handled/i);
  assert.equal(r.poll(2000, true), null, 'completed results are not re-run');
});

test('background reconciler backs off on busy and stops bounded failure retries', () => {
  const r = new BackgroundReconciler();
  r.noteUserPrompt();
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:x', status: 'done', onComplete: 'continue' },
    pendingReconcile: true,
  });
  assert.equal(r.poll(0, true).uids.length, 1);
  r.onResult(true, { started: false, reason: 'busy' }, 10);
  assert.equal(r.poll(100, true), null, 'backoff holds the retry');
  const retry = r.poll(3000, true);
  assert.deepEqual(retry.uids, ['process:x']);
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    r.onResult(
      true,
      { started: true, batch: ['process:x'], completed: false, interrupted: false },
      attempt * 100000,
    );
    if (attempt < 3) {
      assert.equal(r.poll(attempt * 100000 + 60000, true) !== null, true);
    }
  }
  assert.equal(r.waitPrompt, true);
  assert.equal(r.poll(999999, true), null, 'three failures wait for the next prompt');
  r.noteUserPrompt();
  assert.equal(r.waitPrompt, false);
  assert.equal(r.ride.has('process:x'), true, 'the next prompt rides the pending result');
});

test('background reconciler interrupted result waits for a prompt and rides it', () => {
  const r = new BackgroundReconciler();
  r.noteUserPrompt();
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:i', status: 'done', onComplete: 'continue' },
    pendingReconcile: true,
  });
  assert.ok(r.poll(0, true));
  r.onResult(true, { started: true, batch: ['process:i'], completed: false, interrupted: true }, 5);
  assert.equal(r.waitPrompt, true);
  assert.equal(r.pending.has('process:i'), true);
  assert.equal(r.poll(100000, true), null, 'a user stop is not retried automatically');
  r.noteUserPrompt();
  assert.equal(r.waitPrompt, false);
  assert.equal(r.pending.size, 0);
  assert.equal(r.ride.has('process:i'), true);
  r.onUserPromptResult(false, { stopReason: 'error' }, 90000);
  assert.equal(r.pending.has('process:i'), true, 'a failed riding prompt keeps the result');
});

test('a prompt that never reached serve returns its ridden results to the queue', () => {
  const r = new BackgroundReconciler();
  r.noteUserPrompt();
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:s', status: 'done', onComplete: 'continue' },
    pendingReconcile: true,
  });
  assert.ok(r.poll(0, true));
  r.onResult(true, { started: true, batch: ['process:s'], completed: false, interrupted: true }, 1);
  r.noteUserPrompt();
  assert.equal(r.ride.has('process:s'), true);
  r.userPromptSendFailed(10);
  assert.equal(r.pending.has('process:s'), true);
  assert.equal(r.ride.size, 0);
  assert.equal(r.poll(500, true), null, 'brief backoff after the failed prompt write');
  assert.deepEqual(r.poll(3000, true).uids, ['process:s']);
});

test('background reconciler restart decline stays pending until the next prompt', () => {
  const r = new BackgroundReconciler();
  r.noteUserPrompt();
  r.onBackground({
    event: 'finished',
    item: { uid: 'process:r', status: 'done', onComplete: 'continue' },
    pendingReconcile: true,
  });
  assert.ok(r.poll(0, true));
  r.onResult(true, { started: false, reason: 'restart' }, 1);
  assert.equal(r.waitPrompt, true);
  assert.equal(r.poll(999999, true), null);
  r.noteUserPrompt();
  assert.equal(r.ride.has('process:r'), true);
  r.reset();
  assert.equal(r.ride.size, 0, 'a new serve/session starts clean');
  assert.equal(r.poll(0, true), null);
});

// ---- the update card

test('the update card names the version and the package, or stays away', () => {
  const u = {
    version: '0.3.0',
    notesUrl: 'https://github.com/cnshsliu/tango/releases/tag/v0.3.0',
    downloadUrl: 'https://github.com/cnshsliu/tango/releases/download/v0.3.0/Tango_0.3.0_amd64.AppImage',
  };
  const card = updateCard(u, null);
  assert.equal(card.title, 'Update Available · 有新版本');
  assert.ok(card.body.includes('Tango v0.3.0'), card.body);
  assert.ok(card.downloads && card.go.includes('下载'));
  assert.equal(card.notes, u.notesUrl);

  // a release with no package for this platform sends the person to its page
  const page = updateCard({ ...u, downloadUrl: u.notesUrl }, null);
  assert.equal(page.downloads, false);
  assert.equal(page.go, 'Get it · 去下载');
  assert.ok(!page.body.includes('下载安装包'), page.body);

  // nothing newer, or this version was dismissed
  assert.equal(updateCard(null, null), null);
  assert.equal(updateCard({ version: '' }, null), null);
  assert.equal(updateCard(u, '0.3.0'), null);
  assert.ok(updateCard(u, '0.2.9'), 'another dismissed version does not hide this one');
});
