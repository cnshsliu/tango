//! Interactive terminal observer/control surface for the local Swarm Runtime.
//!
//! The TUI is only a client of the same JSONL/RPC protocol as the CLI and dashboard: it polls
//! authoritative state, replays events from its cursor through `events.subscribe`, and submits
//! pause/resume and approval decisions through the Engine thread. State lives in the Runtime, so
//! closing the TUI never stops a Swarm.

use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthChar;
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use serde_json::{json, Value};
use tango_swarm::client::{Client, EventStream, StreamItem};

mod owner;

pub struct TuiData {
    desk: Option<owner::Desk>,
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
    pub confirm: Option<(bool, String)>,
}

impl Default for TuiData {
    fn default() -> Self {
        Self {
            desk: None,
            swarms: Vec::new(),
            selected_swarm: 0,
            swarm_detail: None,
            tasks: Vec::new(),
            approvals: Vec::new(),
            events: VecDeque::new(),
            last_event_seq: 0,
            task_index: 0,
            approval_index: 0,
            view: 0,
            verbose: false,
            status: String::new(),
            confirm: None,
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

    fn load(&mut self, client: &Client) -> Result<bool, String> {
        let previous_id = self.selected_swarm_id();
        let list = client
            .request("swarm.list", json!({}))
            .map_err(|e| e.to_string())?;
        self.swarms = list
            .get("swarms")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        clamp_index(&mut self.selected_swarm, self.swarms.len());
        let current_id = self.selected_swarm_id();
        let swarm_changed = previous_id != current_id;
        if let Some(swarm_id) = current_id {
            self.swarm_detail = client
                .request("swarm.get", json!({ "swarmId": swarm_id }))
                .ok();
            self.tasks = client
                .request("task.list", json!({ "swarmId": swarm_id }))
                .ok()
                .and_then(|v| v.get("tasks").and_then(Value::as_array).cloned())
                .unwrap_or_default();
            self.approvals = client
                .request("approval.list", json!({ "swarmId": swarm_id }))
                .ok()
                .and_then(|v| v.get("approvals").and_then(Value::as_array).cloned())
                .unwrap_or_default();
            if self.events.is_empty() {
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
        Ok(swarm_changed)
    }

    fn selected_approval(&self) -> Option<&Value> {
        self.approvals.get(self.approval_index)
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
    let labels = if width >= 47 {
        ["1 Swarms", "2 Tasks", "3 Approvals", "4 Activity"]
    } else if width >= 31 {
        ["1 Sw", "2 Task", "3 App", "4 Act"]
    } else {
        ["1", "2", "3", "4"]
    };
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            if i == view {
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

pub fn render_lines(data: &TuiData, width: usize, height: usize) -> Vec<String> {
    if let Some(desk) = &data.desk { return desk.render(width, height); }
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
            for (i, swarm) in data.swarms.iter().enumerate() {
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
            for (i, task) in data.tasks.iter().enumerate() {
                let marker = if i == data.task_index { "▶" } else { " " };
                let assignee = task
                    .get("assignedMemberId")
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
            for (i, approval) in data.approvals.iter().enumerate() {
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
    let body_start = 3 + first.min(lines.len() - 3);
    lines.drain(3..body_start);
    lines.resize(3 + body_rows, String::new());
    for row in &mut lines[3..] {
        *row = truncate(row, width);
    }
    lines.push("─".repeat(width.min(120)));
    if let Some((approved, id)) = &data.confirm {
        lines.push(truncate(
            &format!(
                "Confirm {} {} — press y to confirm, any other key cancels",
                if *approved { "APPROVE" } else { "DENY" },
                id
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
                "q quit · h owner · Tab/1-4 · ↑↓/jk · p pause/resume · a approve · d deny · r refresh  {}",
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

fn draw(data: &TuiData) -> Result<(), String> {
    let (width, height) = terminal::size().unwrap_or((100, 30));
    let lines = render_lines(data, width as usize, height as usize);
    let mut out = std::io::stdout();
    // Address rows explicitly: a newline on the bottom row scrolls the tabs away.
    let mut frame = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        queue!(frame, MoveTo(0, row as u16), Clear(ClearType::CurrentLine))
            .map_err(|e| e.to_string())?;
        frame.extend_from_slice(line.as_bytes());
    }
    out.write_all(&frame).map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn event_changes_state(kind: &str) -> bool {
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
    ]
    .iter()
    .any(|prefix| kind.starts_with(prefix))
}

fn decide_approval(client: &Client, data: &mut TuiData, approved: bool, approval_id: &str) {
    let reason = if approved {
        "approved in swarm TUI"
    } else {
        "denied in swarm TUI"
    };
    match client.request(
        "approval.decide",
        json!({
            "approvalId": approval_id,
            "approved": approved,
            "decidedBy": "tui-user",
            "reason": reason,
        }),
    ) {
        Ok(result) => {
            data.status = format!(
                "approval {} → {}",
                short(approval_id),
                text(&result, "status")
            );
        }
        Err(error) => data.status = format!("decision failed: {error}"),
    }
    data.confirm = None;
    let _ = data.load(client);
}

fn toggle_swarm_pause(client: &Client, data: &mut TuiData) {
    let Some(swarm) = data.swarms.get(data.selected_swarm) else {
        return;
    };
    let swarm_id = text(swarm, "swarmId");
    let state = text(swarm, "state");
    let method = if state == "paused" {
        "swarm.resume"
    } else {
        "swarm.pause"
    };
    match client.request(method, json!({ "swarmId": swarm_id })) {
        Ok(result) => {
            data.status = format!(
                "{} {} → {}",
                if method == "swarm.pause" { "paused" } else { "resumed" },
                short(&swarm_id),
                text(&result, "state")
            );
        }
        Err(error) => data.status = format!("swarm action failed: {error}"),
    }
    let _ = data.load(client);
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

fn handle_key(client: &Client, data: &mut TuiData, code: KeyCode, modifiers: KeyModifiers) -> bool {
    if code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL) {
        return true;
    }
    if let Some((approved, id)) = data.confirm.clone() {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                decide_approval(client, data, approved, &id);
            }
            _ => {
                data.confirm = None;
                data.status = "decision cancelled".into();
            }
        }
        return false;
    }
    if let Some(desk) = &mut data.desk {
        if code == KeyCode::Esc { data.desk = None; } else { desk.key(client, code); }
        return false;
    }
    match code {
        KeyCode::Char('h') => {
            if let Some(id) = data.selected_swarm_id() {
                data.desk = Some(owner::Desk::open(client, id));
            }
        }
        KeyCode::Char('q') | KeyCode::Char('Q') => return true,
        KeyCode::Esc => {
            if data.confirm.is_some() {
                data.confirm = None;
            } else {
                return true;
            }
        }
        KeyCode::Char('c') if event::poll(Duration::from_millis(0)).unwrap_or(false) => {}
        KeyCode::Char('c') if event::poll(Duration::from_millis(0)).unwrap_or(false) => {}
        KeyCode::Tab | KeyCode::Right => data.view = (data.view + 1) % 4,
        KeyCode::BackTab | KeyCode::Left => data.view = (data.view + 3) % 4,
        KeyCode::Char('1') => data.view = 0,
        KeyCode::Char('2') => data.view = 1,
        KeyCode::Char('3') => data.view = 2,
        KeyCode::Char('4') => data.view = 3,
        KeyCode::Char('v') if data.view == 3 => data.verbose = !data.verbose,
        KeyCode::Down | KeyCode::Char('j') => move_selection(data, 1),
        KeyCode::Up | KeyCode::Char('k') => move_selection(data, -1),
        KeyCode::Char('r') => {
            data.status = match data.load(client) {
                Ok(_) => "refreshed".into(),
                Err(error) => format!("refresh failed: {error}"),
            };
        }
        KeyCode::Char('p') if data.view == 0 => toggle_swarm_pause(client, data),
        KeyCode::Char('a') if data.view == 2 => {
            if let Some(approval) = data.selected_approval() {
                if text(approval, "status") == "pending" {
                    data.confirm = Some((true, text(approval, "approvalId")));
                } else {
                    data.status = "approval is not pending".into();
                }
            }
        }
        KeyCode::Char('d') if data.view == 2 => {
            if let Some(approval) = data.selected_approval() {
                if text(approval, "status") == "pending" {
                    data.confirm = Some((false, text(approval, "approvalId")));
                } else {
                    data.status = "approval is not pending".into();
                }
            }
        }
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
    if let Err(error) = data.load(&client) {
        eprintln!("tango-swarm-runtime: tui initial load failed: {error}");
        return 1;
    }
    if once || !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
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
    let mut stream: Option<EventStream> = None;
    let mut last_refresh = Instant::now();
    let mut dirty = false;
    loop {
        if let Some(stream_ref) = stream.as_mut() {
            match stream_ref.next(Duration::from_millis(50)) {
                Ok(StreamItem::Event(event)) => {
                    let value = json!({
                        "seq": event.seq,
                        "eventId": event.event_id,
                        "occurredAtMs": event.occurred_at_ms,
                        "kind": event.kind,
                        "payload": event.payload,
                    });
                    let kind = text(&value, "kind");
                    data.push_event(value);
                    if event_changes_state(&kind) {
                        dirty = true;
                    }
                }
                Ok(StreamItem::Closed(_)) | Ok(StreamItem::EndOfStream) => stream = None,
                Ok(StreamItem::Timeout) => {}
                Err(_) => stream = None,
            }
        } else if let Ok(new_stream) = client.subscribe(Some(data.last_event_seq), None) {
            stream = Some(new_stream);
        }
        if dirty || last_refresh.elapsed() >= Duration::from_millis(800) {
            if let Err(error) = data.load(&client) {
                data.status = format!("runtime unavailable: {error}");
            }
            dirty = false;
            last_refresh = Instant::now();
        }
        if let Err(error) = draw(&data) {
            eprintln!("tango-swarm-runtime: tui draw failed: {error}");
            return 1;
        }
        let wait = if dirty {
            Duration::from_millis(0)
        } else {
            Duration::from_millis(100)
        };
        match event::poll(wait) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    if handle_key(&client, &mut data, key.code, key.modifiers) {
                        break;
                    }
                }
                Ok(Event::Resize(_, _)) => {}
                _ => {}
            },
            Ok(false) => {}
            Err(error) => {
                data.status = format!("input error: {error}");
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(desk.parse("approval.decide 1 yes").is_err());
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
        data.confirm = Some((true, "ap-999999999999".into()));
        let lines = render_lines(&data, 100, 24);
        assert!(lines.iter().any(|l| l.contains("Confirm APPROVE ap-999999999999")));
    }
}
