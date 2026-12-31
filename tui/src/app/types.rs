use super::*;

/// The language a conversation is written in — for the few phrases the TUI itself
/// writes into it (the choice ask and Tab's lead-in), so they match what the user
/// and the model are speaking instead of always being Chinese.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum ChatLang {
    Zh,
    Ja,
    Ko,
    En,
}

impl ChatLang {
    pub(super) const ALL: [ChatLang; 4] = [ChatLang::Zh, ChatLang::Ja, ChatLang::Ko, ChatLang::En];

    /// The language of `text`, or None when it has no letters to tell by.
    pub(super) fn of(text: &str) -> Option<ChatLang> {
        let mut cjk = false;
        for c in text.chars() {
            match c {
                // CJK ideographs (Chinese, or kanji — kana below decide Japanese)
                '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{f900}'..='\u{faff}' => {
                    cjk = true
                }
                '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{ff66}'..='\u{ff9d}' => {
                    return Some(ChatLang::Ja);
                }
                '\u{ac00}'..='\u{d7a3}' | '\u{1100}'..='\u{11ff}' => return Some(ChatLang::Ko),
                c if c.is_alphabetic() && !('\u{3000}'..='\u{303f}').contains(&c) => {
                    // letters of a non-CJK script (ASCII, Latin with accents, Cyrillic…):
                    // the TUI's other-language wording, English
                    if !cjk {
                        return Some(ChatLang::En);
                    }
                }
                _ => {}
            }
        }
        cjk.then_some(ChatLang::Zh)
    }

    /// "Tango is waiting for your choice"
    pub(super) fn waiting(self) -> &'static str {
        match self {
            ChatLang::Zh => "Tango 在等你选择",
            ChatLang::Ja => "Tango が選択を待っています",
            ChatLang::Ko => "Tango가 선택을 기다리고 있습니다",
            ChatLang::En => "Tango is waiting for your choice",
        }
    }

    /// What opens the lead-in that quotes the question: "关于" / "About: ".
    pub(super) fn about(self) -> &'static str {
        match self {
            ChatLang::Zh => "关于",
            ChatLang::Ja => "「",
            ChatLang::Ko => "",
            ChatLang::En => "About: ",
        }
    }

    /// What follows the quoted question, before the waiting phrase.
    pub(super) fn about_sep(self) -> &'static str {
        match self {
            ChatLang::Zh => "，",
            ChatLang::Ja => "」、",
            ChatLang::Ko => "에 대해 ",
            ChatLang::En => " ",
        }
    }
}

impl Default for ChatLang {
    /// before the first prompt: the interface's own language
    fn default() -> Self {
        if crate::lang::is_zh() {
            ChatLang::Zh
        } else {
            ChatLang::En
        }
    }
}

/// A row chat_lines() adds for a fold (never a source line): a turn's header, or a
/// What a click on the idle rule's right end does: commit or push run git, next asks the
/// model for the next step.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum RuleLabel {
    /// the single actions button: opens the commit/push/… list
    Actions,
    Next,
    /// the Background Center button
    Background,
}

/// folded run's summary. A click on it toggles that fold.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum FoldRow {
    /// `Worked for 35s ›/⌄`: the turn's reply is folded to this row (level 1) or shown
    Turn,
    /// `🔧 Used 1 tool, searched 1 time, and ran 3 commands ✓/⌄`: the run's rows are folded
    /// into it (level 2) or shown (level 3)
    Run,
}

/// What the chat shows for one source line, or the fold rows placed among them.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Slot {
    Line(usize),
    /// a turn's header: the source index of the user line that started the turn
    Header(usize),
    /// the rule under a header
    Rule,
    /// a folded run's summary: its first and last source line (inclusive)
    Summary(usize, usize),
}

/// A clickable markdown link committed into a chat line: the label as displayed
/// (the `[..](..)` syntax stripped) and the target a double-click opens. Ranges
/// are re-found by label in the displayed text at draw/click time, so view
/// rewrites (timestamp prefix, asciify) never shift them.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LinkRef {
    pub(super) label: String,
    pub(super) target: String,
}

pub(super) struct ChatLine {
    pub(super) text: String,
    pub(super) tone: Tone,
    /// clickable markdown links on this line (empty for most lines)
    pub(super) links: Vec<LinkRef>,
    /// the user prompt exactly as typed, when `text` is its rendered preview (markdown
    /// links shown as labels); menu copy / resend / edit use the original
    pub(super) original_prompt: Option<String>,
    /// wall time recorded when the line was pushed ([HH:MM] for /timestamps)
    pub(super) ts: Option<String>,
    /// full tool output or collapsed user prompt; shown in the independent viewer
    pub(super) output: Option<String>,
    pub(super) prompt_state: Option<PromptState>,
    /// live tool-call id while this ⚙ line's tool is still running (drives the
    /// gear's animated color); the result line clears it by id
    pub(super) tool_id: Option<String>,
    /// the sub-agent task this ⚙ line stands for (taskId / callId / agent): clicking
    /// the line toggles its inline log panel, and the log is kept under this key
    pub(super) task_id: Option<String>,
    pub(super) source_index: usize,
    /// pushed from a serve `notice` frame (system status, not conversation): the
    /// empty-session splash keeps showing and lists these under the wordmark
    pub(super) notice: bool,
    /// a thinking block shown in full instead of its collapsed preview
    pub(super) expanded: bool,
    /// a ⚙ line's full call detail (e.g. the whole bash command); the line shows
    /// it fitted to one row, the viewer and transcript show it whole
    pub(super) call: Option<String>,
    /// the ⚙ line around its call — (`⚙ bash `, ` · 7ms · 已中断`) — so chat_lines
    /// can refit the call to the current width
    pub(super) frame: Option<(String, String)>,
    /// the splash wordmark kept in the chat once the conversation starts: its 5 rows,
    /// drawn with the gradient instead of the wrapped text; never persisted
    pub(super) wordmark: bool,
    /// set on the rows chat_lines() adds for a fold (a turn's header, a run's summary)
    pub(super) fold: Option<FoldRow>,
    /// the assistant reply a `[Copy]` button puts on the clipboard; None on every other line
    pub(super) copy_text: Option<String>,
}

/// The content window of a *collapsed* inline sub-agent log panel, in rows (the frame adds
/// two): the window is open by default, and three content rows keep it a strip under the ⚙
/// line instead of taking the conversation over. Expanding raises it to [`TASK_LOG_MAX`].
pub(super) const TASK_LOG_LINES: usize = 3;
/// What the expand button grows a window to: half the terminal's height at most, so the
/// conversation keeps its half. The window is scrollable, so this only bounds the greed.
pub(super) const TASK_LOG_MAX: usize = 24;
/// A short terminal (or a short conversation) gives the window less than either number.
pub(super) const TASK_LOG_MIN: usize = 1;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum TaskLogKind {
    Start,
    Step,
    Output,
    Text,
    Model,
}

#[derive(Clone)]
pub(super) struct TaskLogEntry {
    pub(super) kind: TaskLogKind,
    pub(super) tool: String,
    pub(super) step: u64,
    pub(super) text: String,
}

/// The latest visible stage of a running background `task` sub-agent, fed by
/// `task_progress` frames whose `background` flag is true. Keyed by the child's
/// session id (the Background Center worker id), so it can appear on the
/// `/tasks` row without touching a foreground `⚙ task` chat line.
#[derive(Clone, Default)]
pub(super) struct BgProgress {
    pub(super) agent: String,
    pub(super) task_id: String,
    pub(super) stage: String,
}

/// Strip terminal escape sequences (CSI / OSC) and stray carriage returns from sub-agent
/// log text, expand tabs and drop other control chars, so wrapping and width math see only
/// what the panel actually draws.
pub(super) fn clean_task_log_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut chars = normalized.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c == '\n' {
            out.push(c);
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

impl TaskLogEntry {
    /// A stable identity: the same event delivered twice (a resent frame) is kept once.
    pub(super) fn same(&self, other: &TaskLogEntry) -> bool {
        self.kind == other.kind
            && self.tool == other.tool
            && self.step == other.step
            && self.text == other.text
    }
}

/// One sub-agent's inline log: every step, its output and the child's public text.
#[derive(Default)]
pub(super) struct TaskLog {
    pub(super) agent: String,
    pub(super) entries: Vec<TaskLogEntry>,
    /// lines scrolled up from the tail: 0 follows the newest activity
    pub(super) scroll_up: usize,
    /// the last drawn maximum scroll (wrapped lines minus the window), for clamping
    pub(super) max_scroll: usize,
}

pub(super) struct Permission {
    pub(super) request: u64,
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) reason: String,
    /// plain-language summary of what the command does (serve-side briefCommand)
    pub(super) brief: String,
    /// rules "a" saves, computed by serve (suggestRules). Empty on an old server:
    /// the local parser below is the fallback.
    pub(super) rules: Vec<String>,
}

/// A masked secret prompt. `request` is Some for a server `secret_request` (an `ask_secret`
/// tool call waiting on a `secret_answer`), None for `/secret <VAR>` (written locally on submit).
/// The typed value is never rendered, logged or put in the transcript.
pub(super) struct SecretPrompt {
    pub(super) request: Option<u64>,
    pub(super) name: String,
    pub(super) prompt: String,
    pub(super) value: String,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PromptTimelineAction {
    Edit,
    Rewind,
    CutContext,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pending {
    SessionPreview,
    /// /login, /logout: the reply carries the outcome
    Login,
    /// /someday: the reply carries the kept list
    Someday,
    /// /alias: the reply carries the alias that is now in force (null = cleared)
    Alias,
    EditLast,
    TimelineMenu,
    CutContext,
    Model,
    Models,
    Sessions,
    /// session manager: the next page of the list (appended, not a replace)
    SessionsMore,
    /// session manager: one session's detail (opens the read-only viewer)
    SessionDetail,
    /// session manager: an operation's reply — plan, toast, then refresh the list
    SessionOp,
    /// /resume [id or prefix]: serve resolves it first, the switch happens only on a unique hit
    ResumeResolve,
    Mode,
    Compact,
    /// /budget: the reply carries the lines and what the session has spent
    Budget,
    /// /cache: the reply carries the hit-rate curve and the verdict
    Cache,
    Status,
    Skill,
    History,
    /// /language <lang>: serve saved it
    Language,
    NvimViewer,
    Theme,
    Mouse,
    Diff,
    Btw,
    Timeline,
    Rewind,
    Undo,
    Redo,
    Fork,
    Handoff,
    /// /send <session> <text> — a short message to another session's user
    Send,
    HandoffList,
    HandoffCancel,
    Autorun,
    /// /flow [on|off]: this session's plan switch. Review is `/flow review`, a turn of its own.
    Flow,
    /// /discuss on/off: the reply carries what is in force now
    Discuss,
    BubbleFill,
    Hygiene,
    HygieneAck,
    /// /storage: the cleanup plan arrived — open (or refresh) the panel
    StoragePlan,
    /// /storage: a cleanup ran — toast its numbers, then ask for a new plan
    StorageDone,
    Takeover,
    Branch,
    Tree,
    Find,
    Export,
    Transcript,
    Rename,
    Recap,
    Context,
    Usage,
    Insights,
    AutocompactShow,
    AutocompactSet,
    Statusline,
    PresetSave,
    PresetList,
    PresetGet,
    PermissionsList,
    PermissionsAdd,
    /// a second+ rule of one "a" press (multi-segment command): saved silently
    PermissionsAddGlobal,
    PermissionsAddQuiet,
    Import,
    PermissionsRemove,
    ConfigShow,
    Pwd,
    Version,
    GitState,
    GitCommit,
    GitPush,
    Shell,
    Cd,
    AddDir,
    Init,
    Doctor,
    Snapshot,
    SnapshotAsk,
    DebugZip,
    Plan,
    Effort,
    Memory,
    Remember,
    Skills,
    Goal,
    /// Steer on a queued prompt: serve stops the model call and continues with these words
    Steer,
    /// /goal <text>: a new goal — once serve confirms it, the work on it starts at once
    GoalSet,
    Loop,
    Worktree,
    Bg,
    /// the Background Center: list, one item + log tail, stop, mark read, or a completion batch.
    /// `open` rides the list request: only its own reply opens the manager, so a slow or
    /// failing cache-only refresh can never consume another request's open intent.
    BackgroundList {
        open: bool,
    },
    BackgroundShow,
    BackgroundStop,
    BackgroundMarkRead,
    BackgroundReconcile,
    StopTask,
    AgentsShow,
    AgentsSet,
    Subtask,
    McpList,
    McpAdd,
    PluginsList,
    Trust,
    TrustStatus,
    /// bare /cd: the remembered-directory picker
    Cwds,
    /// quiet fetches for argument completion: never print, never open a picker
    ArgModels,
    ArgSessions,
    /// `/worktree …` + Tab: the managed worktrees' names
    ArgWorktrees,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PickerKind {
    Model,
    /// /mode bare: the permission-mode picker (zcode-style dropdown)
    Mode,
    Session,
    /// /handoff without an id: pick the session to send this one's brief to
    HandoffTarget,
    /// /takeover without an id: pick the session whose work this one continues
    TakeoverSource,
    /// /send without an id: pick the session to message; the message is typed after
    SendTarget,
    Command,
    History,
    Theme,
    /// /language bare: auto, 中文, English
    Language,
    NvimBackend,
    EditResolution,
    Timeline,
    Find,
    Preset,
    Permissions,
    Skills,
    Worktree,
    /// first start in a project whose config would run commands or widen access
    Trust,
    /// launch: tar snapshots of other sessions idle for 7+ days — prune them or keep them
    SnapshotPrune,
    /// bare /cd, or the session cwd is gone: pick a directory used before, or type one
    Cwd,
    /// the idle rule's 下一步 label: the high-frequency replies, picking one sends it
    /// /orch bare or /orch + Tab: the collaboration family; picking one prefills its command
    Orch,
    /// the idle rule's actions button: commit/push/acceptance/… ; picking one runs it
    IdleActions,
    /// /hygiene: the skills/MCP manager — every item grouped idle/closed/active; pick a row to
    /// close/reopen it, or an action row (close all, reopen all, threshold ←→, reminder toggle)
    Hygiene,
    /// /storage: the storage cleanup manager — one row per bucket (empty sessions, expired
    /// trash, orphan snapshots/locks/goals) with its count and size, plus run/refresh rows
    Storage,
}

#[derive(Clone)]
pub(super) struct PickItem {
    pub(super) id: String,
    /// left column: model id or "prefix · msgs · date"
    pub(super) label: String,
    /// right column: context window, or session name/cwd
    pub(super) note: String,
    pub(super) warn: bool,
    pub(super) current: bool,
    /// optional section header (model picker: source platform, "free" first);
    /// empty = no grouping. Headers are rendered, never selectable.
    pub(super) group: String,
}

pub(super) struct Picker {
    pub(super) kind: PickerKind,
    pub(super) items: Vec<PickItem>,
    pub(super) sel: usize,
    pub(super) query: String,
    /// session pickers only: (id → cwd, branch) for the project/branch filters
    pub(super) scopes: Vec<(String, String, String)>,
    /// the serve cwd and its git branch (empty = no filtering)
    pub(super) cwd: String,
    pub(super) branch: String,
    /// Ctrl+A: show sessions from every project, not just this cwd
    pub(super) all_projects: bool,
    /// Ctrl+B: only sessions recorded on this branch
    pub(super) branch_only: bool,
    /// Ctrl+R in progress: the session id being renamed (query holds the name)
    pub(super) renaming: Option<String>,
    /// Ctrl+T in progress: the session id whose tags are being edited (query holds them,
    /// space- or comma-separated)
    pub(super) tagging: Option<String>,
    /// model picker: the reasoning levels each model takes (id → levels, from serve), and the
    /// level chosen for it with ←→ (id → level; absent = off, the endpoint's default). The
    /// choice rides along with Enter: `set_model { modelId, effort }`.
    pub(super) efforts: std::collections::HashMap<String, Vec<String>>,
    pub(super) effort_pick: std::collections::HashMap<String, String>,
    /// session manager rows by id (the serve rows: pinned/archived/live/tags/idleDays …)
    pub(super) session_rows: std::collections::HashMap<String, serde_json::Value>,
    /// session manager: the server-side filters the list was fetched with
    pub(super) session_idle: Option<u64>,
    /// "" (open) | "archived" | "live" | "trash"
    pub(super) session_state: String,
    /// "activity" (default here) | "created" | "messages" | "cost"
    pub(super) session_sort: String,
    /// how many sessions match the filters on the server (for paging)
    pub(super) session_total: usize,
    /// Ctrl+G bulk: the dry-run plan was shown, the next press confirms
    pub(super) bulk_armed: bool,
    /// Ctrl+E: the id armed for a permanent delete (a second press confirms)
    pub(super) purge_armed: Option<String>,
}

impl Picker {
    pub(super) fn new(kind: PickerKind, items: Vec<PickItem>) -> Self {
        let sel = items.iter().position(|item| item.current).unwrap_or(0);
        Self {
            kind,
            items,
            sel,
            query: String::new(),
            scopes: Vec::new(),
            cwd: String::new(),
            branch: String::new(),
            all_projects: false,
            branch_only: false,
            renaming: None,
            tagging: None,
            efforts: std::collections::HashMap::new(),
            effort_pick: std::collections::HashMap::new(),
            session_rows: std::collections::HashMap::new(),
            session_idle: None,
            session_state: String::new(),
            session_sort: String::new(),
            session_total: 0,
            bulk_armed: false,
            purge_armed: None,
        }
    }

    /// `←`/`→` on a model row: off → its first level → … → its last (`→` stays there), and
    /// `←` from the first goes back to off. A model without levels does nothing.
    pub(super) fn step_effort(&mut self, forward: bool) {
        let Some(id) = self.selected_item().map(|item| item.id) else {
            return;
        };
        let Some(levels) = self.efforts.get(&id).filter(|l| !l.is_empty()).cloned() else {
            return;
        };
        let menu: Vec<String> = std::iter::once("off".to_string()).chain(levels).collect();
        let cur = self
            .effort_pick
            .get(&id)
            .cloned()
            .unwrap_or_else(|| "off".to_string());
        let at = menu.iter().position(|l| *l == cur).unwrap_or(0);
        let next = if forward {
            (at + 1).min(menu.len() - 1)
        } else {
            at.saturating_sub(1)
        };
        if next == 0 {
            self.effort_pick.remove(&id);
        } else {
            self.effort_pick.insert(id, menu[next].clone());
        }
    }

    /// the level to show next to `id` in the model picker: the chosen one, else "off"
    pub(super) fn effort_shown(&self, id: &str) -> Option<&str> {
        if !self.efforts.get(id).is_some_and(|l| !l.is_empty()) {
            return None;
        }
        Some(self.effort_pick.get(id).map_or("off", String::as_str))
    }

    pub(super) fn session_scoped(kind: PickerKind) -> bool {
        matches!(
            kind,
            PickerKind::Session
                | PickerKind::HandoffTarget
                | PickerKind::TakeoverSource
                | PickerKind::SendTarget
        )
    }

    pub(super) fn filterable(&self) -> bool {
        matches!(
            self.kind,
            PickerKind::Model
                | PickerKind::Mode
                | PickerKind::Session
                | PickerKind::HandoffTarget
                | PickerKind::TakeoverSource
                | PickerKind::Command
                | PickerKind::History
                | PickerKind::Cwd
                | PickerKind::Worktree
                | PickerKind::Hygiene
                | PickerKind::Skills
        )
    }

    pub(super) fn filtered_items(&self) -> Vec<&PickItem> {
        // a typed path is not a filter: keep every remembered directory visible
        let raw = self.query.trim();
        if self.kind == PickerKind::Cwd
            && (starts_path(raw) || raw.starts_with('~') || raw.starts_with('.'))
        {
            return self.items.iter().collect();
        }
        let query = raw.to_lowercase();
        // every word must appear (as an in-order subsequence, separators skippable)
        // in the id, label or note — "glm54" finds zhipu-plan/glm-5.4. Matching stays
        // inside one token (a run of alphanumerics, '-', '.', '_'): matching across a
        // whole sentence glued English words together and pulled in noise ("resu" hit
        // "driver/subagent" inside a Chinese note).
        let words: Vec<String> = query.split_whitespace().map(String::from).collect();
        self.items
            .iter()
            .filter(|item| {
                words.is_empty()
                    || words.iter().all(|w| {
                        let needle: Vec<char> = w.chars().collect();
                        [&item.id, &item.label, &item.note].into_iter().any(|text| {
                            text.to_lowercase()
                                .split(|c: char| {
                                    !(c.is_alphanumeric() || matches!(c, '-' | '.' | '_'))
                                })
                                .any(|token| {
                                    let mut i = 0;
                                    for c in token.chars() {
                                        if Some(c) == needle.get(i).copied() {
                                            i += 1;
                                            if i == needle.len() {
                                                return true;
                                            }
                                        }
                                    }
                                    false
                                })
                        })
                    })
            })
            .filter(|item| {
                if !Self::session_scoped(self.kind) {
                    return true;
                }
                let Some((_, cwd, branch)) = self.scopes.iter().find(|(id, _, _)| *id == item.id)
                else {
                    return true; // unknown scope (mock frames): don't hide
                };
                if !self.all_projects && !self.cwd_filter().is_empty() && cwd != &self.cwd_filter()
                {
                    return false;
                }
                if self.branch_only
                    && !self.branch_filter().is_empty()
                    && (branch.is_empty() || branch != &self.branch_filter())
                {
                    return false;
                }
                true
            })
            .collect()
    }

    /// the project filter is the serve cwd; tests inject it directly
    pub(super) fn cwd_filter(&self) -> String {
        self.cwd.clone()
    }

    pub(super) fn branch_filter(&self) -> String {
        self.branch.clone()
    }

    pub(super) fn selected_item(&self) -> Option<PickItem> {
        self.filtered_items()
            .get(self.sel)
            .map(|item| (*item).clone())
    }

    pub(super) fn filter_key(&mut self, code: KeyCode, ctrl: bool) -> bool {
        if !self.filterable() || ctrl {
            return false;
        }
        match code {
            KeyCode::Char(c) => self.query.push(c),
            KeyCode::Backspace => {
                self.query.pop();
            }
            _ => return false,
        }
        self.sel = 0;
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PopKind {
    Slash,
    File,
    /// an argument of /mode /model /send /resume /effort: Tab cycles zsh-style
    Arg,
    /// /history: the conversation's prompts, oldest first; Enter jumps to the chosen one
    History,
}

/// A long note attached to the input box: why a `/model` choice did not switch (a group
/// `config.json` does not define) and how to set it up. It is drawn as rows directly above
/// the input — the box growing to explain itself, not a message joining the transcript —
/// and leaves on Esc or with the next prompt sent.
#[derive(Default)]
pub(super) struct InputNote {
    pub(super) text: String,
    /// `text` wrapped at `rows_w` columns
    pub(super) rows: Vec<String>,
    pub(super) rows_w: usize,
    /// the first row drawn
    pub(super) scroll: usize,
    /// rows drawn (the panel's inner height), for scrolling by a page
    pub(super) visible: usize,
}

pub(super) struct Popup {
    pub(super) items: Vec<String>,
    pub(super) descs: Vec<String>,
    pub(super) sel: usize,
    pub(super) kind: PopKind,
    /// Arg only: the text Tab inserts per item (a session's full id behind its short label)
    pub(super) inserts: Vec<String>,
    /// Arg only: a Tab already inserted items[sel]; the next Tab moves on (menu-complete)
    pub(super) cycling: bool,
    /// Arg only: where the inserted text starts, in chars from the input's start (0:
    /// after the command's first space, the common `/cmd <arg>`)
    pub(super) arg_start: usize,
    /// History only: the chat line each item is (what Enter jumps to)
    pub(super) lines: Vec<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct PastedSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) id: usize,
    pub(super) extra_lines: usize,
    /// Some(image id) when this span is a pasted image chip rather than collapsed text
    pub(super) image: Option<usize>,
    /// a text paste shown in full instead of as its chip label (double-click toggles)
    pub(super) expanded: bool,
}

/// A pasted image: the original local path, kept so the chip can reopen it and the
/// next prompt can upload it. Ids are session-stable (the chat click registry uses them).
#[derive(Clone)]
pub(super) struct ImageAttachment {
    pub(super) id: usize,
    pub(super) path: String,
}

/// A prompt waiting in the local queue: text plus any image paths riding with it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct QueuedPrompt {
    /// what goes to the model
    pub(super) text: String,
    pub(super) images: Vec<String>,
    /// what the queue and the chat show instead of the text: a preset prompt's short label
    /// (same field drives the ❯ row when the queue drains)
    pub(super) label: Option<String>,
    /// the ?choice panel this prompt answers, kept so its card and question survive the wait
    pub(super) choice: Option<Choices>,
    /// Original note, independent of one-off instructions in the prompt.
    pub(super) todo: Option<String>,
}

impl QueuedPrompt {
    /// Tests build queues with it; the input path always goes through the constructor below.
    #[cfg(test)]
    pub(super) fn text_only(text: &str) -> Self {
        Self {
            text: text.to_string(),
            images: Vec::new(),
            label: None,
            choice: None,
            todo: None,
        }
    }
}

pub(super) struct InputDraft {
    pub(super) input: Vec<char>,
    pub(super) cursor: usize,
    pub(super) pastes: Vec<PastedSpan>,
}

pub(super) struct RenderedInput {
    pub(super) text: String,
    pub(super) cursor: usize,
    /// (display_start, display_end, image_id) for each image chip — mouse hit testing
    pub(super) image_ranges: Vec<(usize, usize, usize)>,
    /// raw input range behind each display char: itself, or a whole paste for a label
    pub(super) display_raw: Vec<(usize, usize)>,
}

pub(super) struct InputLayout {
    pub(super) lines: Vec<String>,
    /// display char index of each line's first char (selection highlight / hit mapping)
    pub(super) starts: Vec<usize>,
    pub(super) cursor_row: usize,
    pub(super) cursor_col: usize,
}

/// /help, Tab-completion and the Ctrl+P palette. One entry per command word (aliases too).
/// Adding, renaming or removing a run_slash arm? Update this table, the reference section of
/// docs/handbook.md and docs/reference.md's command list;
/// `slash_commands_stay_in_sync_with_help_and_docs` fails until they agree.
/// how long a toast stays up
pub(super) const TOAST_MS: u128 = 2000;
