# Background Center Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build one Background Center that shows shell background processes, `/bg`, `/subagent`, and `task` workers immediately, unifies their history, and safely lets the model continue from selected completion events.

**Architecture:** Add a core read model over the existing process/task/session authorities, a persisted coordination store for unread/receipts/policy, serve commands and `background` frames, and a TUI badge plus manager. Reuse the existing prompt/worker lane for reconciliation; never start a second model call on the stdin reader thread.

**Tech Stack:** Rust, serde_json, ratatui TestBackend, the existing `tango serve` JSONL protocol, TUI `Serve::mock`, and the repo's Rust guards.

**Spec:** `docs/superpowers/specs/2026-12-17-background-center-design.md`

**Execution worktree:** `/Users/lucas/.tango/worktrees/background-center`, branch `tango/background-center`, created from `main` after this plan is committed. Do not stage unrelated working-tree changes in `/Users/lucas/tango`.

---

## File map

**New files**
- `crates/tango-core/src/background.rs`: `BgWorkItem`, status/kind/policy types, projection from existing records, unread/receipt state, snapshot filtering.
- `crates/tango-core/src/serve_background.rs`: serve command handlers and event-to-frame conversion.
- `crates/tango-core/tests/serve_background.rs`: real-serve read API, completion events, and reconciliation tests.

**Modified core files**
- `crates/tango-core/src/lib.rs`: export `background` and the serve submodule.
- `crates/tango-core/src/processes.rs`: completion listeners outside the process-table lock; optional completion policy on a process.
- `crates/tango-core/src/bgtask.rs`: expose child-ownership check for restart reconciliation.
- `crates/tango-core/src/host.rs`: project live `task` workers and completion events.
- `crates/tango-core/src/serve.rs`: center ownership, command dispatch, `background_reconcile` on the worker lane.
- `crates/tango-core/src/serve_tasks.rs`: emit registry completion diffs from the existing subtask check.
- `crates/tango-core/src/agent.rs`: avoid re-announcing reconciled results on the next prompt.
- `crates/tango-core/src/toolbox.rs`: read `onComplete` for background bash.
- `crates/tango-core/src/tool_schemas.json`: document `onComplete` and its default.
- `crates/tango-client/src/frame.rs`: typed `background` frame.

**Modified TUI files**
- `tui/src/app.rs`: item cache, BG badge, manager, actions, safe-boundary reconciliation.
- `tui/src/child.rs`: no protocol change expected; use existing `Serve::command` and `Serve::mock`.

**Documentation**
- `docs/reference.md`: new serve frames/commands, BG UI and completion policy.
- `docs/handbook.md`: Background Center workflow, `/tasks` behavior, history and safe continuation.
- `README.md`: one feature-tour entry after the UI is usable.

---

## Task 1: Core item model and durable coordination state

**Files:**
- Create: `crates/tango-core/src/background.rs`
- Modify: `crates/tango-core/src/lib.rs`

- [ ] **Step 1: Write failing model/state tests**

Create `crates/tango-core/src/background.rs` with the production types below and this test module:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_uid_does_not_collide_when_p_ids_are_reused() {
        assert_ne!(process_uid(42, 1000), process_uid(42, 1001));
        assert_eq!(process_uid(42, 1000), "process:42:1000");
    }

    #[test]
    fn coordination_round_trips_unread_policy_and_receipts() {
        let root = std::env::temp_dir().join(format!("tango-bg-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut state = Coordination::load(&root);
        state.set_unread("process:42:1000", true);
        state.set_policy("process:42:1000", OnComplete::Notify);
        state.save().unwrap();
        let loaded = Coordination::load(&root);
        assert!(loaded.is_unread("process:42:1000"));
        assert_eq!(loaded.policy("process:42:1000"), Some(OnComplete::Notify));
        loaded.mark_handled("process:42:1000", "2026-12-17T00:00:00Z").unwrap();
        assert!(Coordination::load(&root).is_handled("process:42:1000"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_coordination_is_recoverable() {
        let root = std::env::temp_dir().join(format!("tango-bg-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("background-state.json"), "not-json").unwrap();
        let state = Coordination::load(&root);
        assert!(!state.is_unread("anything"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
```

Run: `cargo test -p tango-core background::tests`
Expected: FAIL, because the types and methods do not exist.

- [ ] **Step 2: Implement the item and coordination types**

Put this public model in `background.rs`:

```rust
use serde_json::{json, Value};
use crate::agent::Shared;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BgKind { Process, Bg, Subagent, Task }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BgStatus { Running, Done, Failed, Stopped, Unknown }

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnComplete { Notify, Continue }

#[derive(Clone, Debug)]
pub struct BgWorkItem {
    pub uid: String,
    pub id: String,
    pub kind: BgKind,
    pub title: String,
    pub cwd: String,
    pub status: BgStatus,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub pid: Option<u32>,
    pub session_id: Option<String>,
    pub worktree: Option<String>,
    pub log_file: Option<String>,
    pub unread: bool,
    pub on_complete: OnComplete,
}

pub fn process_uid(pid: u32, started_at_ms: u64) -> String {
    format!("process:{pid}:{started_at_ms}")
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ItemCoord {
    unread: bool,
    handled_at: Option<String>,
    policy: Option<OnComplete>,
}

#[derive(Default)]
pub struct Coordination {
    root: PathBuf,
    items: BTreeMap<String, ItemCoord>,
}

impl Coordination {
    pub fn load(root: &Path) -> Self {
        let path = root.join("background-state.json");
        let items = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<BTreeMap<String, ItemCoord>>(&s).ok())
            .unwrap_or_default();
        Self { root: root.to_path_buf(), items }
    }

    pub fn is_unread(&self, uid: &str) -> bool {
        self.items.get(uid).is_some_and(|i| i.unread)
    }

    pub fn is_handled(&self, uid: &str) -> bool {
        self.items.get(uid).is_some_and(|i| i.handled_at.is_some())
    }

    pub fn policy(&self, uid: &str) -> Option<OnComplete> {
        self.items.get(uid).and_then(|i| i.policy)
    }

    pub fn set_unread(&mut self, uid: &str, unread: bool) {
        self.items.entry(uid.to_string()).or_default().unread = unread;
    }

    pub fn set_policy(&mut self, uid: &str, policy: OnComplete) {
        self.items.entry(uid.to_string()).or_default().policy = Some(policy);
    }

    pub fn mark_handled(&mut self, uid: &str, at: &str) -> std::io::Result<()> {
        self.items.entry(uid.to_string()).or_default().handled_at = Some(at.to_string());
        self.save()
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let path = self.root.join("background-state.json");
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.items)?)?;
        crate::fs_retry::rename_retry(&tmp, &path)
    }
}
```

Derive string conversion for `BgKind` and `BgStatus` with `serde::{Serialize, Deserialize}`; use `#[serde(rename_all = "lowercase")]`. `BgWorkItem::to_json()` must emit the exact fields used by the serve protocol, including `onComplete: "notify" | "continue"`.

Export it in `lib.rs`:

```rust
pub mod background;
```

- [ ] **Step 3: Run tests and commit**

Run: `cargo test -p tango-core background::tests`
Expected: all three tests PASS.

```bash
git add crates/tango-core/src/background.rs crates/tango-core/src/lib.rs
git commit -m "feat(core): the Background Center item and coordination model"
```

---

## Task 2: Project shell processes and their persisted history

**Files:**
- Modify: `crates/tango-core/src/background.rs`
- Read: `crates/tango-core/src/processes.rs`, `crates/tango-core/src/bgresults.rs`

- [ ] **Step 1: Write failing projection/deduplication tests**

Add tests that build a `BgProcess` and a matching `bgresults` JSON line:

```rust
#[test]
fn a_process_and_its_result_are_one_item() {
    let p = crate::processes::BgProcess {
        id: "p1".into(), pid: 42, command: "echo done".into(), cwd: "/w".into(),
        started_at: 1000, exit_code: Some(0), signal: None, done: true,
        output: "done\n".into(), dropped: 0,
    };
    let item = process_item(&p);
    assert_eq!(item.uid, "process:42:1000");
    assert_eq!(item.status, BgStatus::Done);
    let recorded = json!({"id":"p1","pid":42,"cwd":"/w","command":"echo done",
        "exit":0,"startedAt":1000,"endedAt":1100,"output":"done\n"});
    let items = merge_process_history(vec![item], vec![recorded]);
    assert_eq!(items.len(), 1);
}
```

Run: `cargo test -p tango-core background::tests::a_process_and_its_result_are_one_item`
Expected: FAIL.

- [ ] **Step 2: Implement projection and merge**

Use `crate::session::iso_of` for display timestamps. Map `!done` to `Running`, signal to `Stopped`, zero exit to `Done`, everything else to `Failed`. Shell processes default to `OnComplete::Continue`.

```rust
pub fn process_item(p: &crate::processes::BgProcess) -> BgWorkItem {
    let status = if !p.done {
        BgStatus::Running
    } else if p.signal.is_some() {
        BgStatus::Stopped
    } else if p.exit_code == Some(0) {
        BgStatus::Done
    } else {
        BgStatus::Failed
    };
    BgWorkItem {
        uid: process_uid(p.pid, p.started_at),
        id: p.id.clone(),
        kind: BgKind::Process,
        title: p.command.clone(),
        cwd: p.cwd.clone(),
        status,
        started_at: crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(p.started_at)),
        ended_at: None,
        pid: Some(p.pid),
        session_id: None,
        worktree: None,
        log_file: Some(crate::bgresults::file_for(&p.cwd).to_string_lossy().into_owned()),
        unread: false,
        on_complete: OnComplete::Continue,
    }
}

pub fn merge_process_history(live: Vec<BgWorkItem>, results: Vec<Value>) -> Vec<BgWorkItem> {
    let mut out = live;
    for result in results {
        let uid = process_uid(result["pid"].as_u64().unwrap_or(0) as u32, result["startedAt"].as_u64().unwrap_or(0));
        if let Some(existing) = out.iter_mut().find(|i| i.uid == uid) {
            existing.ended_at = result["endedAt"].as_u64().map(|ms| crate::session::iso_of(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)));
        } else {
            out.push(result_item(&result));
        }
    }
    out
}
```

Implement `result_item` with the same status mapping and `OnComplete::Continue`; it reads the result's `output` only for a summary, not the whole log into the list response. Apply `Coordination::policy` and `is_unread` after merging so an explicit `notify` is not overwritten by the default:

```rust
pub fn result_item(result: &Value) -> BgWorkItem {
    let status = if result["signal"].is_string() {
        BgStatus::Stopped
    } else if result["exit"].as_i64() == Some(0) {
        BgStatus::Done
    } else {
        BgStatus::Failed
    };
    let started_ms = result["startedAt"].as_u64().unwrap_or(0);
    let ended_ms = result["endedAt"].as_u64();
    BgWorkItem {
        uid: process_uid(result["pid"].as_u64().unwrap_or(0) as u32, started_ms),
        id: result["id"].as_str().unwrap_or("?").to_string(),
        kind: BgKind::Process,
        title: result["command"].as_str().unwrap_or("").to_string(),
        cwd: result["cwd"].as_str().unwrap_or("").to_string(),
        status,
        started_at: crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(started_ms)),
        ended_at: ended_ms.map(|ms| crate::session::iso_of(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms))),
        pid: result["pid"].as_u64().map(|p| p as u32),
        session_id: None,
        worktree: None,
        log_file: Some(crate::bgresults::file_for(result["cwd"].as_str().unwrap_or("")).to_string_lossy().into_owned()),
        unread: false,
        on_complete: OnComplete::Continue,
    }
}
```

- [ ] **Step 3: Run the module tests and commit**

Run: `cargo test -p tango-core background::tests`
Expected: PASS, including signal→stopped and nonzero-exit→failed cases.

```bash
git add crates/tango-core/src/background.rs
git commit -m "feat(core): project shell background work and its history"
```

---

## Task 3: Project `/bg`, `/subagent`, and `task` workers

**Files:**
- Modify: `crates/tango-core/src/background.rs`, `crates/tango-core/src/bgtask.rs`, `crates/tango-core/src/host.rs`, `crates/tango-core/src/serve.rs`

- [ ] **Step 1: Write failing registry/session projection tests**

Cover a `/bg` row (no `parent`), a `/subagent` row (`parent` present), and a task session whose `name` starts with `task:`:

```rust
#[test]
fn registry_parent_determines_bg_or_subagent() {
    let bg = registry_item(&json!({"id":"b1","prompt":"build","status":"running","cwd":"/w"}));
    assert_eq!(bg.kind, BgKind::Bg);
    assert_eq!(bg.on_complete, OnComplete::Notify);
    let sub = registry_item(&json!({"id":"s1","prompt":"check","parent":"p","status":"done"}));
    assert_eq!(sub.kind, BgKind::Subagent);
}

#[test]
fn task_sessions_are_history_not_new_live_tasks() {
    let item = worker_session_item(&json!({
        "id":"child1","parent":"parent1","name":"task: inspect","cwd":"/w",
        "createdAt":"2026-12-17T00:00:00Z"
    }));
    assert_eq!(item.kind, BgKind::Task);
    assert_eq!(item.session_id.as_deref(), Some("child1"));
    assert_eq!(item.status, BgStatus::Unknown);
}
```

Run: `cargo test -p tango-core background::tests`
Expected: FAIL.

- [ ] **Step 2: Implement projections and ownership-safe restart status**

`registry_item` maps `parent` absent→`Bg`, present→`Subagent`; both default to `Notify`. Preserve `worktree`, `logFile`, `sessionId`, and ISO timestamps.

`worker_session_item` reads existing `SessionStore::list` metadata only; it does not infer `running` from an old session file. Live worker state will override it in Task 4:

```rust
pub fn worker_session_item(meta: &Value) -> BgWorkItem {
    BgWorkItem {
        uid: format!("worker:{}:{}", meta["parent"].as_str().unwrap_or(""), meta["id"].as_str().unwrap_or("")),
        id: meta["id"].as_str().unwrap_or("").to_string(),
        kind: BgKind::Task,
        title: meta["name"].as_str().unwrap_or("task").to_string(),
        cwd: meta["cwd"].as_str().unwrap_or("").to_string(),
        status: BgStatus::Unknown,
        started_at: meta["createdAt"].as_str().unwrap_or("").to_string(),
        ended_at: None,
        pid: None,
        session_id: meta["id"].as_str().map(String::from),
        worktree: None,
        log_file: Some(crate::paths::sessions_dir().join(format!("{}.jsonl", meta["id"].as_str().unwrap_or(""))).to_string_lossy().into_owned()),
        unread: false,
        on_complete: OnComplete::Notify,
    }
}
```

Make `bgtask::is_our_child` `pub(crate)` and use it in restart reconciliation so a reused unrelated pid cannot keep a stale registry item `running`. If ownership cannot be established, map to `Unknown`.

- [ ] **Step 3: Add a shared live-worker book**

Add to `SubCtx`:

```rust
pub workers: Shared<BTreeMap<String, BgWorkItem>>,
```

Initialize it in `run_serve` and keep a clone on `Serve` as `background_workers`. In `run_sub`, insert a `BgWorkItem` with `uid = format!("worker:{pid}:{id}")` once the model is resolved; on every return path update its final status and `ended_at`. Merge `background_workers` over `worker_session_item` history by `session_id`, so the live entry wins and no old session is announced as running.

- [ ] **Step 4: Run tests and commit**

Run: `cargo test -p tango-core background::tests`
Expected: all projection tests PASS; `cargo check -p tango-core` succeeds.

```bash
git add crates/tango-core/src/background.rs crates/tango-core/src/bgtask.rs crates/tango-core/src/host.rs crates/tango-core/src/serve.rs
git commit -m "feat(core): project background tasks and sub-agent sessions"
```

---

## Task 4: Serve the unified read API

**Files:**
- Create: `crates/tango-core/src/serve_background.rs`
- Modify: `crates/tango-core/src/serve.rs`, `crates/tango-core/src/lib.rs`
- Test: `crates/tango-core/tests/serve_background.rs`

- [ ] **Step 1: Write a failing serve test**

Create a test that writes `tasks-bg.json` and a process result under an isolated `TANGO_HOME`, starts serve, and asks for the list:

```rust
#[test]
fn background_list_unifies_process_results_and_registry_tasks() {
    let fixture = Fixture::new("read-api");
    fixture.write_registry(json!([{"id":"b1","prompt":"build","status":"done","cwd":fixture.cwd}]));
    fixture.write_process_result(json!({"id":"p1","pid":42,"cwd":fixture.cwd,
        "command":"echo done","exit":0,"startedAt":1000,"endedAt":1100,"output":"done\n"}));
    let mut serve = fixture.start();
    let result = serve.command(json!({"cmd":"background_list"}));
    assert_eq!(result["ok"], true);
    let items = result["data"]["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["kind"] == "process"));
    assert!(items.iter().any(|i| i["kind"] == "bg"));
}
```

The fixture follows `serve_goal.rs`: `env_clear`, isolated `HOME`/`TANGO_HOME`, `env_remove("TANGO_RESUME")`, and Windows `SystemRoot/PATH/TEMP/USERPROFILE` restoration. Reuse the fake mock model, not a real provider.

Run: `cargo test -p tango-core --test serve_background background_list_unifies_process_results_and_registry_tasks`
Expected: FAIL with `unknown command` or `ok:false`.

- [ ] **Step 2: Implement list/show/read/stop commands**

`Serve` owns `Shared<BackgroundCenter>`. `BackgroundCenter::snapshot(cwd, all_dirs)` merges process history, registry tasks, worker sessions, and the live-worker book, then applies unread/policy state:

```rust
pub struct BackgroundCenter {
    pub coordination: Coordination,
    pub workers: Shared<BTreeMap<String, BgWorkItem>>,
}

impl BackgroundCenter {
    pub fn snapshot(&mut self, cwd: &str, all_dirs: bool) -> Value {
        let mut by_uid = BTreeMap::new();
        let live = crate::processes::list_processes().iter().map(process_item).collect();
        for item in merge_process_history(live, crate::bgresults::read(cwd)) {
            by_uid.insert(item.uid.clone(), item);
        }
        for item in crate::bgtask::read_all().iter().map(registry_item) {
            by_uid.insert(item.uid.clone(), item);
        }
        for meta in crate::session::SessionStore::list(&crate::paths::sessions_dir(), false) {
            if meta["parent"].is_string() && meta["name"].as_str().is_some_and(|n| n.starts_with("task:")) {
                let item = worker_session_item(&meta);
                by_uid.entry(item.uid.clone()).or_insert(item);
            }
        }
        for (uid, item) in self.workers.lock().unwrap().iter() {
            by_uid.insert(uid.clone(), item.clone());
        }
        let mut items: Vec<BgWorkItem> = by_uid.into_values().filter(|item| {
            item.status == BgStatus::Running || all_dirs || crate::session::SessionStore::same_dir(&item.cwd, Path::new(cwd))
        }).map(|mut item| {
            item.unread = self.coordination.is_unread(&item.uid);
            item.on_complete = self.coordination.policy(&item.uid).unwrap_or(item.on_complete);
            item
        }).collect();
        items.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        let running = items.iter().filter(|i| i.status == BgStatus::Running).count();
        let unread = items.iter().filter(|i| i.unread).count();
        json!({
            "items": items.iter().map(BgWorkItem::to_json).collect::<Vec<_>>(),
            "running": running,
            "unread": unread,
        })
    }
}
```

`background_show` uses the same assembly by uid and appends the referenced log tail (bounded by the existing log reader), never an unbounded file. `background_mark_read` updates and saves coordination before returning. `background_stop` resolves uid→kind→existing stop function.

Add to `IMMEDIATE` and dispatch to `serve_background.rs`:

```rust
pub(crate) fn background_cmds(sv: &Serve, cmd: &Value, name: &str) -> bool {
    match name {
        "background_list" => {
            let all = cmd["allDirs"] == json!(true);
            let data = sv.background_snapshot(all);
            sv.ok(cmd, data);
            true
        }
        "background_show" => {
            let uid = cmd["uid"].as_str().unwrap_or("");
            match sv.background_show(uid) {
                Some(item) => { sv.ok(cmd, item); }
                None => sv.fail(cmd, format!("background_show: no item {uid}")),
            }
            true
        }
        "background_mark_read" => {
            let uid = cmd["uid"].as_str().unwrap_or("");
            sv.background_mark_read(uid);
            sv.ok(cmd, json!({"read": true}));
            true
        }
        "background_stop" => {
            let uid = cmd["uid"].as_str().unwrap_or("");
            match sv.background_stop(uid) {
                Ok(data) => sv.ok(cmd, data),
                Err(e) => sv.fail(cmd, e),
            }
            true
        }
        _ => false,
    }
}
```

An empty uid for `background_mark_read` means all current unread items. `background_stop` routes process ids to `processes::stop_process` and task ids to `bgtask::stop_task`; a missing/already-finished item is a no-op with its current status, not a kill of a reused pid.

- [ ] **Step 3: Run read API tests and docs guard**

Run: `cargo test -p tango-core --test serve_background`
Expected: list, show, mark-read, and already-finished-stop tests PASS.

Update the serve command list in `docs/reference.md`, then:

```bash
cargo build -p tango-guard
target/debug/tango-guard docs-check
```

- [ ] **Step 4: Commit**

```bash
git add crates/tango-core/src/serve_background.rs crates/tango-core/src/serve.rs crates/tango-core/src/lib.rs crates/tango-core/tests/serve_background.rs docs/reference.md
git commit -m "feat(serve): the Background Center read API"
```

---

## Task 5: TUI BG badge and unified panel

**Files:**
- Modify: `tui/src/app.rs`, `crates/tango-client/src/frame.rs`

- [ ] **Step 1: Write failing badge/panel tests**

Add TUI tests using `Serve::mock`:

```rust
fn bg_test_item(id: &str, status: BgStatus) -> tango_core::background::BgWorkItem {
    tango_core::background::BgWorkItem {
        uid: id.into(), id: id.into(), kind: BgKind::Process,
        title: "gh run watch".into(), cwd: "/w".into(), status,
        started_at: "2026-12-17T00:00:00Z".into(), ended_at: None,
        pid: Some(42), session_id: None, worktree: None, log_file: None,
        unread: false, on_complete: OnComplete::Continue,
    }
}

#[test]
fn bg_badge_tracks_running_unread_and_empty_states() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.background_items = BTreeMap::new();
    assert!(!app.background_badge_visible());
    app.background_items.insert("p1".into(), bg_test_item("p1", BgStatus::Running));
    app.background_items.insert("p2".into(), bg_test_item("p2", BgStatus::Running));
    assert_eq!(app.background_badge_text(), Some("BG 2".into()));
    app.background_items.clear();
    let mut done = bg_test_item("p3", BgStatus::Done);
    done.unread = true;
    app.background_items.insert("p3".into(), done);
    assert_eq!(app.background_badge_text(), Some("BG ✓1".into()));
    app.background_items.clear();
    assert_eq!(app.background_badge_text(), None);
}

#[test]
fn tasks_opens_the_background_center_not_the_old_viewer() {
    let mut app = App::new();
    let mut serve = Serve::mock();
    app.run_slash("/tasks", &mut serve);
    let sent: Value = serde_json::from_str(&serve.sent[0]).unwrap();
    assert_eq!(sent["cmd"], "background_list");
    app.frame(json!({"type":"result","id":sent["id"],"ok":true,"data":{
        "items":[{"uid":"p1","id":"p1","kind":"process","title":"gh run watch","status":"running","unread":false}],
        "running":1,"unread":0}}), &mut serve);
    assert!(app.background_manage);
    assert!(app.viewer.is_none());
}
```

Run: `cd tui && cargo test bg_badge_tracks_running_unread_and_empty_states tasks_opens_the_background_center_not_the_old_viewer`
Expected: FAIL.

- [ ] **Step 2: Add item cache, badge, and manager state**

Add `BgAction`, `background_manage`, `background_sel`, `background_buttons`, `background_items`, `background_filter`, and `background_all_dirs`. Add `Pending::BackgroundList`, `BackgroundShow`, `BackgroundStop`, `BackgroundMarkRead`, and `BackgroundReconcile`. Reuse `tango_core::background::{BgKind, BgStatus, BgWorkItem, OnComplete}` rather than duplicating those types in the TUI.

Add `Manager::Background` and `RuleLabel::Background`. `/tasks` sends `background_list`; its result updates the cache and opens the manager instead of constructing the old Viewer. After `hello`, request `background_list` once so existing work appears without a prompt; startup fills history only and does not request reconciliation. After the existing `/bg` start result, refresh the same list so the new task appears immediately.

Build the BG span before `下一步`/`next` and before the busy tip, in busy and idle rules. Give it a clickable rect and make its action open the manager. Use `Tone::Button`, not a filled badge.

- [ ] **Step 3: Implement panel rows and manager precedence**

Render Running, Unread finished, and History in `manage_a`, using the existing `input_spines`, `manage_title`, `manage_keys`, `manage_height`, and `close_other_managers`. Running items ignore directory filtering; history defaults to cwd; `d` toggles all directories and `f` cycles all/running/failed.

Add `background_key` and click handling for `日志`, `会话`, `停止`, `已读`, and `worktree`. Do not add a new keymap action. Add `!background_manage` wherever queue/todo/problems managers currently suppress the choices panel.

- [ ] **Step 4: Run focused tests and commit**

Run: `cd tui && cargo test background_`
Expected: badge, panel, click, keyboard, and precedence tests PASS; the whole TUI suite still passes.

```bash
git add tui/src/app.rs crates/tango-client/src/frame.rs
git commit -m "feat(tui): a BG badge and the unified Background Center"
```

---

## Task 6: History actions, screenshots, and phase-1 docs

**Files:**
- Modify: `tui/src/app.rs`, `docs/handbook.md`, `docs/reference.md`, `README.md`

- [ ] **Step 1: Add action tests before implementation**

Test each action against `Serve::mock`: stop sends `background_stop` with uid; mark-read sends `background_mark_read`; log opens `background_show` then Viewer; session runs `/resume <sessionId>`; worktree opens a read-only path view. A missing session/log/worktree produces a muted unavailable notice and no command.

Also test restart history: inserting a persisted `done` item does not set `background_manage`, does not show a running count, and does not send `background_reconcile`.

Run the new tests and confirm the missing actions fail first.

- [ ] **Step 2: Implement actions and history filtering**

Implement only the action routing needed to make those tests pass. Keep `/stop` behavior compatible by resolving its id through the same item model. Preserve `tango bg` untouched.

- [ ] **Step 3: Produce actual UI screenshots**

Use the existing TestBackend to render four states: empty, two running, one unread completion, and history. Add a test-only helper that writes an HTML table of buffer cells (symbols plus fg/bg) under `/tmp/tango-shots/`. Open those HTML files with the repo's browser automation and save:

```text
/tmp/tango-shots/background-center-empty.png
/tmp/tango-shots/background-center-running.png
/tmp/tango-shots/background-center-unread.png
/tmp/tango-shots/background-center-history.png
```

The HTML is a capture aid only; committed tests assert the Ratatui buffer, not browser layout. Include the PNG paths in the implementation result.

- [ ] **Step 4: Update docs and run phase-1 checks**

Document BG visibility rules, `/tasks` as the unified panel, history scope/filtering, and the read-only commands. Add a README feature-tour line. Run:

```bash
cargo test -p tango-core -p tango-client -p tango-guard
(cd tui && cargo test)
cargo build -p tango-guard
target/debug/tango-guard docs-check
target/debug/tango-guard hook-guard --check
```

Expected: all PASS. Commit:

```bash
git add tui/src/app.rs docs/handbook.md docs/reference.md README.md
git commit -m "feat(tui): Background Center history and actions"
```

Push this phase and build both release binaries plus the `target/release/tango-tui` copy before starting Phase 2.

---

## Task 7: Emit live completion events and typed frames

**Files:**
- Modify: `crates/tango-core/src/processes.rs`, `crates/tango-core/src/serve_background.rs`, `crates/tango-core/src/serve_tasks.rs`, `crates/tango-core/src/host.rs`, `crates/tango-client/src/frame.rs`
- Test: `crates/tango-core/tests/serve_background.rs`

- [ ] **Step 1: Write a failing listener test**

```rust
#[test]
fn finish_listeners_can_read_the_process_table_without_deadlocking() {
    crate::processes::reset();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(0));
    let seen2 = seen.clone();
    crate::processes::on_finish(std::sync::Arc::new(move |_| {
        let _ = crate::processes::list_processes();
        *seen2.lock().unwrap() += 1;
    }));
    let id = crate::processes::start_process("exit 0", ".").unwrap();
    crate::processes::wait_for_test(&id, std::time::Duration::from_secs(5));
    assert_eq!(*seen.lock().unwrap(), 1);
    crate::processes::reset();
}
```

Run it and verify the listener API does not exist yet.

- [ ] **Step 2: Implement start/finish listeners outside the lock**

Add `on_start(Arc<dyn Fn(&BgProcess) + Send + Sync>)` and `on_finish` with the same signature. After a successful spawn and table insertion, clone the new row, drop `PROCS`, and emit `started`. At process exit, update the row and clone it, drop `PROCS`, then call `bgresults::record` and each finish listener. The listener must run after persistence and must never hold the table lock. `reset()` clears processes and both listener lists for test isolation. Add the `wait_for_test(id, timeout)` helper used above:

```rust
pub fn wait_for_test(id: &str, timeout: std::time::Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if get_process(id).is_some_and(|p| p.done) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("process {id} did not finish: {:?}", get_process(id).map(|p| tail(&p, 40)));
}
```

Serve registers listeners that forward `BackgroundEvent::Started` and `BackgroundEvent::Finished` into the center. `/bg` and `/subagent` starts are emitted by `task_cmds` after successful creation; their completions are diffed in the existing `check_subtasks` path; `task` starts/completions come from `run_sub` and `on_task_event`. All three use the same `background` frame shape.

Add `Frame::Background` to the client with `event`, `item`, and `pendingReconcile`; `kind()` returns `background`.

- [ ] **Step 3: Write and run serve completion tests**

A real short background process must produce `started` and `background` finish frames without another prompt. `/bg` completion may use the existing two-second check. Assert exactly one start and one finish frame per item and `pendingReconcile == (item.onComplete == "continue")`. A restart replay emits no start/finish events for old history.

Run: `cargo test -p tango-core --test serve_background`
Expected: PASS on Unix and Windows (use `Write-Output` on Windows, `printf` elsewhere).

- [ ] **Step 4: Document the frame and commit**

Add `background` to the protocol frame list in `docs/reference.md`, then run docs-check and commit:

```bash
git add crates/tango-core/src/processes.rs crates/tango-core/src/serve_background.rs crates/tango-core/src/serve_tasks.rs crates/tango-core/src/host.rs crates/tango-client/src/frame.rs crates/tango-core/tests/serve_background.rs docs/reference.md
git commit -m "feat(serve): live Background Center completion events"
```

---

## Task 8: Immediate TUI updates and unread management

**Files:**
- Modify: `tui/src/app.rs`, `docs/handbook.md`, `docs/reference.md`

- [ ] **Step 1: Write failing live-update tests**

Feed a `background` frame directly into `App::frame` and assert, without sending a prompt:

- the item enters the cache;
- the badge changes immediately;
- one completion notice is appended;
- a duplicate frame does not append a second notice;
- marking one/all read updates the badge and sends the right command;
- a finished old-history frame received at startup updates history but does not mark it unread.

Run the new TUI tests and confirm they fail before adding the handler.

- [ ] **Step 2: Implement frame handling and read receipts**

Add `ServeFrame::Background` handling. The chat notice is concise (`✓`/`✗` plus id and title); it is redacted and does not contain the full log. Unread state changes only through finish events and explicit read actions. The UI never waits for model reconciliation to show completion.

- [ ] **Step 3: Capture updated screenshots and docs**

Replace `/tmp/tango-shots/background-center-unread.png` with the real frame-driven state and keep the running/history captures. Document that completion appears immediately while model continuation is a separate channel.

- [ ] **Step 4: Run checks and commit**

```bash
(cd tui && cargo test)
cargo test -p tango-core -p tango-client -p tango-guard
target/debug/tango-guard docs-check
```

Commit:

```bash
git add tui/src/app.rs docs/handbook.md docs/reference.md
git commit -m "feat(tui): background completions appear without another prompt"
```

Push this phase and rebuild both release binaries.

---

## Task 9: Add `onComplete` to background bash

**Files:**
- Modify: `crates/tango-core/src/processes.rs`, `crates/tango-core/src/toolbox.rs`, `crates/tango-core/src/tool_schemas.json`

- [ ] **Step 1: Write failing policy tests**

Test the default and explicit policy on the process record:

```rust
#[test]
fn background_bash_defaults_to_continue_but_accepts_notify() {
    crate::processes::reset();
    let a = crate::processes::start_process("exit 0", ".").unwrap();
    let b = crate::processes::start_process_with_policy("exit 0", ".", "notify").unwrap();
    assert_eq!(crate::processes::get_process(&a).unwrap().on_complete, "continue");
    assert_eq!(crate::processes::get_process(&b).unwrap().on_complete, "notify");
    crate::processes::reset();
}
```

Also assert invalid `onComplete` returns `bash: onComplete must be notify or continue` without starting a process.

- [ ] **Step 2: Implement policy without a finish race**

Add `on_complete: String` to `BgProcess`, set at insertion time. Keep `start_process(command, cwd)` as a default-continue wrapper and add `start_process_with_policy(command, cwd, policy)`. Do not set policy after `start_process` returns; an instant process could finish first.

In `toolbox.rs`, pass `i["onComplete"]` into the new constructor and validate before spawning. Add the schema property:

```json
"onComplete": {
  "type": "string",
  "enum": ["notify", "continue"],
  "description": "What happens when a background command finishes: notify updates the Background Center only; continue also offers the result to the model at a safe boundary. Default: continue."
}
```

- [ ] **Step 3: Run tests, update docs, commit**

Run core tests and docs-check; document the default and the dev-server `notify` example.

```bash
git add crates/tango-core/src/processes.rs crates/tango-core/src/toolbox.rs crates/tango-core/src/tool_schemas.json docs/reference.md docs/handbook.md
git commit -m "feat(tools): background bash has a completion policy"
```

---

## Task 10: Reconcile completion batches on the existing worker lane

**Files:**
- Modify: `crates/tango-core/src/serve.rs`, `crates/tango-core/src/serve_background.rs`, `crates/tango-core/src/agent.rs`
- Test: `crates/tango-core/tests/serve_background.rs`

- [ ] **Step 1: Write failing reconciliation tests**

Using a fake model and real `background_reconcile` commands, cover:

- `notify` returns `started:false, reason:"notify-only"`.
- Idle `continue` returns `started:true` and produces exactly one model request containing the completed command/result.
- Busy flow returns `started:false, reason:"busy"` and starts no second request.
- A user prompt racing the queued reconcile wins; the batch rides that prompt and no second turn starts.
- Two completions before reconciliation produce one batched request.
- A model failure leaves the receipt pending; a recorded outcome marks it handled once.
- Restart produces no automatic turn; an unhandled continue result is included in the next user prompt.

- [ ] **Step 2: Implement command gating and prompt reuse**

Do not put `background_reconcile` in `IMMEDIATE`. In `dispatch`, if flow is idle and the queue is empty, build the prompt text with `reconcile_prompt(&batch)` and translate it into a normal prompt job:

```rust
let prompt = json!({
    "cmd": "prompt",
    "text": reconcile_prompt(&batch),
    "display": "后台结果处理",
    "displayKind": "background",
    "auto": true,
    "reconcile": batch.iter().map(|i| i.uid.clone()).collect::<Vec<_>>(),
});
```

`reconcile_prompt` enumerates each item's redacted command, status, timestamps and available result tail, then ends with exactly: `Evaluate whether follow-up work is needed. Reply … when no user-facing note is needed.`

If flow is busy, answer `started:false` and leave receipts pending. Re-check on the worker before `prompt_body`; a user prompt already queued wins. Use the current model and permission state unchanged.

After `prompt_body` records an outcome, mark those uids handled and advance the agent's background-results watermark to the latest endedAt. On error/interruption leave them unhandled. `displayKind: "background"` renders as a muted system notice in the TUI, not a user bubble.

- [ ] **Step 3: Prevent duplicate next-prompt delivery**

Change the next-prompt path to skip receipts already handled by reconciliation. Existing unhandled `bgresults::announce` behavior stays for other results; startup still does not announce old history as new.

- [ ] **Step 4: Run e2e tests and commit**

Run: `cargo test -p tango-core --test serve_background`
Expected: all reconciliation cases PASS, including no second in-flight model request.

```bash
git add crates/tango-core/src/serve.rs crates/tango-core/src/serve_background.rs crates/tango-core/src/agent.rs crates/tango-core/tests/serve_background.rs
git commit -m "feat(serve): reconcile background completions on the worker lane"
```

---

## Task 11: TUI safe-boundary reconciliation

**Files:**
- Modify: `tui/src/app.rs`, `docs/reference.md`, `docs/handbook.md`

- [ ] **Step 1: Write failing safety tests**

Test `background_reconcile_safe()` directly:

```rust
fn test_permission() -> Permission {
    Permission {
        request: 1,
        name: "bash".into(),
        detail: "ls".into(),
        reason: "test".into(),
        brief: String::new(),
        rules: Vec::new(),
    }
}

#[test]
fn reconcile_requires_an_idle_empty_unobstructed_input() {
    let mut app = App::new();
    app.background_user_prompted = true;
    assert!(app.background_reconcile_safe());
    app.input = "draft".chars().collect();
    assert!(!app.background_reconcile_safe());
    app.input.clear();
    app.busy = true;
    assert!(!app.background_reconcile_safe());
    app.busy = false;
    app.permission = Some(test_permission());
    assert!(!app.background_reconcile_safe());
}
```

Also test: a `continue` finish sends one reconcile when safe; a `notify` finish sends none; a busy turn sends none until turn end; `started:false` leaves pending; restart history sends none before the first prompt.

- [ ] **Step 2: Implement the scheduler**

The scheduler runs after relevant frames and at turn end. It batches pending `continue` uids, sends `background_reconcile` once, and sets a local in-flight flag until the corresponding result/turn end. It never reads the model or starts a turn itself. Clear the flag on decline so a later safe point can retry. Set `background_user_prompted` only in `send_prompt`; startup/history alone never satisfies the predicate:

```rust
fn background_reconcile_safe(&self) -> bool {
    self.background_user_prompted
        && !self.busy
        && !self.background_reconcile_running
        && self.input.is_empty()
        && self.permission.is_none()
        && self.picker.is_none()
        && self.popup.is_none()
        && self.viewer.is_none()
        && self.prompt_menu.is_none()
        && !self.choices_pending()
        && !self.todo_manage
        && !self.queue_manage
        && !self.problems_manage
        && !self.background_manage
}
```

- [ ] **Step 3: Update docs and screenshots**

Document the exact safe conditions and `…` suppression. Capture a background reconciliation notice screenshot at `/tmp/tango-shots/background-center-reconcile.png`.

- [ ] **Step 4: Run full checks and commit**

```bash
(cd tui && cargo test)
cargo test -p tango-core -p tango-client -p tango-guard
target/debug/tango-guard docs-check
target/debug/tango-guard hook-guard --check
```

Commit:

```bash
git add tui/src/app.rs docs/reference.md docs/handbook.md
git commit -m "feat(tui): reconcile background results only at a safe boundary"
```

---

## Task 12: Full verification and merge

**Files:**
- Modify only files needed to fix failures found by verification.

- [ ] **Step 1: Run the complete local gate**

```bash
cargo test -p tango-core -p tango-client -p tango-guard
(cd tui && cargo test)
cargo build -p tango-guard
target/debug/tango-guard docs-check
target/debug/tango-guard hook-guard --check
git diff --check
```

Expected: all PASS; no docs coverage gaps.

- [ ] **Step 2: Verify screenshots and behavior manually**

Open the PNGs under `/tmp/tango-shots/` and inspect empty/running/unread/history/reconcile states. Verify two live tasks, one finishing while another runs, stop, mark-read, session opening, and no automatic turn for `notify`.

- [ ] **Step 3: Merge to main**

Ensure the worktree contains only this feature, merge fast-forward into `main`, scan the staged diff for secrets, and push without force. Rebuild:

```bash
cargo build --release
(cd tui && cargo build --release)
cp tui/target/release/tango-tui target/release/tango-tui
./target/release/tango-tui --version
```

Do not wait on CI in the implementation turn. Start one background `gh run watch` if needed and inspect its result on a later turn.

- [ ] **Step 4: Final documentation check**

Confirm `docs/reference.md` names every new frame and command, `docs/handbook.md` explains the BG badge, panel, history, completion policies, and safe continuation, and README links the feature. If only internals changed in a final fix commit, state explicitly that no user-visible behavior changed.
