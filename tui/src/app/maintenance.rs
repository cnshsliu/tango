use super::*;

impl App {
    pub(super) fn refresh_git_state(&mut self, serve: &mut Serve) {
        let id = serve.command("git_state", vec![]);
        self.pending.push((id, Pending::GitState));
    }

    /// Launch: other sessions' tar snapshots idle for a week or more — prune them or keep them.
    pub(super) fn ask_snapshot_prune(&mut self, sessions: u64, bytes: u64, days: u64) {
        self.push(
            tr!(
                "快照 · {sessions} 个会话 ≥{days} 天没动 · {}"
                    | "Snapshots · {sessions} sessions idle {days}+ days · {}",
                fmt_bytes(bytes)
            ),
            Tone::Selected,
        );
        self.push(
            t(
                "  只是工作区备份：清理不丢任何文件，只丢那些会话的 rewind · /snapshot 看明细",
                "  Workspace backups only: pruning loses no file, just those sessions' rewind · /snapshot lists them",
            ),
            Tone::Muted,
        );
        let item = |id: &str, label: &str, note: &str| PickItem {
            group: String::new(),
            id: id.into(),
            label: label.into(),
            note: note.into(),
            warn: false,
            current: false,
        };
        let items = vec![
            item(
                "prune",
                t("清理", "Prune"),
                t(
                    "= /snapshot prune，只删 ≥ 这么多天没动的",
                    "= /snapshot prune: only the ones idle this long",
                ),
            ),
            item(
                "keep",
                t("保留", "Keep"),
                t(
                    "这次不动，/snapshot 随时可清",
                    "Not now; /snapshot prune any time",
                ),
            ),
            item(
                "never",
                t("不再询问", "Don't ask again"),
                t(
                    "记住选择：config.json 写 snapshotAsk false，/snapshot 仍可用",
                    "Remembers it: config.json gets snapshotAsk false; /snapshot still works",
                ),
            ),
        ];
        self.picker = Some(Picker::new(PickerKind::SnapshotPrune, items));
    }

    /// Local (no model) safety check before `/purge` deletes this session for good: a running
    /// turn, unsent queued prompts or deferred commands, uncommitted files, and commits that
    /// are not pushed or not merged into the default branch. Empty = safe to purge; each entry
    /// is one reason shown to the user.
    pub(super) fn purge_blockers(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.busy {
            out.push(
                t(
                    "当前回合还在运行（先 esc 中断）",
                    "a turn is still running (esc to interrupt it first)",
                )
                .to_string(),
            );
        }
        if !self.local_queue.is_empty() {
            out.push(tr!(
                "队列里还有 {} 条没发送的提示" | "{} queued prompt(s) not sent yet",
                self.local_queue.len()
            ));
        }
        if !self.deferred.is_empty() {
            out.push(tr!(
                "还有 {} 条等到回合结束才执行的命令" | "{} command(s) still deferred to turn end",
                self.deferred.len()
            ));
        }
        if let Some(cwd) = self.serve_cwd.as_deref() {
            out.extend(Self::git_purge_blockers(cwd));
        }
        out
    }

    /// One `git -C cwd …` call: stdout on success, `None` on failure or missing git.
    pub(super) fn git_out(cwd: &Path, args: &[&str]) -> Option<String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// Git side of the `/purge` safety check (all local, read-only):
    /// - working tree changes (`git status --porcelain`, untracked included);
    /// - commits ahead of the tracking branch (upstream, else `origin/<branch>`);
    /// - commits on this branch not merged into the default branch (`origin/HEAD`'s branch,
    ///   or `main`/`master` when there is no remote).
    pub(super) fn git_purge_blockers(cwd: &Path) -> Vec<String> {
        let mut out = Vec::new();
        if Self::git_out(cwd, &["rev-parse", "--is-inside-work-tree"]).is_none() {
            return out;
        }
        let status = Self::git_out(cwd, &["status", "--porcelain"]).unwrap_or_default();
        let dirty: Vec<String> = status
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.get(3..).unwrap_or(l).trim().to_string())
            .collect();
        if !dirty.is_empty() {
            let shown: Vec<&str> = dirty.iter().take(3).map(String::as_str).collect();
            let tail = if dirty.len() > shown.len() { " …" } else { "" };
            out.push(tr!(
                "工作区有 {n} 个文件未提交：{files}{tail}" | "{n} uncommitted file(s): {files}{tail}",
                n = dirty.len(),
                files = shown.join(", "),
                tail = tail
            ));
        }
        let branch = Self::git_out(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        // commits not on the tracking branch
        let track = Self::git_out(
            cwd,
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
        )
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if branch.is_empty() || branch == "HEAD" {
                return None;
            }
            let r = format!("refs/remotes/origin/{branch}");
            Self::git_out(cwd, &["rev-parse", "--verify", "--quiet", &r])
                .map(|_| format!("origin/{branch}"))
        });
        if let Some(track) = track
            && let Some(n) = Self::git_out(cwd, &["rev-list", "--count", &format!("{track}..HEAD")])
                .and_then(|s| s.trim().parse::<usize>().ok())
            && n > 0
        {
            out.push(tr!(
                "有 {n} 个提交还没推送到 {track}" | "{n} commit(s) not pushed to {track}",
                n = n,
                track = track
            ));
        }
        // commits not merged into the default branch (only meaningful off it)
        let base = Self::git_out(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .map(|s| s.trim().trim_start_matches("origin/").to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ["main", "master"].into_iter().find(|b| {
                    ["refs/heads/", "refs/remotes/origin/"]
                        .iter()
                        .any(|p| {
                            Self::git_out(
                                cwd,
                                &["rev-parse", "--verify", "--quiet", &format!("{p}{b}")],
                            )
                            .is_some()
                        })
                })
                .map(str::to_string)
            });
        if let Some(base) = base
            && branch != base
        {
            let base_ref = if Self::git_out(
                cwd,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/remotes/origin/{base}"),
                ],
            )
            .is_some()
            {
                format!("origin/{base}")
            } else {
                base.clone()
            };
            if let Some(n) = Self::git_out(cwd, &["rev-list", "--count", &format!("{base_ref}..HEAD")])
                .and_then(|s| s.trim().parse::<usize>().ok())
                && n > 0
            {
                let who = if branch == "HEAD" {
                    t("分离 HEAD", "detached HEAD").to_string()
                } else {
                    branch.clone()
                };
                out.push(tr!(
                    "{who} 有 {n} 个提交还没合并到 {base}" | "{who} has {n} commit(s) not merged into {base}",
                    who = who,
                    n = n,
                    base = base
                ));
            }
        }
        out
    }

    /// `/purge`, `/exit-purge`, `/exit --purge`: only when the local check finds nothing to
    /// lose does the session get purged and tango quit; otherwise the reasons are shown and
    /// nothing happens until `/purge --force`. No model call is involved either way.
    pub(super) fn request_purge(&mut self, force: bool) {
        let blockers = if force || self.session_full.is_empty() {
            Vec::new()
        } else {
            self.purge_blockers()
        };
        if blockers.is_empty() {
            self.discard_on_exit = Some("purge");
            self.quit = true;
            return;
        }
        self.push(
            t(
                "⚠ 未执行：本地检查发现还有没落地的内容，/purge 会把它连同会话一起删掉",
                "⚠ Not purged: the local check found work not yet landed — /purge would delete it with the session",
            ),
            Tone::Warning,
        );
        for b in &blockers {
            self.push(format!("  · {b}"), Tone::Warning);
        }
        self.push(
            t(
                "先提交/推送/合并，确认放弃就用 /purge --force（或 /exit-purge --force）",
                "Commit/push/merge it first, or to discard it anyway: /purge --force (or /exit-purge --force)",
            ),
            Tone::Muted,
        );
    }
}
