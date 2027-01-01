//! Worker-owned, bounded reconciliation of attention evidence.
//!
//! The cache lives on the background RPC worker, never in the renderer. Each
//! [`Cache::pump`] pass issues at most one `swarm.list`, one global
//! `approval.list` and [`READ_BUDGET`] detail reads, rotates fairly across
//! projects and returns an immutable [`Snapshot`] clone for the UI thread.
//! Failed or stale facts are reported as incomplete coverage, never as
//! evidence of a decision.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::attention;

/// Detail reads charged per pump; the list/approval sweep reads are separate.
const READ_BUDGET: usize = 4;
/// Facts older than this window (and two full sweeps) are stale.
const STALE_AFTER: Duration = Duration::from_secs(5);
const TERMINAL: [&str; 3] = ["completed", "cancelled", "failed"];

type FactKey = (&'static str, String, String);

#[derive(Clone, Debug)]
struct Fact {
    at: Instant,
    value: Value,
}

/// Immutable per-paint display state cloned out of the worker.
#[derive(Clone, Debug)]
pub(super) struct Snapshot {
    pub rows: Vec<attention::Row>,
    pub incomplete: Vec<String>,
    pub checked: usize,
    pub eligible: usize,
    pub updated: Instant,
    pub progress: attention::Progress,
    pub titles: std::collections::BTreeMap<attention::Key, String>,
}

#[derive(Default)]
pub(crate) struct Cache {
    queue: VecDeque<FactKey>,
    facts: BTreeMap<FactKey, Fact>,
    sweep_started: Option<Instant>,
    sweep_time: Duration,
    last_success: Option<Instant>,
    transport_failed: bool,
}

fn drain_reads<T>(q: &mut VecDeque<T>) -> Vec<T> {
    q.drain(..q.len().min(READ_BUDGET)).collect()
}

impl Cache {
    /// A fact is stale once it is older than the longer of the time window
    /// and two full sweeps.
    fn stale(&self, fact: &Fact, now: Instant) -> bool {
        let window = STALE_AFTER.max(self.sweep_time.saturating_mul(2));
        now.saturating_duration_since(fact.at) >= window
    }

    fn fresh(&self, key: &FactKey, now: Instant) -> Option<&Value> {
        match self.facts.get(key) {
            Some(f) if !f.value.is_null() && !self.stale(f, now) => Some(&f.value),
            _ => None,
        }
    }

    fn enqueue(&mut self, key: FactKey, now: Instant) {
        if self.queue.contains(&key) { return; }
        match self.facts.get(&key) {
            // Fresh facts wait for staleness; failures rotate back next pump.
            Some(f) if !f.value.is_null() && !self.stale(f, now) => return,
            _ => {}
        }
        self.queue.push_back(key);
    }

    /// Forget every fact; the next pump rereads current targets. Used for
    /// state-changing events and on reconnect. Queued reads survive so the
    /// rotation keeps its position: clearing the queue here would re-enqueue
    /// from the head on every event and starve projects past the read budget.
    pub(super) fn invalidate(&mut self) {
        self.facts.clear();
        self.sweep_started = None;
    }

    /// Reconnect: stale facts are cleared and everything is reread.
    pub(super) fn reset(&mut self) {
        self.invalidate();
        self.last_success = None;
    }

    /// Move all queued reads for one project to the front so explicit
    /// navigation wins over the background rotation.
    pub(super) fn prioritize(&mut self, swarm: &str) {
        let mut front = VecDeque::new();
        let mut tail = VecDeque::new();
        for key in self.queue.drain(..) {
            if key.1 == swarm { front.push_back(key); } else { tail.push_back(key); }
        }
        self.queue = front.into_iter().chain(tail).collect();
    }

    /// Advance reconciliation by at most `READ_BUDGET` detail reads. `read`
    /// performs exactly one RPC and must not mutate Runtime state. Returns
    /// false only when the base sweep (`swarm.list`) cannot be read, i.e. the
    /// transport is down; individual fact failures stay partial coverage.
    pub(super) fn pump(
        &mut self,
        now: Instant,
        mut read: impl FnMut(&'static str, &str, &str) -> Result<Value, String>,
    ) -> bool {
        self.transport_failed = false;
        let list_key: FactKey = ("swarm.list", String::new(), String::new());
        let approval_key: FactKey = ("approval.list", String::new(), String::new());
        // Base sweep: at most one global list read per pump.
        if self.fresh(&list_key, now).is_none() {
            match read("swarm.list", "", "") {
                Ok(value) => {
                    self.facts.insert(list_key, Fact { at: now, value });
                    self.last_success = Some(now);
                    self.evict_terminal(now);
                }
                Err(_) => {
                    self.transport_failed = true;
                    return false;
                }
            }
        }
        // One global approvals read per window, shared by the queue and the
        // existing Approvals view (filtered by exact swarm ID there).
        if self.fresh(&approval_key, now).is_none() {
            match read("approval.list", "", "") {
                Ok(value) => {
                    self.facts.insert(approval_key, Fact { at: now, value });
                    self.last_success = Some(now);
                }
                Err(_) => {
                    self.facts.insert(approval_key, Fact { at: now, value: Value::Null });
                }
            }
        }
        self.enqueue_details(now);
        for (method, swarm, task) in drain_reads(&mut self.queue) {
            match read(method, &swarm, &task) {
                Ok(value) => {
                    self.facts.insert((method, swarm.clone(), task.clone()),
                        Fact { at: now, value });
                    self.last_success = Some(now);
                    if method == "swarm.get" { self.enqueue_swarm_details(&swarm, now); }
                }
                Err(_) => {
                    self.facts.insert((method, swarm, task),
                        Fact { at: now, value: Value::Null });
                }
            }
        }
        if self.queue.is_empty() {
            if let Some(started) = self.sweep_started.take() {
                self.sweep_time = now.saturating_duration_since(started).max(self.sweep_time);
            }
        }
        true
    }

    fn enqueue_details(&mut self, now: Instant) {
        let was_empty = self.queue.is_empty();
        let list_key: FactKey = ("swarm.list", String::new(), String::new());
        let Some(list) = self.fresh(&list_key, now).cloned() else { return };
        let mut active = Vec::new();
        for s in list["swarms"].as_array().into_iter().flatten() {
            let (Some(id), Some(state)) = (
                s["swarmId"].as_str().filter(|v| !v.is_empty()),
                s["state"].as_str(),
            ) else { continue };
            if TERMINAL.contains(&state) { continue; }
            active.push(id.to_string());
            self.enqueue(("swarm.get", id.to_string(), String::new()), now);
        }
        // Dependent reads for projects whose swarm.get is already fresh.
        for id in active {
            let key: FactKey = ("swarm.get", id.clone(), String::new());
            let fresh = matches!(self.facts.get(&key),
                Some(f) if !f.value.is_null() && !self.stale(f, now));
            if fresh { self.enqueue_swarm_details(&id, now); }
        }
        if was_empty && !self.queue.is_empty() { self.sweep_started = Some(now); }
    }

    fn enqueue_swarm_details(&mut self, swarm: &str, now: Instant) {
        let key: FactKey = ("swarm.get", swarm.to_string(), String::new());
        let Some(detail) = self.facts.get(&key).map(|f| f.value.clone()) else { return };
        if detail["swarm"]["swarmId"].as_str().filter(|v| !v.is_empty()) != Some(swarm) { return };
        let mut unfinished = false;
        let mut leased = Vec::new();
        for t in detail["tasks"].as_array().into_iter().flatten() {
            let Some(task_id) = t["taskId"].as_str().filter(|v| !v.is_empty()) else { continue };
            match t["status"].as_str() {
                Some("completed" | "cancelled") => {}
                _ => {
                    unfinished = true;
                    if t["leaseId"].as_str().is_some_and(|v| !v.is_empty()) {
                        leased.push(task_id.to_string());
                    }
                }
            }
        }
        for task_id in leased {
            self.enqueue(("task.get", swarm.to_string(), task_id), now);
        }
        // Only a settled delivery can need owner acceptance; skip the preview
        // read while work is still in flight.
        if !unfinished && detail["swarm"]["state"].as_str() == Some("running") {
            self.enqueue(("swarm.finishPreview", swarm.to_string(), String::new()), now);
        }
    }

    /// Terminal or vanished projects drop their cached facts and queued reads.
    fn evict_terminal(&mut self, now: Instant) {
        let list_key: FactKey = ("swarm.list", String::new(), String::new());
        let Some(list) = self.fresh(&list_key, now).cloned() else { return };
        let live: std::collections::BTreeSet<String> = list["swarms"].as_array()
            .into_iter().flatten()
            .filter_map(|s| s["swarmId"].as_str().filter(|v| !v.is_empty()).map(str::to_string))
            .collect();
        self.facts.retain(|(_, swarm, _), _| swarm.is_empty() || live.contains(swarm));
        self.queue.retain(|(_, swarm, _)| swarm.is_empty() || live.contains(swarm));
    }

    /// Fresh global `approval.list` payload for the existing Approvals view.
    pub(super) fn approvals(&self, now: Instant) -> Option<Value> {
        let key: FactKey = ("approval.list", String::new(), String::new());
        self.fresh(&key, now).cloned()
    }

    /// Cached `swarm.list` payload for host-side reuse (e.g. opening a swarm
    /// without a redundant list RPC). `None` before the first successful
    /// sweep; staleness is the caller's check — the snapshot carries the
    /// authoritative coverage notes.
    pub(super) fn swarms(&self) -> Option<&Value> {
        let key: FactKey = ("swarm.list", String::new(), String::new());
        self.facts.get(&key).filter(|f| !f.value.is_null()).map(|f| &f.value)
    }

    /// Fresh `swarm.get` payload for one project, for host reuse without a
    /// redundant detail RPC. `None` when the fact is missing, failed (null)
    /// or stale, so a reused payload is always current evidence.
    pub(super) fn detail(&self, id: &str, now: Instant) -> Option<&Value> {
        let key: FactKey = ("swarm.get", id.to_string(), String::new());
        self.fresh(&key, now)
    }

    /// Project current facts onto the attention queue. `None` only before the
    /// first successful `swarm.list` (initial scan still loading).
    pub(super) fn snapshot(&self, now: Instant) -> Option<Snapshot> {
        let list_key: FactKey = ("swarm.list", String::new(), String::new());
        let list_fact = self.facts.get(&list_key)?;
        if list_fact.value.is_null() { return None; }
        let list = &list_fact.value;
        let list_stale = self.stale(list_fact, now);
        let mut incomplete: Vec<String> = Vec::new();
        if list_stale { incomplete.push("swarm.list stale".into()); }

        let approval_key: FactKey = ("approval.list", String::new(), String::new());
        let approvals = match self.facts.get(&approval_key) {
            Some(f) if !f.value.is_null() && !self.stale(f, now) => Some(f.value.clone()),
            Some(f) if !f.value.is_null() => {
                incomplete.push("approval.list stale".into());
                None
            }
            _ => None,
        };

        let mut swarm_get: BTreeMap<String, Value> = BTreeMap::new();
        let mut task_get: BTreeMap<(String, String), Value> = BTreeMap::new();
        let mut finish_preview: BTreeMap<String, Value> = BTreeMap::new();
        for ((method, swarm, task), fact) in &self.facts {
            if fact.value.is_null() { continue; }
            match *method {
                "swarm.get" => {
                    if self.stale(fact, now) { incomplete.push(format!("{swarm}: swarm.get stale")); }
                    else { swarm_get.insert(swarm.clone(), fact.value.clone()); }
                }
                "task.get" => {
                    if self.stale(fact, now) {
                        incomplete.push(format!("{swarm}/{task}: task.get stale"));
                    } else { task_get.insert((swarm.clone(), task.clone()), fact.value.clone()); }
                }
                "swarm.finishPreview" => {
                    if self.stale(fact, now) { incomplete.push(format!("{swarm}: finishPreview stale")); }
                    else { finish_preview.insert(swarm.clone(), fact.value.clone()); }
                }
                _ => {}
            }
        }

        // Coverage: non-terminal projects are eligible; running/paused ones
        // with a fresh swarm.get are checked. Scoped progress and rows come
        // from the same evidence pass.
        let mut eligible = 0;
        let mut checked = 0;
        for s in list["swarms"].as_array().into_iter().flatten() {
            let (Some(id), Some(state)) = (
                s["swarmId"].as_str().filter(|v| !v.is_empty()),
                s["state"].as_str(),
            ) else { continue };
            if TERMINAL.contains(&state) { continue; }
            eligible += 1;
            if matches!(state, "running" | "paused") && swarm_get.contains_key(id) {
                checked += 1;
            }
        }

        let evidence = attention::Evidence {
            now_ms: tango_swarm::util::now_ms(),
            swarms: list.clone(),
            approvals,
            swarm_get: swarm_get.clone(),
            task_get: task_get.clone(),
            finish_preview: finish_preview.clone(),
        };
        let progress = attention::progress(&evidence);
        let mut projection = attention::project(&evidence);
        incomplete.append(&mut projection.incomplete);

        let goal_of = |id: &str| -> String {
            list["swarms"].as_array().into_iter().flatten()
                .find(|s| s["swarmId"].as_str() == Some(id))
                .and_then(|s| s["goal"].as_str()).unwrap_or("").to_string()
        };
        let task_title = |swarm: &str, task: &str| -> Option<String> {
            swarm_get.get(swarm)?.get("tasks")?.as_array()?
                .iter().find(|t| t["taskId"].as_str() == Some(task))?
                .get("title")?.as_str().map(str::to_string)
        };
        let criterion_text = |swarm: &str, criterion: &str| -> Option<String> {
            swarm_get.get(swarm)?.get("swarm")?.get("acceptance")?.as_array()?
                .iter().find(|d| d["id"].as_str() == Some(criterion))?
                .get("text")?.as_str().map(str::to_string)
        };
        let mut titles = std::collections::BTreeMap::new();
        for row in &projection.rows {
            let (swarm, kind, target) = &row.key;
            let title = match kind {
                attention::Kind::Approval => goal_of(swarm),
                attention::Kind::Pause if target == swarm => goal_of(swarm),
                attention::Kind::Acceptance => criterion_text(swarm, target)
                    .filter(|t| !t.is_empty()).unwrap_or_else(|| goal_of(swarm)),
                _ => task_title(swarm, target)
                    .filter(|t| !t.is_empty()).unwrap_or_else(|| goal_of(swarm)),
            };
            titles.insert(row.key.clone(), title);
        }

        Some(Snapshot {
            rows: projection.rows,
            incomplete,
            checked,
            eligible,
            updated: self.last_success.unwrap_or(now),
            progress,
            titles,
        })
    }

    /// Shift stored fact clocks back for deterministic staleness tests.
    #[cfg(test)]
    fn age(&mut self, by: Duration) {
        for fact in self.facts.values_mut() {
            if let Some(at) = fact.at.checked_sub(by) { fact.at = at; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Server {
        list: Value,
        approvals: Value,
        gets: BTreeMap<String, Value>,
        previews: BTreeMap<String, Value>,
        fails_left: BTreeMap<String, usize>,
        broken_task_get: Option<(String, String)>,
        list_down: bool,
        approval_reads: usize,
        detail_reads: usize,
        writes: usize,
    }

    fn fixture_list(n: usize) -> Value {
        let mut swarms: Vec<Value> = (0..n).map(|i| json!({
            "swarmId": format!("sw-{i:02}"), "state": "running",
            "goal": format!("goal-{i:02}"),
            "parentSwarmId": Value::Null, "spentCny": 1.0,
        })).collect();
        swarms.push(json!({"swarmId": "sw-dead", "state": "completed", "goal": "goal-dead",
            "parentSwarmId": Value::Null, "spentCny": 9.0}));
        json!({ "swarms": swarms })
    }

    fn fixture_get(id: &str, leased: bool) -> Value {
        let task = if leased {
            json!({"taskId": format!("t-{id}"), "status": "in_progress",
                "title": format!("title-{id}"), "leaseId": "L1"})
        } else {
            json!({"taskId": format!("t-{id}"), "status": "completed", "title": format!("title-{id}")})
        };
        json!({"swarm": {"swarmId": id, "state": "running", "goal": format!("goal-{id}")},
            "tasks": [task], "acceptanceStates": []})
    }

    fn fixture_preview(id: &str) -> Value {
        json!({"swarmId": id, "state": "running", "goal": format!("goal-{id}"),
            "incompleteTasks": [], "pendingApprovalIds": [], "activeLeases": 0,
            "activeWriters": 0, "queuedIntegration": 0, "acceptance": []})
    }

    impl Server {
        fn new(n: usize) -> Self {
            let mut gets = BTreeMap::new();
            let mut previews = BTreeMap::new();
            for i in 0..n {
                let id = format!("sw-{i:02}");
                gets.insert(id.clone(), fixture_get(&id, id == "sw-11"));
                previews.insert(id.clone(), fixture_preview(&id));
            }
            let approvals = if n > 3 {
                json!({"approvals": [{"swarmId": "sw-03", "approvalId": "ap-3",
                    "status": "pending", "kind": "read", "createdAtMs": 5,
                    "subject": {"decisionBrief": {"scope": "read:/x"}}}]})
            } else {
                json!({"approvals": []})
            };
            Self {
                list: fixture_list(n), approvals, gets, previews,
                fails_left: BTreeMap::new(), broken_task_get: None, list_down: false,
                approval_reads: 0, detail_reads: 0, writes: 0,
            }
        }

        fn read(&mut self, method: &'static str, swarm: &str, task: &str) -> Result<Value, String> {
            match method {
                "swarm.list" => {
                    if self.list_down { return Err("transport down".into()); }
                    Ok(self.list.clone())
                }
                "approval.list" => {
                    self.approval_reads += 1;
                    Ok(self.approvals.clone())
                }
                "swarm.get" => {
                    self.detail_reads += 1;
                    if self.fails_left.get_mut(swarm).is_some_and(|left| {
                        if *left > 0 { *left -= 1; true } else { false }
                    }) {
                        return Err("noisy project".into());
                    }
                    self.gets.get(swarm).cloned().ok_or_else(|| "unknown swarm".into())
                }
                "task.get" => {
                    self.detail_reads += 1;
                    // Reordered/mismatched result: claims another task's scope.
                    if self.broken_task_get.as_ref().is_some_and(|(s, t)| s == swarm && t == task) {
                        return Ok(json!({"task": {"taskId": "someone-else", "swarmId": swarm},
                            "leases": []}));
                    }
                    Ok(json!({"task": {"taskId": task, "swarmId": swarm}, "leases": []}))
                }
                "swarm.finishPreview" => {
                    self.detail_reads += 1;
                    Ok(self.previews.get(swarm).cloned().unwrap_or_else(|| fixture_preview(swarm)))
                }
                // The cache must never write.
                _ => { self.writes += 1; Err(format!("unexpected method {method}")) }
            }
        }
    }

    fn pump(cache: &mut Cache, server: &mut Server) -> bool {
        cache.pump(Instant::now(), |m, s, t| server.read(m, s, t))
    }

    fn complete(cache: &mut Cache, server: &mut Server) {
        for _ in 0..8 { assert!(pump(cache, server)); }
    }

    #[test]
    fn attention_budget() {
        let mut q: VecDeque<i32> = (0..6).collect();
        assert_eq!(drain_reads(&mut q), vec![0, 1, 2, 3]);
        assert_eq!(drain_reads(&mut q), vec![4, 5]);
    }

    #[test]
    fn attention_cache_eventual_coverage_with_noisy_first_project() {
        let mut server = Server::new(12);
        server.fails_left.insert("sw-00".into(), 2);
        server.broken_task_get = Some(("sw-11".into(), "t-sw-11".into()));
        let mut cache = Cache::default();
        let mut pumps = 0;
        loop {
            let before = server.detail_reads;
            assert!(pump(&mut cache, &mut server));
            assert!(server.detail_reads - before <= READ_BUDGET, "bounded reads per pump");
            pumps += 1;
            let snap = cache.snapshot(Instant::now()).expect("list loaded");
            if snap.checked == 12 { break; }
            assert!(pumps < 40, "coverage must complete without backlog");
        }
        assert!(pumps >= 4, "rotation across 12 projects must take several pumps, got {pumps}");
        let snap = cache.snapshot(Instant::now()).unwrap();
        assert_eq!(snap.eligible, 12, "terminal sw-dead is not eligible");
        assert_eq!(snap.checked, 12);
        let notes = snap.incomplete.join("\n");
        assert!(notes.contains("sw-11/t-sw-11: mismatched task.get scope"), "{notes}");
        assert!(!notes.contains("missing"), "{notes}");
        assert!(!notes.contains("stale"), "{notes}");
        assert_eq!(server.approval_reads, 1, "exactly one global approvals read");
        assert_eq!(server.writes, 0, "the cache never mutates Runtime state");
        assert_eq!(snap.rows.len(), 1);
        assert_eq!(snap.rows[0].key,
            ("sw-03".to_string(), attention::Kind::Approval, "ap-3".to_string()));
        assert!(snap.rows[0].reason.contains("read:/x"));
        assert_eq!(snap.titles[&snap.rows[0].key], "goal-03");
        // Scoped progress: sw-11's leased task executes, the rest completed.
        assert_eq!(snap.progress.tasks, [1, 0, 11, 0]);
        assert_eq!(snap.progress.spend_cny, Some(12.0), "terminal spend excluded");
        assert!(snap.progress.partial_projects.is_empty(), "{:?}", snap.progress.partial_projects);
        assert!(snap.progress.unknown_spend.is_empty(), "{:?}", snap.progress.unknown_spend);
    }

    #[test]
    fn attention_cache_stale_partial_fresh_recovery() {
        let mut server = Server::new(2);
        let mut cache = Cache::default();
        complete(&mut cache, &mut server);
        let fresh = cache.snapshot(Instant::now()).unwrap();
        assert!(fresh.incomplete.is_empty(), "{:?}", fresh.incomplete);
        assert!(fresh.progress.partial_projects.is_empty(), "{:?}", fresh.progress.partial_projects);
        assert_eq!(fresh.checked, 2);

        // Expired facts are labelled stale, never silently used.
        cache.age(Duration::from_secs(10));
        let stale = cache.snapshot(Instant::now()).unwrap();
        let notes = stale.incomplete.join("\n");
        assert!(notes.contains("swarm.get stale"), "{notes}");
        assert!(!stale.progress.partial_projects.is_empty(), "stale totals are partial");

        // One failing read is partial coverage; the next sweep recovers it.
        server.fails_left.insert("sw-01".into(), 1);
        assert!(pump(&mut cache, &mut server));
        let partial = cache.snapshot(Instant::now()).unwrap();
        let notes = partial.incomplete.join("\n");
        assert!(notes.contains("sw-01: swarm.get missing"), "{notes}");
        assert!(partial.progress.partial_projects.contains(&"sw-01".to_string()));

        // Recovery rotates: each pump re-reads only what is missing or stale.
        for _ in 0..4 { assert!(pump(&mut cache, &mut server)); }
        let recovered = cache.snapshot(Instant::now()).unwrap();
        assert!(recovered.incomplete.is_empty(), "{:?}", recovered.incomplete);
        assert!(recovered.progress.partial_projects.is_empty());
        assert_eq!(recovered.checked, 2);
        assert_eq!(server.approval_reads, 2, "one global read per staleness window");
        assert_eq!(server.writes, 0);
    }

    #[test]
    fn attention_cache_disconnect_keeps_stale_then_recovers_on_reconnect() {
        let mut server = Server::new(1);
        let mut cache = Cache::default();
        assert!(pump(&mut cache, &mut server));
        assert!(cache.snapshot(Instant::now()).is_some());
        cache.age(Duration::from_secs(10));
        server.list_down = true;
        let connected = pump(&mut cache, &mut server);
        assert!(!connected);
        assert!(cache.transport_failed, "the base sweep read marks the transport down");
        let offline = cache.snapshot(Instant::now()).unwrap();
        assert!(offline.incomplete.iter().any(|i| i.contains("stale")),
            "{:?}", offline.incomplete);
        assert_eq!(server.writes, 0, "disconnection never replays a write");
        // Reconnect: stale facts are cleared and current targets are reread.
        server.list_down = false;
        cache.reset();
        complete(&mut cache, &mut server);
        assert!(!cache.transport_failed);
        let reconnected = cache.snapshot(Instant::now()).unwrap();
        assert!(reconnected.incomplete.is_empty(), "{:?}", reconnected.incomplete);
        assert!(reconnected.progress.partial_projects.is_empty());
    }

    #[test]
    fn attention_cache_prioritizes_explicit_navigation() {
        let mut cache = Cache::default();
        let now = Instant::now();
        cache.enqueue(("swarm.get", "a".into(), String::new()), now);
        cache.enqueue(("swarm.get", "b".into(), String::new()), now);
        cache.enqueue(("task.get", "a".into(), "t".into()), now);
        cache.prioritize("b");
        assert_eq!(cache.queue[0], ("swarm.get", "b".into(), String::new()));
        assert_eq!(cache.queue.len(), 3, "prioritizing must not duplicate or drop reads");
    }

    #[test]
    fn attention_cache_invalidate_keeps_rotation_fair_under_frequent_events() {
        let mut server = Server::new(10);
        let mut cache = Cache::default();
        // A state-changing event arrives on every pass. If invalidate dropped
        // the queue, each pump would re-enqueue from the head and only the
        // first READ_BUDGET projects would ever be read. Facts cannot
        // accumulate while every pass invalidates, so coverage is tracked as
        // the union of reads across the rotation, not one snapshot's count.
        let mut seen: std::collections::BTreeSet<String> = Default::default();
        let mut pumps = 0;
        while seen.len() < 10 {
            cache.invalidate();
            let before = server.detail_reads;
            let mut reads = |m: &'static str, s: &str, t: &str| {
                let r = server.read(m, s, t);
                if m == "swarm.get" && r.is_ok() { seen.insert(s.to_string()); }
                r
            };
            assert!(cache.pump(Instant::now(), &mut reads));
            assert!(server.detail_reads - before <= READ_BUDGET, "bounded reads per pump");
            pumps += 1;
            let snap = cache.snapshot(Instant::now()).expect("list loaded");
            assert!(!snap.incomplete.is_empty() || seen.len() == 10,
                "mid-rotation coverage is reported incomplete, not dropped: {:?}",
                snap.incomplete);
            assert!(pumps < 20, "later projects must not starve under frequent events");
        }
        assert!(pumps >= 3, "rotation across 10 projects takes several pumps, got {pumps}");
        assert_eq!(server.writes, 0, "the cache never mutates Runtime state");
        // Once events subside, one sweep repaints full coverage with no notes.
        for _ in 0..4 { assert!(pump(&mut cache, &mut server)); }
        let snap = cache.snapshot(Instant::now()).unwrap();
        assert_eq!(snap.eligible, 10);
        assert_eq!(snap.checked, 10);
        assert!(snap.incomplete.is_empty(), "{:?}", snap.incomplete);
    }

    #[test]
    fn attention_cache_host_reuse_accessors_serve_only_current_evidence() {
        let mut server = Server::new(2);
        let mut cache = Cache::default();
        complete(&mut cache, &mut server);
        let now = Instant::now();
        let list = cache.swarms().expect("list cached after a sweep");
        assert_eq!(list["swarms"].as_array().unwrap().len(), 3, "list payload incl. terminal");
        assert_eq!(cache.detail("sw-00", now).unwrap()["swarm"]["goal"], json!("goal-sw-00"));
        assert!(cache.detail("sw-99", now).is_none(), "unknown project has no payload");

        // Stale facts are not served for reuse and are labelled stale.
        cache.age(Duration::from_secs(10));
        assert!(cache.detail("sw-00", now).is_none(), "stale detail must not be reused");
        let snap = cache.snapshot(now).unwrap();
        assert!(snap.incomplete.iter().any(|i| i.contains("stale")), "{:?}", snap.incomplete);
        assert!(cache.swarms().is_some(), "raw list payload stays cached; caller judges age");

        // A failed read leaves a null fact: nothing is served, nothing panics.
        let mut server = Server::new(1);
        server.fails_left.insert("sw-00".into(), usize::MAX);
        let mut cache = Cache::default();
        for _ in 0..3 { assert!(pump(&mut cache, &mut server)); }
        assert!(cache.detail("sw-00", Instant::now()).is_none());
        assert!(cache.swarms().is_some());
        let snap = cache.snapshot(Instant::now()).unwrap();
        assert!(snap.incomplete.iter().any(|i| i.contains("sw-00: swarm.get missing")),
            "{:?}", snap.incomplete);
    }
}
