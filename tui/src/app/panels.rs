use super::*;

/// A clickable row action in the Background Center panel.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum BgAction {
    Log(String),
    Session(String),
    Stop(String),
    MarkRead(String),
    Worktree(String),
}

/// What the Background Center panel lists (`f` cycles it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BgFilter {
    All,
    Running,
    Failed,
}

impl BgFilter {
    pub(super) fn next(self) -> Self {
        match self {
            BgFilter::All => BgFilter::Running,
            BgFilter::Running => BgFilter::Failed,
            BgFilter::Failed => BgFilter::All,
        }
    }
}

/// One drawn line of the Background Center panel.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum BgPanelRow {
    Section(String),
    Item(String),
}

/// What a typed `/stop <arg>` resolves to against the cached Background Center list.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum BgStopTarget {
    /// Stop this uid (the exact uid, or the row a display id uniquely names).
    Uid(String),
    /// Several rows share the id and more than one is running: stop nothing.
    Ambiguous,
    /// Several rows share the id but none is running: nothing to stop.
    NoRunning,
    /// Nothing cached carries the arg: keep the `stop_task` registry path.
    Uncached,
}

/// A clickable action in the /queue manager (inside the input box).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum QueueAction {
    Header,            // click the queue header: focus keyboard actions
    Supplement(usize), // hand this queued item to the running turn now
    Remove(usize),     // drop this queued item
    Edit(usize),       // the item goes back to the input box
    SupplementAll,     // hand every queued item to the running turn, as one next message
    ClearAll,          // drop every queued item
}

/// Shortcut tips rotated on the input rule while a turn runs (20s per tip).
pub(super) const TIPS: &[(&str, &str)] = &[
    (
        "ctrl+v 粘贴剪贴板图片，自动变成 [图片] chip",
        "ctrl+v pastes an image from the clipboard as an [image] chip",
    ),
    (
        "alt+enter 让进行中的回合立刻接着处理你刚打的这句",
        "alt+enter stops the model call and continues with what you typed",
    ),
    (
        "忙碌时回车自动排队 · /queue 管理队列",
        "Enter while busy queues the prompt · /queue manages the queue",
    ),
    (
        "/todo <内容> 记待办 · /todo <编号> [补充要求] 去做那条 · /todo show 常驻（❓、?suggest、?todos 也收在这里）",
        "/todo <text> adds a to-do · /todo <number> [supplement] works it · /todo show keeps the list up (❓, ?suggest and ?todos land here too)",
    ),
    (
        "选项面板最后一行可直接写自己的回答，enter 发送 · esc 只收起面板",
        "The last line of a choice panel takes your own answer — Enter sends it · esc only hides the panel",
    ),
    (
        "ctrl+o 展开最近工具输出 · /focus 安静模式",
        "ctrl+o expands the latest tool output · /focus for quiet mode",
    ),
    (
        "ctrl+r 历史提示 · ctrl+p 命令面板 · ctrl+e 编辑草稿",
        "ctrl+r prompt history · ctrl+p command palette · ctrl+e edit the draft",
    ),
    (
        "alt+↑/alt+↓ 在历史提示之间逐条跳转",
        "alt+↑/alt+↓ steps through earlier prompts one by one",
    ),
    (
        "/rewind 时间轴回滚代码+对话 · /export 导出会话",
        "/rewind rewinds code and conversation on a timeline · /export exports the session",
    ),
];

/// Where a new open note goes: after the existing open notes, before done notes and the rest.
/// Whether a reply's closing question is the model **offering to do something** — 「要不要我顺手
/// 把权重预先下载好？」, "Shall I also pre-download the weights?" — rather than asking for a fact
/// or a decision it needs before it can go on.
///
/// An offer is not a task the user owes an answer to: the usual reply is 不用了, and a row in the
/// to-do panel reads as work to be done, so a stream of polite offers quietly fills the list with
/// things nobody asked for. These are skipped. A genuine question (missing information, which
/// approach to take) still parks, because that one really does block the work.
///
/// Deliberately narrow — it matches the offer's own first person ("我", "I"), not every sentence
/// that mentions 要 or 需要, so "这个字段要必填吗？" stays on the list.
pub(super) fn is_offer_to_act(line: &str) -> bool {
    // markdown emphasis and bullet/quote prefixes are decoration around the sentence
    let clean: String = line
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`' | '~'))
        .collect();
    let clean = clean.trim();
    let clean = clean
        .strip_prefix("- ")
        .or_else(|| clean.strip_prefix("* "))
        .or_else(|| clean.strip_prefix("> "))
        .unwrap_or(clean)
        .trim();
    // Chinese patterns are matched with the spaces gone: a line may wrap or use a full-width space
    let tight: String = clean.chars().filter(|c| !c.is_whitespace()).collect();
    const ZH: &[&str] = &[
        "要不要",
        "需不需要",
        "用不用",
        "想不想",
        "是否需要我",
        "需要我",
        "要我帮",
        "要我先",
        "要不要顺",
    ];
    if ZH.iter().any(|p| tight.contains(p)) {
        return true;
    }
    let loose = clean.to_lowercase();
    const EN: &[&str] = &[
        "shall i",
        "should i",
        "do you want me to",
        "want me to",
        "would you like me to",
        "need me to",
        "want i to",
        "if you'd like, i can",
        "if you want, i can",
    ];
    EN.iter().any(|p| loose.contains(p))
}

/// A to-do row must name **something to do**. Two shapes are not that, however they arrived:
///
/// - an offer to act on the user's behalf (`要不要我顺手…？`) — the answer is usually 不用了;
/// - a question (`是否需要加一层缓存？`, `Is the token cache shared?`) — it waits on a decision or
///   a fact, so as a row it reads like owed work that can never be completed by doing it.
///
/// Applied to the model's own `?todos` / `?suggest` blocks as well: the marker says *record this*,
/// and a model that records a question has asked for the wrong thing under this rule. Skipped lines
/// are counted out loud rather than dropped in silence.
pub(super) fn is_not_a_task(line: &str) -> bool {
    if is_offer_to_act(line) {
        return true;
    }
    let s = line
        .trim()
        .trim_start_matches(['-', '*', '>', '·', ' '])
        .trim_end_matches(['*', '_', '`', ' ', '」', '』', '）', ')'])
        .trim()
        .to_string();
    if s.is_empty() {
        return false;
    }
    if s.ends_with('?') || s.ends_with('？') {
        return true;
    }
    // a leading 是否/能不能 marks a question even when the writer dropped the mark
    let tight: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    ["是否", "要不要", "需不需要", "能不能", "有没有", "用不用"]
        .iter()
        .any(|p| tight.starts_with(p))
}

pub(super) fn note_slot(todos: &[TodoItem]) -> usize {
    todos
        .iter()
        .position(|t| !matches!(&t.kind, TodoKind::Note { done: false, .. }))
        .unwrap_or(todos.len())
}

/// One line for an effort level in the /effort picker. The names are the API's and differ per
/// model (`low high max` on GLM-5.4, `low medium high xhigh max` on Claude Opus 5.5, …).
pub(super) fn effort_note(level: &str) -> &'static str {
    match level {
        "none" => t("不思考", "No thinking"),
        "minimal" => t("几乎不思考", "Barely any thinking"),
        "low" => t("轻度推理", "Light reasoning"),
        "medium" => t("中等推理", "Medium reasoning"),
        "high" => t("增强推理", "Deep reasoning"),
        "xhigh" => t("更强推理", "Deeper reasoning"),
        "max" => t("最深推理", "Deepest reasoning"),
        "ultra" => t("极致推理", "Maximal reasoning"),
        _ => "",
    }
}

/// Something the model left for the user to act on: a blocking choice (?choice) the
/// user hasn't answered, or a side suggestion (?suggest). Per-item: it leaves the
/// list only when the user explicitly handles it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TodoKind {
    Choice {
        question: String,
        preview: Vec<String>,
        options: Vec<ChoiceOption>,
    },
    Suggest {
        text: String,
    },
    /// the user's own note from `/todo <text>`; stays until done and dropped
    Note {
        text: String,
        done: bool,
    },
}

impl TodoItem {
    pub(super) fn note(text: impl Into<String>) -> Self {
        Self {
            kind: TodoKind::Note {
                text: text.into(),
                done: false,
            },
        }
    }
}

/// how many ?todos items the chat previews; the rest are listed only in /todo
pub(super) const TODOS_RENDER_CAP: usize = 5;

/// One ?choice option: the scannable label plus an optional muted annotation
/// (the indented line under it) explaining consequences.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChoiceOption {
    pub(super) label: String,
    pub(super) note: Option<String>,
    /// a built-in reply of the 下一步 panel: runs its preset instead of sending the label
    pub(super) act: Option<QuickAct>,
}

/// The preset replies of the 下一步 panel (what should happen next, go ahead, …).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum QuickAct {
    Next,
    Todo,
    Go,
    Finish,
    Retry,
    Plan,
    /// fills `/discuss ` in the input box instead of sending anything
    Discuss,
}

#[derive(Clone, Debug)]
pub(super) struct TodoItem {
    pub(super) kind: TodoKind,
}

/// A click target in the full-access acknowledgement dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FullAccessAction {
    Toggle, // the "我已了解风险" row
    Enable, // 启用 (treats an unchecked box as checked only on a second, explicit click)
}

/// A click target in the /todo dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum TodoAction {
    Expand(usize),      // re-open this unanswered choice's option panel
    Run(usize),         // act on a suggestion: send "执行这条建议" as the next prompt
    Drop(usize),        // dismiss without acting
    Done(usize),        // a note: mark done — it leaves the list
    Work(usize),        // a note: send its text as the next prompt — go do it
    SomedayUp(usize),   // a kept idea: make it a to-do and drop it from someday
    SomedayDrop(usize), // a kept idea: remove it (it was never going to happen)
}

/// How bad a language-server problem is; the order is the list's (errors first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

impl Severity {
    pub(super) fn parse(v: Value) -> Self {
        match v.as_str() {
            Some("warning") => Severity::Warning,
            Some("info") => Severity::Info,
            Some("hint") => Severity::Hint,
            _ => Severity::Error, // LSP leaves the reading of a missing severity to the client
        }
    }

    /// The marker in the list and the status bar (ASCII mode: `!` `w` `i` `-`).
    pub(super) fn icon(self, ascii: bool) -> &'static str {
        match (self, ascii) {
            (Severity::Error, false) => "✗",
            (Severity::Error, true) => "!",
            (Severity::Warning, false) => "⚠",
            (Severity::Warning, true) => "w",
            (Severity::Info, false) => "ℹ",
            (Severity::Info, true) => "i",
            (Severity::Hint, false) => "·",
            (Severity::Hint, true) => "-",
        }
    }

    pub(super) fn tone(self) -> Tone {
        match self {
            Severity::Error => Tone::Error,
            Severity::Warning => Tone::Warning,
            Severity::Info | Severity::Hint => Tone::Muted,
        }
    }
}

/// One problem a language server reports for a file (`diagnostics` frame; positions are 1-based).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Problem {
    pub(super) line: u32,
    pub(super) col: u16,
    pub(super) severity: Severity,
    pub(super) message: String,
    pub(super) code: Option<String>,
    pub(super) source: Option<String>,
}

impl Problem {
    pub(super) fn from_json(v: &Value) -> Option<Problem> {
        let message = v["message"].as_str()?.trim();
        if message.is_empty() {
            return None;
        }
        Some(Problem {
            line: v["line"].as_u64().unwrap_or(1).max(1) as u32,
            col: v["col"].as_u64().unwrap_or(1).max(1) as u16,
            severity: Severity::parse(v["severity"].clone()),
            message: message.to_string(),
            code: v["code"].as_str().map(str::to_string),
            source: v["source"].as_str().map(str::to_string),
        })
    }
}

/// What a language server last reported for one file tango edited: the newest list
/// replaces the older one, and an empty list drops the file (`/problems` lists them).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileProblems {
    pub(super) file: String,
    pub(super) items: Vec<Problem>,
}

/// The model asked the user to pick; the panel renders above the input box.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choices {
    pub(super) question: String,
    /// bar-indented preview block ("| " lines) — commands/paths the ask is about
    pub(super) preview: Vec<String>,
    pub(super) options: Vec<ChoiceOption>,
    pub(super) sel: usize, // highlighted row (↑↓ + enter, or click)
    /// set when this panel offers 接受/忽略 for a ?suggest (its text), not a real ?choice
    pub(super) suggest: Option<String>,
    /// the panel is the model's predicted next replies, not a `?choice`: no explain row,
    /// the user's own answer goes out without the quote lead-in
    pub(super) predicted: bool,
    /// the panel is the 下一步 panel: built-in replies (`act` rows), no explain row
    pub(super) quick: bool,
}
