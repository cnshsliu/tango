// The window's script: Tauri's commands and events in, DOM out.
//
// Everything that decides *what* something means is Rust's (markers, briefs, the session
// itself); the view model in view.js says where a frame lands; this file draws it and sends
// what the user does.
import { renderMarkdown } from './markdown.js';
import { Session, BackgroundReconciler, toolKind, tokens, cost, commit, updateCard } from './view.js';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

// a broken page is a line in the launcher's log, never a window that silently does nothing
const report = (err) => {
  try {
    invoke('ui_error', { message: String(err?.stack || err) });
  } catch {
    /* the bridge itself is what is broken */
  }
};
window.addEventListener('error', (e) => report(e.error ?? e.message));
window.addEventListener('unhandledrejection', (e) => report(e.reason));
const el = {
  chat: $('chat'),
  input: $('input'),
  send: $('send'),
  interrupt: $('interrupt'),
  sessionName: $('session-name'),
  status: $('status'),
  sessionList: $('session-list'),
  newSession: $('new-session'),
  openFolder: $('open-folder'),
  swarmView: $('swarm-view'),
  swarmModal: $('swarm-modal'),
  swarmFrame: $('swarm-frame'),
  swarmClose: $('swarm-close'),
  choices: $('choices'),
  todos: $('todos'),
  todosCount: $('todos-count'),
  attachments: $('attachments'),
  file: $('file'),
  model: $('model'),
  queueBtn: $('queue-btn'),
  queueN: $('queue-n'),
  mode: $('mode'),
  perm: $('permission'),
  permTitle: $('perm-title'),
  permReason: $('perm-reason'),
  permCall: $('perm-call'),
  permRules: $('perm-rules'),
  permAllow: $('perm-allow'),
  permReject: $('perm-reject'),
  permAlways: $('perm-always'),
  picker: $('picker'),
  pickerTitle: $('picker-title'),
  pickerFilter: $('picker-filter'),
  pickerList: $('picker-list'),
  toast: $('toast'),
  update: $('update'),
  updateTitle: $('update-title'),
  updateBody: $('update-body'),
  updateNotes: $('update-notes'),
  updateGo: $('update-go'),
  updateClose: $('update-close'),
};

const state = {
  session: null,
  epoch: 0,
  sessionId: '',
  name: '',
  model: '',
  effort: '',
  efforts: [],
  mode: '',
  cwd: '',
  branch: '',
  busy: false,
  nextId: 1,
  pending: new Map(), // our id → what the answer is for
  sessions: [],
  models: [],
  images: [], // {path, name}
  permission: null,
  connected: false,
  background: new BackgroundReconciler(),
  backgroundLine: null,
};

const view = new Session();

// ---------------------------------------------------------------- helpers

function toast(text, ms = 2600) {
  el.toast.textContent = text;
  el.toast.classList.remove('hidden');
  clearTimeout(toast.t);
  toast.t = setTimeout(() => el.toast.classList.add('hidden'), ms);
}

function cmd(name, extra = {}) {
  return { cmd: name, ...extra };
}

/** Send a serve command with our own id; `what` says what its answer is for. */
async function send(frame, what = null) {
  if (!state.connected) {
    toast('还没有会话 / no session yet');
    return null;
  }
  const line = { id: state.nextId++, ...frame };
  if (what) state.pending.set(line.id, what);
  try {
    await invoke('send', { line: JSON.stringify(line) });
  } catch (e) {
    toast(String(e));
    return null;
  }
  return line.id;
}

function scrollToBottom(force = false) {
  const near = el.chat.scrollHeight - el.chat.scrollTop - el.chat.clientHeight < 140;
  if (force || near) el.chat.scrollTop = el.chat.scrollHeight;
}

/** One mutable line for automatic background-result work, like the TUI's status line. */
function backgroundStatus(text, tone = 'muted') {
  const kind = tone === 'warn' ? 'error' : 'notice';
  if (state.backgroundLine && view.lines.includes(state.backgroundLine)) {
    state.backgroundLine.text = text;
    state.backgroundLine.kind = kind;
  } else {
    state.backgroundLine = { kind, text };
    view.lines.push(state.backgroundLine);
  }
  renderChat();
  scrollToBottom();
}

/** Can an automatic background-result turn start without touching what the user is doing? */
function backgroundSafe() {
  return (
    state.connected &&
    !view.busy &&
    !state.permission &&
    !el.perm.open &&
    !el.picker.open &&
    !view.choices &&
    el.choices.classList.contains('hidden') &&
    !(el.input.value ?? '').trim() &&
    state.images.length === 0 &&
    view.queue.length === 0
  );
}

/** The window's side of the background-result safety handshake (same protocol as the TUI). */
async function pumpBackground() {
  if (!state.connected) return;
  const next = state.background.poll(Date.now(), backgroundSafe());
  if (!next) return;
  view.busy = true;
  state.busy = true;
  backgroundStatus(
    `⟳ Processing ${next.uids.length} background result(s)… · 正在处理后台结果`,
    'muted',
  );
  renderStatus();
  renderChat();
  const id = await send(
    { cmd: 'background_reconcile', uids: next.uids, waitForOutcome: true },
    'background-reconcile',
  );
  if (id == null) {
    state.background.sendFailed(Date.now());
    view.busy = false;
    state.busy = false;
    backgroundStatus('! Background result handling failed to start; will retry · 稍后重试', 'warn');
    renderStatus();
    renderChat();
  }
}

// ---------------------------------------------------------------- rendering

function node(tag, cls, text) {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
}

function renderTool(l) {
  const details = node('details', `tool ${l.status === 'failed' ? 'failed' : ''}`);
  if (l.open) details.open = true;
  details.addEventListener('toggle', () => { l.open = details.open; });
  const summary = node('summary');
  summary.append(node('span', 'name', l.status === 'running' ? '⚙ …' : l.status === 'failed' ? '⚙ ⚠' : '⚙'));
  summary.append(node('span', 'name', `${l.name}`));
  summary.append(node('span', 'what', l.text || ''));
  if (l.ms && l.status !== 'running') summary.append(node('span', 'ms', `${l.ms}ms`));
  details.append(summary);
  if (l.call && l.call !== l.text) details.append(node('div', 'call', `$ ${l.call}`));
  if (l.output) details.append(node('pre', '', l.output));
  return details;
}

function renderThinking(l) {
  const d = node('details', 'think');
  if (l.open) d.open = true;
  const s = node('summary', '', `🤖 思考 · thinking`);
  d.append(s);
  const body = node('div', 'body', l.text);
  d.append(body);
  d.addEventListener('toggle', () => { l.open = d.open; });
  return d;
}

function renderLine(l) {
  if (l.kind === 'tool') return renderTool(l);
  if (l.kind === 'thinking') return renderThinking(l);
  const wrap = node('div', `msg ${l.kind}`);
  const who = {
    user: '❯ 你 · you',
    assistant: '● tango',
    notice: '· notice',
    error: '! error',
    retry: '⟳ retry',
  }[l.kind] ?? '';
  if (who) wrap.append(node('div', 'who', who));
  const body = node('div', 'body');
  if (l.kind === 'assistant') {
    body.innerHTML = renderMarkdown(l.text);
  } else {
    body.textContent = l.text;
  }
  wrap.append(body);
  return wrap;
}

let frameQueued = false;
function renderChat() {
  if (frameQueued) return;
  frameQueued = true;
  requestAnimationFrame(() => {
    frameQueued = false;
    const atBottom = el.chat.scrollHeight - el.chat.scrollTop - el.chat.clientHeight < 140;
    el.chat.replaceChildren(...view.lines.map(renderLine));
    // the streaming turn: thinking and text, with a caret while the model is talking
    if (view.busy) {
      const live = node('div', 'msg assistant streaming');
      live.append(node('div', 'who', '● tango'));
      if (view.stream.thinking && !view.stream.text) {
        const d = node('details', 'think');
        d.open = true;
        d.append(node('summary', '', '🤖 思考 · thinking'));
        d.append(node('div', 'body', view.stream.thinking));
        live.append(d);
      }
      const body = node('div', 'body');
      body.innerHTML = renderMarkdown(view.stream.text);
      live.append(body);
      el.chat.append(live);
    }
    if (atBottom) el.chat.scrollTop = el.chat.scrollHeight;
  });
}

function renderStatus() {
  const bits = [];
  if (state.model) bits.push(state.model + (state.effort && state.effort !== 'off' ? ` · ${state.effort}` : ''));
  if (view.contextWindow) bits.push(`ctx ${tokens(view.contextTokens)}/${tokens(view.contextWindow)}`);
  if (view.cost) bits.push(cost(view.cost));
  if (state.mode) bits.push(state.mode);
  if (state.branch) bits.push(`⌥ ${state.branch}`);
  el.status.textContent = bits.join('  ·  ');
  el.mode.textContent = state.mode ? `mode: ${state.mode}` : '';
  el.model.textContent = state.model ? state.model.split('/').pop() : 'model';
  el.sessionName.textContent = state.name || state.sessionId || '—';
  el.interrupt.classList.toggle('hidden', !view.busy);
  el.queueN.textContent = String(view.queue.length);
  el.queueBtn.classList.toggle('hidden', view.queue.length === 0);
}

function renderSessions() {
  el.sessionList.replaceChildren(
    ...state.sessions.map((s) => {
      const row = node('div', `session ${s.id === state.sessionId ? 'active' : ''}`);
      row.append(node('div', 'title', s.name || s.topic || s.id));
      row.append(node('div', 'meta', `${shortId(s.id)}  ${s.cwd ?? ''}`));
      row.title = s.topic || s.id;
      row.addEventListener('click', () => openSession(s.id));
      return row;
    }),
  );
  if (!state.sessions.length) el.sessionList.append(node('div', 'dim small', 'No sessions yet.'));
}

/** The folder picker: a session started in the directory the user picks. */
async function openFolder() {
  try {
    const dir = await invoke('choose_folder');
    if (!dir) return; // cancelled
    localStorage.setItem('tango.cwd', dir);
    state.cwd = dir;
    await newSession();
  } catch (e) {
    toast(String(e), 5000);
  }
}

/** The Swarm command center, embedded in the window (same Tauri shell). */
async function openSwarmDashboard() {
  try {
    const url = await invoke('swarm_dashboard_url');
    if (!url) {
      toast('Swarm 指挥中心未启用：配置 swarm.dashboardPort 并启动 runtime / Swarm dashboard is not configured', 6000);
      return;
    }
    el.swarmFrame.src = url;
    el.swarmModal.classList.remove('hidden');
  } catch (e) {
    toast(String(e), 5000);
  }
}

function closeSwarmDashboard() {
  el.swarmModal.classList.add('hidden');
  el.swarmFrame.src = 'about:blank';
}

function shortId(id) {
  return String(id ?? '').replace(/-.*/, '').slice(0, 8);
}

function renderTodos() {
  el.todosCount.textContent = view.todos.length ? String(view.todos.length) : '';
  el.todos.replaceChildren(
    ...view.todos.map((t) => {
      const row = node('div', `todo ${t.done ? 'done' : ''} ${t.kind === 'choice' ? 'clickable' : ''}`);
      row.append(node('span', 'dot', t.done ? '✓' : '·'));
      row.append(node('span', '', t.text));
      if (t.kind === 'choice' && t.choices) {
        row.title = '仍然可以回答 / still answerable';
        row.addEventListener('click', () => showChoices(t.text, [], t.choices));
      }
      return row;
    }),
  );
  if (!view.todos.length) el.todos.append(node('div', 'dim small', '空 · empty'));
}

function showChoices(question, preview, options) {
  el.choices.replaceChildren();
  if (question) el.choices.append(node('h3', '', question));
  for (const p of preview ?? []) el.choices.append(node('div', 'preview', p));
  options.forEach((o, i) => {
    const b = node('button', 'choice');
    b.append(node('span', '', `${i + 1}. ${o.label}`));
    if (o.note) b.append(node('span', 'note', o.note));
    b.addEventListener('click', () => {
      view.closeChoices();
      el.choices.classList.add('hidden');
      el.choices.replaceChildren();
      submit(o.label);
    });
    el.choices.append(b);
  });
  el.choices.classList.remove('hidden');
}

function hideChoices() {
  el.choices.classList.add('hidden');
  el.choices.replaceChildren();
}

function renderAttachments() {
  el.attachments.replaceChildren(
    ...state.images.map((img) => {
      const chip = node('span', 'chip', `▣ ${img.name}`);
      const x = node('button', '', '×');
      x.addEventListener('click', () => {
        state.images = state.images.filter((i) => i !== img);
        renderAttachments();
      });
      chip.append(x);
      return chip;
    }),
  );
}

// ---------------------------------------------------------------- frames

function onFrame(f) {
  if (f._epoch && state.epoch && f._epoch !== state.epoch) return; // a replaced child's late frame
  switch (f.type) {
    case 'hello': {
      state.background.reset();
      state.backgroundLine = null;
      state.sessionId = f.sessionId ?? '';
      state.model = f.model ?? '';
      state.effort = f.effort ?? '';
      state.efforts = f.efforts ?? [];
      state.mode = f.mode ?? '';
      state.cwd = f.cwd ?? '';
      state.branch = f.branch ?? '';
      state.name = f.sessionName || f.sessionAlias || '';
      state.connected = true;
      view.cost = f.totalCostUsd ?? 0;
      view.contextTokens = f.contextTokens ?? 0;
      view.contextWindow = f.contextWindow ?? 0;
      if (f.goal) view.todos.push({ text: `● goal: ${f.goal}`, done: false, kind: 'goal' });
      renderStatus();
      renderTodos();
      // the transcript: a resumed session redraws from history
      send(cmd('history'), 'history');
      send(cmd('sessions'), 'sessions');
      send(cmd('models'), 'models');
      break;
    }
    case 'background': {
      state.background.onBackground(f);
      if (
        f.event === 'finished' &&
        f.item &&
        (f.item.kind === 'process' || f.item.kind === 'bg')
      ) {
        const ok = f.item.status === 'done';
        const word = ok ? '完成' : f.item.status === 'failed' ? '失败' : '已结束';
        view.lines.push({
          kind: 'notice',
          text: `${ok ? '✓' : '✗'} 后台 ${f.item.id || f.item.uid || '?'} ${word}`,
        });
        renderChat();
        scrollToBottom();
      }
      pumpBackground();
      break;
    }
    case 'stream':
    case 'tool_result':
    case 'turn_end':
    case 'notice':
    case 'error':
    case 'retry':
    case 'steered':
    case 'task_progress':
    case 'predict':
      view.apply(f);
      if (f.type === 'turn_end' || f.type === 'steered') renderStatus();
      if (f.type === 'error' && f.fatal) {
        state.connected = false;
        toast(`tango serve: ${f.message}`);
      }
      renderChat();
      break;
    case 'message': {
      // the assistant's reply joins the chat now, so a steer that follows stays under it.
      // Rust then reads its markers and the same line is updated.
      const text = view.stream.text;
      const thinking = view.stream.thinking;
      view.stream = { text: '', thinking: '' };
      if (thinking) view.lines.push({ kind: 'thinking', text: thinking });
      if (!text.trim()) break;
      if (state.background.waiting && text.trim() === '…') break;
      const row = { kind: 'assistant', text };
      view.lines.push(row);
      invoke('markers', { text })
        .then((m) => {
          const c = commit(m);
          row.text = c.text;
          if (c.choices) {
            view.choices = { question: lastQuestion(c.text), options: c.choices, preview: c.preview };
            view.todos.push({ text: lastQuestion(c.text) || 'choice', done: false, kind: 'choice', choices: c.choices });
          }
          for (const t of c.todos) view.todos.push({ text: t, done: false, kind: 'todo' });
          for (const s of c.suggests) view.todos.push({ text: s, done: false, kind: 'suggest' });
          if (c.done) {
            const open = view.todos.filter((t) => !t.done && t.kind === 'todo');
            if (open.length) open[open.length - 1].done = true;
          }
          renderTodos();
          renderChat();
          if (view.choices) showChoices(view.choices.question, view.choices.preview, view.choices.options);
          scrollToBottom();
        })
        .catch((e) => toast(String(e)));
      break;
    }
    case 'permission_request': {
      state.permission = f;
      el.permReason.textContent = f.reason ?? '';
      el.permCall.textContent = [f.call?.name, briefish(f.call?.input)].filter(Boolean).join(' ');
      el.permRules.textContent = f.rules?.length ? `本会话不再问将记住 / “always” saves: ${f.rules.join(', ')}` : '';
      el.permAlways.classList.toggle('hidden', !f.rules?.length);
      el.perm.showModal();
      break;
    }
    case 'result': {
      const what = state.pending.get(f.id);
      state.pending.delete(f.id);
      if (what === 'prompt') {
        state.background.onUserPromptResult(f.ok, f.data ?? {}, Date.now());
        view.busy = false;
        state.busy = false;
        renderStatus();
        renderChat();
        if (!f.ok) {
          const msg = f.error ?? 'the turn failed';
          if (f.data?.blocked && f.data?.text) {
            el.input.value = f.data.text;
            autosize();
          }
          toast(msg, 6000);
        }
        pumpQueue();
        pumpBackground();
      } else if (what === 'background-reconcile') {
        const out = state.background.onResult(f.ok, f.data ?? {}, Date.now());
        view.busy = false;
        state.busy = false;
        if (out?.notice) backgroundStatus(out.notice.text, out.notice.tone);
        renderStatus();
        renderChat();
        // a prompt queued while the automatic turn ran goes first, like the TUI
        pumpQueue();
        pumpBackground();
      } else if (what === 'sessions') {
        state.sessions = (f.data?.sessions ?? []).map((s) => ({
          id: s.id,
          name: s.name,
          topic: s.topic,
          cwd: s.cwd,
          createdAt: s.createdAt,
          ago: s.ago,
        }));
        renderSessions();
      } else if (what === 'models') {
        state.models = f.data?.models ?? [];
        state.efforts = f.data?.efforts ?? state.efforts;
      } else if (what === 'history') {
        loadHistory(f.data?.items ?? []);
      } else if (what === 'model-switch') {
        if (!f.ok) {
          toast(f.error ?? 'cannot switch', 5000);
          // a group config.json does not define: serve's explanation stays in the chat
          // (the terminal grows the input box for it; here it is a line of its own)
          if (f.data?.help) view.lines.push({ kind: 'notice', text: f.data.help });
        } else {
          renderStatus();
        }
      } else if (what === 'mode') {
        if (!f.ok) toast(f.error ?? 'cannot set the mode', 5000);
      }
      break;
    }
    default:
      break;
  }
}

function briefish(input) {
  if (!input || typeof input !== 'object') return '';
  for (const k of ['command', 'path', 'url', 'query', 'pattern']) {
    if (typeof input[k] === 'string' && input[k]) return input[k];
  }
  return JSON.stringify(input).slice(0, 120);
}

function lastQuestion(text) {
  const lines = String(text ?? '').trim().split('\n');
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const t = lines[i].trim();
    if (t) return t.length > 90 ? `${t.slice(0, 90)}…` : t;
  }
  return '';
}

/** The session's past, mapped the way live frames are — the same shapes, redrawn. */
function loadHistory(items) {
  view.lines = [];
  for (const it of items) {
    if (it.kind === 'user' && it.displayKind === 'background') {
      view.lines.push({ kind: 'notice', text: `· ${it.display || it.text || '后台结果处理'}` });
    } else if (it.kind === 'user' || it.kind === 'assistant') {
      view.lines.push({ kind: it.kind, text: it.display || it.text || '' });
    } else if (it.kind === 'thinking') {
      view.lines.push({ kind: 'thinking', text: it.text ?? '' });
    } else if (it.kind === 'tool') {
      view.lines.push({
        kind: 'tool',
        toolId: `h-${view.lines.length}`,
        name: it.name ?? '?',
        text: briefish(it.input),
        status: it.isError ? 'failed' : 'done',
        call: briefish(it.input),
        output: it.output ?? '',
        open: false,
      });
    } else if (it.kind === 'notice' || it.kind === 'handoff' || it.kind === 'mail') {
      view.lines.push({ kind: 'notice', text: it.text ?? '' });
    }
  }
  renderChat();
  scrollToBottom(true);
}

// ---------------------------------------------------------------- sending

function autosize() {
  el.input.style.height = 'auto';
  el.input.style.height = `${Math.min(el.input.scrollHeight, 220)}px`;
}

function pumpQueue() {
  if (view.busy || !view.queue.length) return;
  const next = view.queue.shift();
  state.busy = true;
  view.busy = true;
  state.background.noteUserPrompt();
  renderStatus();
  send({ cmd: 'prompt', text: next.text, images: next.images, display: next.text }, 'prompt').then((id) => {
    if (id != null) {
      view.promptSent(id, next.text);
      renderChat();
      scrollToBottom(true);
    } else {
      state.busy = false;
      view.busy = false;
      state.background.userPromptSendFailed(Date.now());
      renderStatus();
    }
  });
}

function submit(text, steer = false) {
  const body = text ?? el.input.value;
  if (!body.trim() && !state.images.length) return;
  const images = state.images.map((i) => i.path);
  if (text === undefined) {
    el.input.value = '';
    state.images = [];
    renderAttachments();
    autosize();
  }
  // a running turn: steer it (the TUI's Alt+Enter) or queue behind it
  if (view.busy) {
    if (steer) {
      send({ cmd: 'steer', text: body, images });
      view.stream = { text: '', thinking: '' };
      renderChat();
    } else {
      view.queue.push({ text: body, images });
      renderStatus();
    }
    return;
  }
  state.busy = true;
  view.busy = true;
  state.background.noteUserPrompt();
  send({ cmd: 'prompt', text: body, images, display: body }, 'prompt').then((id) => {
    if (id == null) {
      state.busy = false;
      view.busy = false;
      state.background.userPromptSendFailed(Date.now());
      renderStatus();
      return;
    }
    view.promptSent(id, body);
    renderChat();
    scrollToBottom(true);
  });
}

async function openSession(id) {
  try {
    view.lines = [];
    view.stream = { text: '', thinking: '' };
    view.busy = false;
    view.queue = [];
    view.todos = [];
    view.choices = null;
    state.background.reset();
    state.backgroundLine = null;
    state.connected = false;
    state.sessionId = '';
    state.epoch = 0; // until the new child's hello, nothing it says is trusted
    await invoke('start', { resume: id, cwd: null });
    renderChat();
    renderTodos();
  } catch (e) {
    toast(String(e), 5000);
  }
}

async function newSession() {
  try {
    view.lines = [];
    view.stream = { text: '', thinking: '' };
    view.busy = false;
    view.queue = [];
    view.todos = [];
    view.choices = null;
    state.background.reset();
    state.backgroundLine = null;
    state.connected = false;
    state.sessionId = '';
    state.epoch = 0;
    // a directory chosen in the picker is remembered: the next window opens there, not at
    // `$HOME` (a Finder launch has no working directory of its own)
    const remembered = localStorage.getItem('tango.cwd') || '';
    await invoke('start', { cwd: state.cwd || remembered || null, resume: null });
    renderChat();
    renderTodos();
  } catch (e) {
    toast(String(e), 5000);
  }
}

// ---------------------------------------------------------------- dialogs

function answerPermission(allow, always = false) {
  const f = state.permission;
  state.permission = null;
  el.perm.close();
  if (!f) return;
  // "always" is a rule per segment, saved the way the TUI's "a" does it, then the allow
  if (always && allow) for (const rule of f.rules ?? []) send({ cmd: 'permissions_add', rule });
  send({ cmd: 'permission', request: f.request, allow });
}

el.perm.addEventListener('close', () => {
  if (state.permission) answerPermission(false);
});
el.permAllow.addEventListener('click', (e) => { e.preventDefault(); answerPermission(true); });
el.permReject.addEventListener('click', (e) => { e.preventDefault(); answerPermission(false); });
el.permAlways.addEventListener('click', (e) => { e.preventDefault(); answerPermission(true, true); });

// model picker: models × effort
function showPicker() {
  el.pickerTitle.textContent = '模型 · Model';
  el.pickerFilter.value = '';
  el.pickerFilter.classList.remove('hidden');
  const draw = () => {
    const q = el.pickerFilter.value.toLowerCase();
    const rows = state.models
      .filter((m) => !q || String(m.id).toLowerCase().includes(q))
      .map((m) => {
        const row = node('div', `picker-item ${m.id === state.model ? 'active' : ''}`);
        row.append(node('span', 'id', m.id));
        const why = [];
        if (m.key === false) why.push('no key');
        if (m.efforts?.length) why.push(`effort: ${m.efforts.join('/')}`);
        row.append(node('span', 'why', why.join(' · ')));
        row.addEventListener('click', () => {
          el.picker.close();
          switchModel(m);
        });
        return row;
      });
    el.pickerList.replaceChildren(...rows);
    if (!rows.length) el.pickerList.append(node('div', 'dim small', 'Nothing matches.'));
  };
  el.pickerFilter.oninput = draw;
  draw();
  el.picker.showModal();
  el.pickerFilter.focus();
}

async function switchModel(m) {
  const extra = {};
  if (m.efforts?.length) {
    // keep the current level when the new model takes it, else its own highest
    extra.effort = m.efforts.includes(state.effort) ? state.effort : m.efforts[0];
  }
  const id = await send({ cmd: 'set_model', modelId: m.id, ...extra }, 'model-switch');
  if (id != null) {
    state.model = m.id;
    if (extra.effort) state.effort = extra.effort;
    renderStatus();
  }
}

function showModes() {
  el.pickerTitle.textContent = '模式 · Mode';
  el.pickerFilter.value = '';
  el.pickerFilter.classList.add('hidden');
  const modes = [
    ['confirm', '默认 · Default', '每个工具都问 · ask before each tool'],
    ['ask', '较宽 · Ask', '只问有风险的命令 · ask only for risky commands'],
    ['auto', '自动 · Auto', '不问 · run without asking'],
    ['readonly', '只读 · Read-only', '不写、不跑 · no writes, no shell'],
  ];
  el.pickerList.replaceChildren(
    ...modes.map(([id, name, why]) => {
      const row = node('div', `picker-item ${id === state.mode ? 'active' : ''}`);
      row.append(node('span', 'id', name));
      row.append(node('span', 'why', why));
      row.addEventListener('click', () => {
        el.picker.close();
        setMode(id);
      });
      return row;
    }),
  );
  el.picker.showModal();
}

function setMode(mode) {
  if (!mode || mode === state.mode) return;
  state.mode = mode;
  renderStatus();
  send({ cmd: 'set_mode', mode }, 'mode');
}

// ---------------------------------------------------------------- input

el.send.addEventListener('click', () => submit());
el.input.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    submit(undefined, e.altKey);
  }
});
el.input.addEventListener('input', autosize);
el.input.addEventListener('paste', (e) => {
  const item = [...(e.clipboardData?.items ?? [])].find((i) => i.type.startsWith('image/'));
  if (!item) return;
  e.preventDefault();
  const file = item.getAsFile();
  if (file) addImage(file);
});
el.file.addEventListener('change', () => {
  for (const file of el.file.files ?? []) addImage(file);
  el.file.value = '';
});

async function addImage(file) {
  const buf = await file.arrayBuffer();
  const b64 = btoa(String.fromCharCode(...new Uint8Array(buf)));
  try {
    const path = await invoke('save_image', { data: b64, mime: file.type || 'image/png' });
    state.images.push({ path, name: file.name || 'image' });
    renderAttachments();
  } catch (e) {
    toast(String(e));
  }
}

// ---------------------------------------------------------------- update

// A newer release is a corner note, once a day (the shell keeps the answer), never a dialog:
// what is running goes on. `×` puts this version away until the next one.
const SKIP_KEY = 'tango-update-dismissed';

function showUpdate(update) {
  const card = updateCard(update, localStorage.getItem(SKIP_KEY));
  if (!card) return;
  el.updateTitle.textContent = card.title;
  el.updateBody.textContent = card.body;
  el.updateNotes.textContent = card.notesLabel;
  el.updateGo.textContent = card.go;
  el.update.dataset.version = card.version;
  el.update.dataset.downloads = card.downloads ? '1' : '';
  el.updateNotes.dataset.url = card.notes;
  el.updateGo.dataset.url = update.downloadUrl;
  el.update.classList.remove('hidden');
}

function hideUpdate(remember) {
  if (remember) localStorage.setItem(SKIP_KEY, el.update.dataset.version ?? '');
  el.update.classList.add('hidden');
}

el.updateClose.addEventListener('click', () => hideUpdate(true));
el.updateNotes.addEventListener('click', (e) => {
  e.preventDefault();
  invoke('open_url', { url: el.updateNotes.dataset.url }).catch((e) => toast(String(e), 5000));
});
el.updateGo.addEventListener('click', () => {
  const page = !el.update.dataset.downloads;
  invoke('open_url', { url: el.updateGo.dataset.url })
    .then(() => toast(page ? '已打开发布页 / release page opened' : '浏览器在下载安装包，下载后打开它即可 / downloading — open the package when it arrives', 6000))
    .catch((e) => toast(String(e), 5000));
  hideUpdate(false);
});

async function checkForUpdate() {
  try {
    const update = await invoke('check_update');
    if (update) showUpdate(update);
  } catch {
    /* offline, or the check was turned off: nothing to say */
  }
}

el.interrupt.addEventListener('click', () => {
  state.images = [];
  send({ cmd: 'interrupt' });
});
el.newSession.addEventListener('click', newSession);
el.openFolder.addEventListener('click', openFolder);
el.swarmView.addEventListener('click', openSwarmDashboard);
el.swarmClose.addEventListener('click', closeSwarmDashboard);
el.model.addEventListener('click', showPicker);
el.mode.addEventListener('click', showModes);
el.queueBtn.addEventListener('click', () => {
  if (!view.queue.length) return;
  const next = view.queue.shift();
  submit(next.text, true);
});

// ---------------------------------------------------------------- boot

async function boot() {
  await listen('frame', (e) => {
    const f = e.payload;
    if (f.type === 'hello') {
      state.epoch = f._epoch ?? state.epoch;
    }
    onFrame(f);
  });
  await listen('log', (e) => console.debug('[serve]', e.payload.line));
  await listen('gone', () => {
    state.connected = false;
    view.busy = false;
    state.busy = false;
    state.background.reset();
    renderStatus();
    toast('tango serve 已退出 / tango serve exited', 6000);
  });

  setInterval(() => {
    pumpBackground();
  }, 1000);
  newSession();
  // once the session is up: a newer release is a corner note, not the first thing seen
  setTimeout(checkForUpdate, 4000);
}

boot();
