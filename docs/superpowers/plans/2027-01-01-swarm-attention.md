# Swarm TUI attention-first workflow Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Open the interactive Swarm TUI on decisions across local projects, with one Enter to the right evidence and a compact live summary below.

**Architecture:** Project authoritative Runtime reads into an in-memory queue. Keep the existing background RPC worker, bound its reads, and recheck targets before navigation and confirmation. No new scheduler, storage, permission grants or Runtime writes.

**Tech Stack:** Rust, serde_json, crossterm, unicode-width, existing local JSONL RPC, Cargo binary tests and isolated Unix PTY tests.

---

Approved 2027-01-01: [design at 81fa1769](../specs/2027-01-01-swarm-attention-design.md). This document is a plan, not evidence of implementation. Work in order. Do not change the chat TUI, HQ, wizard, noninteractive output or production Runtime. Run from repo root. Keep unrelated edits out of commits.

## File map and baseline

- `crates/tango-swarm/src/swarm_tui.rs` (host): `TuiData`, `apply_snapshot`, `tab_bar`, `render_lines`, `Action`, `handle_key`, `run`, existing regressions.
- Create `crates/tango-swarm/src/swarm_tui/attention.rs` (facts, ordering, totals and selection), `attention/cache.rs` (worker-owned reconciliation), `attention/view.rs` (rendering and read-only inspection). Inline `#[cfg(test)]` tests beside each unit.
- `crates/tango-swarm/src/swarm_tui/owner.rs`: add focused detail and confirmation guards; preserve existing `Desk::parse`, pinned numbering and message idempotency.
- `crates/tango-swarm/tests/support/cli.rs`: isolated CLI and interactive coverage. Read `src/collab.rs` functions `list_swarms`, `get_swarm`, `get_task`, `list_approvals`, `swarm_finish_preview` for contracts; no edits planned there.
- `docs/handbook.md`, `docs/reference.md`: workflows and key reference. `docs/product-direction.md`: record only verified delivery.

- [ ] Before changing source, preserve an isolated negative control: `cargo build -p tango-swarm --bin tango-swarm-runtime && export ATTENTION_BASE=$(mktemp -d)/tango-swarm-runtime && cp target/debug/tango-swarm-runtime "$ATTENTION_BASE"`. Use the same shell for the PTY test.
- [ ] Run `cargo test -p tango-swarm --bin tango-swarm-runtime swarm_tui::` and `cargo test -p tango-swarm --test cli cli_approvals_events_and_tui_snapshot_expose_control_surface`. Record passing counts; isolate any pre-existing failure first. Use the same shell for these shortcuts:

```sh
S=crates/tango-swarm/src/swarm_tui
B=crates/tango-swarm/src/swarm_tui.rs
C=crates/tango-swarm/tests/support/cli.rs
unit() { cargo test -p tango-swarm --bin tango-swarm-runtime "$1"; }
```

### Task 1 — Establish a cross-project queue with stable identities

**Files:** `$B` and `$S/attention.rs`.

- [ ] Add `mod attention;` beside `mod owner;`. In the new module import `super::*`. Add this test inside `#[cfg(test)] mod tests { use super::*; }`:

```rust
#[test]
fn attention_order() {
    let items = vec![row(Kind::Pause,"b","b",Some(1)),
        row(Kind::Approval,"a","ap2",None), row(Kind::Approval,"b","ap1",Some(9)),
        row(Kind::Approval,"b","ap1",Some(9))];
    let items = ordered(items);
    assert_eq!(items.iter().map(|r| r.key.2.as_str()).collect::<Vec<_>>(), ["ap1","ap2","b"]);
}
```

- [ ] Run `unit attention_order`; expect missing `Kind`/`row`. Define the model in `attention.rs`:

```rust
#[derive(Clone,Copy,Debug,Eq,PartialEq,Ord,PartialOrd)]
pub(super) enum Kind { Approval, Pause, Stall, Acceptance }
pub(super) type Key = (String, Kind, String);
#[derive(Clone,Debug)]
pub(super) struct Row { pub key: Key, pub at: Option<i64>, pub reason: String, pub action: &'static str }
fn row(kind: Kind, swarm: &str, target: &str, at: Option<i64>) -> Row {
    Row { key: (swarm.into(),kind,target.into()), at, reason: String::new(),
        action: match kind { Kind::Approval => "Review scope", Kind::Pause => "Inspect pause",
            Kind::Stall => "Inspect progress", Kind::Acceptance => "Check evidence" } }
}
fn ordered(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a,b| (a.key.1,a.at.unwrap_or(i64::MAX),&a.key)
        .cmp(&(b.key.1,b.at.unwrap_or(i64::MAX),&b.key)));
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|r| seen.insert(r.key.clone()));
    rows
}
```

- [ ] Run `unit attention_order`; require one passing test. Commit `git add "$B" "$S/attention.rs" && git commit -m 'feat(swarm-tui): define stable attention ordering'`.

### Task 2 — Separate actionable evidence from ordinary work

**Files:** `$S/attention.rs` and its tests. Use raw `Value` only at RPC boundaries. Require nonempty IDs; report malformed records as incomplete coverage, never create empty keys.

- [ ] Add these regression cases and run `unit attention_evidence` before production code (expect undefined predicates):

```rust
#[test]
fn attention_evidence() {
    let mut l=json!({"status":"active","leaseId":"L","expiresAtMs":80,
        "stalledEscalatedAtMs":20,"lastProgressAtMs":5});
    assert!(stalled(&l,"L",30));
    assert!(!stalled(&l,"new",30));
    assert!(!stalled(&l,"L",80));
    l["lastProgressAtMs"]=json!(21);
    assert!(!stalled(&l,"L",30));
    let p=json!({"state":"running","incompleteTasks":[],"activeLeases":0,
        "activeWriters":0,"queuedIntegration":0,"pendingApprovalIds":[]});
    assert!(!needs_owner(&p,"pending",false));
    assert!(needs_owner(&p,"pending",true));
    assert!(needs_owner(&p,"failed",false));
    assert!(!needs_owner(&Value::Null,"failed",true));
}
```

- [ ] Add these predicates; missing data is not evidence of a decision:

```rust
fn stalled(l:&Value,id:&str,now:i64)->bool {
    l["status"]=="active" && l["leaseId"]==id && l["expiresAtMs"].as_i64().is_some_and(|t| t>now)
        && l["stalledEscalatedAtMs"].as_i64().is_some_and(|at|
            l["lastProgressAtMs"].as_i64().is_some_and(|p| p<=at))
}
fn needs_owner(p:&Value,status:&str,explicit:bool)->bool {
    p["state"]=="running" && p["incompleteTasks"]==json!([]) && p["pendingApprovalIds"]==json!([])
        && ["activeLeases","activeWriters","queuedIntegration"].iter().all(|k| p[*k]==0)
        && (status=="failed" || (status=="pending" && explicit))
}
```

- [ ] Build rows from the following exact joins. For each match create `row(kind, swarm_id, target_id, at)` and fill `reason` with the indicated evidence. Attach the project goal and task title at render time using IDs. Skip terminal projects first; reject any mismatched response scope.

| Kind | Source and match | Target / time / reason |
|---|---|---|
| Approval | `approval.list {}` pending, project exists | `approvalId`, `createdAtMs`, `kind` and `subject.decisionBrief.scope` |
| Pause | `swarm.get.swarm.state == paused`; intersect `pauseDetail.exhaustedTaskIds` with unfinished tasks | each `taskId`, `pauseDetail.atMs`, `attempt/maxAttempts`; if none and Runtime requests intervention, one project ID with `pauseReason`, `blockedReason`, `hint` |
| Stall | current `tasks[].leaseId` matched by `stalled` in `task.get.leases`; no exhausted row for task | `taskId`, `stalledEscalatedAtMs`, last progress time |
| Acceptance | join `swarm.acceptance[].id` to `acceptanceStates[].criterionId` and `finishPreview.acceptance` for same goal; require matching status and `needs_owner` | `criterionId`, `updatedAtMs`, criterion text and status; use `requiresUserConfirmation` only from current definition |

- [ ] Feed `ordered` only current matches. Test fixtures with duplicate pause IDs, normal pending review, a cancelled project, cooldown, `pause_requested`, unresolved dependencies and delivery still integrating. Expected: one row per exhausted task, no generic duplicate, no routine rows. Run `unit attention_`; commit `git add "$S/attention.rs" && git commit -m 'feat(swarm-tui): require current evidence for human intervention'`.

### Task 3 — Compute scoped progress without double billing

**Files:** `$S/attention.rs` and inline tests.

- [ ] Run `unit attention_spend` after adding the test below; expect missing `spend`.

```rust
#[test]
fn attention_spend() {
    let mut all=json!({"p":{"spentCny":7.5,"parentSwarmId":null},
        "c":{"spentCny":4.0,"parentSwarmId":"p"}});
    assert_eq!(spend(&all,&["c","p"]),Some(7.5));
    assert_eq!(spend(&all,&["c"]),Some(4.0));
    all["p"]["spentCny"]=Value::Null;
    assert_eq!(spend(&all,&["p"]),None);
}
```

- [ ] Index the entire list by swarm ID, then pass distinct running/paused IDs. Never assume a missing parent is a root.

```rust
fn spend(all:&Value,active:&[&str])->Option<f64> {
    let mut total=0.;
    for &id in active {
        let mut seen=std::collections::BTreeSet::new();
        let mut cursor=id;
        let mut included=false;
        loop {
            if !seen.insert(cursor) { return None; }
            let p=all.get(cursor)?.get("parentSwarmId")?;
            if p.is_null() { break; }
            cursor=p.as_str()?;
            included |= active.contains(&cursor);
        }
        if !included { total+=all[id]["spentCny"].as_f64()?; }
    }
    total.is_finite().then_some(total)
}
fn bucket(status:&str)->usize {
    match status { "in_progress"=>0,"blocked"|"paused"|"failed"=>1,"completed"=>2,_=>3 }
}
```

- [ ] Count once by `(swarmId,taskId)` from current `swarm.get.tasks`, not attempts. Add `assert_eq!(["assigned","in_progress","blocked","completed","review"].map(bucket),[3,0,1,2,3]);` to the test. Include active and paused counts; mark partial task totals and unknown spend separately. Run `unit attention_spend`; commit `git add "$S/attention.rs" && git commit -m 'feat(swarm-tui): count current work and nested CNY spend once'`.

### Task 4 — Reconcile on the existing background thread

**Files:** `$B` (`Burst`, `TuiData::load`, worker loop, `apply_snapshot`); `$S/attention.rs`, new `$S/attention/cache.rs`.

- [ ] Add `pub(super) mod cache;` and test the read budget in `cache.rs`. Run `unit attention_budget` (missing `drain_reads`).

```rust
#[test]
fn attention_budget() {
    let mut q=(0..6).collect();
    assert_eq!(drain_reads(&mut q),vec![0,1,2,3]);
    assert_eq!(drain_reads(&mut q),vec![4,5]);
}
```

- [ ] Keep cache state outside the `while let Ok((id, action))` loop, never in the renderer. Use the following queue for detail work, including lease checks and finish previews. Charge **every** additional detail RPC against this budget. Deduplicate requests by full key, append refreshed items at the tail, prioritize explicit navigation. Return a cloned display snapshot only, not histories.

```rust
use std::collections::{BTreeMap,VecDeque};
use serde_json::Value;
use std::time::Instant;
#[derive(Default)]
pub(crate) struct Cache {
    queue: VecDeque<(&'static str,String,String)>, // method, swarm, task (empty for project)
    facts: BTreeMap<(&'static str,String,String),(Instant,Value)>,
}
fn drain_reads<T>(q:&mut VecDeque<T>)->Vec<T> {
    q.drain(..q.len().min(4)).collect()
}
```

- [ ] Reuse `swarm.list` and selected `swarm.get`; use one global `approval.list {}` in interactive mode and filter by exact ID for the existing Approvals view. Leave `--once` on its current selected-project path. Enqueue remaining active `swarm.get`, then `task.get` for leased tasks (including initial startup), and `swarm.finishPreview` only for settled delivery candidates. Reject stale lease/goal versions and evict terminal projects. Include `cost.recorded` and `acceptance.*` in invalidation, preserve the existing 150/800 ms throttle and 500-event cap. Never use the event tail as the authoritative queue.
- [ ] Store last success per fact. Mark initial scan loading, missing reads partial, expired facts stale (5 seconds or two full sweeps, whichever is longer), failed transport disconnected. Show checked/eligible counts and last success age. On reconnect discard confirmations and reread current targets. `apply_snapshot` must not erase the cursor or claim an empty success on failure. Inject deterministic read failures and reordered results into a test client closure; assert stale → partial → fresh, no writes, bounded reads and eventual coverage for 12 projects despite a noisy first project.
- [ ] Run `unit attention_` and `unit burst_retains_invalidation`; require passes, including the budget test. Commit `git add "$B" "$S/attention.rs" "$S/attention/cache.rs" && git commit -m 'feat(swarm-tui): reconcile attention with bounded background reads'`.

### Task 5 — Open on Attention and preserve keyboard navigation

**Files:** `$B`, `$S/attention.rs`, new `$S/attention/view.rs`, `docs/handbook.md`, `docs/reference.md`.

- [ ] Add the binary regression below. Run `unit attention_home` (expect Swarms instead of Attention).

```rust
#[test]
fn attention_home() {
    let mut d=TuiData::default();
    assert_eq!(d.view,4);
    for (key,want) in [(KeyCode::Tab,0),(KeyCode::BackTab,4),(KeyCode::Char('3'),2),
        (KeyCode::Char('0'),4)] {
        let mut a=None;
        handle_key(&mut a,&mut d,key,KeyModifiers::NONE);
        assert_eq!(d.view,want); assert!(a.is_none());
    }
    let lines=render_lines(&d,80,9);
    assert_eq!(lines.len(),9);
    assert!(lines.join("\n").contains("Loading"));
    assert!(!lines.join("\n").contains("No decisions needed"));
}
```

- [ ] Keep internal indices 0–3 unchanged. Use `view: 4` for startup, create `pub(super) mod view;`, handle it after wizard/desk but before the existing selected-project header. In the main key match use:

```rust
KeyCode::Char('0') => data.view=4,
KeyCode::Tab | KeyCode::Right => data.view=(data.view+1)%5,
KeyCode::BackTab | KeyCode::Left => data.view=(data.view+4)%5,
```

- [ ] Render tabs in order `[4,0,1,2,3]` with labels `0 Attention` through `4 Activity`; fall back to digits at narrow widths. Reserve header, tabs, progress and hints before queue scrolling. Use `height.saturating_sub(4)`, `truncate` for every dynamic line, and prefer freshness warnings over counts at tiny sizes. Include `n` on empty projects, `No decisions needed` only on fresh, complete coverage. Test widths 0/18/32/49/80 with multiline CJK titles and heights 0/1/4/9, 30 rows, selected last item, control characters, unknown money and `¥0.00` actual spend. Existing `pinned_tabs_and_footer_survive_long_rows_and_scrolling` must still pass.
- [ ] Track focus by full key with explicit states for first paint and removed selection. On reorder find the old key; on removal show “Item changed — select again”, prevent Enter and `h` until deliberate movement. On Attention, `h` targets only the focused project. When changing project via Enter, clear old detail and reset indices before applying new data, not after the new detail is loaded. Test insertion ahead, deletion, same short prefix and identical titles.
- [ ] Document `0`, existing `1–4`, Tab order, progress scope and partial states under the Swarm TUI paragraphs of both docs. Run `unit swarm_tui::`; pin any legacy fixture that specifically tests Swarms to `view: 0`, not the new default. Commit `git add "$B" "$S/attention.rs" "$S/attention/view.rs" docs/handbook.md docs/reference.md && git commit -m 'feat(swarm-tui): open on attention with pinned live progress'`.

### Task 6 — Inspect with Enter; fail closed on changed decisions

**Files:** `$B`, `$S/attention/view.rs`, `$S/owner.rs`, both user docs.

- [ ] Replace `approval_confirmation_keeps_original_id_across_async_refresh` only for the removed-target case; retain a separate reorder case where the unchanged original request stays pending. Run `unit attention_confirmation` and observe the old `Action::Decide` after removal.

```rust
#[test]
fn attention_confirmation() {
    let mut d=TuiData{view:2,..Default::default()};
    d.swarms.push(json!({"swarmId":"s","state":"running"}));
    d.approvals.push(json!({"swarmId":"s","approvalId":"first","status":"pending","subject":{"scope":"read"}}));
    let mut a=None;
    handle_key(&mut a,&mut d,KeyCode::Char('d'),KeyModifiers::NONE);
    assert!(d.confirm.is_some());
    let mut next=TuiData{ swarms:d.swarms.clone(),..Default::default() };
    next.approvals.push(json!({"swarmId":"s","approvalId":"second","status":"pending"}));
    d.apply_snapshot(next);
    handle_key(&mut a,&mut d,KeyCode::Char('y'),KeyModifiers::NONE);
    assert!(a.is_none() && d.confirm.is_none());
}
```

- [ ] Add an `Inspect` action carrying full key and request generation. Execute on the worker, return a typed navigation result rather than parsing a status string. Discard replies after navigation/cancellation. Re-read the project and matching evidence from Task 2. Open the exact approval in `3`, scrollable project pause details for project-only pauses, or `Desk::open` with a focused `task.get`/`swarm.finishPreview` section **above** general mail. Show full criterion, evidence and current attempts. Do not rely on a one-line `Desk.status`; provide scrolling, Esc to close and `0` outside input to return. Keep `0` typable in the Owner input.
- [ ] Pin the approval object rather than just `(bool,String)`. Show `requestedBy`, `subject.decisionBrief.{scope,why,impact,grantType}`, explicit unknown values and an explanation of approve vs deny. A change in pending status, scope, requester or task invalidates the confirmation both on refresh and immediately before sending. Use this predicate on the fresh `approval.list` row:

```rust
fn same_request(old:&Value,new:&Value)->bool {
    ["swarmId","approvalId"].iter().all(|k|old[*k].as_str().is_some_and(|v|!v.is_empty()))
        && old["status"]=="pending" && new["status"]=="pending"
        && ["swarmId","approvalId","taskId","kind","requestedBy","subject","createdAtMs"]
            .iter().all(|k|old[*k]==new[*k])
}
```

- [ ] Keep `a/d` → `y` and Owner Enter → F2. Pin goal version, task ID, attempt, lease or criterion/evidence snapshot as relevant; recheck the pinned context before F2 dispatch. Block stale or unrelated targets; never send a mutation from Attention itself. Runtime remains final authority. Differentiate unsent, refused, confirmed and transport-unknown results, including a successful mutation followed by a failed refresh. No write replay. Only remove an item on fresh evidence. Verify `readyToDeliver` is not presented as published.
- [ ] Extend tests for changed scope on same ID, unrelated reordering, stale data, Enter without write, Esc, late inspection reply, approval already decided and disconnection after sending. Add the confirmation and recovery workflow to both docs. Run `unit swarm_tui::`; commit `git add "$B" "$S/attention/view.rs" "$S/owner.rs" docs/handbook.md docs/reference.md && git commit -m 'feat(swarm-tui): inspect pinned evidence and guard human decisions'`.

### Task 7 — Prove the interactive workflow and document evidence

**Files:** `$C`, `docs/product-direction.md`. Keep the existing `--once` test unchanged as the compatibility control.

- [ ] Add `#[cfg(unix)] #[test] fn attention_two_projects_pty()` in `$C`. Use `TestRoot`, `run`, `bin`, `wait_until` and `Client::connect_local` as in `cli_approvals_events_and_tui_snapshot_expose_control_surface`. Seed two isolated projects using this setup:

```rust
let t=TestRoot::new("attention-pty");
let home=t.config_home();
std::fs::create_dir_all(&home).unwrap();
let root=SwarmRoot::at(&t.path);
let create=|goal:&str| {
    let out=run(&home,&root,&["swarm","create","--goal",goal,"--autonomy","guarded","--budget","10"]);
    assert!(out.status.success(),"{}",text(&out));
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["swarmId"].as_str().unwrap().to_owned()
};
let first=create("Unaffected project");
let second=create("Needs owner");
assert_ne!(first,second);
let c=tango_swarm::client::Client::connect_local(&root).unwrap();
let ap=c.request("approval.request",json!({"swarmId":second,"kind":"read",
    "scope":"fixture only","reason":"inspect report","grantType":"one-time"})).unwrap();
assert!(ap["approvalId"].is_string());
```

- [ ] Use a Unix pseudo-terminal (`libc::openpty`, 100×24, slave stdin/stdout, `Command::new(bin()).args(["tui","--root"]).arg(root.path()).env("TANGO_HOME",&home)`), close unused descriptors and terminate only the fixture child/Runtime on teardown. Use bounded screen waits, not sleeps. Verify the reader sees the known `Needs your attention` heading and pending row before testing absence. For the first run only, substitute `Command::new(std::env::var_os("ATTENTION_BASE").unwrap())` for the interactive client, leaving the isolated server and fixture setup unchanged. Run `cargo test -p tango-swarm --test cli attention_two_projects_pty -- --nocapture`: expect the legacy Swarms heading but no Attention heading. Restore `Command::new(bin())`, remove the temporary override and rerun the same command: expect the Attention heading and all assertions passing.
- [ ] Send Enter (`\r`) once; expect the second project's scope. Send `a` then Esc, check `approval.list` still pending. Send `a` then `y`, verify exactly one `approval.decided` event for this ID via `audit.query`, none for the first project. Return with `0`; verify the fresh empty state. Repeat with two pending requests, resolve the selected one via a separate client, prove `y` cannot decide the other. Repeat an interrupted read and reconnect on the **isolated** root; verify stale warning, recovery and no repeated writes. Run the existing 32-agent stress test with `unit high_frequency_32_agents`.
- [ ] Capture actual terminal frames in `/tmp/tango-attention-shots/{populated,empty,stale}.png` via Playwright or ego-browser screenshot of a terminal emulator replaying the fixture PTY stream. Verify visible content, narrow layout and no sensitive data. No hand-written mock screenshot. Record initial Enter count (target 1), false alerts and missed actionable items vs fixture records (target 0 each), plus observed limits. Report absolute screenshot paths. Do not claim interactive coverage from `--once`.
- [ ] Run `cargo test -p tango-swarm`, `cargo build -p tango-guard && target/debug/tango-guard docs-check` and `git diff --check`. Require zero failures and a nonzero test count for each targeted filter. Record verified results in the existing product-direction status section, not a new roadmap. Commit `git add "$C" docs/product-direction.md && git commit -m 'test(swarm-tui): verify attention across projects in an isolated terminal'`.

## Review gates

After Task 3 review false positives and totals; after Task 6 review target identity and all write paths; after Task 7 review screenshots and audit evidence. Stop on incomplete coverage rather than silently lowering acceptance. Follow repository main-branch checks and release rules at delivery. No deployment or production Swarm actions.
