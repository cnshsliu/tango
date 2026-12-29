use super::*;

impl App {
    pub(super) fn open_quick_picker(&mut self) {
        let rows: [(QuickAct, &str, &str, &str); 6] = [
            (
                QuickAct::Next,
                t("下一步", "next"),
                t(
                    "下一步做什么？给一个具体建议",
                    "What should happen next? One concrete suggestion",
                ),
                NEXT_PROMPT,
            ),
            (
                QuickAct::Go,
                t("去做", "go ahead"),
                t(
                    "同意上一条提议，现在就做",
                    "Approve the last proposal, do it now",
                ),
                GO_AHEAD_PROMPT,
            ),
            (
                QuickAct::Finish,
                t("做完为止", "all the way"),
                t(
                    "不用中途确认，做完再汇报",
                    "No checkpoint questions; report when it is done",
                ),
                KEEP_GOING_PROMPT,
            ),
            (
                QuickAct::Retry,
                t("重试", "retry"),
                t(
                    "再试一次；再失败就换办法",
                    "Try again; a different way if it fails again",
                ),
                RETRY_PROMPT,
            ),
            (
                QuickAct::Plan,
                t("先讲计划", "plan first"),
                t(
                    "先给计划，批准后再动手",
                    "The plan first; act after I approve it",
                ),
                PLAN_FIRST_PROMPT,
            ),
            (
                QuickAct::Discuss,
                t("先讨论", "discuss"),
                t(
                    "先谈清楚再动手；你确认后我才执行（填入 /discuss）",
                    "Talk it through first; I act once you confirm (fills /discuss)",
                ),
                "",
            ),
        ];
        let mut options: Vec<ChoiceOption> = rows
            .iter()
            .map(|(act, label, note, _)| ChoiceOption {
                label: label.to_string(),
                note: Some(note.to_string()),
                act: Some(*act),
            })
            .collect();
        // take the next task from the todo list and go do it: the note previews the first
        // open note, so the row says what will be worked before it is picked
        let todo_note = match self.todos.iter().find_map(|t| match &t.kind {
            TodoKind::Note { text, done: false } => Some(text.clone()),
            _ => None,
        }) {
            Some(text) => text.chars().take(22).collect::<String>(),
            None => t("没有未完成的待办", "No open todo").to_string(),
        };
        options.insert(
            1,
            ChoiceOption {
                label: t("下个待办", "next todo").to_string(),
                note: Some(todo_note),
                act: Some(QuickAct::Todo),
            },
        );
        self.choices = Some(Choices {
            question: t("下一步做什么？", "What next?").to_string(),
            preview: Vec::new(),
            options,
            sel: 0,
            suggest: None,
            predicted: false,
            quick: true,
        });
        self.choices_collapsed = false;
    }

    /// Run a built-in reply of the 下一步 panel.
    pub(super) fn run_quick_act(&mut self, serve: &mut Serve, act: QuickAct, label: &str) {
        if act == QuickAct::Todo {
            // take the first open note and go do it — the same as Enter on it in
            // /todo: its text becomes the next prompt and it leaves the list
            if let Some(i) = self
                .todos
                .iter()
                .position(|t| matches!(t.kind, TodoKind::Note { done: false, .. }))
            {
                self.todo_action(serve, TodoAction::Work(i));
            } else {
                self.push(
                    t(
                        "没有未完成的待办 · /todo <内容> 记一条",
                        "No open todo · /todo <text> adds one",
                    ),
                    Tone::Muted,
                );
            }
            return;
        }
        if act == QuickAct::Discuss {
            self.discuss_prefill();
            return;
        }
        let prompt = match act {
            QuickAct::Next => NEXT_PROMPT,
            QuickAct::Go => GO_AHEAD_PROMPT,
            QuickAct::Finish => KEEP_GOING_PROMPT,
            QuickAct::Retry => RETRY_PROMPT,
            QuickAct::Plan => PLAN_FIRST_PROMPT,
            QuickAct::Todo => NEXT_PROMPT,
            // returned above: 先讨论 fills the input box, it sends no prompt
            QuickAct::Discuss => NEXT_PROMPT,
        };
        self.commit_prompt(serve, prompt, Some(label.to_string()));
    }

    /// /orch: the collaboration family as a picker; picking one prefills its standalone
    /// command (arguments then complete exactly as for that command).
    pub(super) fn open_orch_picker(&mut self, partial: &str) {
        let rows: [(&str, &str, &str); 5] = [
            (
                "share",
                t("分享进展摘要", "share a brief"),
                t(
                    "/share <会话> · 模型写摘要递给对方，自己继续",
                    "/share <session> · a model-written brief; you keep working",
                ),
            ),
            (
                "share --full",
                t("分享完整记录", "share full transcript"),
                t(
                    "/share --full <会话> · 整段对话复制过去，不含工具输出",
                    "/share --full <session> · the whole conversation, tool output left out",
                ),
            ),
            (
                "send",
                t("一句话通知", "send a note"),
                t(
                    "/send <会话> <消息> · 轻量协调，不打断对方回合",
                    "/send <session> <text> · light coordination, never interrupts",
                ),
            ),
            (
                "takeover",
                t("拉取对方进展", "take over"),
                t(
                    "/takeover <会话> · 把对方的摘要并入自己",
                    "/takeover <session> · pull that session's brief into this one",
                ),
            ),
            (
                "fork",
                t("复制到新会话", "fork"),
                t(
                    "/fork [名字] · 完整复制到新会话，原会话不变",
                    "/fork [name] · copy into a new session; the original stays",
                ),
            ),
        ];
        let items: Vec<PickItem> = rows
            .into_iter()
            .map(|(id, label, note)| PickItem {
                group: String::new(),
                id: id.into(),
                label: label.into(),
                note: note.into(),
                warn: false,
                current: false,
            })
            .collect();
        let mut picker = Picker::new(PickerKind::Orch, items);
        if !partial.is_empty() {
            if let Some(i) = picker
                .items
                .iter()
                .position(|it| it.id.starts_with(partial))
            {
                picker.sel = i;
            }
        }
        self.picker = Some(picker);
    }

    /// The idle rule's single actions button: commit, push, commit+push, acceptance, tests,
    /// review, PR — picking one runs exactly the matching command/preset.
    /// /hygiene: the skills/MCP manager. Every item is listed, grouped 闲置 → 已关闭 → 活跃
    /// (each header carries its count and token cost), biggest savings first inside a group.
    /// Picking an item closes it (or reopens a closed one) — reversible; the action rows close
    /// all idle, reopen all closed, step the idle threshold (←→) and toggle the reminder.
    /// `/storage`: the cleanup manager. Each bucket is one selectable row (count + bytes +
    /// what it is), then the "clean everything" and "rescan" action rows. Two-line rows, same
    /// as the other managers. Nothing is removed until a row is picked.
    pub(super) fn open_storage_picker(&mut self, d: &Value) {
        let keep = self.storage_keep.take();
        let mut rows: Vec<PickItem> = Vec::new();
        let cats = d["categories"].as_array().cloned().unwrap_or_default();
        for c in &cats {
            let id = c["id"].as_str().unwrap_or("");
            let n = c["count"].as_u64().unwrap_or(0);
            let bytes = c["bytes"].as_u64().unwrap_or(0) as f64 / 1e6;
            let (name, what) = match id {
                "empty" => (
                    t("空会话", "Empty sessions"),
                    t(
                        "什么都没说过的会话文件（10 分钟以上、非当前、无活锁）",
                        "session files nothing was ever said in (10+ min old, not the open one, no live lock)",
                    ),
                ),
                "trash" => (
                    t("回收站过期", "Expired recycle bin"),
                    t(
                        "在回收站待满保留期的文件（trashRetentionDays）",
                        "files that sat in the recycle bin past trashRetentionDays",
                    ),
                ),
                "snapshots" => (
                    t("孤儿快照", "Orphan snapshots"),
                    t("会话文件已不存在的 git 快照", "git snapshots whose session file is gone"),
                ),
                "locks" => (
                    t("孤儿锁", "Orphan locks"),
                    t("进程已退出的会话锁文件", "lock files of processes that exited"),
                ),
                "goals" => (
                    t("孤儿 goal", "Orphan goals"),
                    t("会话文件已不存在的 goal 文件", "goal files whose session file is gone"),
                ),
                other => (other, ""),
            };
            let label = if n > 0 {
                tr!("{name} · {n} 个" | "{name} · {n}", name = name, n = n)
            } else {
                tr!("{name} · 无" | "{name} · none", name = name)
            };
            rows.push(PickItem {
                group: t("清理项", "buckets").to_string(),
                id: format!("cat:{id}"),
                label,
                note: format!("{bytes:.1} MB · {what}"),
                warn: n == 0,
                current: keep.as_deref() == Some(format!("cat:{id}").as_str()),
            });
        }
        let total = d["count"].as_u64().unwrap_or(0);
        let bytes = d["bytes"].as_u64().unwrap_or(0) as f64 / 1e6;
        let action = |id: &str, label: String, note: String, warn: bool| PickItem {
            group: t("动作", "actions").to_string(),
            id: id.into(),
            label,
            note,
            warn,
            current: false,
        };
        rows.push(action(
            "run:all",
            if total > 0 {
                tr!("清理以上全部 · {total} 项 · {bytes:.1} MB" | "Clean everything · {total} item(s) · {bytes:.1} MB")
            } else {
                t("清理以上全部 · 没有可清理的", "Clean everything · nothing to clean").to_string()
            },
            t(
                "立即删除 · 不可恢复 · 想清一类就选上面那行",
                "deletes now, permanent · pick a bucket above to clean just one",
            )
            .to_string(),
            total == 0,
        ));
        rows.push(action(
            "refresh",
            t("重新扫描", "Rescan").to_string(),
            t("重新统计（过期判断会按当前时间重算）", "count again with the current time")
                .to_string(),
            false,
        ));
        let mut picker = Picker::new(PickerKind::Storage, rows);
        if let Some(keep) = keep {
            if let Some(i) = picker.items.iter().position(|r| r.id == keep) {
                picker.sel = i;
            }
        }
        self.picker = Some(picker);
    }

    pub(super) fn open_hygiene_picker(&mut self, items: &[Value], days: u64, snoozed: bool) {
        // (sort key, row): idle and closed sort by cost, active by recency
        let mut idle: Vec<(u64, PickItem)> = Vec::new();
        let mut closed: Vec<(u64, PickItem)> = Vec::new();
        let mut active: Vec<(u64, u64, PickItem)> = Vec::new();
        let (mut idle_tok, mut closed_tok, mut active_tok) = (0u64, 0u64, 0u64);
        for it in items {
            let kind = it["kind"].as_str().unwrap_or("?");
            let name = it["name"].as_str().unwrap_or("?");
            let enabled = it["enabled"].as_bool().unwrap_or(true);
            let d = it["days"].as_u64().unwrap_or(0);
            let tok = it["tokens"].as_u64().unwrap_or(0);
            let stale = it["stale"].as_bool().unwrap_or(enabled && d >= days);
            let status = if !enabled {
                t("已关闭", "closed").to_string()
            } else if stale {
                tr!("{d} 天未用" | "{d}d idle")
            } else if d == 0 {
                t("今天用过", "used today").to_string()
            } else {
                tr!("{d} 天前用过" | "used {d}d ago")
            };
            let scope = if kind == "mcp" {
                "MCP".to_string()
            } else {
                it["scope"].as_str().unwrap_or("skill").to_string()
            };
            let mut note = format!("{scope} · ~{tok} tok · {status}");
            let desc = it["description"].as_str().unwrap_or("");
            if !desc.is_empty() {
                note.push_str(" · ");
                note.push_str(desc);
            }
            let row = PickItem {
                group: String::new(), // the group header is stamped per bucket below
                id: format!("{kind}:{name}"),
                label: name.to_string(),
                note,
                warn: false,
                current: !enabled,
            };
            if !enabled {
                closed_tok += tok;
                closed.push((tok, row));
            } else if stale {
                idle_tok += tok;
                idle.push((tok, row));
            } else {
                active_tok += tok;
                active.push((d, tok, row));
            }
        }
        idle.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.label.cmp(&b.1.label)));
        closed.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.label.cmp(&b.1.label)));
        active.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut rows: Vec<PickItem> = Vec::new();
        let (idle_n, closed_n) = (idle.len(), closed.len());
        let stamp = |rows: &mut Vec<PickItem>, group: String, bucket: Vec<PickItem>| {
            for mut r in bucket {
                r.group = group.clone();
                rows.push(r);
            }
        };
        let n = idle.len();
        stamp(
            &mut rows,
            tr!("闲置 ≥{days} 天 · {n} 项 ≈ {idle_tok} tok/请求"
                | "idle ≥{days}d · {n} items ≈ {idle_tok} tok/request"),
            idle.into_iter().map(|(_, r)| r).collect(),
        );
        let n = closed.len();
        stamp(
            &mut rows,
            tr!("已关闭 · {n} 项 · 已省 ~{closed_tok} tok/请求"
                | "closed · {n} items · saving ~{closed_tok} tok/request"),
            closed.into_iter().map(|(_, r)| r).collect(),
        );
        let n = active.len();
        stamp(
            &mut rows,
            tr!("活跃 · {n} 项 · ~{active_tok} tok/请求"
                | "active · {n} items · ~{active_tok} tok/request"),
            active.into_iter().map(|(_, _, r)| r).collect(),
        );
        let actions = tr!("动作" | "actions");
        let action = |id: &str, label: String, note: String, current: bool| PickItem {
            group: actions.clone(),
            id: id.into(),
            label,
            note,
            warn: false,
            current,
        };
        if idle_n > 0 {
            rows.push(action(
                "close-all",
                tr!("关闭全部闲置（{idle_n} 项）" | "close all idle ({idle_n})"),
                tr!("可逆 · 随时在「已关闭」组里重开" | "reversible · reopen anytime from the closed group"),
                false,
            ));
        }
        if closed_n > 0 {
            rows.push(action(
                "open-all",
                tr!("重开全部已关闭（{closed_n} 项）" | "reopen all closed ({closed_n})"),
                tr!("恢复进上下文 · MCP 需 /restart" | "back into the context · MCP needs /restart"),
                false,
            ));
        }
        rows.push(action(
            &format!("threshold:{days}"),
            tr!("闲置阈值：{days} 天" | "idle threshold: {days}d"),
            tr!("←→ 调整（7/14/30/60/90）· 立即生效" | "←→ change (7/14/30/60/90) · applies at once"),
            false,
        ));
        rows.push(action(
            "snooze",
            if snoozed {
                t("自动提醒：关", "auto reminder: off").into()
            } else {
                t("自动提醒：开", "auto reminder: on").into()
            },
            if snoozed {
                tr!("enter 重新开启提醒" | "enter turns reminders back on")
            } else {
                tr!("enter 关闭提醒 · /hygiene 仍可查看" | "enter turns reminders off · /hygiene still lists")
            },
            !snoozed,
        ));
        let mut picker = Picker::new(PickerKind::Hygiene, rows);
        // keep your place across the refresh a toggle triggers; else land on the first idle
        // row (the idle bucket always leads the list)
        let keep = self.hygiene_keep.take();
        let at = keep
            .as_deref()
            .and_then(|id| {
                picker
                    .items
                    .iter()
                    .position(|r| r.id == id || (id.starts_with("threshold:") && r.id.starts_with("threshold:")))
            })
            .or(if idle_n > 0 { Some(0) } else { None });
        picker.sel = at.unwrap_or(0);
        self.picker = Some(picker);
    }

    /// ←→ (or Enter) on the threshold row: step 7→14→30→60→90→7; a custom value snaps to the
    /// next step in the direction of travel. The answer is a full hygiene payload, so the
    /// picker refreshes with the new grouping at once.
    pub(super) fn step_hygiene_threshold(&mut self, cur: &str, forward: bool, serve: &mut Serve) {
        const STEPS: [u64; 5] = [7, 14, 30, 60, 90];
        let cur: u64 = cur.parse().unwrap_or(14);
        let next = match STEPS.iter().position(|d| *d == cur) {
            Some(i) if forward => STEPS[(i + 1) % STEPS.len()],
            Some(i) => STEPS[(i + STEPS.len() - 1) % STEPS.len()],
            None if forward => STEPS.iter().copied().find(|d| *d > cur).unwrap_or(STEPS[0]),
            None => STEPS
                .iter()
                .rev()
                .copied()
                .find(|d| *d < cur)
                .unwrap_or(*STEPS.last().unwrap()),
        };
        let id = serve.command("hygiene_days", vec![("days", Value::from(next))]);
        self.pending.push((id, Pending::Hygiene));
        // step the displayed row at once, so a second ←→ before the refresh lands steps from
        // the pending value, not the stale one
        if let Some(p) = self.picker.as_mut()
            && let Some(row) = p.items.iter_mut().find(|r| r.id.starts_with("threshold:"))
        {
            row.id = format!("threshold:{next}");
            row.label = tr!("闲置阈值：{next} 天" | "idle threshold: {next}d");
        }
        self.hygiene_keep = Some(format!("threshold:{next}"));
    }

    pub(super) fn open_idle_actions_picker(&mut self) {
        let rows: [(&str, &str, &str); 7] = [
            (
                "commit",
                t("提交", "commit"),
                t(
                    "/commit · 模型总结并写提交信息",
                    "/commit · the model writes the message",
                ),
            ),
            (
                "push",
                t("推送", "push"),
                t(
                    "git push · 立即推送当前分支",
                    "git push · push the branch now",
                ),
            ),
            (
                "commit-push",
                t("提交并推送", "commit + push"),
                t("/commit-push", "/commit-push"),
            ),
            (
                "commit-push-test",
                t("提交·推送·验收", "commit + push + accept"),
                t(
                    "/commit-push-test · 先验收刚做的改动再提交推送",
                    "/commit-push-test · verify first",
                ),
            ),
            (
                "test",
                t("跑测试与检查", "run tests"),
                t("/test · 只跑不提交", "/test · run only, no commit"),
            ),
            ("review", t("审查改动", "review"), t("/review", "/review")),
            (
                "pr",
                t("提交并开 PR", "commit + PR"),
                t("/commit-pr", "/commit-pr"),
            ),
        ];
        let items: Vec<PickItem> = rows
            .into_iter()
            .map(|(id, label, note)| PickItem {
                group: String::new(),
                id: id.into(),
                label: label.into(),
                note: note.into(),
                warn: false,
                current: false,
            })
            .collect();
        self.picker = Some(Picker::new(PickerKind::IdleActions, items));
    }

    pub(super) fn open_mode_picker(&mut self) {
        let modes: [(&str, &str, &str); 5] = [
            (
                "plan",
                t("💡 只出计划", "💡 Plan only"),
                t(
                    "只研究、写计划，不改文件也不跑命令",
                    "Research and write a plan; no file changes, no commands",
                ),
            ),
            (
                "confirm",
                t("✋ 每步确认", "✋ Confirm each step"),
                t(
                    "改文件、跑命令前都先问",
                    "Asks before changing files and running commands",
                ),
            ),
            (
                "ask",
                t("🛡 风险确认（默认）", "🛡 Confirm risks (default)"),
                t(
                    "项目内的改动直接做，高风险操作先问",
                    "Changes inside the project go through, risky operations ask first",
                ),
            ),
            (
                "auto",
                t("⚠ 完全放行", "⚠ Full access"),
                t(
                    "不再确认，全部直接执行",
                    "No more confirmations, everything runs",
                ),
            ),
            (
                "readonly",
                t("🚫 只读", "🚫 Read-only"),
                t(
                    "只看不改，写入和命令都拒绝",
                    "Look, don't touch: writes and commands are refused",
                ),
            ),
        ];
        let items = modes
            .into_iter()
            .map(|(id, label, note)| PickItem {
                group: String::new(),
                id: id.into(),
                label: label.into(),
                note: note.into(),
                warn: false,
                current: match id {
                    "plan" => self.plan_mode,
                    other => !self.plan_mode && self.mode == other,
                },
            })
            .collect();
        self.picker = Some(Picker::new(PickerKind::Mode, items));
    }

    /// Shift+Tab's cycle. `auto` is left out: full access only ever comes through its
    /// acknowledgement (`/mode auto` or the picker); from auto the next press goes to plan.
    pub(super) const MODE_CYCLE: [&'static str; 4] = ["ask", "plan", "confirm", "readonly"];

    /// Shift+Tab: switch to the next mode in
    /// `MODE_CYCLE` right away. The local state moves at once, so quick presses keep stepping
    /// instead of all starting from the same mode; serve's replies then confirm it.
    pub(super) fn cycle_mode(&mut self, serve: &mut Serve) {
        let now = if self.plan_mode {
            "plan"
        } else {
            self.mode.as_str()
        };
        let at = Self::MODE_CYCLE.iter().position(|m| *m == now).unwrap_or(0);
        let next = Self::MODE_CYCLE[(at + 1) % Self::MODE_CYCLE.len()];
        if next == "plan" {
            // plan lies over the permission mode, which stays as it was
            let id = serve.command("set_plan", vec![("on", Value::Bool(true))]);
            self.pending.push((id, Pending::Plan));
            self.plan_mode = true;
            return;
        }
        if self.plan_mode {
            let id = serve.command("set_plan", vec![("on", Value::Bool(false))]);
            self.pending.push((id, Pending::Plan));
            self.plan_mode = false;
        }
        let id = serve.command("set_mode", vec![("mode", Value::String(next.into()))]);
        self.pending.push((id, Pending::Mode));
        self.mode = next.into();
    }

    /// /mcp and /mcp add: configured servers (with their address and last error), then the catalog.
    pub(super) fn render_mcp_list(&mut self, d: &Value) {
        let mut text = t("MCP 服务器：\n\n", "MCP servers:\n\n").to_string();
        if let Some(list) = d["servers"].as_array() {
            for s in list {
                let connected = s["connected"].as_bool().unwrap_or(false);
                let target = s["target"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(90)
                    .collect::<String>();
                text.push_str(&format!(
                    "  {} {}\n",
                    s["name"].as_str().unwrap_or("?"),
                    if connected {
                        t("· 已连接", "· connected")
                    } else {
                        t("· 未连接", "· not connected")
                    }
                ));
                if !target.is_empty() {
                    text.push_str(&format!("      {target}\n"));
                }
                if let Some(e) = s["error"].as_str() {
                    let e: String = e.chars().take(160).collect();
                    text.push_str(&format!("      {e}\n"));
                }
            }
        }
        if d["servers"].as_array().is_none_or(|a| a.is_empty()) {
            text.push_str(t("  （无）\n", "  (none)\n"));
        }
        text.push_str(t(
            "\n工具以 mcp_<server>_<tool> 形式出现在模型工具表里\n",
            "\nTools appear in the model's tool list as mcp_<server>_<tool>\n",
        ));
        if let Some(list) = d["catalog"].as_array()
            && !list.is_empty()
        {
            text.push_str(t("\n常用远程服务器 · /mcp add <名字> 添加到 ~/.tango/config.json（然后 /restart）：\n\n", "\nCommon remote servers · /mcp add <name> adds one to ~/.tango/config.json (then /restart):\n\n"));
            for c in list {
                let added = d["servers"]
                    .as_array()
                    .is_some_and(|ss| ss.iter().any(|s| s["name"].as_str() == c["id"].as_str()));
                text.push_str(&format!(
                    "  {:<10} {}{}\n",
                    format!("/mcp add {}", c["id"].as_str().unwrap_or("?")),
                    c["description"].as_str().unwrap_or(""),
                    if added {
                        t("  ✓ 已添加", "  ✓ added")
                    } else {
                        ""
                    }
                ));
                let auth = c["auth"].as_str().unwrap_or("none");
                if auth != "none" {
                    text.push_str(&tr!(
                        "              需要：{auth}\n" | "              needs: {auth}\n"
                    ));
                }
            }
        }
        self.viewer = Some(Viewer::read_only("MCP", text));
    }

    /// The zcode-style permission-mode picker: plan, confirm, ask, auto, readonly,
    /// one line each, the current one marked.
    /// The idle rule's 下一步 label: the replies that end most turns — what's next, the
    /// approval, the run-to-the-end, the retry, the plan-first. Picking one sends it.
    /// The 下一步 panel: the replies that end most turns, in the choices panel (the one
    /// place for every such list). Picking one sends its preset, or takes the next todo.
    /// /discuss with no topic (and the quick replies' 先讨论 row): say what happens next, then
    /// put the command in the input box with the cursor after the space, waiting for the topic.
    pub(super) fn discuss_prefill(&mut self) {
        self.push(
            t(
                "好的，先讨论，你我达成一致后，按你的指令执行。",
                "All right — we discuss first; once we agree, I act on your word.",
            ),
            Tone::Muted,
        );
        self.input = "/discuss ".chars().collect();
        self.cursor = self.input.len();
        self.popup = None;
    }
}
