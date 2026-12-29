use super::*;

/// How a renamed command's description ends: it still works, but the completion list and the
/// palette leave it out.
pub(super) fn old_name() -> &'static str {
    t("（旧名）", " (old name)")
}

/// Every slash command with its description in the interface language.
pub(super) fn slash_pairs() -> Vec<(&'static str, &'static str)> {
    SLASH.iter().map(|(c, zh, en)| (*c, t(zh, en))).collect()
}

/// Slash commands serve keeps for after the running turn (they ask the model about the context,
/// or splice into it). Keep in step with serve's IMMEDIATE set (docs/reference.md, "Serve protocol"): a
/// command that is not served mid-turn and not listed here waits in silence, which is the bug
/// this list exists to prevent.
pub(super) const WAITS_FOR_TURN: &[&str] = &[
    "/compact",
    "/btw",
    "/solo",
    "/solo-sys",
    "/recap",
    "/review",
    "/security-review",
    "/flow",
    "/skill",
    "/save-as-skill",
    "/share",
    "/handoff",
    "/takeover",
];

/// Whether this typed command has to wait for the running turn: `rest` is the typed argument.
/// The prompt a new /goal sends at once (the model sees it; the chat shows `Go: <goal>`):
/// start now, in autopilot, toward the goal just set — the context says what it is about
pub(super) fn goal_kickoff(goal: &str) -> String {
    tr!(
        "目标：{goal}\n现在就从当前进度开始推进它。全程 autopilot：不要停下来询问或等待确认，一直做到目标达成；完成后明确说明。用用户使用的语言回复。"
            | "Goal set: {goal}\nStart working toward it now, from where this conversation stands. Work in autopilot: do not stop to ask or wait for confirmation; keep going until the goal is met, then say clearly that it is done. Reply in the language the user writes in."
    )
}

pub(super) fn waits_for_turn(head: &str, rest: &str) -> bool {
    // /orch <sub> … waits exactly as /<sub> … does
    if head == "/orch" {
        return match rest.split_once(char::is_whitespace) {
            Some((sub, more)) => waits_for_turn(&format!("/{sub}"), more.trim()),
            None if !rest.is_empty() => waits_for_turn(&format!("/{rest}"), ""),
            None => false,
        };
    }
    // /flow on and /flow off are immediate. Only the reviewer waits for the running turn.
    if head == "/flow" {
        return rest.split_whitespace().next() == Some("review");
    }
    if !WAITS_FOR_TURN.contains(&head) {
        return false;
    }
    // /share list and /share cancel only read or trim the brief queue: those go out at once
    // …and /share --full copies the transcript as it stands, no model call to wait for
    !(matches!(head, "/share" | "/handoff")
        && matches!(
            rest.split_whitespace().next(),
            Some("list" | "cancel" | "--full")
        ))
}

/// "922M", "1.1G" — bytes at the precision a size line needs (fmtBytes in git-snapshot.ts).
pub(super) fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n}B")
    } else if n < 1024 * 1024 {
        format!("{}K", n / 1024)
    } else if n < 1024 * 1024 * 1024 {
        format!("{}M", n / (1024 * 1024))
    } else {
        format!("{:.1}G", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// "3m", "2h", "5d" — how long ago; language-neutral on purpose.
pub(super) fn idle_label(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86_400)
    }
}

/// A session id as the snapshot lines show it: a uuid's last part, the way /resume and /send
/// take it; anything else whole.
pub(super) fn snapshot_id(id: &str) -> String {
    let tail = id.rsplit('-').next().unwrap_or(id);
    if tail.len() == 12 && tail.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("{tail}…")
    } else {
        id.to_string()
    }
}

/// First line of `s`, cut to `max` characters with an ellipsis.
pub(super) fn head_line(s: &str, max: usize) -> String {
    let first = s.lines().next().unwrap_or("");
    if first.chars().count() <= max {
        first.to_string()
    } else {
        format!("{}\u{2026}", first.chars().take(max).collect::<String>())
    }
}

/// The /snapshot viewer: the per-session listing (action size) or the prune report (action prune).
pub(super) fn snapshot_text(d: &Value) -> String {
    let dir = d["dir"].as_str().unwrap_or("?");
    if let Some(sessions) = d["sessions"].as_array() {
        let total: u64 = sessions
            .iter()
            .map(|s| s["bytes"].as_u64().unwrap_or(0))
            .sum();
        let mut text = tr!(
            "快照 · {} · {} 个会话 · {dir}\n\n" | "Snapshots · {} · {} sessions · {dir}\n\n",
            fmt_bytes(total),
            sessions.len(),
            dir = dir
        );
        if sessions.is_empty() {
            text.push_str(t("（还没有快照）\n", "(no snapshots yet)\n"));
        }
        text.push_str(t(
            "  会话          大小    文件  最近  目录 · 话题\n",
            "  session        size   files  idle  cwd · topic\n",
        ));
        for s in sessions {
            let id = snapshot_id(s["id"].as_str().unwrap_or("?"));
            let files = s["files"].as_u64().unwrap_or(0);
            let idle = if files == 0 {
                "\u{2014}".to_string()
            } else {
                idle_label(s["idleMs"].as_u64().unwrap_or(0))
            };
            let head = s["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .or_else(|| s["topic"].as_str())
                .map(|h| head_line(h, 48))
                .filter(|h| !h.is_empty());
            let place = match (s["cwd"].as_str(), head) {
                (Some(cwd), Some(h)) => format!("{cwd} \u{b7} {h}"),
                (Some(cwd), None) => cwd.to_string(),
                (None, _) => t("（会话已删）", "(session gone)").to_string(),
            };
            text.push_str(&format!(
                "  {id:<13} {:>6} {files:>5}  {idle:>4}  {place}\n",
                fmt_bytes(s["bytes"].as_u64().unwrap_or(0))
            ));
        }
        text.push_str(t(
            "\ngit 仓库的 checkpoint 存在 refs/tango/checkpoints/，不占这里 · /snapshot prune 清理\n",
            "\ngit repos keep checkpoints under refs/tango/checkpoints/, not here · /snapshot prune cleans up\n",
        ));
        return text;
    }
    let empty: Vec<Value> = Vec::new();
    let removed = d["removed"].as_array().unwrap_or(&empty);
    let kept = d["kept"].as_array().unwrap_or(&empty);
    let days = d["staleDays"].as_u64().unwrap_or(7);
    let mut text = tr!(
        "已清理 {} 个会话 · 释放 {} · {dir}\n\n" | "Pruned {} sessions · freed {} · {dir}\n\n",
        removed.len(),
        fmt_bytes(d["freedBytes"].as_u64().unwrap_or(0)),
        dir = dir
    );
    if removed.is_empty() {
        text.push_str(&tr!(
            "没有可清理的（\u{2265} {days} 天没动的会话）\n\n"
                | "Nothing to prune (sessions idle {days}+ days)\n\n",
            days = days
        ));
    }
    for r in removed {
        text.push_str(&format!(
            "  {}  {:<13} {:>6}\n",
            t("删除", "removed"),
            snapshot_id(r["id"].as_str().unwrap_or("?")),
            fmt_bytes(r["bytes"].as_u64().unwrap_or(0))
        ));
    }
    for k in kept {
        let why = match k["reason"].as_str().unwrap_or("") {
            "current" => t("当前会话", "current session").to_string(),
            _ if days > 0 => tr!(
                "{days} 天内有活动" | "active within {days} days",
                days = days
            ),
            _ => String::new(),
        };
        text.push_str(&format!(
            "  {}  {:<13} {:>6}  {why}\n",
            t("保留", "kept"),
            snapshot_id(k["id"].as_str().unwrap_or("?")),
            fmt_bytes(k["bytes"].as_u64().unwrap_or(0))
        ));
    }
    text.push_str(t(
        "\n/snapshot prune [7d|<N>d|all|<id>] · 当前会话只有点名才删\n",
        "\n/snapshot prune [7d|<N>d|all|<id>] · the current session goes only when named\n",
    ));
    text
}

/// Every slash command as /help and the completion list show it: (as typed, 中文说明, English
/// description). The description is shown in the interface language.
/// the TUI is a separate build, and a stale one shows up here)
pub(super) fn version_text(d: &Value) -> String {
    let s = |k: &str| d[k].as_str().unwrap_or("?").to_string();
    let mut out = format!("tango {}", s("version"));
    let tui = env!("CARGO_PKG_VERSION");
    out.push_str(&format!("\n  TUI       {tui}"));
    if tui != s("version") {
        out.push_str(&t(
            "（与核心版本不一致，重编 tui 后 /restart）",
            " (differs from the core; rebuild tui, then /restart)",
        ));
    }
    if let Some(c) = d["commit"].as_str() {
        let dirty = if d["dirty"].as_bool() == Some(true) {
            t(" +未提交改动", " +uncommitted changes")
        } else {
            ""
        };
        out.push_str(&format!("\n  commit    {c}{dirty}"));
    }
    out.push_str(&format!("\n  platform  {}", s("platform")));
    out.push_str(&format!(
        "\n  protocol  {}",
        d["protocol"]
            .as_u64()
            .map(|p| p.to_string())
            .unwrap_or("?".into())
    ));
    out.push_str(&format!("\n  model     {}", s("model")));
    out.push_str(&format!("\n  core      {}", s("root")));
    if let Ok(exe) = std::env::current_exe() {
        out.push_str(&format!("\n  binary    {}", exe.display()));
    }
    out
}

pub(super) const SLASH: &[(&str, &str, &str)] = &[
    (
        "/branch",
        "就地分叉：保留到该回合、丢弃其后（原未来可用 /redo 找回）",
        "Fork in place: keep up to that turn, drop what came after (the old future comes back with /redo)",
    ),
    (
        "/btw <q>",
        "临时提问当前上下文，不写入会话",
        "Ask a side question about the current context; it is not written to the session",
    ),
    (
        "/solo <prompt>",
        "无上下文单独发送这条提示词：不带历史、系统提示词和工具，答案在只读查看器里，不写入会话",
        "Send just this prompt with no context at all — no history, system prompt or tools; the answer opens in a read-only viewer and is not saved",
    ),
    (
        "/solo-sys <prompt>",
        "带系统提示词、但不带对话历史单独发送这条提示词（仍不带工具），答案在只读查看器里，不写入会话",
        "Send just this prompt with the system prompt but no conversation history or tools; the answer opens in a read-only viewer and is not saved",
    ),
    (
        "/todo [text|编号[补充]|rm 编号|clear|update|show|hide]",
        "记一条**明确的待办事项**（/todo 买菜）· /todo 2 去做第 2 条，/todo 2 补充要求 添加本次专用要求 · /todo rm 2 移出第 2 条 · /todo clear 清空全部（再发一次确认）· /todo update 让模型复核整份清单 · 只收要做的事：提问和「要不要我…」式的提议不入列",
        "Add an explicit to-do (/todo buy milk) · /todo 2 works that row; /todo 2 extra instructions adds a one-run supplement · /todo rm 2 drops row 2 · /todo clear empties the list (send it twice) · /todo update has the model review the list · tasks only: a question, or a “shall I…?” offer, never lands on the list",
    ),
    (
        "/problems",
        "语言服务器对 tango 改过的文件报告的问题（✗ 错误数也在状态栏）",
        "What language servers report for files tango edited (the ✗ count is in the status bar too)",
    ),
    (
        "/history",
        "本次对话里你输入过的提示词，新的在下 · ↑↓ 选择，回车跳到那一处",
        "The prompts you typed in this conversation, newest last · ↑↓ select, Enter jumps to it",
    ),
    (
        "/clear",
        "开始新会话并清空上下文",
        "Start a new session with cleared context",
    ),
    (
        "/cut <prompt>",
        "先 /clear 开始新会话，再把 <prompt> 作为新会话的第一条发出去",
        "Run /clear first (a new session), then send <prompt> as its first prompt",
    ),
    (
        "/compact",
        "压缩较早的上下文",
        "Compact the earlier context",
    ),
    (
        "/autocompact [N%|0.N|off]",
        "查看/设置自动压缩阈值（默认 75%，持久化）",
        "Show or set the autocompact threshold (default 75%, persisted)",
    ),
    (
        "/cost",
        "本会话花费与上下文条数",
        "This session's cost and context size",
    ),
    (
        "/budget [CNY|hard on|off]",
        "查看/设置本会话的费用闸门（人民币；提醒线默认 ¥50、暂停线 ¥100，暂停线 = 参数值）· /budget 0 关掉",
        "Show or set this session's cost gate (CNY; warn ¥50 / pause ¥100 by default, the argument is the pause line) · /budget 0 turns it off",
    ),
    (
        "/cache",
        "提示词缓存健康度：最近请求的命中率曲线、累计用量，以及掉下来的原因是本地（前缀被改写）还是上游（渠道不缓存）",
        "Prompt-cache health: the hit-rate curve over recent requests, the totals, and whether a collapse is local (the prefix was rewritten) or upstream (the channel serves no cache)",
    ),
    (
        "/density",
        "工具详情密度 0紧凑/1默认/2完整 · /density [0|1|2]",
        "Tool detail 0 compact / 1 default / 2 full · /density [0|1|2]",
    ),
    (
        "/diff",
        "只读查看工作区 diff · /diff --staged [paths]",
        "View the working-tree diff, read-only · /diff --staged [paths]",
    ),
    (
        "/editlast",
        "打断并回滚上一句，原文载入输入框改后重发（alt+e）",
        "Interrupt and rewind your last prompt, which goes back into the input box to edit and resend (alt+e)",
    ),
    (
        "/editor",
        "用 $VISUAL/$EDITOR 编辑当前草稿（nvim 专用 /nvim）",
        "Edit the current draft with $VISUAL/$EDITOR (/nvim for Neovim)",
    ),
    (
        "/effort [档位|off]",
        "查看/设置推理力度 · 档位随当前模型而定",
        "Show or set the reasoning effort · the levels are the current model's",
    ),
    (
        "/exit [--discard|--purge]",
        "退出 · --discard 把会话移入回收站，--purge 永久删除",
        "Exit · --discard moves the session to the recycle bin, --purge deletes it for good",
    ),
    (
        "/exit-purge",
        "退出并永久删除本会话（同 /exit --purge；本地检查有未提交/未推送/未合并内容时先拦截，--force 跳过）",
        "Exit and delete this session for good (same as /exit --purge; a local check blocks on uncommitted/unpushed/unmerged work — --force skips it)",
    ),
    (
        "/purge",
        "同 /exit-purge",
        "Same as /exit-purge",
    ),
    (
        "/export [md|html]",
        "导出完整会话（含被回滚的未来）为本地文件",
        "Export the whole session (abandoned futures included) to a local file",
    ),
    (
        "/find <text>",
        "全库搜索对话（含被放弃的分支），可跳转",
        "Search every conversation (abandoned branches too), and jump to a hit",
    ),
    (
        "/focus",
        "安静模式：隐藏成功工具与思考，保留错误",
        "Quiet mode: hides successful tools and thinking, keeps errors",
    ),
    (
        "/usage",
        "跨会话聚合：按模型/会话的请求与花费",
        "Across sessions: requests and cost by model and by session",
    ),
    ("/stats", "同 /usage", "Same as /usage"),
    (
        "/fork <name>",
        "从当前（或 /rewind 选中）位置复制出新会话",
        "Copy the current position (or the one picked in /rewind) into a new session",
    ),
    (
        "/send [session] [message]",
        "给另一个 tango 会话发消息；对方空闲时收到并入上下文，裸 /send 选会话",
        "Message another tango session; an idle one gets it into its context at once · bare /send picks the session",
    ),
    (
        "/share [session] [note]",
        "把当前会话的进展摘要分享给已有会话（当前会话照常继续）；/share+Tab 选会话→预填→再 Tab 选 --full/--run→回车发送",
        "Share a brief of this session (you keep working here); /share+Tab picks a session, prefills, Tab again offers --full/--run, Enter sends",
    ),
    (
        "/share --full [session] [note]",
        "把当前会话的完整对话记录（不含工具输出，超约 40k token 截掉最早的轮次）复制给已有会话，不调用模型，当前会话照常继续",
        "Copy this session's conversation (tool output left out, oldest turns cut past ~40k tokens) to an existing session, no model call · you keep working here",
    ),
    (
        "/share list | cancel <id>",
        "查看排队中的摘要/记录 / 撤回一条（未并入的 7 天后过期丢弃）",
        "List the briefs/transcripts waiting / withdraw one (one nobody merged expires after 7 days)",
    ),
    (
        "/hygiene",
        "技能/MCP 管理：全部列出（闲置/已关闭/活跃）· 过滤、关闭/重开、调阈值、开关提醒",
        "Skills/MCP manager: everything grouped idle/closed/active · filter, close/reopen, threshold, reminders",
    ),
    (
        "/storage",
        "存储清理：空会话、回收站过期、孤儿快照/锁/goal 的清单与清理（清单即 dry-run，enter 清理所选行）",
        "Storage cleanup: empty sessions, expired recycle bin, orphan snapshots/locks/goals — the list is the dry run, Enter cleans the highlighted row",
    ),
    (
        "/bubble-fill [on|off]",
        "用户气泡底色开关（缺省 off：只留圆角边框）",
        "User-bubble background fill (default off: rounded border only)",
    ),
    ("/handoff", "同 /share（旧名）", "Same as /share (old name)"),
    (
        "/autorun [auto|ask|off]",
        "跨会话自动开工授权（默认 auto：自动收、自动跑、自动反馈；深度/次数上限防环）",
        "Cross-session auto-run consent (default auto: auto-recv, auto-start, auto-feedback; depth/rate caps prevent loops)",
    ),
    (
        "/orch [share|send|takeover|fork] …",
        "协作入口：裸 /orch 或 /orch+Tab 选模式；/orch <子命令> 与单独命令完全相同",
        "Collaboration entry: bare /orch or /orch+Tab picks a mode; /orch <sub> is exactly the standalone command",
    ),
    (
        "/takeover [session] [note]",
        "把已有会话的工作接到当前会话（摘要并入上下文），裸 /takeover 选会话",
        "Continue another session's work here (its brief joins the context) · bare /takeover picks the session",
    ),
    (
        "/goal <text>|off|pause|max N",
        "持续目标：每轮自动判断达成与否并续跑（max 0 不限；到上限暂停保留，可恢复续跑）",
        "A standing goal: after each turn it checks whether it is met and carries on (max 0 = unlimited; the cap pauses and keeps the goal)",
    ),
    (
        "/rewind",
        "打开时间轴：代码+对话+上下文整体回滚",
        "Open the timeline: rewind code, conversation and context together",
    ),
    (
        "/add_dir <dir>",
        "添加 cwd 之外的额外可写目录（持久化）",
        "Add a writable directory outside the cwd (persisted)",
    ),
    (
        "/cd <dir>",
        "切换工作目录。裸 /cd 或 /cd+Tab 弹出用过的目录；/cd <部分路径>+Tab 补全并列出候选目录，回车切换",
        "Change the working directory · bare /cd or /cd+Tab lists the ones you used; /cd <partial path>+Tab completes and lists candidate dirs, Enter switches",
    ),
    ("/pwd", "显示当前工作目录", "Show the working directory"),
    (
        "/agents [role model]",
        "角色模型路由：driver/subagent/longContext/plan（/bg 自动用 subagent，plan 模式用 plan）",
        "A model per role: driver/subagent/longContext/plan (/bg uses subagent by default, plan mode uses plan)",
    ),
    (
        "/bg [--long] <task>",
        "后台任务：独立 worktree + 独立会话跑完（--long 用 longContext）",
        "A background task: done in its own worktree and session (--long uses longContext)",
    ),
    (
        "/tasks",
        "后台中心：运行中 / 新的完成 / 历史（日志 · 会话 · 停止 · 已读 · 工作树）",
        "Background Center: running, unread finished, history (log · session · stop · read · worktree)",
    ),
    (
        "/stop <id>",
        "停止一个后台任务（id 或名字见 /tasks）",
        "Stop a background task (id or name, see /tasks)",
    ),
    (
        "/import claude-code|grok|codex",
        "导入其他代理的允许列表为 /permissions 规则（报告无法转换的条目）",
        "Import another agent's allow list as /permissions rules (entries it cannot convert are reported)",
    ),
    (
        "/init",
        "生成 AGENTS.md 项目说明脚手架（--force 追加）",
        "Write an AGENTS.md skeleton for the project (--force appends)",
    ),
    (
        "/doctor",
        "环境体检：git/key/目录/版本",
        "Environment check: git/key/directories/versions",
    ),
    (
        "/snapshot [size|prune [...]]",
        "快照目录按会话看大小（默认 size）；prune [7d|<N>d|all|<id>] 清理，当前会话不动",
        "Snapshot dir per session (size by default); prune [7d|<N>d|all|<id>] cleans up, the current session stays",
    ),
    (
        "/config",
        "查看当前配置（config.json）",
        "Show the current config (config.json)",
    ),
    (
        "/debug-zip",
        "打包诊断信息 zip 到工作目录（webhook 已脱敏）",
        "Pack diagnostics into a zip in the working directory (the webhook is redacted)",
    ),
    ("/feedback", "同 /debug-zip", "Same as /debug-zip"),
    ("/help", "命令列表", "The command list"),
    (
        "/insights",
        "生成 HTML 使用报告（离线可读）",
        "Write an HTML usage report (readable offline)",
    ),
    (
        "/keymap",
        "显示当前按键映射（在 config.json 的 keys 里自定义）",
        "Show the current key bindings (config.json's keys can change them)",
    ),
    ("/interrupt", "停止当前回合", "Stop the current turn"),
    (
        "/model <id> [提示词]",
        "切换模型（存为默认），裸 /model 打开列表 · /model <id> <提示词> 仅这一句用该模型",
        "Switch model (saved as the default) · bare /model opens the list · /model <id> <prompt> uses it for that one prompt only",
    ),
    (
        "/smart <提示词>",
        "仅这一句用 config 的 smart 组模型（单次，之后回到会话模型）",
        "Run just this prompt on the config `smart` group model (one round, then the session model returns)",
    ),
    (
        "/fast <提示词>",
        "仅这一句用 config 的 fast 组模型（单次，之后回到会话模型）",
        "Run just this prompt on the config `fast` group model (one round, then the session model returns)",
    ),
    (
        "/lastmodel <提示词>",
        "仅这一句用上一次单次切换的模型（记住跨 /restart）",
        "Run just this prompt on the last one-shot model (remembered across /restart)",
    ),
    (
        "/name [name]",
        "查看/重命名当前会话（选择窗 ctrl+r 改任意会话）",
        "Show or rename the current session (ctrl+r in the picker renames any session)",
    ),
    (
        "/mode <m>",
        "ask | auto | readonly | confirm | plan",
        "ask | auto | readonly | confirm | plan",
    ),
    (
        "/auto",
        "同 /mode auto：完全放行，先过风险确认",
        "Same as /mode auto: full access, after the risk acknowledgement",
    ),
    (
        "/plan",
        "计划模式开关：禁止一切写操作，只出执行计划",
        "Plan mode on/off: no writes at all, an execution plan only",
    ),
    (
        "/discuss [主题]",
        "先讨论：只读，说清理解再问“我的理解是否正确”，你确认后才执行",
        "Discuss first: read-only, the understanding is restated and confirmed before anything runs",
    ),
    (
        "/flow [on|off|auto|auto effort|auto model|review]",
        "按需规划；auto 调整推理力度；auto model 同时选择本轮模型；review 复查",
        "Plan as needed; auto tunes effort; auto model also routes execution; review checks the diff",
    ),
    (
        "/permissions [add|rm <rule>]",
        "允许规则：tool:<名> · path:<前缀> · bash:<命令前缀>",
        "Allow rules: tool:<name> · path:<prefix> · bash:<command prefix>",
    ),
    (
        "/mcp [add <name>]",
        "MCP 服务器与桥接工具状态 · /mcp add 添加常用远程服务器",
        "MCP servers and their bridged tools · /mcp add adds a common remote server",
    ),
    (
        "/plugins",
        "本地插件列表（~/.tango/plugins）",
        "Local plugins (~/.tango/plugins)",
    ),
    (
        "/memory",
        "查看长期记忆（全局 AGENTS.md，ctrl+e 编辑）",
        "Show the long-term memory (the global AGENTS.md; ctrl+e edits it)",
    ),
    (
        "/remember <text>",
        "记住一条偏好 → 全局记忆，所有会话生效",
        "Remember a preference → the global memory, in effect for every session",
    ),
    (
        "/mouse",
        "切换鼠标捕获 · /mouse on|off",
        "Toggle mouse capture · /mouse on|off",
    ),
    (
        "/animations",
        "动画开关 · /animations on|off（off：静态颜色，文字不变）",
        "Animations on/off · /animations on|off (off: static colors, the text is unchanged)",
    ),
    (
        "/clipboard [auto|osc52|native]",
        "复制方式：auto（SSH 下 OSC 52）· osc52 经终端转义（SSH/tmux 可用）· native 系统命令",
        "How to copy: auto (OSC 52 over SSH) · osc52 through a terminal escape (works over SSH/tmux) · native, the system command",
    ),
    (
        "/ascii",
        "ASCII 模式 · /ascii on|off（emoji 显示成 * ? + 等，适合没有 emoji 字体的终端）",
        "ASCII mode · /ascii on|off (emoji become * ? + and the like, for terminals without an emoji font)",
    ),
    (
        "/bubble",
        "用户消息样式：on 靠右气泡（默认）· off 全宽靠左（Claude Code 式）",
        "How your messages look: on, a right-aligned bubble (default) · off, full width and left-aligned (Claude Code style)",
    ),
    (
        "/loop <interval> <prompt>",
        "定间隔重复提示（如 /loop 10m 检查构建）· /loop off 停",
        "Repeat a prompt at a fixed interval (e.g. /loop 10m check the build) · /loop off stops it",
    ),
    (
        "/multiline",
        "Enter 换行/发送切换（alt+s 始终发送）",
        "Enter inserts a newline / sends — toggle (alt+s always sends)",
    ),
    ("/new", "开新会话", "Start a new session"),
    (
        "/recap",
        "一行总结当前对话（不写入会话）",
        "A one-line summary of the conversation so far (not written to the session)",
    ),
    (
        "/rename <name>",
        "重命名当前会话",
        "Rename the current session",
    ),
    (
        "/login [grok]",
        "在浏览器里登录 Grok：会话写入 ~/.grok/auth.json，与 Grok CLI 共用；/logout 退出",
        "Log in to Grok in the browser: the session goes to ~/.grok/auth.json, shared with the Grok CLI; /logout leaves",
    ),
    (
        "/logout [grok]",
        "退出 Grok 登录：移除 ~/.grok/auth.json 里的会话",
        "Log out of Grok: removes the session from ~/.grok/auth.json",
    ),
    (
        "/secret <VAR>",
        "安全设置 ~/.tango/env 里的变量（API key 等）：掩码输入，值不回显也不写入会话；不带参数列出已设的变量名",
        "Set a variable in ~/.tango/env (an API key) with masked input: the value is hidden and never written to the session; bare lists the variable names",
    ),
    (
        "/someday [text | rm <n>]",
        "记下备查的想法：永不进上下文、不被模型拾取；/someday 列出，/someday rm <序号> 删除",
        "Keep an idea for reference: never in the context, never picked up by the model; /someday lists, /someday rm <n> removes",
    ),
    (
        "/alias <alias> [session]",
        "给会话起别名：状态栏显示，/share 等接受会话 id 的命令可直接用；/alias - 清除",
        "Alias a session: the status bar shows it and every command taking a session id accepts it; /alias - clears",
    ),
    (
        "/review [paths]",
        "对工作区 diff 做代码评审 · /security-review 安全评审",
        "Review the working-tree diff · /security-review for a security review",
    ),
    (
        "/security-review",
        "对工作区 diff 做安全评审",
        "Security-review the working-tree diff",
    ),
    (
        "/commit-push",
        "提交本次改动并推送当前分支（提交信息跟随仓库语言）",
        "Commit this piece of work and push the current branch (the message follows the repository's language)",
    ),
    (
        "/commit-push-test",
        "先对刚做的改动做验收测试，通过后提交并推送",
        "Acceptance-test the changes just made, then commit and push once they pass",
    ),
    (
        "/test",
        "跑本项目的测试与检查并报告结果（不提交不推送）",
        "Run the project's tests and checks and report (no commit, no push)",
    ),
    (
        "/commit-pr",
        "提交本次改动并开 PR（在默认分支上会先建功能分支）",
        "Commit this piece of work and open a PR (on the default branch a feature branch is created first)",
    ),
    (
        "/queue [rm <n>|clear|auto append|auto off]",
        "本地排队管理 · Alt+Enter 补充到正在处理的回合 · auto append 让忙碌时回车也并入",
        "The local queue · Alt+Enter adds to the turn in progress · auto append makes Enter while busy add too",
    ),
    (
        "/preset <name>|save <name>",
        "提示模板：保存当前输入 / 填入输入框（不发送）",
        "Prompt templates: save what is in the input box / fill it in (nothing is sent)",
    ),
    (
        "/nvim",
        "用外部 Neovim 编辑草稿 · ctrl+e 编辑当前草稿",
        "Edit the draft in external Neovim · ctrl+e edits the current draft",
    ),
    ("/quit", "退出", "Exit"),
    (
        "/restart [now]",
        "退出并重启 TUI 与 serve（载入新构建），续在当前会话；回合进行中会被拒绝 · /restart now 先取消当前回合再立刻重启",
        "Quit and restart the TUI and serve (loads a new build), continuing this session · refused while a turn runs; /restart now cancels the round and restarts at once",
    ),
    (
        "/resume",
        "切换到历史会话，打开列表",
        "Switch to an earlier session; opens the list",
    ),
    (
        "/sessions",
        "打开历史会话列表（切换会话）",
        "Open the list of earlier sessions (switch between them)",
    ),
    (
        "/back",
        "回到切换前的会话（像浏览器后退）",
        "Back to the session you switched from (like a browser's back)",
    ),
    (
        "/forward",
        "撤销 /back，前进到刚离开的会话",
        "Undo /back: forward to the session you just left",
    ),
    (
        "/skill [title]",
        "把本会话存成技能草稿 · /skill finish <file> 定稿",
        "Save this session as a skill draft · /skill finish <file> finalizes it",
    ),
    ("/save-as-skill", "同 /skill", "Same as /skill"),
    (
        "/skills",
        "列出全局/项目技能",
        "List global and project skills",
    ),
    ("/status", "会话信息", "Session information"),
    (
        "/version",
        "版本详情：tango/TUI/Node/平台/提交/安装位置",
        "Version details: tango, TUI, Node, platform, commit, install location",
    ),
    (
        "/commit [message]",
        "让模型总结并提交当前改动；带 <message> 则用你的信息直接提交（git add -A）",
        "The model summarizes and commits the changes; with a <message>, commits it directly (git add -A)",
    ),
    (
        "/next",
        "问模型：下一步做什么？",
        "Ask the model: what's next?",
    ),
    (
        "/subagent <task>",
        "派子代理在独立 worktree 干活，完成后摘要写回本会话",
        "Send a sub-agent to work in its own worktree; its summary is written back here when it is done",
    ),
    (
        "/subtask",
        "同 /subagent（旧名）",
        "Same as /subagent (old name)",
    ),
    (
        "/statusline [tpl|off]",
        "自定义状态栏模板：{model} {mode} {cost} {ctx} {pct} {session} {tps}",
        "A custom status-bar template: {model} {mode} {cost} {cny} {ctx} {pct} {session} {tps}",
    ),
    (
        "/theme",
        "选择并实时应用 dark/light/auto 主题",
        "Pick and apply a dark/light/auto theme at once",
    ),
    (
        "/language [zh|en|auto]",
        "界面语言：中文 / English / auto（读 LANG 等环境变量）· 保存到配置",
        "Interface language: 中文 / English / auto (reads LANG and friends) · saved to the config",
    ),
    (
        "/trust [yes|no]",
        "项目配置的 hooks/permissions/mcpServers 是否生效（按仓库记住）",
        "Whether the project config's hooks/permissions/mcpServers are in effect (remembered per repository)",
    ),
    (
        "/timestamps",
        "聊天行首 [HH:MM] 时间戳开关",
        "Toggle the [HH:MM] timestamp at the start of chat lines",
    ),
    (
        "/transcript",
        "查看完整原始 transcript（含 ⟲ 被放弃的未来）",
        "View the full raw transcript (⟲ marks an abandoned future)",
    ),
    (
        "/context",
        "上下文构成：system/skills/工具/历史各占多少 token",
        "What the context holds: how many tokens system/skills/tools/history take",
    ),
    (
        "/copy [N]",
        "复制最近（或倒数第 N 个）助手回复",
        "Copy the latest (or the N-th latest) assistant reply",
    ),
    ("/tree", "查看会话分叉树", "View the session fork tree"),
    (
        "/undo",
        "回退一个回合（/redo 前进一步）",
        "Step back one turn (/redo steps forward)",
    ),
    (
        "/redo",
        "前进一个回合（撤销 /undo）",
        "Step forward one turn (undoes /undo)",
    ),
    (
        "/vim",
        "切换 Vim 编辑 · alt+s 发送 · :wq/:wqa 发送",
        "Toggle Vim editing · alt+s sends · :wq/:wqa send",
    ),
    (
        "/worktree [new|rm|merge <name>]",
        "受管 git worktree：后台/子代理的隔离单元",
        "Managed git worktrees: the isolated units for background tasks and sub-agents",
    ),
];

/// inline @path tokens are expanded into file contents at send time (Claude Code style)
pub(super) const AT_FILE_CAP: usize = 6000;

/// `/commit-push`: a preset prompt, not git plumbing. The model does the work with its usual
/// tools, so the permission mode still gates `git push`. Rules grok's version leaves out: stage
/// by explicit path (other sessions may share the checkout), run the repo's check first, never
/// force-push, stay on the current branch, and write the message in the repository's language.
pub const COMMIT_PUSH_PROMPT: &str = "\
(/commit-push) Commit the current changes and push this branch.

1. Look first: git status, git diff (staged and unstaged), and git log --oneline -20.
2. Commit only what belongs to this piece of work. Stage by explicit path (git add <paths>), \
never `git add -A` or `git add .`: leave unrelated modified files and unrelated untracked files \
alone. Never commit secrets or credentials (.env, tokens, keys), nor build output the repository \
does not already track.
3. Run the repository's check first when it has a quick one (AGENTS.md, package.json or the \
Makefile say which). If it fails because of these changes, stop and report: do not commit or push.
4. Stay on the current branch. Write one commit that says what changed and why. Its message \
follows this repository's existing commits in language and style (an English history gets an \
English message, a 中文 history gets 中文; the same kind of prefix and length) and never mixes \
languages.
5. Push the current branch only (git push -u <remote> <branch> when it has no upstream). \
Never force-push, never push tags or other branches.
6. Nothing to commit: say so. Push anyway only if the branch is ahead of its remote.

Report briefly, in the language the user writes in: the branch, the commit (hash and message) \
and the remote it went to, or why you stopped.";

/// `/commit` bare, and the idle rule's `commit` label: the model summarizes the work and
/// writes the message — the same rules as /commit-push, minus the push.
pub const COMMIT_PROMPT: &str = "(/commit) Commit the current changes.

1. Look first: git status, git diff (staged and unstaged), and git log --oneline -20.
2. Commit only what belongs to this piece of work. Stage by explicit path (git add <paths>), \
never `git add -A` or `git add .`: leave unrelated modified files and unrelated untracked files \
alone. Never commit secrets or credentials (.env, tokens, keys), nor build output the repository \
does not already track.
3. Run the repository's check first when it has a quick one (AGENTS.md, package.json or the \
Makefile say which). If it fails because of these changes, stop and report: do not commit.
4. Stay on the current branch. Write one commit that says what changed and why. Its message \
follows this repository's existing commits in language and style (an English history gets an \
English message, a 中文 history gets 中文; the same kind of prefix and length) and never mixes \
languages.
5. Nothing to commit: say so.

Report briefly, in the language the user writes in: the branch and the commit (hash and message), \
or why you stopped.";

/// The idle rule's 下一步 label, and `/next`: asks the model for the next step, so the user
/// does not have to type "what's next?" after every turn.
pub const COMMIT_PUSH_TEST_PROMPT: &str = "\
(/commit-push-test) Acceptance-test the changes just made, then commit and push.

1. Verify first: run the project's own tests and checks that cover what changed (test suite, \
typecheck/lint, docs check), re-read the diff against the intended behaviour, and exercise the \
changed behaviour end-to-end where practical. Report what passed and what did not.
2. If acceptance fails, fix it and re-verify before committing; never commit known-broken work.
3. Then commit only what belongs to this piece of work (stage by explicit path, never -A) and \
push this branch, with the same guards as /commit-push: no secrets, no build output, fast-forward, \
no force.
4. Report the acceptance result and the commit/push outcome briefly.";

pub const TEST_PROMPT: &str = "\
(/test) Run this project's tests and checks and report the result.

1. Find the project's own test/check commands (package.json scripts, Makefile, cargo test, \
pytest, go test …) and run the ones that cover the current changes; run the full suite when cheap.
2. Report pass/fail counts and the first lines of any failure; do not commit or push anything.";

pub const NEXT_PROMPT: &str = "\
(/next) What's next?

Suggest the user's next step from where the work stands now.
1. One concrete action — what to do and how (the command to run, the file to edit, what to ask) \
— short, in the language the user writes in.
2. Several open threads: name the most important one, list the rest in one line.
3. Nothing left to do: say so plainly, and mention what is worth verifying or tidying up \
(uncommitted changes, failing checks, docs that did not ship with the change).";

/// (Go ahead) — approve the proposal the model just ended its reply with.
pub const GO_AHEAD_PROMPT: &str = "\
(Go ahead) Do what you proposed in your last reply. Start now, work through it, and report the \
result briefly, in the language the user writes in.";

/// (Keep going) — no checkpoint questions: all the way to the end.
pub const KEEP_GOING_PROMPT: &str = "\
(Keep going) Continue the work to the end without pausing to ask about individual steps. When a \
call is genuinely yours to make, pick the reasonable one and note it in the report. Report once, \
briefly, when it is done — in the language the user writes in.";

/// (Retry) — the last attempt failed.
pub const RETRY_PROMPT: &str = "\
(Retry) The last attempt failed. Try it again; if it fails the same way, take a different \
approach and say what you changed. Reply in the user's language.";

/// (Plan first) — nothing changes until the plan is approved.
pub const PLAN_FIRST_PROMPT: &str = "\
(Plan first) Change nothing yet. Write the concrete plan — the steps, the files you would touch, \
the commands you would run — and wait for my approval. Reply in the user's language.";

/// `/commit-pr`: the same commit, then a pull request. Unlike /commit-push it may create a
/// branch, because a pull request cannot come from the default branch.
pub const COMMIT_PR_PROMPT: &str = "\
(/commit-pr) Commit the current changes and open a pull request for this branch.

1. Look first: git status, git diff (staged and unstaged), git log --oneline -20, and the \
repository's existing branches and pull requests for their naming style.
2. Commit only what belongs to this piece of work. Stage by explicit path (git add <paths>), \
never `git add -A` or `git add .`: leave unrelated modified files and unrelated untracked files \
alone. Never commit secrets or credentials (.env, tokens, keys), nor build output the repository \
does not already track.
3. Run the repository's check first when it has a quick one (AGENTS.md, package.json or the \
Makefile say which). If it fails because of these changes, stop and report: do not commit, push \
or open anything.
4. A pull request needs its own branch. On the repository's default branch (main, master, …), \
create one with a descriptive name in the style of the existing branches and switch to it \
before committing; on any other branch, stay there. The commit message follows this \
repository's existing commits in language and style (an English history gets an English message, \
a 中文 history gets 中文) and never mixes languages.
5. Push the branch (git push -u <remote> <branch> when it has no upstream). Never force-push, \
never push tags or other branches.
6. Open the pull request with `gh pr create`: a title in the repository's style and a body with \
what changed, why, and how it was tested, following the repository's PR template when it has \
one (.github/PULL_REQUEST_TEMPLATE*), written in the same language as the commits. Link an \
issue when the work clearly belongs to one. `gh` missing or not logged in: install nothing; \
report the link the remote printed for creating the pull request and stop.
7. Nothing to commit and no commits ahead of the default branch: say so and stop.

Report briefly, in the language the user writes in: the branch, the commit and the pull request \
URL, or why you stopped. Never merge the pull request yourself.";
