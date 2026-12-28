use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum automatic recovery attempts for one supervised failure streak.
pub(super) const MAX_ATTEMPTS: u32 = 3;
/// Minimum spacing between automatic recovery attempts.
pub(super) const RETRY_DELAY_MS: u64 = 10_000;

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Supervisor {
    pub(super) active: BTreeSet<String>,
    pub(super) failed: BTreeSet<String>,
    pub(super) deadline: Option<u64>,
    pub(super) attempts: u32,
    /// Stable uid -> hash of the exact command and cwd that started it. Raw commands and cwd
    /// paths are never persisted here (commands may contain secrets).
    #[serde(default)]
    pub(super) fingerprints: BTreeMap<String, String>,
    /// Temporary (service/watcher) resource uids owned by the active goal. They are released
    /// when the goal is done, off, or replaced; they are not counted as goal work.
    #[serde(default)]
    pub(super) resources: BTreeSet<String>,
    /// Work whose outcome is unknown after a restart: it is treated as failed until verified.
    #[serde(default)]
    pub(super) unknown: BTreeSet<String>,
    /// The user interrupted the current round; automatic recovery stays off until the next
    /// user prompt or an explicit `/goal resume`.
    #[serde(default)]
    pub(super) interrupted: bool,
    /// A `?choice` question or budget pause is waiting for the person.
    #[serde(default)]
    pub(super) awaiting_user: Option<String>,
    /// Explicit blocked reason after exhausting bounded recovery.
    #[serde(default)]
    pub(super) blocked_reason: Option<String>,
    /// The previously running goal work finished cleanly and the goal should get one wake.
    #[serde(default)]
    pub(super) needs_resume: bool,
}

impl Supervisor {
    #[allow(dead_code)]
    pub fn start(&mut self, id: &str, _now: u64) {
        self.active.insert(id.into());
    }

    /// Start supervised work with a command+cwd fingerprint, used only to recognise a verified
    /// replacement of an earlier failure.
    pub fn start_owned(&mut self, id: &str, fingerprint: String, _now: u64) {
        self.active.insert(id.into());
        self.fingerprints.insert(id.into(), fingerprint);
    }

    pub fn finish(&mut self, id: &str, success: bool, now: u64) {
        if !self.active.remove(id) {
            return;
        }
        self.unknown.remove(id);
        if success {
            self.clear_replaced_failure(id, now);
            self.fingerprints.remove(id);
        } else {
            self.failed.insert(id.into());
            self.deadline.get_or_insert(now);
        }
    }

    /// A successful job only clears an earlier failure when its exact command+cwd fingerprint
    /// matches. An unrelated successful job never clears a failure.
    fn clear_replaced_failure(&mut self, replacement: &str, now: u64) {
        let Some(fp) = self.fingerprints.get(replacement).cloned() else {
            return;
        };
        let Some(old) = self
            .failed
            .iter()
            .find(|id| self.fingerprints.get(*id) == Some(&fp))
            .cloned()
        else {
            return;
        };
        self.failed.remove(&old);
        self.fingerprints.remove(&old);
        self.unknown.remove(&old);
        if self.failed.is_empty() {
            self.deadline = None;
            self.attempts = 0;
            self.blocked_reason = None;
            // A process exit cannot answer a question or authorize more spending.
        } else {
            self.deadline.get_or_insert(now);
        }
    }

    /// Record a harness-level failure (done-check unavailable / failed turn) under a synthetic
    /// id. It participates in the same bounded retry path and cannot be cleared by a model YES.
    pub fn note_synthetic_failure(&mut self, id: &str, now: u64) {
        self.failed.insert(id.into());
        self.deadline.get_or_insert(now);
    }

    /// Clear a synthetic failure after a valid done-check / clean turn recovers it. Real
    /// background failures are untouched.
    pub fn clear_synthetic(&mut self, id: &str) {
        if self.failed.remove(id) {
            self.unknown.remove(id);
            if self.failed.is_empty() {
                self.deadline = None;
                self.attempts = 0;
                self.blocked_reason = None;
                // Keep any user-choice / budget gate; only a user answer clears it.
            }
        }
    }

    pub fn due(&self, now: u64) -> bool {
        !self.exhausted() && self.deadline.is_some_and(|at| now >= at)
    }

    pub fn can_finish(&self) -> bool {
        self.active.is_empty() && self.failed.is_empty()
    }

    pub fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn has_failed(&self) -> bool {
        !self.failed.is_empty()
    }

    pub fn retry(&mut self, now: u64) {
        if !self.due(now) {
            return;
        }
        self.attempts += 1;
        self.deadline = Some(now.saturating_add(RETRY_DELAY_MS));
    }

    pub fn exhausted(&self) -> bool {
        self.attempts >= MAX_ATTEMPTS
    }

    pub fn restart(&mut self, now: u64) {
        if !self.active.is_empty() {
            for id in std::mem::take(&mut self.active) {
                self.unknown.insert(id.clone());
                self.failed.insert(id);
            }
            self.deadline.get_or_insert(now);
        }
        // Ownership is per-process: resources from a previous serve cannot be stopped by this
        // one. They are not blindly carried over or re-run.
        self.resources.clear();
        self.fingerprints.retain(|id, _| self.failed.contains(id) || self.active.contains(id));
    }

    #[allow(dead_code)]
    pub fn verified_retry(&mut self, failed: &str, replacement: &str, now: u64) {
        if self.failed.contains(failed) && self.active.remove(replacement) {
            self.failed.remove(failed);
            self.unknown.remove(failed);
            self.fingerprints.remove(failed);
            self.fingerprints.remove(replacement);
            if self.failed.is_empty() {
                self.deadline = None;
                self.attempts = 0;
                self.blocked_reason = None;
            } else {
                self.deadline.get_or_insert(now);
            }
        }
    }

    pub fn track_resource(&mut self, uid: &str) {
        self.resources.insert(uid.into());
    }

    #[cfg(test)]
    pub fn resources(&self) -> Vec<String> {
        self.resources.iter().cloned().collect()
    }

    /// Reset for a new goal / off / completion; returns the temporary resources that were
    /// owned by the old goal so the caller can release them outside locks.
    pub fn reset(&mut self) -> Vec<String> {
        let resources: Vec<String> = self.resources.iter().cloned().collect();
        *self = Supervisor::default();
        resources
    }

    /// An explicit `/goal resume` re-arms recovery but keeps unresolved work.
    pub fn resume(&mut self, now: u64) {
        self.interrupted = false;
        self.awaiting_user = None;
        self.blocked_reason = None;
        self.attempts = 0;
        self.needs_resume = false;
        if self.has_failed() {
            self.deadline = Some(now);
        } else if self.has_active() {
            self.deadline = None;
        } else {
            self.deadline = None;
        }
    }

    pub fn mark_interrupted(&mut self) {
        self.interrupted = true;
    }

    /// The next explicit user prompt clears transient interrupt/waiting flags. Bounded-retry
    /// exhaustion stays blocked until `/goal resume`, off, or a new goal.
    pub fn user_prompt(&mut self) {
        self.interrupted = false;
        self.awaiting_user = None;
    }

    pub fn wait_for_user(&mut self, reason: &str) {
        self.awaiting_user = Some(reason.into());
    }

    pub fn set_blocked(&mut self, reason: &str) {
        self.blocked_reason = Some(reason.into());
    }

    pub fn mark_needs_resume(&mut self) {
        self.needs_resume = true;
    }

    pub fn clear_needs_resume(&mut self) {
        self.needs_resume = false;
    }

    pub fn state(&self, paused: bool) -> &'static str {
        if paused {
            "paused"
        } else if self.blocked_reason.is_some() || (self.has_failed() && self.exhausted()) {
            "blocked"
        } else if self.awaiting_user.is_some() {
            "waiting"
        } else if self.interrupted {
            "interrupted"
        } else if self.has_failed() {
            "recovering"
        } else if self.has_active() {
            "running"
        } else if self.needs_resume {
            "resuming"
        } else {
            "idle"
        }
    }

    pub fn blocked_reason(&self) -> Option<String> {
        if let Some(r) = &self.blocked_reason {
            return Some(r.clone());
        }
        if let Some(a) = &self.awaiting_user {
            return Some(match a.as_str() {
                "choice" => "waiting for user choice".into(),
                "budget" => "waiting for budget decision".into(),
                other => format!("waiting for user input ({other})"),
            });
        }
        if !self.unknown.is_empty() {
            return Some("background work was lost on restart; verification required".into());
        }
        if self.has_failed() && self.exhausted() {
            return Some("automatic recovery paused after 3 attempts".into());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missed_wakeup_retries_but_never_approves_a_failed_job() {
        let mut s = Supervisor::default();
        s.start("a", 1);
        assert!(!s.due(100));
        s.finish("a", false, 200);
        s.finish("a", false, 300);
        assert!(s.due(300));
        assert!(!s.can_finish());
        s.retry(300);
        assert!(!s.due(301));
        assert!(!s.due(10_299));
        assert!(s.due(10_300));
        assert!(s.due(10_301));
        s.start("unrelated", 11_000);
        s.finish("unrelated", true, 12_000);
        assert!(!s.can_finish());
        s.start("b", 20_000);
        s.verified_retry("a", "b", 22_000);
        assert!(s.can_finish());
    }
    #[test]
    fn restart_tracks_only_owned_work_and_bounds_recovery() {
        let mut s = Supervisor::default();
        s.start("own", 1);
        s.finish("foreign", false, 2);
        assert_eq!(s.active.len(), 1);
        let mut restored: Supervisor = serde_json::from_value(serde_json::json!(s)).unwrap();
        restored.restart(3);
        assert!(!restored.can_finish());
        for now in [4, 10_004, 20_004] {
            restored.retry(now);
        }
        assert!(restored.exhausted());
        restored.restart(50_000);
        assert!(!restored.due(50_000));
    }

    #[test]
    fn successful_replacement_does_not_answer_the_users_question() {
        let mut s = Supervisor::default();
        s.start_owned("bad", "same".into(), 1);
        s.finish("bad", false, 2);
        s.start_owned("retry", "same".into(), 3);
        s.wait_for_user("choice");
        s.finish("retry", true, 4);
        assert!(!s.has_failed());
        assert_eq!(s.state(false), "waiting");
    }

    #[test]
    fn only_an_exact_fingerprinted_replacement_clears_a_failure() {
        let mut s = Supervisor::default();
        s.start_owned("bad", "fp-cargo-test:/repo".into(), 1);
        s.finish("bad", false, 2);
        assert!(s.due(2));
        // unrelated success does not clear the failure
        s.start_owned("other", "fp-echo:/repo".into(), 3);
        s.finish("other", true, 4);
        assert!(s.has_failed());
        assert!(!s.can_finish());
        // exact command+cwd replacement does
        s.start_owned("fixed", "fp-cargo-test:/repo".into(), 5);
        s.finish("fixed", true, 6);
        assert!(!s.has_failed());
        assert!(s.can_finish());
    }

    #[test]
    fn restart_marks_lost_active_work_unknown_and_does_not_rerun() {
        let mut s = Supervisor::default();
        s.start_owned("job", "fp".into(), 1);
        s.track_resource("process:1:2");
        s.restart(1000);
        assert!(s.unknown.contains("job"));
        assert!(s.failed.contains("job"));
        assert!(s.resources().is_empty());
        assert!(s.blocked_reason().is_some());
    }
}

/// A stable, non-reversible fingerprint of the exact command and working directory. It is the
/// only form persisted in the goal file (raw commands may carry secrets).
pub(super) fn goal_fingerprint(command: &str, cwd: &str) -> String {
    let mut payload = Vec::with_capacity(command.len() + cwd.len() + 1);
    payload.extend_from_slice(command.as_bytes());
    payload.push(0);
    payload.extend_from_slice(cwd.as_bytes());
    super::sha1_hex(&payload)
}

/// Public (protocol) view of the goal supervisor state.
pub(super) fn goal_supervisor_status(
    g: &super::Goal,
) -> (String, Option<String>, serde_json::Value) {
    let s = &g.supervisor;
    let state = s.state(g.paused).to_string();
    let reason = s.blocked_reason();
    let info = serde_json::json!({
        "active": s.active.len(),
        "failed": s.failed.len(),
        "attempts": s.attempts,
        "deadline": s.deadline,
        "resources": s.resources.len(),
        "unknown": s.unknown.len(),
    });
    (state, reason, info)
}

impl super::Serve {
    /// A `job` with the `continue` policy started under an active explicit goal becomes
    /// supervised work. Temporary resources (`service` / `watcher`) are tracked separately for
    /// goal-end release; `notify` jobs and `persistent` resources are never supervised work.
    pub(super) fn supervise_process_start(&self, p: &crate::processes::BgProcess) {
        let uid = crate::background::process_uid(p.pid, p.started_at);
        let now = super::now_ms();
        let mut changed = false;
        {
            let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            if g.text.is_none() || g.paused || g.supervisor.interrupted {
                return;
            }
            match p.resource_kind.as_str() {
                "service" | "watcher" => {
                    if !g.supervisor.resources.contains(&uid) {
                        g.supervisor.track_resource(&uid);
                        changed = true;
                    }
                }
                "job" if p.on_complete == "continue" => {
                    if !g.supervisor.active.contains(&uid) {
                        let fp = goal_fingerprint(&p.command, &p.cwd);
                        g.supervisor.start_owned(&uid, fp, now);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.persist_goal();
        }
    }

    /// Finish only tracked uids. A clean successful finish wakes the goal once if nothing else
    /// is outstanding; only an exact command+cwd replacement can clear a failure.
    pub(super) fn supervise_process_finish(&self, p: &crate::processes::BgProcess) {
        let uid = crate::background::process_uid(p.pid, p.started_at);
        let now = super::now_ms();
        {
            let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            if g.text.is_none() {
                return;
            }
            let had_active = g.supervisor.active.contains(&uid);
            let had_resource = g.supervisor.untrack_resource_if_present(&uid);
            if !had_active && !had_resource {
                return;
            }
            if had_active {
                let success = p.exit_code == Some(0)
                    && p.signal.as_deref().map_or(true, |s| s.is_empty());
                g.supervisor.finish(&uid, success, now);
                if success && !g.paused && g.supervisor.can_finish() {
                    g.supervisor.mark_needs_resume();
                }
            }
        }
        self.persist_goal();
    }

    /// A safe boundary for automatic goal recovery: no running/queued turn, no pending user
    /// gate, no discussion, no cost-gate pause, and no interrupt in force.
    fn goal_recovery_boundary(&self) -> bool {
        if self.abort.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        if !self.pending.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
            || !self
                .secret_pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
        {
            return false;
        }
        if self.inbox.lock().unwrap_or_else(|p| p.into_inner()).is_busy() {
            return false;
        }
        {
            let lv = self.live.lock().unwrap_or_else(|p| p.into_inner());
            if lv.discuss {
                return false;
            }
            if crate::budget::verdict_for_model(
                &lv.model,
                lv.total_cost_usd,
                crate::cost::cny_rate(),
                &lv.budget,
                lv.budget_ignored,
            ) == crate::budget::Verdict::Pause
            {
                return false;
            }
        }
        let f = self.flow.lock().unwrap_or_else(|p| p.into_inner());
        !f.in_flight && f.queued.is_empty()
    }

    /// Queue one automatic goal turn through the existing serial queue, claiming the idle slot
    /// atomically under the flow lock so two ticks/prompts cannot both enqueue a continuation.
    fn dispatch_goal_wake(&self, text: &str, goal_gen: u32) -> bool {
        let Some(tx) = self.jobs.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
            return false;
        };
        let prompt = crate::misc::goal_prompt(text);
        let mut flow = self.flow.lock().unwrap_or_else(|p| p.into_inner());
        if flow.in_flight || !flow.queued.is_empty() {
            return false;
        }
        let gen = flow.gen;
        let job = serde_json::json!({
            "cmd": "prompt",
            "text": prompt,
            "goalGen": goal_gen,
            "auto": true,
        });
        flow.in_flight = true;
        flow.running_text = Some(prompt);
        if tx.send(super::Job::Cmd(job, gen, false)).is_err() {
            flow.in_flight = false;
            flow.running_text = None;
            return false;
        }
        true
    }

    /// The 2s supervisor tick: bounded failure recovery, one wake after clean background work,
    /// and a clear paused/blocked transition after exhausting recovery.
    pub(super) fn supervisor_tick(self: &std::sync::Arc<Self>) {
        let Ok(_guard) = self.supervisor_tick_lock.try_lock() else {
            return;
        };
        let now = super::now_ms();
        let (text, paused, sup, gen) = {
            let g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            (
                g.text.clone(),
                g.paused,
                g.supervisor.clone(),
                g.gen,
            )
        };
        let Some(text) = text else { return };
        // A replacement may run longer than the retry interval. Neither re-dispatch
        // nor exhaust its recovery budget while the outcome is still outstanding.
        if paused || sup.interrupted || sup.awaiting_user.is_some() || sup.has_active() {
            return;
        }
        // Exhausted recovery parks the goal explicitly, once, and spends no more rounds.
        if sup.has_failed() && sup.exhausted() {
            if !self.goal_recovery_boundary() {
                return;
            }
            let mut newly = false;
            let reason = "automatic recovery paused after 3 attempts";
            {
                let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
                if g.gen == gen && g.text.is_some()
                    && !g.paused && !g.supervisor.has_active()
                    && g.supervisor.awaiting_user.is_none()
                    && g.supervisor.has_failed()
                    && g.supervisor.exhausted()
                {
                    g.paused = true;
                    g.supervisor.set_blocked(reason);
                    g.gen += 1;
                    newly = true;
                }
            }
            if newly {
                self.persist_goal();
                self.notice(self.ui(
                    &format!("⏸ goal 已暂停：后台失败自动恢复已重试 3 次（{text}）· /goal resume 恢复，/goal off 清除"),
                    &format!("⏸ Goal paused: background recovery failed 3 times ({text}) · /goal resume, /goal off"),
                ));
            }
            return;
        }
        if !self.background.prompted.load(std::sync::atomic::Ordering::SeqCst) {
            // A restart never starts an automatic turn before the first user prompt.
            return;
        }
        let recovery = sup.has_failed();
        let wake_resume = !recovery && !sup.has_active() && sup.needs_resume;
        if !recovery && !wake_resume {
            return;
        }
        if recovery && !sup.due(now) {
            return;
        }
        if !self.goal_recovery_boundary() {
            return;
        }
        if recovery {
            let attempt = {
                let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
                if g.text.is_none()
                    || g.paused
                    || g.supervisor.interrupted
                    || g.supervisor.awaiting_user.is_some()
                    || !g.supervisor.due(now)
                {
                    return;
                }
                g.supervisor.retry(now);
                g.supervisor.attempts
            };
            if attempt == 0 {
                return;
            }
            // Persist the counter before dispatch, so a crash cannot reset the bound.
            self.persist_goal();
            if self.dispatch_goal_wake(&text, gen) {
                self.notice(self.ui(
                    &format!("● goal 自动恢复（第 {attempt}/{MAX_ATTEMPTS} 次）：{text}"),
                    &format!("● goal recovery (attempt {attempt}/{MAX_ATTEMPTS}): {text}"),
                ));
            }
        } else {
            {
                let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
                if g.text.is_none()
                    || g.paused
                    || !g.supervisor.needs_resume
                    || g.supervisor.has_active()
                    || g.supervisor.has_failed()
                {
                    return;
                }
                g.supervisor.clear_needs_resume();
            }
            self.persist_goal();
            if self.dispatch_goal_wake(&text, gen) {
                self.notice(self.ui(
                    &format!("● goal 自动继续（后台工作完成后）：{text}"),
                    &format!("● goal auto-continue (after background work): {text}"),
                ));
            }
        }
    }

    /// Observe what a turn ended on. A question (`?choice`), budget pause, or failed turn is
    /// never allowed to bypass supervision or to settle a background failure silently.
    pub(super) fn note_goal_turn_outcome(&self, failed: bool, choice: bool, budget: bool) {
        let mut changed = false;
        let now = super::now_ms();
        {
            let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            if g.text.is_none() {
                return;
            }
            if choice || budget {
                let r = if choice { "choice" } else { "budget" };
                if g.supervisor.awaiting_user.as_deref() != Some(r) {
                    g.supervisor.wait_for_user(r);
                    changed = true;
                }
            } else if failed {
                g.supervisor.note_synthetic_failure("goal:turn", now);
                changed = true;
            } else {
                if g.supervisor.failed.contains("goal:turn") {
                    g.supervisor.clear_synthetic("goal:turn");
                    changed = true;
                }
                // Only prepare_goal_for_user_prompt or explicit resume can answer a gate.
            }
        }
        if changed {
            self.persist_goal();
        }
    }

    /// An explicit user prompt clears transient interrupt / waiting-for-user flags.
    pub(super) fn prepare_goal_for_user_prompt(&self) {
        let mut changed = false;
        {
            let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            if g.supervisor.interrupted || g.supervisor.awaiting_user.is_some() {
                g.supervisor.user_prompt();
                changed = true;
            }
        }
        if changed {
            self.persist_goal();
        }
    }

    /// Complete a goal, resetting supervision and returning temporary resources to release.
    pub(super) fn finish_goal_completed(&self, gen: u32) -> Option<Vec<String>> {
        let resources = {
            let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
            if g.gen != gen || g.text.is_none() || g.paused {
                return None;
            }
            if !g.supervisor.can_finish() {
                return None;
            }
            let resources = g.supervisor.reset();
            g.text = None;
            g.rounds = 0;
            g.gen += 1;
            resources
        };
        self.persist_goal();
        Some(resources)
    }

    pub(super) fn release_goal_temporary_resources(&self, resources: &[String]) {
        if !resources.is_empty() {
            // No goal/flow lock is held across stopping a process.
            crate::processes::release_goal_resources(resources);
        }
    }

    /// Mark the current round interrupted (the goal stays; recovery stays off until the next
    /// user prompt or `/goal resume`). The caller persists the goal outside locks.
    pub(super) fn mark_goal_interrupted(&self) {
        let mut g = self.goal.lock().unwrap_or_else(|p| p.into_inner());
        if g.text.is_some() {
            g.supervisor.mark_interrupted();
            g.gen += 1;
        }
    }
}

impl Supervisor {
    fn untrack_resource_if_present(&mut self, uid: &str) -> bool {
        self.resources.remove(uid)
    }
}
