// The session as a view model: serve's frames in, the conversation's shape out.
//
// Nothing here touches the DOM. The plan's rule is "judgement in Rust, rendering in the window":
// what a message asks (?choice, ?todos) and what a tool line says come from Rust
// (`invoke('markers')` / `invoke('brief')`); this file only decides where a frame lands in the
// conversation. That makes it testable without a window (tests/view.test.mjs).

/** The name a tool line shows after the gear, from the tool's own name. */
export function toolKind(name) {
  if (name === 'bash') return 'run';
  if (name === 'write' || name === 'edit' || name === 'notebook') return 'write';
  if (name === 'read') return 'read';
  if (name === 'grep' || name === 'find' || name === 'websearch') return 'search';
  if (name === 'task') return 'task';
  if (name === 'lsp') return 'lsp';
  return name;
}

/** A short "3 秒" / "1.2k" style count for the status line. */
export function tokens(n) {
  if (!n) return '0';
  if (n < 1000) return String(n);
  if (n < 1000000) return `${(n / 1000).toFixed(n < 10000 ? 1 : 0)}k`;
  return `${(n / 1000000).toFixed(1)}M`;
}

export function cost(usd) {
  if (!usd) return '$0.00';
  return usd < 0.01 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`;
}

/** One line of the conversation. */
export function line(kind, fields = {}) {
  return { kind, text: '', ...fields };
}

export class Session {
  constructor() {
    /** finished lines: user, assistant, thinking, tool, notice, error, retry */
    this.lines = [];
    /** the turn being streamed: text and thinking arrive as deltas */
    this.stream = { text: '', thinking: '' };
    this.busy = false;
    /** an open ?choice block, with the preview lines under it */
    this.choices = null;
    /** to-dos the model added (?todos) or the user typed */
    this.todos = [];
    /** prompts waiting for the running turn; the window shows and sends them */
    this.queue = [];
    /** the serve id of the prompt whose result ends the current turn */
    this.promptId = null;
    this.cost = 0;
    this.contextTokens = 0;
    this.contextWindow = 0;
    this.lastError = null;
  }

  /** A prompt is on its way to serve: it becomes the user's line and the turn starts. */
  promptSent(id, text, display) {
    this.lines.push(line('user', { text: display ?? text }));
    this.promptId = id;
    this.busy = true;
    this.stream = { text: '', thinking: '' };
  }

  /** A `?choice` block is answered: the panel goes away. */
  closeChoices() {
    this.choices = null;
  }

  /** One frame. Returns `{ send: [frame], committed: bool }` for the window to act on. */
  apply(frame) {
    const out = { send: [], committed: false };
    switch (frame.type) {
      case 'stream': {
        const ev = frame.event ?? {};
        if (ev.type === 'text') {
          this.stream.text += ev.delta ?? '';
        } else if (ev.type === 'thinking') {
          this.stream.thinking += ev.delta ?? '';
        } else if (ev.type === 'tool_call_start') {
          this.lines.push(line('tool', {
            toolId: ev.id ?? '',
            name: ev.name ?? '?',
            tool: toolKind(ev.name ?? ''),
            text: '',
            status: 'running',
            call: '',
            output: '',
            open: false,
          }));
        } else if (ev.type === 'tool_call_delta') {
          const t = this.tool(ev.id);
          if (t) {
            t.call += ev.delta ?? '';
            // the running line shows the command once its arguments parse, not JSON noise
            const brief = parseBrief(t.call);
            if (brief) t.text = brief;
          }
        } else if (ev.type === 'reset') {
          // the attempt died mid-stream on a hub that retries one (transport.rs) and the request
          // is going out again: nothing it showed is part of the answer, and the calls it had
          // started never ran (the `retry` frame right after says what happened)
          this.stream = { text: '', thinking: '' };
          this.lines = this.lines.filter((l) => !(l.kind === 'tool' && l.status === 'running'));
        }
        break;
      }
      case 'message': {
        // the assistant's text is complete; markers are read by Rust before this is called
        break;
      }
      case 'tool_result': {
        const id = frame.call?.id ?? '';
        const t = this.tool(id);
        const target = t ?? line('tool', { toolId: id, name: frame.call?.name ?? '?', tool: toolKind(frame.call?.name ?? '') });
        target.status = frame.isError ? 'failed' : 'done';
        target.ms = frame.ms ?? 0;
        target.output = frame.output ?? '';
        target.call = briefOf(frame.call?.input) ?? target.call;
        if (!t) this.lines.push(target);
        break;
      }
      case 'turn_end': {
        if (typeof frame.totalCostUsd === 'number') this.cost = frame.totalCostUsd;
        this.contextTokens = frame.contextTokens ?? frame.usage?.input ?? this.contextTokens;
        this.contextWindow = frame.contextWindow ?? this.contextWindow;
        break;
      }
      case 'notice': {
        this.lines.push(line('notice', { text: frame.text ?? '' }));
        break;
      }
      case 'error': {
        this.lastError = frame.message ?? 'error';
        this.lines.push(line('error', { text: frame.message ?? 'error', fatal: !!frame.fatal }));
        break;
      }
      case 'retry': {
        this.lines.push(line('retry', {
          text: frame.text ?? `⟳ retry ${frame.attempt}/${frame.max}: ${frame.reason ?? '?'}`,
        }));
        break;
      }
      case 'steered': {
        // the new sentence continues the turn; what already streamed stays above it
        if (this.stream.thinking) this.lines.push(line('thinking', { text: this.stream.thinking }));
        if ((this.stream.text ?? '').trim()) this.lines.push(line('assistant', { text: this.stream.text }));
        this.stream = { text: '', thinking: '' };
        this.lines.push(line('user', { text: frame.display ?? frame.text ?? '' }));
        break;
      }
      case 'predict': {
        // the guesses ride on a choices panel; nothing is decided here
        break;
      }
      case 'task_progress': {
        // A background task's progress belongs to the Background Center; never rewrite a
        // foreground tool row with it.
        if (frame.background) break;
        const t = this.tool(frame.callId);
        if (t) t.text = `task ${frame.agent} · ${frame.step} · ${frame.tool} ${frame.detail ?? ''}`.trim();
        break;
      }
      case 'notice_clear':
        break;
      default:
        break;
    }
    return out;
  }

  tool(id) {
    if (!id) return null;
    for (let i = this.lines.length - 1; i >= 0; i -= 1) {
      const l = this.lines[i];
      if (l.kind === 'tool' && l.toolId === id) return l;
    }
    return null;
  }
}

/** Delay before re-offering a declined/failed automatic background reconciliation (ms). */
export function backgroundRetryDelay(attempt) {
  const secs = [0, 2, 4, 8, 16, 30][Math.min(Math.max(attempt, 0), 5)];
  return secs * 1000;
}

/**
 * The desktop side of the same background-result handshake the TUI speaks:
 * observe live `background` frames, wait for a user prompt in this serve and a safe UI
 * boundary, then ask the caller to send ONE `background_reconcile` with waitForOutcome.
 * Pure state machine: no DOM, timers, or invoke; `now` is passed in milliseconds so tests
 * are deterministic.
 */
export class BackgroundReconciler {
  constructor() {
    this.reset();
  }

  /** A new serve/session: history/receipts from the old one never trigger a turn here. */
  reset() {
    this.pending = new Set();
    this.inflight = [];
    this.ride = new Set();
    this.running = new Set();
    this.seenFinished = new Set();
    this.waiting = false;
    this.waitPrompt = false;
    this.retryAt = 0;
    this.attempts = 0;
    this.busyAttempts = 0;
    this.userPrompted = false;
  }

  /** A real user prompt is being sent: its server turn claims pending results and rides them. */
  noteUserPrompt() {
    this.userPrompted = true;
    this.waitPrompt = false;
    this.retryAt = 0;
    this.attempts = 0;
    this.busyAttempts = 0;
    for (const uid of this.pending) this.ride.add(uid);
    this.pending.clear();
  }

  /** A live Background Center transition from serve. */
  onBackground(frame) {
    const item = frame?.item;
    const uid = item?.uid;
    if (!uid) return;
    if (frame.event === 'started') {
      this.running.add(uid);
      return;
    }
    if (frame.event !== 'finished') return;
    this.running.delete(uid);
    if (this.seenFinished.has(uid)) return;
    this.seenFinished.add(uid);
    if (
      frame.pendingReconcile &&
      item.onComplete === 'continue' &&
      (item.status === 'done' || item.status === 'failed')
    ) {
      this.pending.add(uid);
      this.attempts = 0;
      this.busyAttempts = 0;
      this.retryAt = 0;
    }
  }

  /**
   * Ask for the next automatic batch, or null. `safe` is the window's local boundary:
   * idle, no draft/images, no permission/picker/choices/queue.
   */
  poll(now, safe) {
    if (!this.userPrompted || !safe || this.waiting || this.waitPrompt) return null;
    if (!this.pending.size) return null;
    if (this.retryAt && now < this.retryAt) return null;
    const uids = [...this.pending];
    this.pending.clear();
    this.inflight = uids;
    this.waiting = true;
    return { uids };
  }

  /** The window could not write the request (disconnected): keep it for a later try. */
  sendFailed(now) {
    if (!this.waiting) return null;
    const batch = this.inflight.slice();
    this.inflight = [];
    this.waiting = false;
    for (const uid of batch) this.pending.add(uid);
    this.attempts = Math.min(this.attempts + 1, 5);
    this.retryAt = now + backgroundRetryDelay(this.attempts);
    return batch;
  }

  /** A user prompt could not be written to serve: keep the results it was meant to ride. */
  userPromptSendFailed(now) {
    const ridden = [...this.ride];
    this.ride.clear();
    for (const uid of ridden) this.pending.add(uid);
    if (ridden.length) this.retryAt = now + backgroundRetryDelay(1);
    return ridden;
  }

  /** The final result of the in-flight reconcile turn. */
  onResult(ok, data, now) {
    if (!this.waiting) return null;
    const batch = this.inflight.slice();
    this.inflight = [];
    this.waiting = false;
    if (ok && data?.started === false) {
      if (data.reason === 'notify-only') {
        this.pending = new Set([...this.pending].filter((u) => !batch.includes(u)));
        this.attempts = 0;
        this.retryAt = 0;
        return { batch, notice: { tone: 'muted', text: 'Background results already handled · 后台结果无需处理' } };
      }
      for (const uid of batch) this.pending.add(uid);
      this.retryAt = 0;
      if (data.reason === 'restart') {
        this.waitPrompt = true;
        return {
          batch,
          notice: {
            tone: 'muted',
            text: `⏳ ${batch.length} background result(s) wait for your next prompt · 下次提问时一并处理`,
          },
        };
      }
      this.busyAttempts = Math.min(this.busyAttempts + 1, 5);
      this.retryAt = now + backgroundRetryDelay(this.busyAttempts);
      return {
        batch,
        notice: { tone: 'muted', text: '⏳ Background results pending; will retry · 后台结果稍后自动继续' },
      };
    }
    if (ok && data?.completed === true) {
      this.pending = new Set([...this.pending].filter((u) => !batch.includes(u)));
      this.attempts = 0;
      this.busyAttempts = 0;
      this.retryAt = 0;
      this.waitPrompt = false;
      const running = this.running.size;
      return {
        batch,
        notice: {
          tone: 'ok',
          text: running
            ? `✓ Background results handled · 后台结果已处理 · ${running} still running`
            : '✓ Background results handled · 后台结果已处理',
        },
      };
    }
    for (const uid of batch) this.pending.add(uid);
    if (data?.interrupted === true) {
      this.waitPrompt = true;
      this.retryAt = 0;
      return {
        batch,
        notice: {
          tone: 'muted',
          text: `⏸ ${batch.length} background result(s) kept for your next prompt · 已暂停，下次提问时一并处理`,
        },
      };
    }
    this.attempts += 1;
    if (this.attempts >= 3) {
      this.waitPrompt = true;
      this.retryAt = 0;
      return {
        batch,
        notice: {
          tone: 'warn',
          text: `! ${batch.length} background result(s) not handled yet; kept for the next prompt or completion · 已保留`,
        },
      };
    }
    this.retryAt = now + backgroundRetryDelay(this.attempts);
    return {
      batch,
      notice: { tone: 'warn', text: '! Background result handling failed; will retry · 稍后自动重试' },
    };
  }

  /** Result of an ordinary user prompt that may have carried (ridden) pending receipts. */
  onUserPromptResult(ok, data, now) {
    const ridden = [...this.ride];
    this.ride.clear();
    if (!ridden.length) return null;
    const accepted =
      ok &&
      !data?.blocked &&
      !['aborted', 'content_filter', 'error', 'omit_images'].includes(data?.stopReason);
    if (accepted) return null;
    for (const uid of ridden) this.pending.add(uid);
    this.busyAttempts = 0;
    this.attempts += 1;
    if (this.attempts >= 3) {
      this.waitPrompt = true;
      this.retryAt = 0;
    } else {
      this.retryAt = now + backgroundRetryDelay(this.attempts);
    }
    return { batch: ridden };
  }
}

/** The command a partial JSON argument stream is writing, once it is whole. */
export function parseBrief(args) {
  if (!args) return '';
  try {
    const v = JSON.parse(args);
    return briefOf(v);
  } catch {
    return '';
  }
}

/** What a tool call says after its name — the same rule the ⚙ line uses. */
export function briefOf(input) {
  if (!input || typeof input !== 'object') return '';
  for (const key of ['command', 'path', 'url', 'query', 'pattern']) {
    if (typeof input[key] === 'string' && input[key]) return input[key];
  }
  return '';
}

/** The line a message commits as, once Rust has read its markers. */
export function commit(markersResult) {
  return {
    text: markersResult?.text ?? '',
    choices: markersResult?.choices?.length ? markersResult.choices : null,
    preview: markersResult?.preview ?? [],
    todos: markersResult?.todos ?? [],
    suggests: markersResult?.suggests ?? [],
    done: !!markersResult?.done,
  };
}

/**
 * What the update card says, from the shell's `check_update` answer (`version`, `notesUrl`,
 * `downloadUrl`): null when there is nothing to say — no newer release, or this version was
 * dismissed until the next one. The card is a corner note, never a dialog: a running session
 * is not interrupted.
 */
export function updateCard(update, dismissed) {
  if (!update || !update.version) return null;
  if (dismissed === update.version) return null;
  const downloads = update.downloadUrl && update.downloadUrl !== update.notesUrl;
  return {
    version: update.version,
    title: 'Update Available · 有新版本',
    body: downloads
      ? `Tango v${update.version} is ready. Your sessions won't be interrupted — the download only brings the package; install it when it suits you. / 新版本已发布。更新不会打断正在进行的会话：这里只下载安装包，方便时再安装。`
      : `Tango v${update.version} is ready. Your sessions won't be interrupted. / 新版本已发布，更新不会打断正在进行的会话。`,
    notes: update.notesUrl,
    notesLabel: 'Release notes · 更新说明',
    downloads,
    go: downloads ? 'Update · 下载更新' : 'Get it · 去下载',
  };
}
