//! Interactive terminal observer/control surface for the local Swarm Runtime.
//!
//! The TUI is only a client of the same JSONL/RPC protocol as the CLI and dashboard: it polls
//! authoritative state, replays events from its cursor through `events.subscribe`, and submits
//! pause/resume and approval decisions through the Engine thread. State lives in the Runtime, so
//! closing the TUI never stops a Swarm.

use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthChar;
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use serde_json::{json, Value};
use tango_swarm::client::{Client, StreamItem};

mod attention;
mod owner;
#[path = "swarm_tui/attention/cache.rs"]
mod cache;
#[path = "swarm_tui/attention/view.rs"]
mod view;
#[path = "swarm_tui/attention/inspect.rs"]
mod inspect;

#[derive(Clone, Debug)]
struct Wizard {
    step: usize,
    goal: String,
    criteria: String,
    root: String,
    template: String,
    mode: String,
    budget: String,
}

impl Default for Wizard {
    fn default() -> Self {
        Self { step: 0, goal: String::new(), criteria: String::new(), root: String::new(),
            template: String::new(), mode: "guarded".into(), budget: String::new() }
    }
}

const WIZARD_PROMPTS: [&str; 7] = [
    "目标（一句/一段话）",
    "验收标准（用 ; 分隔多项）",
    "项目根目录（可空；Git 仓库用于代码交付）",
    "模板 ID（可空自动推荐，如 software-delivery）",
    "权限模式 guarded / supervised / autonomous（默认 guarded）",
    "硬预算人民币（0 表示无上限；软提醒另配）",
    "确认：Enter 创建并自动启动 Workers，Esc 取消",
];

pub struct TuiData {
    wizard: Option<Wizard>,
    desk: Option<owner::Desk>,
    desk_busy: bool,
    pub swarms: Vec<Value>,
    pub selected_swarm: usize,
    pub swarm_detail: Option<Value>,
    pub tasks: Vec<Value>,
    pub approvals: Vec<Value>,
    pub events: VecDeque<Value>,
    pub last_event_seq: u64,
    pub task_index: usize,
    pub approval_index: usize,
    pub view: usize,
    pub verbose: bool,
    pub status: String,
    /// Staged human decision: approve/deny plus the pinned approval object,
    /// never a bare id. The pin is revalidated against the current approval
    /// list and the offline flag before anything is sent.
    pub confirm: Option<(bool, Value)>,
    /// Last reconciled attention queue; `None` while the initial scan loads.
    attention: Option<cache::Snapshot>,
    /// The last worker pass could not reach the Runtime (stale data only).
    pub offline: bool,
    /// Keyboard focus for the Attention queue, pinned by full key.
    focus: view::Focus,
    /// Approval detail opened with Enter; scrollable, Esc closes, `0` returns
    /// to the Attention queue.
    pub approval_detail: Option<Value>,
    pub detail_scroll: usize,
    /// Generation of the in-flight inspect request. Late replies from a
    /// superseded or cancelled navigation are discarded.
    pub inspecting: Option<u64>,
    inspect_gen: u64,
    /// Project the in-flight inspect will navigate to in the fresh snapshot.
    expect_nav: Option<String>,
}

impl Default for TuiData {
    fn default() -> Self {
        Self {
            wizard: None,
            desk: None,
            desk_busy: false,
            swarms: Vec::new(),
            selected_swarm: 0,
            swarm_detail: None,
            tasks: Vec::new(),
            approvals: Vec::new(),
            events: VecDeque::new(),
            last_event_seq: 0,
            task_index: 0,
            approval_index: 0,
            view: 4,
            verbose: false,
            status: String::new(),
            confirm: None,
            attention: None,
            offline: false,
            focus: view::Focus::default(),
            approval_detail: None,
            detail_scroll: 0,
            inspecting: None,
            inspect_gen: 0,
            expect_nav: None,
        }
    }
}

fn short(id: &str) -> String {
    id.chars().take(14).collect()
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn clamp_index(index: &mut usize, len: usize) {
    if len == 0 {
        *index = 0;
    } else if *index >= len {
        *index = len - 1;
    }
}

impl TuiData {
    fn selected_swarm_id(&self) -> Option<String> {
        self.swarms
            .get(self.selected_swarm)
            .map(|s| text(s, "swarmId"))
            .filter(|id| !id.is_empty())
    }

    fn push_event(&mut self, event: Value) {
        if let Some(seq) = event.get("seq").and_then(Value::as_u64) {
            if seq <= self.last_event_seq && !self.events.is_empty() {
                return;
            }
            self.last_event_seq = self.last_event_seq.max(seq);
        }
        self.events.push_back(event);
        while self.events.len() > 500 {
            self.events.pop_front();
        }
    }

    fn load(&mut self, client: &Client, selected: Option<&str>, initial: bool) -> Result<(), String> {
        self.load_with_approvals(client, selected, initial, None, None, None)
    }

    /// `global_approvals` is the interactive path: one shared `approval.list {}`
    /// read filtered by exact swarm ID, instead of a per-project read. `None`
    /// keeps the legacy selected-project read (noninteractive `--once`).
    /// `cached_list`/`cached_detail` reuse fresh facts the attention cache
    /// already read this pass, so a pump never issues a duplicate
    /// `swarm.list`/`swarm.get`; `None` keeps the RPC path.
    fn load_with_approvals(
        &mut self,
        client: &Client,
        selected: Option<&str>,
        initial: bool,
        global_approvals: Option<&Value>,
        cached_list: Option<&Value>,
        cached_detail: Option<&Value>,
    ) -> Result<(), String> {
        let list = match cached_list {
            Some(value) => value.clone(),
            None => client
                .request("swarm.list", json!({}))
                .map_err(|e| e.to_string())?,
        };
        self.swarms = list
            .get("swarms")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        self.selected_swarm = selected.and_then(|id| self.swarms.iter()
            .position(|s| s["swarmId"] == id)).unwrap_or_default();
        if let Some(swarm_id) = self.selected_swarm_id() {
            let detail = match cached_detail {
                Some(value) if value["swarm"]["swarmId"].as_str() == Some(swarm_id.as_str()) => value.clone(),
                _ => client.request("swarm.get", json!({"swarmId":swarm_id}))
                    .map_err(|e| e.to_string())?,
            };
            self.tasks = detail["tasks"].as_array().cloned().unwrap_or_default();
            self.swarm_detail = Some(detail);
            self.approvals = match global_approvals {
                Some(global) => global["approvals"].as_array().cloned().unwrap_or_default()
                    .into_iter()
                    .filter(|a| a["swarmId"] == json!(swarm_id))
                    .collect(),
                None => client.request("approval.list", json!({"swarmId":swarm_id}))
                    .map_err(|e| e.to_string())?["approvals"].as_array().cloned().unwrap_or_default(),
            };
            if initial {
                // Read the tail, not the oldest page of a long-running swarm.
                let latest = client.request("runtime.status", json!({})).ok()
                    .and_then(|s| s["lastEventSeq"].as_u64()).unwrap_or_default();
                let after = self.last_event_seq.max(latest.saturating_sub(500));
                if let Ok(audit) = client.request(
                    "audit.query",
                    json!({ "afterSeq": after, "limit": 500 }),
                ) {
                    if let Some(events) = audit.get("events").and_then(Value::as_array) {
                        for event in events {
                            self.push_event(event.clone());
                        }
                    }
                }
            }
        } else {
            self.swarm_detail = None;
            self.tasks.clear();
            self.approvals.clear();
        }
        clamp_index(&mut self.task_index, self.tasks.len());
        clamp_index(&mut self.approval_index, self.approvals.len());
        Ok(())
    }

    fn apply_snapshot(&mut self, snapshot: Self) {
        if self.selected_swarm_id() != snapshot.selected_swarm_id() {
            self.confirm = None;
            self.approval_detail = None;
            self.detail_scroll = 0;
            self.task_index = 0;
            self.approval_index = 0;
        }
        self.swarms = snapshot.swarms;
        self.selected_swarm = snapshot.selected_swarm;
        self.swarm_detail = snapshot.swarm_detail;
        self.tasks = snapshot.tasks;
        self.approvals = snapshot.approvals;
        self.attention = snapshot.attention;
        self.offline = snapshot.offline;
        clamp_index(&mut self.task_index, self.tasks.len());
        clamp_index(&mut self.approval_index, self.approvals.len());
        if let Some((_, pinned)) = &self.confirm {
            // A confirmation is only usable while the exact pinned request is
            // still pending in current, online evidence. Removal, a scope or
            // requester change, or an offline pass cancels it immediately
            // instead of letting a later keypress send a stale decision.
            if self.offline || !self.approvals.iter().any(|a| inspect::same_request(pinned, a)) {
                self.confirm = None;
                self.status = "Request changed — not sent; review again".into();
            }
        }
        if let Some(s) = &self.attention {
            self.focus.reconcile(&s.rows);
        }
        if self.status.starts_with("runtime unavailable:") { self.status.clear(); }
    }

    /// Apply one inspect reply. Replies from a superseded generation or a
    /// navigation the user already cancelled are discarded, never painted.
    fn finish_inspect(&mut self, gen: u64, detail: inspect::Detail) {
        if self.inspecting != Some(gen) { return; }
        self.inspecting = None;
        let target = self.expect_nav.as_deref();
        let project_current = target.is_some_and(|id| self.swarms.iter().any(|s| {
            text(s,"swarmId")==id && !matches!(text(s,"state").as_str(),"completed"|"cancelled"|"failed")
        }));
        if !project_current {
            self.approval_detail=None;
            self.status="Project changed or closed — inspect again".into();
            return;
        }
        match detail {
            inspect::Detail::Owner(desk) => { self.desk = Some(*desk); }
            inspect::Detail::Approval(approval) => {
                let Some(index) = self.approvals.iter().position(|a| inspect::same_request(&approval, a)) else {
                    self.status = "Request changed — inspect again".into();
                    return;
                };
                self.approval_index = index;
                self.approval_detail = Some(approval);
                self.detail_scroll = 0;
                self.view = 2;
            }
        }
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut cells = 0;
    let mut ellipsis_at = 0;
    for ch in text.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        cells += ch.width().unwrap_or(0);
        if cells > max {
            out.truncate(ellipsis_at);
            if max > 0 { out.push('…'); }
            break;
        }
        out.push(ch);
        if cells < max { ellipsis_at = out.len(); }
    }
    out
}

fn tab_bar(view: usize, width: usize) -> String {
    // Attention leads the row even though it lives at index 4 internally.
    let labels: [&str; 5] = if width >= 61 {
        ["0 Attention", "1 Swarms", "2 Tasks", "3 Approvals", "4 Activity"]
    } else if width >= 39 {
        ["0 Att", "1 Sw", "2 Task", "3 App", "4 Act"]
    } else {
        ["0", "1", "2", "3", "4"]
    };
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            let tab = if i == 0 { 4 } else { i - 1 };
            if tab == view {
                format!("[{label}]")
            } else {
                format!(" {label} ")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn activity(data: &TuiData, rows: usize) -> Vec<String> {
    let selected = data.selected_swarm_id();
    let mut finished = std::collections::HashSet::new();
    let mut shown = std::collections::HashSet::new();
    let mut lines = Vec::new();
    for event in data.events.iter().rev() {
        if lines.len() >= rows { break; }
        let p = &event["payload"];
        let kind = event["kind"].as_str().unwrap_or_default();
        if data.verbose {
            lines.push(format!("#{:<5} {kind}  {p}", event["seq"].as_u64().unwrap_or(0)));
            continue;
        }
        if let Some(id) = selected.as_deref() {
            if p["swarmId"].as_str() != Some(id) { continue; }
        }
        let mid = p["memberId"].as_str();
        let tid = p["taskId"].as_str();
        let action = p["actionId"].as_str();
        let model = p["model"].as_str().unwrap_or("Model");
        let ms = event["occurredAtMs"].as_u64();
        let message = match kind {
            "lease.renewed" | "lease.granted" | "action.intended" | "task.quality_gates"
            | "worker.writer_registered" | "worker.writer_ended" | "member.session_created"
            | "member.session_revoked" => continue,
            "cost.recorded" if p["kind"] == "model" => continue,
            "model.request_completed" | "model.request_failed" => {
                if let Some(id) = action { finished.insert(id); }
                let status = p["status"].as_u64();
                if kind == "model.request_failed" || status.is_some_and(|s| !(200..300).contains(&s)) {
                    format!("{model} request failed{}", status.map(|s| format!(" · HTTP {s}")).unwrap_or_default())
                } else {
                    // Keep the latest success per task, not a wall of model calls.
                    if !shown.insert((mid, tid)) { continue; }
                    let start = action.and_then(|id| data.events.iter().rev().find(|e| {
                        e["kind"] == "model.request_dispatched" && e["payload"]["actionId"] == id
                    })).and_then(|e| e["occurredAtMs"].as_u64());
                    let elapsed = ms.zip(start).and_then(|(end, start)| end.checked_sub(start))
                        .map(|dt| format!(" · {:.1}s", dt as f64 / 1000.0)).unwrap_or_default();
                    let cost = p["costCny"].as_f64().map(|v| format!(" · ¥{v:.2}")).unwrap_or_default();
                    format!("{model} replied{elapsed}{cost}")
                }
            }
            "model.request_dispatched" if action.is_some_and(|id| finished.contains(id)) => continue,
            "model.request_dispatched" => format!("Sent request to {model}"),
            "task.assigned" => format!("Assigned · attempt {}", p["attempt"]),
            "task.progress" => text(p, "message"),
            "task.review_required" => "Awaiting review".into(),
            "task.rework_required" => "Changes requested".into(),
            "task.retry" => format!("Retry authorized · {}", text(p, "reason")),
            "task.failed" => format!("Failed · {}", text(p, "reason")),
            "task.attempts_exhausted" => "Retries exhausted · intervention required".into(),
            "task.completed" => "Task completed".into(),
            "task.stalled" | "task.stalled_escalated" => "No recent stage progress".into(),
            "lease.expired" => "Lease expired".into(),
            "deliverable.added" => format!("Delivered {}", text(p, "refUri")),
            "swarm.pause_requested" | "swarm.paused" if p["requestedBy"].is_string() => {
                let label = if kind == "swarm.paused" { "Paused" } else { "Pause requested" };
                format!("{label} · {} via {} · {}", text(p, "requestedBy"), text(p, "source"), text(p, "reason"))
            }
            "swarm.goal_updated" => format!("Goal updated · {}", text(p, "reason")),
            _ => format!("{} {}", kind.replace(['.', '_'], " "), text(p, "reason")),
        };
        let role = mid.and_then(|id| data.swarm_detail.as_ref()?["members"].as_array()?
            .iter().find(|m| m["memberId"] == id)?["role"].as_str());
        let who = role.or(mid).or(tid).unwrap_or("Swarm");
        let time = ms.map(|ms| format!("{:02}:{:02}:{:02}Z", ms / 3600000 % 24, ms / 60000 % 60, ms / 1000 % 60))
            .unwrap_or_else(|| format!("#{}", event["seq"]));
        lines.push(format!("{time}  {}  {message}", short(who)));
    }
    lines
}

/// Scrollable detail for one pinned approval: full scope, consequences and
/// approve/deny explanation from `inspect::approval_lines`, plus a status row
/// carrying decision outcomes ("→ approved", "Request changed", …).
fn approval_detail_lines(data: &TuiData, pin: &Value, width: usize, height: usize) -> Vec<String> {
    if height == 0 { return Vec::new(); }
    let goal = data.swarms.iter()
        .find(|s| text(s, "swarmId") == text(pin, "swarmId"))
        .map(|s| text(s, "goal"))
        .unwrap_or_default();
    let decision = data.confirm.as_ref().map(|c| c.0);
    let mut lines = inspect::approval_lines(
        pin, &goal, decision, data.detail_scroll, width, height.saturating_sub(1),
    );
    if height > 1 {
        lines.push(truncate(&data.status, width));
    }
    lines.truncate(height);
    lines.resize(height, String::new());
    lines
}

pub fn render_lines(data: &TuiData, width: usize, height: usize) -> Vec<String> {
    if let Some(w) = &data.wizard {
        let mut lines = vec![
            truncate("新建 Swarm 项目 · Enter 下一步 · Backspace 删除 · Esc 取消", width),
            "─".repeat(width.min(120)),
            truncate(&format!("目标：{}", w.goal), width),
            truncate(&format!("验收：{}", criteria_list(&w.criteria).join(" | ")), width),
            truncate(&format!("目录：{}  模板：{}  模式：{}  预算：{}", w.root, w.template, w.mode, w.budget), width),
            truncate(&format!("[步骤 {}/7] {}：{}_", w.step + 1, WIZARD_PROMPTS[w.step], wizard_input(w)), width),
        ];
        lines.push(String::new());
        lines.push(truncate("创建将调用 swarm.define 预览、显式确认后 swarm.create，并尝试 swarm.launchWorkers 自动启动 Worker。", width));
        if !data.status.is_empty() { lines.push(truncate(&data.status, width)); }
        lines.truncate(height);
        while lines.len() < height { lines.push(String::new()); }
        return lines;
    }
    if let Some(desk) = &data.desk { return desk.render(width, height); }
    // A pinned approval (opened with Enter, or staged with a/d) renders as a
    // scrollable detail wherever the user is; Esc closes it, `0` returns to
    // the Attention queue.
    let pinned = data.approval_detail.clone()
        .or_else(|| data.confirm.as_ref().map(|c| c.1.clone()));
    if let Some(pin) = pinned {
        return approval_detail_lines(data, &pin, width, height);
    }
    if data.view == 4 { return view::render(data, width, height); }
    let tabs = truncate(&tab_bar(data.view, width), width);
    if height < 2 { return vec![tabs; height]; }
    let mut lines: Vec<String> = Vec::new();
    let pending = data
        .approvals
        .iter()
        .filter(|a| text(a, "status") == "pending")
        .count();
    let goal = data
        .selected_swarm_id()
        .and_then(|id| {
            data.swarms
                .iter()
                .find(|s| text(s, "swarmId") == id)
                .map(|s| text(s, "goal"))
        })
        .unwrap_or_default();
    let header = format!(
        "Tango Swarm TUI · {} swarm(s) · {} pending approval(s) · {}",
        data.swarms.len(),
        pending,
        truncate(&goal, width.saturating_sub(58))
    );
    let exhausted = data.swarm_detail.as_ref().map(|detail| &detail["swarm"])
        .filter(|swarm| swarm["state"] == "paused" && swarm["pauseReason"] == "attempts_exhausted"
            && swarm["pauseDetail"]["pauseId"].is_null()
            && swarm["swarmId"].as_str() == data.selected_swarm_id().as_deref());
    if let Some(swarm) = exhausted {
        let task = swarm["pauseDetail"]["exhaustedTaskIds"][0].as_str().unwrap_or("see Tasks");
        lines.push(truncate(&format!("Paused: Retries exhausted · {task}"), width));
        lines.push(tabs);
        lines.push(truncate("Action: task.retry · Fix the cause, then grant one more attempt", width));
    } else {
        lines.push(truncate(&header, width));
        lines.push(tabs);
        lines.push("─".repeat(width.min(120)));
    }

    let body_rows = height.saturating_sub(5);
    let selected = match data.view {
        0 => data.selected_swarm,
        1 => data.task_index,
        2 => data.approval_index,
        _ => 0,
    };
    let first = (selected + 1).saturating_sub(body_rows);
    match data.view {
        0 => {
            if data.swarms.is_empty() {
                lines.push("  No Swarms yet — create one with `tango-swarm-runtime swarm create --goal ...`".into());
            }
            for (i, swarm) in data.swarms.iter().enumerate().skip(first).take(body_rows) {
                let marker = if i == data.selected_swarm { "▶" } else { " " };
                let used = swarm.get("spentCny").and_then(Value::as_f64).unwrap_or(0.0);
                let limit = swarm.get("budgetCny").and_then(Value::as_f64).unwrap_or(0.0);
                lines.push(truncate(
                    &format!(
                        "{marker} [{}] {}  {}  ¥{:.2}/¥{:.2}",
                        text(swarm, "state"),
                        short(&text(swarm, "swarmId")),
                        text(swarm, "goal"),
                        used,
                        limit
                    ),
                    width,
                ));
            }
        }
        1 => {
            if data.tasks.is_empty() {
                lines.push("  No tasks in this Swarm.".into());
            }
            for (i, task) in data.tasks.iter().enumerate().skip(first).take(body_rows) {
                let marker = if i == data.task_index { "▶" } else { " " };
                let assignee = task
                    .get("assigneeMemberId")
                    .or_else(|| task.get("assignedMemberId"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        task.get("attempts")
                            .and_then(Value::as_array)
                            .and_then(|a| a.last())
                            .and_then(|a| a.get("memberId"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("-");
                lines.push(truncate(
                    &format!(
                        "{marker} [{}] {} r={} @{}  {}",
                        text(task, "status"),
                        short(&text(task, "taskId")),
                        text(task, "risk"),
                        short(assignee),
                        text(task, "title")
                    ),
                    width,
                ));
            }
        }
        2 => {
            if data.approvals.is_empty() {
                lines.push("  No approvals requested in this Swarm.".into());
            }
            for (i, approval) in data.approvals.iter().enumerate().skip(first).take(body_rows) {
                let marker = if i == data.approval_index { "▶" } else { " " };
                let subject = approval
                    .get("subject")
                    .map(|s| serde_json::to_string(s).unwrap_or_default())
                    .unwrap_or_default();
                lines.push(truncate(
                    &format!(
                        "{marker} [{}] {} {} by {}  {}",
                        text(approval, "status"),
                        short(&text(approval, "approvalId")),
                        text(approval, "kind"),
                        text(approval, "requestedBy"),
                        subject
                    ),
                    width,
                ));
            }
        }
        3 => {
            let progress = activity(data, body_rows);
            if progress.is_empty() {
                lines.push("  No recent activity in this view.".into());
            }
            lines.extend(progress);
        }
        _ => {}
    }
    lines.resize(3 + body_rows, String::new());
    for row in &mut lines[3..] {
        *row = truncate(row, width);
    }
    lines.push("─".repeat(width.min(120)));
    if let Some((approved, pinned)) = &data.confirm {
        lines.push(truncate(
            &format!(
                "Confirm {} {} — press y to confirm, any other key cancels",
                if *approved { "APPROVE" } else { "DENY" },
                text(pinned, "approvalId")
            ),
            width,
        ));
    } else if data.view == 3 {
        let toggle = if data.verbose { "v summary · All events" } else { "v verbose · Progress" };
        let cost = data.swarms.get(data.selected_swarm).and_then(|s| s["spentCny"].as_f64())
            .map(|v| format!(" · Swarm ¥{v:.2}")).unwrap_or_default();
        lines.push(truncate(&format!("{toggle} · q quit{cost} · r refresh  {}", data.status), width));
    } else if exhausted.is_some() {
        lines.push(truncate("q quit · 2 Tasks · 4 Activity · Resume alone cannot add attempts", width));
    } else {
        lines.push(truncate(
            &format!(
                "q quit · n new · h owner · Tab/0-4 · ↑↓/jk · p pause/resume · a approve · d deny · r refresh  {}",
                data.status
            ),
            width,
        ));
    }
    lines.truncate(height);
    lines
}

pub fn snapshot_text(data: &TuiData) -> String {
    let mut out = String::new();
    out.push_str("Tango Swarm TUI snapshot\n");
    out.push_str("\nSwarms:\n");
    if data.swarms.is_empty() {
        out.push_str("  (none)\n");
    }
    for (i, swarm) in data.swarms.iter().enumerate() {
        let marker = if i == data.selected_swarm { "*" } else { " " };
        out.push_str(&format!(
            " {marker} [{}] {}  {}\n",
            text(swarm, "state"),
            text(swarm, "swarmId"),
            text(swarm, "goal")
        ));
    }
    if let Some(swarm_id) = data.selected_swarm_id() {
        out.push_str(&format!("\nSwarm {swarm_id}:\n"));
        if let Some(detail) = &data.swarm_detail {
            out.push_str(&format!("  {}\n", detail));
        }
        out.push_str("Tasks:\n");
        if data.tasks.is_empty() {
            out.push_str("  (none)\n");
        }
        for task in &data.tasks {
            out.push_str(&format!(
                "  - [{}] {} {} (risk={})\n",
                text(task, "status"),
                text(task, "taskId"),
                text(task, "title"),
                text(task, "risk")
            ));
        }
        out.push_str("Approvals:\n");
        if data.approvals.is_empty() {
            out.push_str("  (none)\n");
        }
        for approval in &data.approvals {
            out.push_str(&format!(
                "  - [{}] {} {} by {}\n",
                text(approval, "status"),
                text(approval, "approvalId"),
                text(approval, "kind"),
                text(approval, "requestedBy")
            ));
        }
        out.push_str("Recent events:\n");
        if data.events.is_empty() {
            out.push_str("  (none)\n");
        }
        for event in data.events.iter().rev().take(20) {
            out.push_str(&format!(
                "  #{} {}\n",
                event.get("seq").and_then(Value::as_i64).unwrap_or(0),
                text(event, "kind")
            ));
        }
    }
    out
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let mut out = std::io::stdout();
        let _ = execute!(out, Show, LeaveAlternateScreen);
    }
}

fn changed_rows(lines: &[String], previous: &[String]) -> std::io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        if previous.get(row) == Some(line) { continue; }
        queue!(frame, MoveTo(0, row as u16), Clear(ClearType::CurrentLine))?;
        frame.extend_from_slice(line.as_bytes());
    }
    Ok(frame)
}

fn draw(data: &TuiData, previous: &mut Vec<String>) -> std::io::Result<()> {
    let (width, height) = terminal::size().unwrap_or((100, 30));
    let lines = render_lines(data, width as usize, height as usize);
    let frame = changed_rows(&lines, previous)?;
    if !frame.is_empty() {
        let mut out = std::io::stdout().lock();
        out.write_all(&frame)?;
        out.flush()?;
    }
    *previous = lines;
    Ok(())
}

// Same retention as Activity. Even if a state event falls out of the window,
// its invalidation survives until the UI swaps out this batch.
#[derive(Default)]
struct Burst {
    events: VecDeque<Value>,
    dirty: bool,
}

impl Burst {
    fn push(&mut self, event: Value) {
        self.dirty |= event_changes_state(event["kind"].as_str().unwrap_or_default());
        if self.events.len() == 500 { self.events.pop_front(); }
        self.events.push_back(event);
    }
}

fn refresh_due(dirty: bool, elapsed: Duration) -> bool {
    elapsed >= Duration::from_millis(if dirty { 150 } else { 800 })
}

fn event_changes_state(kind: &str) -> bool {
    if matches!(kind, "lease.renewed" | "member.heartbeat" | "action.intended") { return false; }
    [
        "swarm.",
        "task.",
        "lease.",
        "member.",
        "approval.",
        "action.",
        "deliverable.",
        "acceptance.",
        "integration.",
        "worktree.",
        "cost.",
    ]
    .iter()
    .any(|prefix| kind.starts_with(prefix))
}

#[derive(Debug)]
enum Action {
    CreateProject { goal: String, criteria: Vec<String>, root: String, template: String, mode: String, budget: f64 },
    OpenDesk(String),
    Desk(Box<owner::Desk>, (&'static str, Value)),
    /// Read-only navigation: re-read the exact target on the worker and
    /// return typed evidence (approval detail or owner desk). `gen` lets the
    /// UI discard late replies after a newer navigation or a cancel.
    Inspect { key: attention::Key, gen: u64 },
    Refresh,
    /// Human decision on the pinned approval object; the worker rechecks the
    /// exact request against fresh evidence before sending.
    Decide(bool, Value),
    Pause(bool, String),
}

impl Action {
    fn execute(self, client: &Client, result: &mut Option<inspect::Detail>) -> String {
        match self {
            Self::CreateProject { goal, criteria, root, template, mode, budget } => {
                let mut define = json!({
                    "goal": goal,
                    "acceptance": criteria.iter().map(|s| json!({"text": s})).collect::<Vec<_>>(),
                    "autonomy": mode,
                });
                if !root.trim().is_empty() { define["projectRoot"] = json!(root.trim()); }
                if !template.trim().is_empty() { define["templateId"] = json!(template.trim()); }
                let preview = match client.request("swarm.define", define) {
                    Ok(v) => v,
                    Err(e) => return format!("create preview failed: {e}"),
                };
                let mut params = json!({
                    "autonomy": mode, "budgetCny": budget, "creationSource": "tui"
                });
                for key in ["goal","acceptance","projectRoot","baseRef","templateId","templateVersion",
                    "topology","maxMembers","maxConcurrency","maxAttempts","autoPlan","autoTeam","mode","tasks"] {
                    if !preview["definition"][key].is_null() { params[key] = preview["definition"][key].clone(); }
                }
                let created = match client.request("swarm.create", params) {
                    Ok(v) => v,
                    Err(e) => return format!("create failed: {e}"),
                };
                let id = text(&created, "swarmId");
                let mut note = format!("created {} · {}", short(&id), text(&created, "state"));
                if let Some(warnings) = preview["warnings"].as_array().filter(|w| !w.is_empty()) {
                    note.push_str(&format!(" · {} warning(s)", warnings.len()));
                }
                match client.request("swarm.launchWorkers", json!({"swarmId": id})) {
                    Ok(workers) => note.push_str(&format!(" · workers started {} already {} failed {}",
                        workers["started"].as_array().map_or(0, Vec::len),
                        workers["alreadyRunning"].as_array().map_or(0, Vec::len),
                        workers["failed"].as_array().map_or(0, Vec::len))),
                    Err(e) => note.push_str(&format!(" · workers not started: {e}")),
                }
                note
            }
            Self::OpenDesk(id) => {
                *result = Some(inspect::Detail::Owner(Box::new(owner::Desk::open(client, id))));
                String::new()
            }
            Self::Desk(mut desk, (method, args)) => {
                desk.send(client, method, args);
                *result = Some(inspect::Detail::Owner(desk));
                String::new()
            }
            Self::Inspect { key, .. } => match inspect::open(client, &key) {
                Ok(detail) => {
                    *result = Some(detail);
                    String::new()
                }
                Err(error) => error,
            },
            Self::Refresh => "refreshed".into(),
            Self::Decide(approved, pinned) => inspect::decide(client, approved, pinned),
            Self::Pause(pause, id) => {
                let method = if pause { "swarm.pause" } else { "swarm.resume" };
                let mut params = json!({"swarmId":id});
                if pause {
                    params["source"] = json!("tui");
                    params["requestedBy"] = json!("tui-user");
                    params["reason"] = json!("pause hotkey");
                }
                match client.request(method, params) {
                    Ok(result) => format!("{method} {} → {}", short(&id), text(&result, "state")),
                    Err(error) => format!("swarm action failed: {error}"),
                }
            }
        }
    }
}

fn move_selection(data: &mut TuiData, delta: isize) {
    let (index, len) = match data.view {
        0 => (&mut data.selected_swarm, data.swarms.len()),
        1 => (&mut data.task_index, data.tasks.len()),
        2 => (&mut data.approval_index, data.approvals.len()),
        _ => return,
    };
    if len == 0 {
        return;
    }
    let next = (*index as isize + delta).rem_euclid(len as isize) as usize;
    *index = next;
}

fn criteria_list(raw: &str) -> Vec<String> {
    raw.split([';', '；', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

fn wizard_input(w: &Wizard) -> &str {
    match w.step {
        0 => &w.goal, 1 => &w.criteria, 2 => &w.root, 3 => &w.template, 4 => &w.mode, _ => &w.budget,
    }
}

/// Stage an approve/deny on the pinned approval object (never a bare id).
/// The pin is revalidated again when `y` is pressed and once more on the
/// worker before anything is sent.
fn stage_decision(data: &mut TuiData, approved: bool) {
    let pin = data.approval_detail.clone()
        .or_else(|| data.confirm.as_ref().map(|c| c.1.clone()))
        .or_else(|| data.approvals.get(data.approval_index).cloned());
    let Some(pin) = pin else {
        return;
    };
    if data.offline || data.attention.as_ref().is_some_and(|s| s.updated.elapsed() > Duration::from_secs(5)) {
        data.status = "Offline or stale — refresh before deciding".into();
    } else if pin["status"] == "pending" && data.approvals.iter().any(|a| inspect::same_request(&pin, a)) {
        data.confirm = Some((approved, pin));
    } else {
        data.status = "approval is not pending".into();
    }
}

fn handle_key(action: &mut Option<Action>, data: &mut TuiData, code: KeyCode, modifiers: KeyModifiers) -> bool {
    if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
        return true;
    }
    if data.inspecting.take().is_some() {
        data.expect_nav = None;
        data.status = "Inspection cancelled".into();
        if code == KeyCode::Esc { return false; }
    }
    if let Some(wizard) = &mut data.wizard {
        match code {
            KeyCode::Esc => { data.wizard = None; data.status = "create cancelled".into(); }
            KeyCode::Backspace => {
                let target = match wizard.step {
                    0 => &mut wizard.goal, 1 => &mut wizard.criteria, 2 => &mut wizard.root,
                    3 => &mut wizard.template, 4 => &mut wizard.mode, _ => &mut wizard.budget,
                };
                target.pop();
            }
            KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) && !modifiers.contains(KeyModifiers::ALT) => {
                let target = match wizard.step {
                    0 => &mut wizard.goal, 1 => &mut wizard.criteria, 2 => &mut wizard.root,
                    3 => &mut wizard.template, 4 => &mut wizard.mode, _ => &mut wizard.budget,
                };
                if target.chars().count() < 1024 { target.push(c); }
            }
            KeyCode::Enter if wizard.step < 6 => {
                if matches!(wizard.step, 0 | 1) && wizard_input(wizard).trim().is_empty() {
                    data.status = "this field is required".into();
                } else if wizard.step == 1 && criteria_list(&wizard.criteria).is_empty() {
                    data.status = "add at least one acceptance criterion".into();
                } else {
                    wizard.step += 1;
                    if wizard.step == 4 && wizard.mode.trim().is_empty() { wizard.mode = "guarded".into(); }
                }
            }
            KeyCode::Enter => {
                let mode = wizard.mode.trim().to_string();
                let budget = wizard.budget.trim().parse::<f64>().ok().filter(|b| b.is_finite() && *b >= 0.0);
                if !matches!(mode.as_str(), "guarded" | "supervised" | "autonomous") {
                    data.status = "mode must be guarded, supervised or autonomous".into();
                } else if budget.is_none() {
                    data.status = "budget must be a non-negative number (0 = unlimited)".into();
                } else {
                    *action = Some(Action::CreateProject {
                        goal: wizard.goal.trim().into(),
                        criteria: criteria_list(&wizard.criteria),
                        root: wizard.root.clone(), template: wizard.template.clone(),
                        mode, budget: budget.unwrap(),
                    });
                    data.wizard = None;
                    data.status = "creating project and starting workers…".into();
                }
            }
            _ => {}
        }
        return false;
    }
    if let Some((approved, pinned)) = data.confirm.clone() {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                data.confirm = None;
                if data.offline || data.attention.as_ref().is_some_and(|s| s.updated.elapsed() > Duration::from_secs(5)) {
                    // Never replay a human decision from stale evidence.
                    data.status = "offline — decision not sent".into();
                } else if data.approvals.iter().any(|a| inspect::same_request(&pinned, a)) {
                    *action = Some(Action::Decide(approved, pinned));
                } else {
                    data.status = "Request changed — not sent; review again".into();
                }
            }
            _ => {
                data.confirm = None;
                data.status = "Decision cancelled".into();
            }
        }
        return false;
    }
    if data.desk_busy {
        if code == KeyCode::Esc {
            data.desk = None;
            data.status = "Request still in progress".into();
        }
        return false;
    }
    if let Some(desk) = &mut data.desk {
        if code == KeyCode::Esc {
            data.desk = None;
        } else if let Some(request) = desk.key(code) {
            data.desk_busy = true;
            *action = Some(Action::Desk(Box::new(desk.clone()), request));
            desk.set_status("Request pending · input locked · Esc hide (does not cancel)");
        }
        return false;
    }
    // Scrollable approval detail: only deliberate keys act here. Esc closes
    // (cancelling any staged decision first via the confirm block above),
    // `0` returns to the Attention queue, a/d stage, y sends via the confirm
    // block, arrows scroll; everything else is swallowed.
    if data.approval_detail.is_some() {
        match code {
            KeyCode::Esc => {
                data.approval_detail = None;
                data.detail_scroll = 0;
                data.inspecting = None;
            }
            KeyCode::Char('0') => {
                data.approval_detail = None;
                data.detail_scroll = 0;
                data.inspecting = None;
                data.view = 4;
            }
            KeyCode::Down | KeyCode::Char('j') => data.detail_scroll += 1,
            KeyCode::Up | KeyCode::Char('k') => data.detail_scroll = data.detail_scroll.saturating_sub(1),
            KeyCode::Char('a') => stage_decision(data, true),
            KeyCode::Char('d') => stage_decision(data, false),
            _ => {}
        }
        return false;
    }
    match code {
        KeyCode::Char('h') => {
            if data.view == 4 {
                // On Attention, `h` targets only the focused project and
                // stays blocked until the selection is deliberate.
                if let Some(key) = data.focus.key() {
                    data.desk_busy = true;
                    let mut desk = owner::Desk::new(json!({"swarm":{"swarmId":key.0}}), vec![]);
                    desk.set_status("Opening · input locked · Esc hide");
                    data.desk = Some(desk);
                    *action = Some(Action::OpenDesk(key.0));
                }
            } else if let Some(id) = data.selected_swarm_id() {
                data.desk_busy = true;
                let mut desk = owner::Desk::new(json!({"swarm":{"swarmId":id}}), vec![]);
                desk.set_status("Opening · input locked · Esc hide");
                data.desk = Some(desk);
                *action = Some(Action::OpenDesk(id));
            }
        }
        KeyCode::Char('n') => {
            data.wizard = Some(Wizard::default());
            data.status = "新建项目：填写目标、验收、目录、模板、权限和预算".into();
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => return true,
        KeyCode::Esc => {
            if data.confirm.is_some() {
                data.confirm = None;
            } else {
                return true;
            }
        }
        KeyCode::Tab | KeyCode::Right => data.view = (data.view + 1) % 5,
        KeyCode::BackTab | KeyCode::Left => data.view = (data.view + 4) % 5,
        KeyCode::Char('0') => data.view = 4,
        KeyCode::Char('1') => data.view = 0,
        KeyCode::Char('2') => data.view = 1,
        KeyCode::Char('3') => data.view = 2,
        KeyCode::Char('4') => data.view = 3,
        KeyCode::Char('v') if data.view == 3 => data.verbose = !data.verbose,
        KeyCode::Enter if data.view == 4 => {
            // Read-only inspect of the focused row; the worker re-reads the
            // exact target and the reply navigates or opens the detail.
            if let Some(key) = data.focus.key() {
                data.inspect_gen += 1;
                data.inspecting = Some(data.inspect_gen);
                data.expect_nav = Some(key.0.clone());
                data.status = "Opening evidence…".into();
                *action = Some(Action::Inspect { key, gen: data.inspect_gen });
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if data.view == 4 {
                let rows = data.attention.as_ref().map(|s| s.rows.clone()).unwrap_or_default();
                data.focus.move_by(&rows, 1);
            } else {
                move_selection(data, 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if data.view == 4 {
                let rows = data.attention.as_ref().map(|s| s.rows.clone()).unwrap_or_default();
                data.focus.move_by(&rows, -1);
            } else {
                move_selection(data, -1);
            }
        }
        KeyCode::Char('r') => *action = Some(Action::Refresh),
        KeyCode::Char('p') if data.view == 0 => {
            if let Some(s) = data.swarms.get(data.selected_swarm) {
                *action = Some(Action::Pause(s["state"] != "paused", text(s, "swarmId")));
            }
        }
        KeyCode::Char('a') if data.view == 2 => stage_decision(data, true),
        KeyCode::Char('d') if data.view == 2 => stage_decision(data, false),
        _ => {}
    }
    false
}

pub fn run(root: &tango_swarm::paths::SwarmRoot, config: &tango_swarm::config::SwarmConfig, once: bool) -> i32 {
    let client = match tango_swarm::client::ensure_runtime(root, config) {
        Ok(client) => client,
        Err(error) => {
            eprintln!("tango-swarm-runtime: tui cannot connect to runtime: {error}");
            return 3;
        }
    };
    let mut data = TuiData::default();
    if once || !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        if let Err(error) = data.load(&client, None, true) {
            eprintln!("tango-swarm-runtime: tui initial load failed: {error}");
            return 1;
        }
        print!("{}", snapshot_text(&data));
        return 0;
    }
    if let Err(error) = terminal::enable_raw_mode() {
        eprintln!("tango-swarm-runtime: cannot enter raw mode: {error}");
        return 1;
    }
    let _guard = TerminalGuard;
    if let Err(error) = execute!(std::io::stdout(), EnterAlternateScreen, Hide) {
        eprintln!("tango-swarm-runtime: cannot open alternate screen: {error}");
        return 1;
    }
    let inbox = Arc::new(Mutex::new(Burst::default()));
    let root = root.clone();
    let feed = inbox.clone();
    let feed_root = root.clone();
    std::thread::spawn(move || {
        let mut cursor = None;
        while Arc::strong_count(&feed) > 1 {
            if let Ok(reader) = Client::connect_local(&feed_root) {
                if cursor.is_none() {
                    cursor = reader.request("runtime.status", json!({})).ok()
                        .and_then(|s| s["lastEventSeq"].as_u64()).map(|seq| seq.saturating_sub(500));
                }
                if let Ok(mut stream) = reader.subscribe(cursor, None) {
                    drop(reader);
                    while Arc::strong_count(&feed) > 1 {
                        match stream.next(Duration::from_secs(1)) {
                            Ok(StreamItem::Event(e)) => {
                                if cursor.is_some_and(|seq| e.seq <= seq) { continue; }
                                cursor = Some(e.seq);
                                let value = json!({"seq":e.seq,"eventId":e.event_id,"occurredAtMs":e.occurred_at_ms,
                                    "kind":e.kind,"payload":e.payload});
                                feed.lock().unwrap().push(value);
                            }
                            Ok(StreamItem::Timeout) => continue,
                            _ => break,
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    // Only one snapshot can be in flight. A slow Runtime cannot block input or
    // build a backlog of redundant RPCs. Never replay a mutation on reconnect.
    // The third tuple slot tells the worker to invalidate cached attention
    // facts because state-changing events arrived.
    let (jobs, work) = mpsc::sync_channel::<(Option<String>, Option<Action>, bool)>(1);
    let (results, replies) = mpsc::channel::<(
        Option<String>,
        Result<TuiData, String>,
        Option<String>,
        bool,
        Option<inspect::Detail>,
        Option<u64>,
    )>();
    std::thread::spawn(move || {
        let mut client = Some(client);
        let mut attention_cache = cache::Cache::default();
        while let Ok((id, action, attention_dirty)) = work.recv() {
            let explicit = action.is_some();
            if attention_dirty || explicit { attention_cache.invalidate(); }
            if explicit {
                if let Some(selected) = id.as_deref() { attention_cache.prioritize(selected); }
            }
            let mut note = None;
            let is_desk = matches!(action, Some(Action::OpenDesk(_) | Action::Desk(..)));
            let inspect_gen = match &action {
                Some(Action::Inspect { gen, .. }) => Some(*gen),
                _ => None,
            };
            let mut detail = None;
            let result = (|| {
                if client.is_none() {
                    client = Some(Client::connect_local(&root).map_err(|e| e.to_string())?);
                    // Reconnect: stale facts are cleared and current targets
                    // are reread; confirmations were discarded by the UI side.
                    attention_cache.reset();
                }
                let c = client.as_ref().unwrap();
                note = action.map(|a| a.execute(c, &mut detail));
                // Reconcile the attention queue with bounded reads before
                // painting: one swarm.list, one global approval.list and at
                // most the detail read budget per pass.
                let connected = attention_cache.pump(Instant::now(), |method, swarm, task| {
                    let params = match method {
                        "swarm.list" | "approval.list" => json!({}),
                        "swarm.get" | "swarm.finishPreview" => json!({"swarmId": swarm}),
                        "task.get" => json!({"taskId": task}),
                        other => return Err(format!("unknown attention read {other}")),
                    };
                    c.request(method, params).map_err(|e| e.to_string())
                });
                let mut snapshot = TuiData::default();
                snapshot.attention = attention_cache.snapshot(Instant::now());
                snapshot.offline = !connected;
                let approvals = attention_cache.approvals(Instant::now());
                // Reuse the facts this pump just read: no duplicate
                // swarm.list/approval.list/swarm.get RPCs per paint. Only a
                // connected sweep guarantees freshness; on a failed transport
                // keep the RPC path so the failure surfaces and reconnects.
                let now = Instant::now();
                let cached_list = if connected {
                    attention_cache.swarms().cloned()
                } else {
                    None
                };
                let cached_detail = if connected {
                    id.as_deref().and_then(|sid| attention_cache.detail(sid, now).cloned())
                } else {
                    None
                };
                snapshot.load_with_approvals(
                    c, id.as_deref(), false, approvals.as_ref(),
                    cached_list.as_ref(), cached_detail.as_ref(),
                )?;
                Ok::<_, String>(snapshot)
            })();
            if result.is_err() { client = None; }
            if results.send((id, result, note, is_desk, detail, inspect_gen)).is_err() { break; }
        }
    });
    let mut last_refresh = Instant::now();
    let mut dirty = false;
    let mut pending = Some(Action::Refresh);
    let mut busy = false;
    let mut repaint = true;
    let mut previous = Vec::new();
    loop {
        let reply = replies.try_recv();
        if matches!(reply, Err(mpsc::TryRecvError::Disconnected)) {
            eprintln!("tango-swarm-runtime: RPC worker disconnected");
            return 1;
        }
        if let Ok((id, result, note, is_desk, detail, inspect_gen)) = reply {
            busy = false;
            let had_note = note.is_some();
            let mut detail = detail;
            if is_desk {
                data.desk_busy = false;
                match detail.take() {
                    Some(inspect::Detail::Owner(desk)) => match &mut data.desk {
                        Some(current) => *current = *desk,
                        None => (), // Esc hid the request; don't reopen it on completion.
                    },
                    _ => if let Some(current) = &mut data.desk {
                        current.set_status("Reconnect failed · not sent · retry or refresh");
                    },
                }
            }
            let inspecting = inspect_gen.is_some() && inspect_gen == data.inspecting;
            if inspect_gen.is_none() || inspecting {
                if let Some(note) = note { data.status = note; }
            }
            let applies = match inspect_gen {
                Some(_) => inspecting && data.expect_nav == id && detail.is_some(),
                None => id == data.selected_swarm_id(), // includes initial None → first project
            };
            match result {
                Ok(snapshot) if applies => {
                    let valid = !snapshot.offline && snapshot.selected_swarm_id() == id;
                    data.apply_snapshot(snapshot);
                    if let (Some(gen), Some(d)) = (inspect_gen, detail) {
                        if valid { data.finish_inspect(gen, d); }
                        else { data.status = "Request changed — inspect again".into(); }
                    }
                },
                Ok(snapshot) => {
                    data.attention = snapshot.attention;
                    data.offline = snapshot.offline;
                    if let Some(s) = &data.attention {
                        let rows = s.rows.clone();
                        data.focus.reconcile(&rows);
                    }
                    dirty = true;
                }
                Err(e) => {
                    // Keep a decision outcome visible even when the follow-up
                    // refresh fails; only drop the (already sent) pending
                    // confirmation state and mark the transport down.
                    if !had_note { data.status = format!("runtime unavailable: {e}"); }
                    data.offline = true;
                    data.confirm = None;
                }
            }
            if inspecting { data.inspecting = None; data.expect_nav = None; }
            repaint = true;
        }
        let burst = std::mem::take(&mut *inbox.lock().unwrap());
        dirty |= burst.dirty;
        repaint |= data.view == 3 && !burst.events.is_empty();
        for e in burst.events { data.push_event(e); }
        if !busy && (pending.is_some() || refresh_due(dirty, last_refresh.elapsed())) {
            // An inspect navigates: the fresh snapshot selects the inspected
            // project, not whatever was selected when the reply arrives.
            let target = match &pending {
                Some(Action::Inspect {key, ..}) => Some(key.0.clone()),
                _ => data.selected_swarm_id(),
            };
            if jobs.send((target, pending.take(), dirty)).is_err() { return 1; }
            last_refresh = Instant::now();
            busy = true;
            dirty = false;
        }
        if repaint {
            if let Err(error) = draw(&data, &mut previous) {
                eprintln!("tango-swarm-runtime: tui draw failed: {error}");
                return 1;
            }
            repaint = false;
        }
        // Terminal readiness wakes poll immediately; no subscription read here.
        match event::poll(Duration::from_millis(16)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    let before = data.selected_swarm;
                    let mut action = None;
                    if handle_key(&mut action, &mut data, key.code, key.modifiers) { break; }
                    if before != data.selected_swarm {
                        data.swarm_detail = None;
                        data.tasks.clear();
                        data.approvals.clear();
                        data.task_index = 0;
                        data.approval_index = 0;
                        dirty = true;
                    }
                    if let Some(a) = action {
                        if pending.is_none() { pending = Some(a); }
                        else {
                            if data.desk_busy { data.desk = None; }
                            data.desk_busy = false;
                            data.status = "request pending".into();
                        }
                    }
                    repaint = true;
                }
                Ok(Event::Resize(_, _)) => { previous.clear(); repaint = true; }
                Ok(_) => {}
                Err(_) => return 1,
            },
            Ok(false) => {}
            Err(_) => return 1,
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_frequency_32_agents_keep_input_and_bounded_history() {
        let mut data = TuiData { view: 3, ..Default::default() };
        let inbox = Arc::new(Mutex::new(Burst::default()));
        let feed = inbox.clone();
        let started = Instant::now();
        let producer = std::thread::spawn(move || {
            for seq in 1..=32_000u64 {
                let kind = if seq % 10 == 1 { "task.progress" } else { "lease.renewed" };
                let event = json!({"seq":seq,"kind":kind,"payload":{"memberId":format!("m-{}",seq%32)}});
                feed.lock().unwrap().push(event);
            }
        });
        let mut keys = 0;
        let mut previous = Vec::new();
        loop {
            let burst = std::mem::take(&mut *inbox.lock().unwrap());
            assert!(burst.events.len() <= 500);
            for event in burst.events { data.push_event(event); }
            let before = data.verbose;
            assert!(!handle_key(&mut None, &mut data, KeyCode::Char('v'), KeyModifiers::NONE));
            assert_ne!(data.verbose, before);
            keys += 1;
            let lines = render_lines(&data, 96, 24);
            assert!(!changed_rows(&lines, &previous).unwrap().is_empty());
            assert!(changed_rows(&lines, &lines).unwrap().is_empty());
            previous = lines;
            if data.last_event_seq == 32_000 { break; }
            assert!(started.elapsed() < Duration::from_secs(30), "event feed stalled");
            std::thread::yield_now();
        }
        producer.join().unwrap();
        assert_eq!(data.events.len(), 500);
        for (i, event) in data.events.iter().enumerate() { assert_eq!(event["seq"], 31_501+i); }
        eprintln!("32 agents, 32000 events, {keys} input/paint cycles: {:?}", started.elapsed());
    }

    #[test]
    fn burst_retains_invalidation_and_throttles_refreshes() {
        let mut burst = Burst::default();
        burst.push(json!({"kind":"task.completed"}));
        for _ in 0..1000 { burst.push(json!({"kind":"lease.renewed"})); }
        assert!(burst.dirty);
        assert_eq!(burst.events.len(), 500);
        assert!(!refresh_due(true, Duration::from_millis(149)));
        assert!(refresh_due(true, Duration::from_millis(150)));
        assert!(!refresh_due(false, Duration::from_millis(799)));
        assert!(refresh_due(false, Duration::from_millis(800)));
        let diff = changed_rows(&["tabs".into(),"new".into()], &["tabs".into(),"old".into()]).unwrap();
        assert!(diff.ends_with(b"new"));
        assert!(!diff.windows(4).any(|w| w == b"tabs"));
    }

    #[test]
    fn renewals_do_not_trigger_state_rpc() {
        assert!(!event_changes_state("lease.renewed"));
        assert!(!event_changes_state("member.heartbeat"));
        assert!(event_changes_state("lease.expired"));
        assert!(event_changes_state("approval.requested"));
    }

    #[test]
    fn attention_confirmation() {
        for change in ["reorder", "removed", "scope", "offline"] {
            let mut data = TuiData { view: 2, ..Default::default() };
            data.swarms.push(json!({"swarmId":"s","state":"running"}));
            let first = json!({"approvalId":"first","swarmId":"s","status":"pending","subject":{"scope":"read"}});
            data.approvals.push(first.clone());
            let mut action = None;
            handle_key(&mut action, &mut data, KeyCode::Char('d'), KeyModifiers::NONE);
            assert!(data.confirm.is_some() && action.is_none());
            let mut next = TuiData {swarms:data.swarms.clone(),offline:change=="offline",..Default::default()};
            next.approvals.push(json!({"approvalId":"second","swarmId":"s","status":"pending"}));
            if change != "removed" { next.approvals.push(first.clone()); }
            if change == "scope" { next.approvals[1]["subject"]["scope"] = json!("write"); }
            data.apply_snapshot(next);
            handle_key(&mut action, &mut data, KeyCode::Char('y'), KeyModifiers::NONE);
            if change == "reorder" { assert!(action.is_some()); } else { assert!(action.is_none(),"{change}"); }
        }
    }

    #[test]
    fn attention_cancelled_reply_and_offline_staging() {
        let mut data = TuiData { inspecting: Some(1), expect_nav: Some("s".into()), ..Default::default() };
        let mut action = None;
        handle_key(&mut action, &mut data, KeyCode::Char('1'), KeyModifiers::NONE);
        let pin = json!({"approvalId":"a","swarmId":"s","status":"pending"});
        data.finish_inspect(1, inspect::Detail::Approval(pin.clone()));
        assert!(data.approval_detail.is_none());
        data.approvals.push(pin);
        data.offline = true;
        stage_decision(&mut data, true);
        assert!(data.confirm.is_none());
    }

    #[test]
    fn attention_rejects_project_closed_during_inspection() {
        let mut data = TuiData { inspecting: Some(1), expect_nav: Some("s".into()), ..Default::default() };
        data.swarms.push(json!({"swarmId":"s", "state":"cancelled"}));
        let pin = json!({"approvalId":"a","swarmId":"s","status":"pending"});
        data.approvals.push(pin.clone());
        data.finish_inspect(1, inspect::Detail::Approval(pin));
        assert!(data.approval_detail.is_none());
        assert_eq!(data.view,4);
    }

    #[test]
    fn attention_home() {
        let mut d = TuiData::default();
        assert_eq!(d.view,4);
        for (key,want) in [(KeyCode::Tab,0),(KeyCode::BackTab,4),(KeyCode::Char('3'),2),(KeyCode::Char('0'),4)] {
            let mut a=None;
            handle_key(&mut a,&mut d,key,KeyModifiers::NONE);
            assert_eq!(d.view,want); assert!(a.is_none());
        }
        let lines=render_lines(&d,80,9);
        assert_eq!(lines.len(),9);
        assert!(lines.join("\n").contains("Loading"));
        assert!(!lines.join("\n").contains("No decisions needed"));
    }

    #[test]
    fn owner_commands_pin_scope_and_require_writer_confirmation() {
        let bundle = json!({"swarm":{"swarmId":"s","goalVersion":3},"owner":{"memberId":"owner:s"},
            "members":[{"memberId":"m"},{"memberId":"n"}],
            "tasks":[{"taskId":"t","assigneeMemberId":"m"}]});
        let mut desk = owner::Desk::new(bundle, vec![json!({"senderMemberId":"owner:s","recipientMemberId":"m",
            "receipt":"queued","payload":{"threadId":"th","version":2,"goalVersion":3}})]);
        let (method, args) = desk.parse("steer 1 change direction").unwrap();
        assert_eq!(method, "message.direct");
        assert_eq!(args["taskId"], "t");
        assert_eq!(args["recipientMemberId"], "m");
        assert_eq!(desk.parse("meeting 1,2 why").unwrap().1["memberIds"], json!(["m","n"]));
        assert_eq!(desk.parse("decision 1 yes").unwrap().1["expectedVersion"], 2);
        assert!(desk.parse("review 1 done").is_err());
        assert!(desk.parse("chat 1").is_err());
        assert!(desk.parse("steer 1").is_err());
        assert!(desk.parse("meeting 1,2").is_err());
        desk.pack = json!({"swarmId":"other","taskId":"t","version":5,"endedAtMs":null});
        assert!(desk.parse("review 1 CLOSED done").is_err());
        desk.pack["swarmId"] = json!("s");
        assert!(desk.parse("review 1 done").is_err());
        assert_eq!(desk.parse("review 1 CLOSED done").unwrap().1["version"], 5);
        let (m, a) = desk.parse("issue Fix login :: repairs form :: code,test").unwrap();
        assert_eq!(m, "task.create"); assert_eq!(a["title"], "Fix login");
        assert_eq!(a["requiredCapabilities"], json!(["code","test"]));
        let (_, d) = desk.parse("issue Next step :: after :: code :: T1").unwrap();
        assert_eq!(d["dependsOn"], json!(["t"]));
        let (em, ea) = desk.parse("edit 1 description revised spec").unwrap();
        assert_eq!(em, "task.update"); assert_eq!(ea["description"], "revised spec");
        let (dm, da) = desk.parse("deps 1 T1").unwrap();
        assert_eq!(dm, "task.update"); assert_eq!(da["dependsOn"], json!(["t"]));
        assert_eq!(desk.parse("deps 1 none").unwrap().1["dependsOn"], json!([]));
        assert_eq!(desk.parse("start").unwrap().0, "swarm.launchWorkers");
        assert_eq!(desk.parse("plan software").unwrap().0, "swarm.plan");
        assert_eq!(desk.parse("plan software").unwrap().1["mode"], "software");
        assert_eq!(desk.parse("finish").unwrap().0, "swarm.finishPreview");
        assert_eq!(desk.parse("retry 1 fixed cause").unwrap().0, "task.retry");
        let (m, a) = desk.parse("accept M1 checked screenshots").unwrap();
        assert_eq!(m, "acceptance.evaluate"); assert_eq!(a["status"], "satisfied");
        assert_eq!(a["evaluatedBy"], "user");
        assert_eq!(desk.parse("reject M2 missing evidence").unwrap().1["status"], "failed");
        assert!(desk.parse("approval.decide 1 yes").is_err());
        desk.task_detail = Some(json!({
            "task":{"taskId":"t","title":"Fix login","status":"rework","attempt":2,"risk":"medium","priority":1,
                "description":"full details","requiredCapabilities":["code"],"branch":"swarm/x","worktreePath":"/tmp/wt"},
            "attempts":[{"attempt":1,"result":"failed","reason":"bad","evidence":{"reason":"tests failed"}}],
            "deliverables":[{"kind":"test","summary":"unit passed","refUri":"git:abc","evidence":{"exitCode":0}}]
        }));
        let rendered = desk.render(140, 40).join("\n");
        assert!(rendered.contains("full details") && rendered.contains("tests failed")
            && rendered.contains("unit passed") && rendered.contains("git:abc"), "{rendered}");
        let mut data = TuiData { desk: Some(desk), ..Default::default() };
        let mut action = None;
        for c in "chat 1 hello".chars() {
            handle_key(&mut action, &mut data, KeyCode::Char(c), KeyModifiers::NONE);
        }
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        assert!(action.is_none());
        handle_key(&mut action, &mut data, KeyCode::F(2), KeyModifiers::NONE);
        assert!(matches!(action.take(), Some(Action::Desk(_, ("message.direct", _)))));
        assert!(render_lines(&data, 100, 20).iter().any(|line| line.contains("input locked")));
        assert!(render_lines(&data, 100, 20).iter().any(|line| line.contains("chat 1 hello")));
        handle_key(&mut action, &mut data, KeyCode::Esc, KeyModifiers::NONE);
        assert!(data.desk.is_none() && data.desk_busy);
        handle_key(&mut action, &mut data, KeyCode::F(2), KeyModifiers::NONE);
        assert!(action.is_none());
    }

    #[test]
    fn activity_summarizes_selected_swarm_and_retains_raw_events() {
        let mut data = TuiData { view: 3, ..Default::default() };
        data.swarms.push(json!({"swarmId":"s", "spentCny":1.25}));
        data.swarm_detail = Some(json!({"members":[{"memberId":"m", "role":"implementer"}]}));
        for (i, kind) in ["task.review_required", "lease.renewed", "model.request_dispatched",
            "model.request_completed", "cost.recorded", "lease.expired"].iter().enumerate() {
            data.push_event(json!({"seq":i+1,"occurredAtMs":i*1000,"kind":kind,
                "payload":{"swarmId":"s","memberId":"m","actionId":"a","model":"astra","status":200,"costCny":0.18,"kind":"model"}}));
        }
        data.push_event(json!({"seq":7,"kind":"task.failed","payload":{"swarmId":"other","reason":"unrelated"}}));
        let summary = render_lines(&data, 90, 14).join("\n");
        assert!(summary.contains("implementer") && summary.contains("Awaiting review"), "{summary}");
        assert!(summary.contains("Lease expired") && summary.contains("1.0s"));
        assert_eq!(summary.matches("astra").count(), 1);
        assert!(summary.contains("¥0.18") && summary.contains("¥1.25"));
        assert!(!summary.contains("lease.renewed") && !summary.contains("unrelated"));
        assert!(summary.contains("v verbose") && !summary.contains("d deny"));
        data.verbose = true;
        let raw = render_lines(&data, 90, 14).join("\n");
        assert!(raw.contains("lease.renewed") && raw.contains("model.request_dispatched"));
        assert!(raw.contains("v summary"));
        assert_eq!(data.events.len(), 7);
    }

    #[test]
    fn exhausted_pause_explains_intervention_on_every_tab() {
        let mut data = TuiData::default();
        data.swarms.push(json!({"swarmId":"sw-test", "state":"paused"}));
        data.swarm_detail = Some(json!({"swarm":{
            "swarmId":"sw-test", "state":"paused", "pauseReason":"attempts_exhausted",
            "pauseDetail":{"exhaustedTaskIds":["t-failed"]}
        }}));
        for view in 0..4 {
            data.view = view;
            let rows = render_lines(&data, 80, 10);
            assert!(rows[0].contains("Retries exhausted") && rows[0].contains("t-failed"));
            assert!(rows[2].contains("task.retry"));
            assert!(!rows[9].contains("pause/resume"));
        }
        data.swarm_detail = None;
        assert!(!render_lines(&data, 80, 10)[0].contains("exhausted"));
    }

    #[test]
    fn pinned_tabs_and_footer_survive_long_rows_and_scrolling() {
        let mut data = TuiData::default();
        for i in 0..30 {
            let title = format!("{}\n{}", i, "多语言界面".repeat(30));
            data.swarms.push(json!({"swarmId":"sw-test", "goal":title}));
            data.tasks.push(json!({"taskId":format!("t-{i}"), "title":title}));
            data.approvals.push(json!({"approvalId":"a", "subject":title}));
            data.push_event(json!({"seq":i+1,"kind":"task.progress","payload":title}));
        }
        data.task_index = 29;
        for view in 0..4 {
            data.view = view;
            for width in [32, 49, 80] {
                let lines = render_lines(&data, width, 9);
                assert_eq!(lines.len(), 9);
                assert!(lines[1].contains('4') && lines[1].contains(&format!("[{}",view+1)));
                assert!(lines[8].contains("q quit"));
                assert!(lines.iter().all(|line| !line.chars().any(char::is_control) && line.chars().count() <= width));
                if view == 1 { assert!(lines[6].contains("t-29")); }
            }
        }
    }

    #[test]
    fn snapshot_and_render_expose_state_for_observation() {
        let mut data = TuiData::default();
        data.swarms.push(json!({
            "swarmId": "sw-1234567890abcdef",
            "state": "running",
            "goal": "ship feature",
            "spentCny": 1.5,
            "budgetCny": 10,
        }));
        data.tasks.push(json!({
            "taskId": "t-abcdef123456",
            "title": "write tests",
            "status": "in_progress",
            "risk": "low",
        }));
        data.approvals.push(json!({
            "approvalId": "ap-999999999999",
            "kind": "action:high_risk",
            "status": "pending",
            "requestedBy": "worker-a",
            "subject": {"actionKind": "deploy.production"},
        }));
        data.push_event(json!({"seq": 7, "kind": "task.completed", "payload": {"taskId": "t-1"}}));
        let snap = snapshot_text(&data);
        assert!(snap.contains("sw-1234567890abcdef"));
        assert!(snap.contains("write tests"));
        assert!(snap.contains("action:high_risk"));
        assert!(snap.contains("#7 task.completed"));
        data.view = 2;
        let lines = render_lines(&data, 100, 24);
        assert!(lines[0].contains("1 pending approval"));
        assert!(lines.iter().any(|l| l.contains("action:high_risk")));
        assert!(lines.iter().any(|l| l.contains("a approve · d deny")));
        data.confirm = Some((true, data.approvals[0].clone()));
        let lines = render_lines(&data, 100, 24);
        assert!(lines.iter().any(|l| l.contains("Confirm APPROVE ap-999999999999")));
    }

    #[test]
    fn new_project_wizard_collects_fields_and_requires_explicit_submit() {
        let mut data = TuiData::default();
        let mut action = None;
        handle_key(&mut action, &mut data, KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(data.wizard.is_some());
        for c in "build app".chars() { handle_key(&mut action, &mut data, KeyCode::Char(c), KeyModifiers::NONE); }
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        for c in "tests pass; docs updated".chars() { handle_key(&mut action, &mut data, KeyCode::Char(c), KeyModifiers::NONE); }
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        // empty root and template are allowed
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        for c in "0".chars() { handle_key(&mut action, &mut data, KeyCode::Char(c), KeyModifiers::NONE); }
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        assert!(action.is_none(), "budget step only advances to the explicit confirmation step");
        handle_key(&mut action, &mut data, KeyCode::Enter, KeyModifiers::NONE);
        match action {
            Some(Action::CreateProject { goal, criteria, mode, budget, .. }) => {
                assert_eq!(goal, "build app");
                assert_eq!(criteria, vec!["tests pass", "docs updated"]);
                assert_eq!(mode, "guarded");
                assert_eq!(budget, 0.0, "zero means explicit unlimited, not rejected");
            }
            other => panic!("expected explicit create action, got {:?}", other),
        }
    }
}
