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
