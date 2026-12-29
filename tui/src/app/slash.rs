use super::*;

impl App {
    pub(super) fn run_slash(&mut self, text: &str, serve: &mut Serve) {
        let trimmed = text.trim();
        let (head, rest) = match trimmed.split_once(' ') {
            Some((h, r)) => (h, r.trim()),
            None => (trimmed, ""),
        };
        let head_lower = head.to_lowercase();
        let head = head_lower.as_str();
        // sent commands join the ↑/↓ input-box history (dedup against the last entry),
        // minus the noise: exits and context resets, and usage errors that change nothing
        if Self::slash_worth_recording(head, rest)
            && self.prompt_history.last().map(String::as_str) != Some(trimmed)
        {
            self.prompt_history.push(trimmed.to_string());
        }
        // serve runs these only once the running turn is over: while one runs, say so and keep
        // the command — it goes out, in the order typed, when the turn ends
        if self.busy && waits_for_turn(&head, &rest) {
            self.push(
                tr!(
                    "⏳ {head} 等当前回合结束后执行" | "⏳ {head} runs once the current turn ends",
                    head = head
                ),
                Tone::Muted,
            );
            self.deferred.push(trimmed.to_string());
            return;
        }
        match head {
            "/exit-purge" | "/purge" => {
                // shorthand for `/exit --purge`: the same local safety check, `--force` skips it
                let args: Vec<&str> = rest.split_whitespace().collect();
                let force = args
                    .iter()
                    .any(|w| matches!(*w, "--force" | "-f" | "--yes"));
                if args
                    .iter()
                    .any(|w| !matches!(*w, "--force" | "-f" | "--yes"))
                {
                    self.push(
                        t(
                            "/purge [--force]：退出并永久删除本会话（同 /exit --purge）",
                            "/purge [--force]: exit and delete this session for good (same as /exit --purge)",
                        ),
                        Tone::Error,
                    );
                } else {
                    self.request_purge(force);
                }
            }
            "/exit" | "/quit" | ":q" => {
                let words: Vec<String> = rest.split_whitespace().map(|w| w.to_lowercase()).collect();
                let force = words
                    .iter()
                    .any(|w| matches!(w.as_str(), "--force" | "-f" | "--yes"));
                let words: Vec<&str> = words
                    .iter()
                    .map(String::as_str)
                    .filter(|w| !matches!(*w, "--force" | "-f" | "--yes"))
                    .collect();
                match words.as_slice() {
                    [] => self.quit = true,
                    ["--discard" | "--trash"] => {
                        self.discard_on_exit = Some("trash");
                        self.quit = true;
                    }
                    ["--purge"] => self.request_purge(force),
                    _ => self.push(
                        t(
                            "/exit [--discard|--purge] [--force]（或 /exit-purge / /purge）· --discard 退出并把此会话移入回收站（tango sessions restore --last 恢复） · --purge 退出并永久删除，--force 跳过本地安全检查",
                            "/exit [--discard|--purge] [--force] (or /exit-purge / /purge) · --discard exits and moves this session to the recycle bin (tango sessions restore --last restores it) · --purge exits and deletes it for good; --force skips the local safety check",
                        ),
                        Tone::Error,
                    ),
                }
            }
            "/restart" => {
                // `/restart now` is the one-keystroke version of "esc, then /restart": it cancels
                // the running round and restarts on the new binary without waiting for the turn to
                // finish. Plain /restart still waits, because a turn mid-flight is usually work the
                // user meant to keep.
                let now = matches!(
                    rest.trim().to_lowercase().as_str(),
                    "now" | "立即" | "马上" | "force"
                );
                if self.busy && !now {
                    self.push(t("回合进行中 · 先 esc 中断再 /restart（或直接 /restart now）", "A turn is running · esc to interrupt it, then /restart — or just /restart now"), Tone::Error);
                } else if self.session_full.is_empty() {
                    self.push(
                        t(
                            "serve 还没就绪，没有可续的会话",
                            "serve is not up yet; there is no session to continue",
                        ),
                        Tone::Error,
                    );
                } else {
                    if self.busy {
                        // the same notify esc sends, so the model call stops now rather than
                        // running to the end of the round
                        serve.notify(json!({ "cmd": "interrupt" }));
                        self.note_interrupt_requested();
                        self.push(
                            t("↻ 已取消当前回合，正在重启 …（排队中的提示不会执行）", "↻ Cancelled the current round, restarting … (queued prompts will not run)"),
                            Tone::Warning,
                        );
                    }
                    self.request_restart();
                }
            }
            "/help" => {
                self.push(t("命令：", "commands:"), Tone::Selected);
                for (c, d) in slash_pairs() {
                    self.push(format!("  {c:<14} {d}"), Tone::Muted);
                }
                self.push(
                    t(
                        "  @path         把文件或目录清单附进下一条提示",
                        "  @path         inline a file or dir listing into the next prompt",
                    ),
                    Tone::Muted,
                );
                self.push(
                    t("  tab / ↑↓      补全 · ctrl+o 工具 · alt+s 发送 · esc 中断/清空/模式", "  tab / ↑↓      complete · ctrl+o tools · alt+s send · esc interrupt/clear/mode"),
                    Tone::Muted,
                );
            }
            "/clear" => {
                // Match mainstream coding CLIs: /clear starts a fresh context, not merely
                // hides the old transcript. switch_session/respawn_into creates the new
                // serve session and clears all visual and model-side run state.
                self.push(
                    t(
                        "↻ 新会话（已清空上下文）…",
                        "↻ new session (context cleared)…",
                    ),
                    Tone::Muted,
                );
                self.switch_session(None);
            }
            "/cut" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/cut <prompt>", "usage: /cut <prompt>"),
                        Tone::Muted,
                    );
                } else {
                    // the new session's serve is respawned below; the prompt goes out with its
                    // first `hello`, so it is the first turn of the session /clear just opened
                    self.cut_prompt = Some(rest.to_string());
                    self.push(
                        t(
                            "↻ 新会话（已清空上下文）…",
                            "↻ new session (context cleared)…",
                        ),
                        Tone::Muted,
                    );
                    self.switch_session(None);
                }
            }
            "/focus" => {
                self.focus = !self.focus;
                self.last_visual_total = 0;
                self.jump_to_bottom();
                self.push(
                    if self.focus {
                        t(
                            "focus 已开启 · 仅保留对话与错误",
                            "focus is on · only the conversation and errors are shown",
                        )
                    } else {
                        t(
                            "focus 已关闭 · 显示全部工具活动",
                            "focus is off · all tool activity is shown",
                        )
                    },
                    Tone::Muted,
                );
            }
            "/new" => {
                self.push(t("↻ 新会话 …", "↻ new session …"), Tone::Muted);
                self.switch_session(None);
            }
            "/sessions" => self.run_slash("/resume", serve),
            "/back" => self.navigate(false),
            "/forward" => self.navigate(true),
            "/rewind" => {
                let id = serve.command("timeline", vec![]);
                self.pending.push((id, Pending::Timeline));
            }
            "/undo" | "/redo" => {
                let id = serve.command(head.trim_start_matches('/'), vec![]);
                self.pending.push((
                    id,
                    if head == "/undo" {
                        Pending::Undo
                    } else {
                        Pending::Redo
                    },
                ));
            }
            "/fork" => {
                let name = rest.trim().to_string();
                let mut extra = vec![];
                if !name.is_empty() {
                    extra.push(("name", Value::String(name)));
                }
                let id = serve.command("fork", extra);
                self.pending.push((id, Pending::Fork));
            }
            "/send" => {
                let mut rest = rest.trim();
                let run = match rest.strip_prefix("--run") {
                    Some(r) if r.is_empty() || r.starts_with(char::is_whitespace) => {
                        rest = r.trim();
                        true
                    }
                    _ => false,
                };
                if rest.is_empty() {
                    // pick the target first; the message is typed after the id.
                    // only live windows: a closed session would just queue the mail
                    let id = serve.command("sessions", vec![("live", Value::Bool(true))]);
                    self.pending.push((id, Pending::Sessions));
                    self.session_pick = Some(PickerKind::SendTarget);
                } else {
                    let (session, text) =
                        rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                    if text.trim().is_empty() {
                        self.push(
                            t(
                                "用法：/send <会话> <消息>",
                                "usage: /send <session> <message>",
                            ),
                            Tone::Muted,
                        );
                    } else {
                        let mut extra = vec![
                            ("session", Value::String(session.into())),
                            ("text", Value::String(text.trim().into())),
                        ];
                        if run {
                            extra.push(("run", Value::Bool(true)));
                        }
                        let id = serve.command("send", extra);
                        self.pending.push((id, Pending::Send));
                        self.push(t("✉ 发送中 …", "✉ Sending …"), Tone::Muted);
                    }
                }
            }
            "/hygiene" => {
                let id = serve.command("hygiene", vec![]);
                self.pending.push((id, Pending::Hygiene));
            }
            "/storage" => {
                // the cleanup manager: a dry-run first, always — nothing is removed until a
                // row is picked in the panel
                let id = serve.command("cleanup_plan", vec![]);
                self.pending.push((id, Pending::StoragePlan));
            }
            "/autorun" => {
                let want = rest.trim();
                let mut extra = vec![];
                if !want.is_empty() {
                    extra.push(("policy", Value::String(want.into())));
                }
                let id = serve.command("autorun", extra);
                self.pending.push((id, Pending::Autorun));
            }
            "/orch" => {
                // one entry point for the collaboration family: bare (or Tab) picks a mode,
                // /orch <sub> … is exactly /<sub> … with the same arguments
                let rest = rest.trim();
                if rest.is_empty() {
                    self.open_orch_picker("");
                } else {
                    let (sub, more) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                    if matches!(sub, "share" | "send" | "takeover" | "fork") {
                        self.run_slash(&format!("/{sub} {more}").trim().to_string(), serve);
                    } else {
                        self.push(
                            t("用法：/orch <share|send|takeover|fork> … · 裸 /orch 或 /orch+Tab 选模式", "usage: /orch <share|send|takeover|fork> … · bare /orch or /orch+Tab picks a mode"),
                            Tone::Warning,
                        );
                    }
                }
            }
            "/share" | "/handoff" | "/takeover" => {
                let purpose = if head == "/takeover" {
                    PickerKind::TakeoverSource
                } else {
                    PickerKind::HandoffTarget
                };
                let mut rest = rest.trim().to_string();
                // flags may sit before or after the session: --full copies the transcript,
                // --run asks the target to auto-start (the Tab flow appends them after the id)
                let (mut full, mut run) = (false, false);
                if head != "/takeover" {
                    let kept: Vec<&str> = rest
                        .split_whitespace()
                        .filter(|w| match *w {
                            "--full" => {
                                full = true;
                                false
                            }
                            "--run" => {
                                run = true;
                                false
                            }
                            _ => true,
                        })
                        .collect();
                    rest = kept.join(" ");
                }
                self.transfer_full = full;
                self.transfer_run = run;
                // session ids are hex UUIDs, so "list"/"cancel" never collide with a prefix
                let (sub, sub_arg) = rest
                    .split_once(char::is_whitespace)
                    .unwrap_or((rest.as_str(), ""));
                if head != "/takeover" && sub == "list" {
                    let id = serve.command("handoff_list", vec![]);
                    self.pending.push((id, Pending::HandoffList));
                } else if head != "/takeover" && sub == "cancel" {
                    let q = sub_arg.trim();
                    if q.is_empty() {
                        self.push(
                            t(
                                "用法：/share cancel <queue id> · /share list 查看",
                                "usage: /share cancel <queue id> · /share list to see them",
                            ),
                            Tone::Warning,
                        );
                    } else {
                        let id = serve
                            .command("handoff_cancel", vec![("queueId", Value::String(q.into()))]);
                        self.pending.push((id, Pending::HandoffCancel));
                    }
                } else if rest.is_empty() {
                    // no id: list the LIVE windows (the ids they display), not resumable history
                    let id = serve.command("sessions", vec![("live", Value::Bool(true))]);
                    self.pending.push((id, Pending::Sessions));
                    self.session_pick = Some(purpose);
                } else {
                    let (session, note) = rest
                        .split_once(char::is_whitespace)
                        .unwrap_or((rest.as_str(), ""));
                    self.transfer_full = false;
                    self.transfer_run = false;
                    self.send_transfer(purpose, session, note.trim(), full, run, serve);
                }
            }
            "/branch" => {
                let id = serve.command("branch", vec![]);
                self.pending.push((id, Pending::Branch));
            }
            "/tree" => {
                let id = serve.command("tree", vec![]);
                self.pending.push((id, Pending::Tree));
            }
            "/context" => {
                let id = serve.command("context", vec![]);
                self.pending.push((id, Pending::Context));
            }
            "/history" => self.open_history(),
            "/problems" => {
                // the list of what language servers report for the files tango edited
                self.problems_manage = !self.problems_manage;
                self.problems_sel = 0;
                if self.problems_manage {
                    self.close_other_managers(Manager::Problems);
                } else {
                    self.problems_rows.clear();
                    self.problems_fill_buttons.clear();
                }
            }
            "/todo" => {
                // `/todo <text>` adds a note and shows the whole list; bare toggles it;
                // `/todo <number>` goes and does that one; show/hide keep the panel up
                let note = rest.trim();
                if note.eq_ignore_ascii_case("show") {
                    self.todo_persist = true;
                    self.save_panel_flag(true);
                    let id = serve.command("someday", vec![("text", Value::String(String::new()))]);
                    self.pending.push((id, Pending::Someday));
                    self.push(
                        t(
                            "待办和备查会一直显示在输入框上方 · /todo hide 关掉",
                            "To-dos and kept notes stay above the input · /todo hide closes it",
                        ),
                        Tone::Success,
                    );
                } else if note.eq_ignore_ascii_case("hide") {
                    self.todo_persist = false;
                    self.save_panel_flag(false);
                    self.push(
                        t("已停止常驻显示", "the standing panel is off"),
                        Tone::Muted,
                    );
                } else if note.eq_ignore_ascii_case("clear") || note == "清空" {
                    let n = self.todos.len();
                    if n == 0 {
                        self.push(
                            t("待办已经是空的", "the to-do list is already empty"),
                            Tone::Muted,
                        );
                        self.todo_clear_armed = 0;
                    } else if self.todo_clear_armed == n {
                        // second press, list unchanged: clear every row and the saved notes with it
                        let notes = self
                            .todos
                            .iter()
                            .filter(|t| matches!(t.kind, TodoKind::Note { .. }))
                            .count();
                        self.todos.clear();
                        self.todo_clear_armed = 0;
                        self.todo_sel = 0;
                        self.save_notes();
                        self.todo_manage = false;
                        self.todo_buttons.clear();
                        self.push(
                            tr!("🧹 已清空 {n} 条待办（其中 {notes} 条笔记已从文件移除）"
                                | "🧹 Cleared {n} to-dos ({notes} notes removed from the file)"),
                            Tone::Success,
                        );
                    } else {
                        self.todo_clear_armed = n;
                        let notes = self
                            .todos
                            .iter()
                            .filter(|t| matches!(t.kind, TodoKind::Note { .. }))
                            .count();
                        let asks = self
                            .todos
                            .iter()
                            .filter(|t| matches!(t.kind, TodoKind::Choice { .. }))
                            .count();
                        let sugg = self
                            .todos
                            .iter()
                            .filter(|t| matches!(t.kind, TodoKind::Suggest { .. }))
                            .count();
                        self.push(
                            tr!("⚠ 将清空全部 {n} 条待办（{notes} 条你自己的笔记 · {asks} 个待答问题 · {sugg} 条建议），笔记会同时从 todos.json 删掉 · 再发一次 /todo clear 执行" | "⚠ This clears all {n} to-dos ({notes} of your own notes · {asks} pending asks · {sugg} suggestions), and the notes go with it from todos.json · send /todo clear again to do it", notes = notes, asks = asks, sugg = sugg),
                            Tone::Warning,
                        );
                    }
                } else if note.eq_ignore_ascii_case("update") || note == "更新" {
                    self.todo_update(serve);
                } else if note.eq_ignore_ascii_case("rm") || note == "删除" {
                    // bare `rm` with no number: a usage line, not a to-do called "rm". (The
                    // space-taking form below cannot catch it, and falling through would add
                    // the word itself as a note.)
                    let n = self.todos.len();
                    self.push(
                        tr!("用法：/todo rm <编号>（当前 {n} 条）· /todo 查看"
                            | "Usage: /todo rm <number> ({n} on the list) · /todo shows them"),
                        Tone::Warning,
                    );
                } else if let Some(num) = note
                    .strip_prefix("rm ")
                    .or_else(|| note.strip_prefix("RM "))
                    .or_else(|| note.strip_prefix("删除 "))
                {
                    // `/todo rm <num>` drops that row, whatever kind it is — the other actions
                    // *use* a row (work it, answer it, expand it), so removing one had no way in
                    // short of marking a note done.
                    match num.trim().parse::<usize>() {
                        Ok(idx) if idx >= 1 && idx <= self.todos.len() => {
                            let head = self.todo_head(idx - 1);
                            self.todos.remove(idx - 1);
                            // the notes are the persisted half; the rest live only in this session
                            self.save_notes();
                            self.todo_sel = self.todo_sel.min(self.todos.len().saturating_sub(1));
                            self.push(
                                tr!("已移出待办：{head}" | "Removed from the to-do list: {head}"),
                                Tone::Muted,
                            );
                        }
                        _ => {
                            let n = self.todos.len();
                            self.push(
                                tr!("用法：/todo rm <编号>（当前 {n} 条）· /todo 查看" | "Usage: /todo rm <number> ({n} on the list) · /todo shows them"),
                                Tone::Warning,
                            );
                        }
                    }
                } else if let Some(number) = note
                    .split_whitespace()
                    .next()
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()) || s.parse::<usize>().is_ok())
                {
                    let n = self.todos.len();
                    if let Ok(idx @ 1..) = number.parse::<usize>()
                        && idx <= n
                    {
                        self.todo_sel = idx - 1;
                        let act = self.todo_primary(idx - 1);
                        self.todo_action_with_supplement(
                            serve,
                            act,
                            note[number.len()..].trim_start(),
                        );
                    } else {
                        self.push(
                            tr!("待办里没有第 {number} 条（当前 {n} 条）· /todo 查看"
                                | "no to-do number {number} ({n} on the list) · /todo shows them"),
                            Tone::Warning,
                        );
                    }
                } else if !note.is_empty() {
                    if let Some(i) = self.todos.iter().position(
                        |t| matches!(&t.kind, TodoKind::Note { text, done: false } if text == note),
                    ) {
                        self.push(
                            tr!("已在待办里：{note}" | "Already on the to-do list: {note}"),
                            Tone::Muted,
                        );
                        self.todo_sel = i;
                    } else {
                        self.todos
                            .insert(note_slot(&self.todos), TodoItem::note(note));
                        self.todo_sel = note_slot(&self.todos) - 1;
                        self.save_notes();
                        self.push(tr!("已记下：{note}" | "Noted: {note}"), Tone::Success);
                    }
                    // recording is not managing: the note goes on the standing list and the
                    // prompt stays yours — /todo (bare) is how you open the manager
                    self.maybe_announce_panel();
                } else if !self.todo_manage
                    && self.todos.is_empty()
                    && self.someday_items.is_empty()
                {
                    self.push(
                        t(
                            "暂无待办或备查 · /todo <内容> 记一条",
                            "No to-dos or kept ideas · /todo <text> adds one",
                        ),
                        Tone::Muted,
                    );
                } else {
                    self.todo_manage = !self.todo_manage;
                    if self.todo_manage {
                        self.close_other_managers(Manager::Todo);
                    }
                    // opening lands where you left it (the newest note, usually), not at the top
                    self.todo_sel = self.todo_sel.min(self.todos.len().saturating_sub(1));
                    if !self.todo_manage {
                        self.todo_buttons.clear();
                    }
                }
            }
            "/queue" => {
                let arg = rest.trim();
                if arg == "clear" {
                    let n = self.local_queue.len();
                    self.local_queue.clear();
                    self.push(
                        tr!("已清空 {n} 条排队提示" | "Cleared {n} queued prompts"),
                        Tone::Muted,
                    );
                } else if let Some(num) = arg.strip_prefix("rm ") {
                    match num.trim().parse::<usize>() {
                        Ok(idx) if idx >= 1 && idx <= self.local_queue.len() => {
                            let removed = self.local_queue.remove(idx - 1);
                            let head: String = removed
                                .text
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(40)
                                .collect();
                            self.push(
                                tr!("已移除排队 #{idx}：{head}" | "Removed queued #{idx}: {head}"),
                                Tone::Muted,
                            );
                        }
                        _ => self.push(
                            t(
                                "用法：/queue rm <编号>（/queue 里看编号）",
                                "usage: /queue rm <number> (the numbers are listed in /queue)",
                            ),
                            Tone::Muted,
                        ),
                    }
                } else if arg.starts_with("auto") {
                    match rest.trim().strip_prefix("auto").unwrap_or("").trim() {
                        "append" => {
                            self.queue_auto_append = true;
                            self.push(
                                t("queue auto append 已开启：忙碌时回车会停下当前模型调用，并立刻接着处理这句", "queue auto append is on: Enter while busy stops the model call and continues with your words"),
                                Tone::Success,
                            );
                        }
                        "off" | "queue" => {
                            self.queue_auto_append = false;
                            self.push(
                                t(
                                    "queue auto append 已关闭：忙碌时回车恢复排队",
                                    "queue auto append is off: Enter while busy queues again",
                                ),
                                Tone::Muted,
                            );
                        }
                        "" => {
                            let state = if self.queue_auto_append {
                                t("append（并入当前回合）", "append (add to the current turn)")
                            } else {
                                t("queue（排队）", "queue")
                            };
                            self.push(
                                tr!(
                                    "忙碌时回车当前行为：{state} · /queue auto append 开启 · /queue auto off 关闭" | "Enter while busy currently does: {state} · /queue auto append turns it on · /queue auto off turns it off"
                                ),
                                Tone::Muted,
                            );
                        }
                        other => self.push(
                            tr!("用法：/queue auto append|off（收到 {other}）"
                                | "usage: /queue auto append|off (got {other})"),
                            Tone::Muted,
                        ),
                    }
                } else if arg == "all" {
                    self.queue_supplement_all(serve);
                } else if arg.is_empty() {
                    self.queue_manage = !self.queue_manage;
                    self.queue_sel = 0;
                    if self.queue_manage {
                        self.close_other_managers(Manager::Queue);
                    } else {
                        self.queue_buttons.clear();
                    }
                } else {
                    self.push(
                        t("用法：/queue · /queue rm <n> · /queue all（全部并入当前） · /queue clear · /queue auto append|off", "usage: /queue · /queue rm <n> · /queue all (add every queued prompt to the current turn) · /queue clear · /queue auto append|off"),
                        Tone::Muted,
                    );
                }
            }
            "/config" => {
                let id = serve.command("config_show", vec![]);
                self.pending.push((id, Pending::ConfigShow));
            }
            "/keymap" => {
                let mut text = t(
                    "当前按键映射（config.json 的 keys 可自定义）：\n\n",
                    "Current key bindings (config.json's keys can change them):\n\n",
                )
                .to_string();
                for (name, key) in self.keys.summary() {
                    text.push_str(&format!("  {name:<14} {key}\n"));
                }
                self.viewer = Some(Viewer::read_only(t("按键映射", "Key bindings"), text));
            }
            "/init" => {
                let force = rest.split_whitespace().any(|p| p == "--force");
                let mut extra = vec![];
                if force {
                    extra.push(("force", Value::Bool(true)));
                }
                let id = serve.command("init", extra);
                self.pending.push((id, Pending::Init));
            }
            "/doctor" => {
                let id = serve.command("doctor", vec![]);
                self.pending.push((id, Pending::Doctor));
            }
            "/snapshot" => {
                // /snapshot [size | prune [7d | <N>d | all | <id>]] — bare /snapshot is size
                let lower = rest.to_lowercase();
                let parsed = if rest.is_empty() || lower == "size" {
                    Some(("size", ""))
                } else if lower == "prune" {
                    Some(("prune", ""))
                } else {
                    lower.strip_prefix("prune ").map(|a| ("prune", a.trim()))
                };
                match parsed {
                    Some((action, arg)) => {
                        let id = serve.command(
                            "snapshot",
                            vec![
                                ("action", Value::String(action.to_string())),
                                ("arg", Value::String(arg.to_string())),
                            ],
                        );
                        self.pending.push((id, Pending::Snapshot));
                    }
                    None => self.push(
                        t(
                            "/snapshot [size|prune [7d|<N>d|all|<id>]] · 裸 /snapshot 看大小",
                            "/snapshot [size|prune [7d|<N>d|all|<id>]] · bare /snapshot shows sizes",
                        ),
                        Tone::Error,
                    ),
                }
            }
            "/debug-zip" | "/feedback" => {
                let id = serve.command("debug_zip", vec![]);
                self.pending.push((id, Pending::DebugZip));
            }
            "/usage" | "/stats" => {
                let id = serve.command("usage", vec![]);
                self.pending.push((id, Pending::Usage));
            }
            "/insights" => {
                let id = serve.command("insights", vec![]);
                self.pending.push((id, Pending::Insights));
            }
            "/version" => {
                let id = serve.command("version", vec![]);
                self.pending.push((id, Pending::Version));
            }
            "/next" => {
                self.commit_prompt(serve, NEXT_PROMPT, Some("/next".into()));
            }
            "/commit" => {
                if rest.trim().is_empty() {
                    // bare: the model summarizes the work and writes the message
                    self.commit_prompt(serve, COMMIT_PROMPT, Some("/commit".into()));
                } else {
                    // a typed message is the user's own wording: instant git plumbing, no turn
                    let id = serve.command(
                        "git_commit",
                        vec![("message", Value::String(rest.trim().into()))],
                    );
                    self.pending.push((id, Pending::GitCommit));
                    self.push(
                        t("⎇ git commit 提交中 …", "⎇ git commit running …"),
                        Tone::Muted,
                    );
                }
            }
            "/pwd" => {
                let id = serve.command("pwd", vec![]);
                self.pending.push((id, Pending::Pwd));
            }
            "/cd" => {
                if rest.is_empty() {
                    let id = serve.command("cwds", vec![]);
                    self.pending.push((id, Pending::Cwds));
                } else {
                    self.cd_to(rest.trim(), serve);
                }
            }
            "/add_dir" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/add_dir <dir>", "usage: /add_dir <dir>"),
                        Tone::Muted,
                    );
                } else {
                    let id =
                        serve.command("add_dir", vec![("dir", Value::String(rest.trim().into()))]);
                    self.pending.push((id, Pending::AddDir));
                }
            }
            "/effort" => {
                let arg = rest.trim();
                if arg.is_empty() {
                    let id = serve.command("status", vec![]);
                    self.pending.push((id, Pending::Effort));
                } else {
                    let id =
                        serve.command("set_effort", vec![("level", Value::String(arg.into()))]);
                    self.pending.push((id, Pending::Effort));
                }
            }
            "/bg" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/bg <任务描述>", "usage: /bg <what to do>"),
                        Tone::Muted,
                    );
                } else {
                    let long = rest.starts_with("--long");
                    let prompt = if long {
                        rest.trim_start_matches("--long").trim()
                    } else {
                        rest.trim()
                    };
                    let mut extra = vec![("prompt", Value::String(prompt.into()))];
                    if long {
                        extra.push(("long", Value::Bool(true)));
                    }
                    let id = serve.command("bg", extra);
                    self.pending.push((id, Pending::Bg));
                }
            }
            "/agents" => {
                if rest.is_empty() {
                    let id = serve.command("agents_show", vec![]);
                    self.pending.push((id, Pending::AgentsShow));
                } else if let Some((role, model)) = rest.split_once(' ') {
                    let id = serve.command(
                        "agents_set",
                        vec![
                            ("role", Value::String(role.trim().into())),
                            ("model", Value::String(model.trim().into())),
                        ],
                    );
                    self.pending.push((id, Pending::AgentsSet));
                } else {
                    self.push(
                        t(
                            "用法：/agents [driver|subagent|longContext|plan] <model>",
                            "usage: /agents [driver|subagent|longContext|plan] <model>",
                        ),
                        Tone::Muted,
                    );
                }
            }
            "/subagent" | "/subtask" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/subagent <小任务描述> · 完成后摘要自动写回", "usage: /subagent <the small task> · a summary is written back when it is done"),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("subtask", vec![("prompt", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Subtask));
                }
            }
            "/plugins" => {
                let id = serve.command("plugins_list", vec![]);
                self.pending.push((id, Pending::PluginsList));
            }
            "/mcp" => {
                // `/mcp add <name>`: a catalog server into the global config
                if let Some(name) = rest.trim().strip_prefix("add ") {
                    let id =
                        serve.command("mcp_add", vec![("name", Value::String(name.trim().into()))]);
                    self.pending.push((id, Pending::McpAdd));
                } else if rest.trim() == "add" {
                    self.push(
                        t(
                            "用法：/mcp add <名字>（/mcp 里列出可添加的）",
                            "usage: /mcp add <name> (/mcp lists the ones that can be added)",
                        ),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("mcp_list", vec![]);
                    self.pending.push((id, Pending::McpList));
                }
            }
            "/tasks" => {
                // the unified Background Center: this request's own reply opens the manager
                self.request_background_list(serve, true);
            }
            "/stop" => {
                if rest.is_empty() {
                    self.push(
                        t(
                            "用法：/stop <任务id或名字>（/tasks 里看）",
                            "usage: /stop <task id or name> (see /tasks)",
                        ),
                        Tone::Muted,
                    );
                } else {
                    let arg = rest.trim();
                    // resolve through the SAME item model the panel stops from, so
                    // /stop <id or uid> and the panel's 停止 agree; a display id several
                    // rows share stops the running one, or nothing at all when that is
                    // ambiguous; an id the list has not cached yet keeps the registry
                    // stop (what `tango bg` tasks answer to)
                    match self.background_stop_target(arg) {
                        BgStopTarget::Uid(uid) => {
                            let id = serve.command(
                                "background_stop",
                                vec![("uid", Value::String(uid))],
                            );
                            self.pending.push((id, Pending::BackgroundStop));
                        }
                        BgStopTarget::Ambiguous => {
                            // the panel's rows show status/kind/title, never a uid:
                            // point at the actionable way out — select the row, stop it
                            self.push(
                                tr!(
                                    "id {arg} 不唯一 · 在 /tasks 面板选中目标行按 s 停止"
                                        | "id {arg} is ambiguous · select the target row in the /tasks panel and press s to stop",
                                    arg = arg
                                ),
                                Tone::Muted,
                            );
                        }
                        BgStopTarget::NoRunning => {
                            // several finished rows share the id: there is nothing running
                            // to stop, so do not point at the panel's stop key (it is inert
                            // on finished rows)
                            self.push(
                                tr!(
                                    "id {arg} 没有运行中的匹配项 · 无需停止"
                                        | "no running item matches id {arg} · nothing to stop",
                                    arg = arg
                                ),
                                Tone::Muted,
                            );
                        }
                        BgStopTarget::Uncached => {
                            let id = serve.command(
                                "stop_task",
                                // the task id rides under "task": "id" is the request's own, which the reply carries back
                                vec![("task", Value::String(arg.into()))],
                            );
                            self.pending.push((id, Pending::StopTask));
                        }
                    }
                }
            }
            "/worktree" => {
                let arg = rest.trim();
                // a bare subcommand is a typo in progress, not "list everything":
                // say what's missing instead of popping the worktree picker
                if matches!(arg, "new" | "rm" | "remove" | "merge") {
                    let what = match arg {
                        "new" => t("new <名字>", "new <name>"),
                        "merge" => t(
                            "merge <名字>（主工作区需干净）",
                            "merge <name> (the main worktree must be clean)",
                        ),
                        _ => t("rm <名字>", "rm <name>"),
                    };
                    self.push(
                        tr!("用法：/worktree {what} · /worktree 看列表"
                            | "usage: /worktree {what} · bare /worktree lists them"),
                        Tone::Muted,
                    );
                } else if let Some(name) = arg.strip_prefix("new ") {
                    let id = serve.command(
                        "worktree_create",
                        vec![("name", Value::String(name.trim().into()))],
                    );
                    self.pending.push((id, Pending::Worktree));
                } else if let Some(name) = arg
                    .strip_prefix("rm ")
                    .or_else(|| arg.strip_prefix("remove "))
                {
                    let id = serve.command(
                        "worktree_remove",
                        vec![("name", Value::String(name.trim().into()))],
                    );
                    self.pending.push((id, Pending::Worktree));
                } else if let Some(name) = arg.strip_prefix("merge ") {
                    let id = serve.command(
                        "worktree_merge",
                        vec![("name", Value::String(name.trim().into()))],
                    );
                    self.pending.push((id, Pending::Worktree));
                } else {
                    let id = serve.command("worktree_list", vec![]);
                    self.pending.push((id, Pending::Worktree));
                }
            }
            "/loop" => {
                if rest.trim() == "off" {
                    let id = serve.command("loop", vec![("off", Value::Bool(true))]);
                    self.pending.push((id, Pending::Loop));
                } else if let Some((interval, prompt)) = rest.split_once(' ') {
                    let secs = match interval.trim().chars().last() {
                        Some('m') => interval
                            .trim()
                            .trim_end_matches('m')
                            .parse::<f64>()
                            .map(|n| n * 60.0)
                            .ok(),
                        Some('h') => interval
                            .trim()
                            .trim_end_matches('h')
                            .parse::<f64>()
                            .map(|n| n * 3600.0)
                            .ok(),
                        Some('s') => interval.trim().trim_end_matches('s').parse::<f64>().ok(),
                        _ => interval.trim().parse::<f64>().ok(),
                    };
                    match secs {
                        Some(secs) if secs >= 10.0 && !prompt.trim().is_empty() => {
                            let id = serve.command(
                                "loop",
                                vec![
                                    ("everySec", Value::from(secs as u64)),
                                    ("prompt", Value::String(prompt.trim().into())),
                                ],
                            );
                            self.pending.push((id, Pending::Loop));
                        }
                        _ => self.push(
                            t("用法：/loop <10s|5m|1h> <prompt> · 间隔下限 10 秒", "usage: /loop <10s|5m|1h> <prompt> · the interval is at least 10 seconds"),
                            Tone::Muted,
                        ),
                    }
                } else {
                    self.push(
                        t(
                            "用法：/loop <10s|5m|1h> <prompt> · /loop off",
                            "usage: /loop <10s|5m|1h> <prompt> · /loop off",
                        ),
                        Tone::Muted,
                    );
                }
            }
            "/goal" => {
                let arg = rest.trim();
                let id = serve.command("goal", vec![("text", Value::String(arg.into()))]);
                // bare /goal shows it, off/pause/resume/max N adjust it; only a new goal starts work
                let sub = arg.is_empty()
                    || matches!(arg, "off" | "pause" | "resume")
                    || arg
                        .strip_prefix("max ")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
                self.pending
                    .push((id, if sub { Pending::Goal } else { Pending::GoalSet }));
            }
            "/skills" => {
                let id = serve.command("skills", vec![]);
                self.pending.push((id, Pending::Skills));
            }
            "/memory" => {
                let id = serve.command("memory", vec![]);
                self.pending.push((id, Pending::Memory));
            }
            "/remember" => {
                if rest.is_empty() {
                    self.push(
                        t(
                            "用法：/remember <一句话>",
                            "usage: /remember <one sentence>",
                        ),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("remember", vec![("text", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Remember));
                }
            }
            // preset prompts (grok's /commit-push, /commit-pr): the model runs git with its
            // usual tools, so the permission mode still gates `git push`
            "/commit-push" => {
                self.commit_prompt(serve, COMMIT_PUSH_PROMPT, Some("/commit-push".into()))
            }
            "/commit-push-test" => self.commit_prompt(
                serve,
                COMMIT_PUSH_TEST_PROMPT,
                Some("/commit-push-test".into()),
            ),
            "/test" => self.commit_prompt(serve, TEST_PROMPT, Some("/test".into())),
            "/commit-pr" => self.commit_prompt(serve, COMMIT_PR_PROMPT, Some("/commit-pr".into())),
            "/review" | "/security-review" => {
                let cmd = if head == "/review" {
                    "review"
                } else {
                    "security_review"
                };
                let id = serve.command(cmd, vec![]);
                // the result lands like a prompt result: same busy lifecycle
                self.prompt_id = id;
                self.busy = true;
                self.push(t("评审进行中 …", "Reviewing …"), Tone::Muted);
            }
            "/plan" => {
                let on = !self.plan_mode;
                let id = serve.command("set_plan", vec![("on", Value::Bool(on))]);
                self.pending.push((id, Pending::Plan));
            }
            "/discuss" => {
                let topic = rest.trim();
                if topic.eq_ignore_ascii_case("off") || topic == "退出" {
                    let id = serve.command("discuss", vec![("on", Value::String("off".into()))]);
                    self.pending.push((id, Pending::Discuss));
                } else if topic.is_empty() {
                    // the invitation and the half-typed command: the topic is what comes next
                    self.discuss_prefill();
                } else {
                    // the first word may name the model to talk with; serve owns that call
                    // (it has the catalog), so the topic is submitted only once it agrees
                    let id = serve.command(
                        "discuss",
                        vec![
                            ("on", Value::String("on".into())),
                            ("text", Value::String(topic.to_string())),
                        ],
                    );
                    self.discuss_draft = Some(topic.to_string());
                    self.pending.push((id, Pending::Discuss));
                }
            }
            "/flow" => {
                let want = rest.trim();
                if want == "review" {
                    let id = serve.command("flow_review", vec![]);
                    // the reviewer can think for minutes: same busy lifecycle as /review
                    self.prompt_id = id;
                    self.busy = true;
                } else if !matches!(
                    want,
                    "" | "on" | "off" | "auto" | "auto effort" | "auto model"
                ) {
                    self.push(
                        t(
                            "用法：/flow [on|off|auto|auto effort|auto model|review]",
                            "usage: /flow [on|off|auto|auto effort|auto model|review]",
                        ),
                        Tone::Muted,
                    );
                } else {
                    let mut extra = vec![];
                    if !want.is_empty() {
                        extra.push(("on", Value::String(want.into())));
                    }
                    let id = serve.command("flow", extra);
                    self.pending.push((id, Pending::Flow));
                }
            }
            "/permissions" => {
                let arg = rest.trim();
                // `add global <rule>` / `rm global <rule>`: ~/.tango/config.json, every project
                let scope = |action: &str| -> Option<(bool, &str)> {
                    let rest = arg.strip_prefix(action)?.trim_start();
                    match rest.strip_prefix("global ") {
                        Some(rule) => Some((true, rule.trim())),
                        None => Some((false, rest)),
                    }
                };
                let kv = |rule: &str, global: bool| {
                    let mut kv = vec![("rule", Value::String(rule.into()))];
                    if global {
                        kv.push(("scope", Value::String("global".into())));
                    }
                    kv
                };
                if let Some((global, rule)) = scope("add ") {
                    let id = serve.command("permissions_add", kv(rule, global));
                    self.pending.push((id, Pending::PermissionsAdd));
                } else if let Some((global, rule)) = scope("rm ").or_else(|| scope("remove ")) {
                    let id = serve.command("permissions_remove", kv(rule, global));
                    self.pending.push((id, Pending::PermissionsRemove));
                } else {
                    let id = serve.command("permissions_list", vec![]);
                    self.pending.push((id, Pending::PermissionsList));
                }
            }
            "/import" => {
                let mut parts = rest.split_whitespace();
                match parts.next() {
                    Some(source @ ("claude-code" | "grok" | "codex")) => {
                        let mut extra = vec![("source", Value::String(source.into()))];
                        // codex only: optional config.toml path (default ~/.codex/config.toml)
                        if let (Some(path), "codex") = (parts.next(), source) {
                            extra.push(("path", Value::String(path.into())));
                        }
                        let id = serve.command("import", extra);
                        self.pending.push((id, Pending::Import));
                    }
                    _ => self.push(
                        t(
                            "用法：/import claude-code|grok|codex [config.toml]",
                            "usage: /import claude-code|grok|codex [config.toml]",
                        ),
                        Tone::Muted,
                    ),
                }
            }
            "/preset" => {
                let arg = rest.trim();
                if rest.trim() == "save" || rest.trim() == "save " {
                    self.push(
                        t(
                            "用法：/preset save <name>（保存当前输入框内容）",
                            "usage: /preset save <name> (saves what is in the input box)",
                        ),
                        Tone::Muted,
                    );
                } else if let Some(name) = arg.strip_prefix("save ") {
                    let text: String = self.input.iter().collect();
                    if text.trim().is_empty() {
                        self.push(t("输入框为空 — 先写好再 /preset save", "The input box is empty — write the template first, then /preset save"), Tone::Muted);
                    } else {
                        let id = serve.command(
                            "preset_save",
                            vec![
                                ("name", Value::String(name.trim().into())),
                                ("text", Value::String(text)),
                            ],
                        );
                        self.pending.push((id, Pending::PresetSave));
                        self.input.clear();
                        self.cursor = 0;
                    }
                } else if arg.is_empty() {
                    let id = serve.command("preset_list", vec![]);
                    self.pending.push((id, Pending::PresetList));
                } else {
                    let id = serve.command("preset_get", vec![("name", Value::String(arg.into()))]);
                    self.pending.push((id, Pending::PresetGet));
                }
            }
            "/statusline" => {
                if rest.is_empty() {
                    let cur = self.statusline.clone().unwrap_or_else(|| "（默认）".into());
                    self.push(
                        tr!(
                            "当前状态栏模板：{cur}\n可用占位符：{{model}} {{mode}} {{cost}} {{cny}} {{session}} {{tokens}} {{ctx}} {{pct}} {{work}} {{tps}} · /statusline off 恢复默认" | "Current status-bar template: {cur}\nPlaceholders: {{model}} {{mode}} {{cost}} {{cny}} {{session}} {{tokens}} {{ctx}} {{pct}} {{work}} {{tps}} · /statusline off restores the default"
                        ),
                        Tone::Muted,
                    );
                } else if rest.trim() == "off" {
                    let id = serve.command("set_statusline", vec![("template", Value::Null)]);
                    self.pending.push((id, Pending::Statusline));
                } else {
                    let id = serve.command(
                        "set_statusline",
                        vec![("template", Value::String(rest.trim().into()))],
                    );
                    self.pending.push((id, Pending::Statusline));
                }
            }
            "/autocompact" => {
                if rest.is_empty() {
                    let id = serve.command("status", vec![]);
                    self.pending.push((id, Pending::AutocompactShow));
                } else {
                    let id = serve.command(
                        "set_autocompact",
                        vec![("value", Value::String(rest.trim().into()))],
                    );
                    self.pending.push((id, Pending::AutocompactSet));
                }
            }
            "/timestamps" => {
                self.timestamps = !self.timestamps;
                self.push(
                    tr!(
                        "时间戳 {}" | "Timestamps {}",
                        if self.timestamps {
                            t("开", "on")
                        } else {
                            t("关", "off")
                        }
                    ),
                    Tone::Muted,
                );
            }
            "/density" => {
                let arg = rest.trim();
                self.density = if arg == "0" || arg == "1" || arg == "2" {
                    arg.parse().unwrap_or(1)
                } else {
                    (self.density + 1) % 3
                };
                let name = match self.density {
                    0 => t("0 紧凑（仅工具名）", "0 compact (tool names only)"),
                    2 => t(
                        "2 完整（成功工具也显示输出）",
                        "2 full (successful tools show their output too)",
                    ),
                    _ => t(
                        "1 默认（每次调用一行，出错的也是）",
                        "1 default (one line per call; failures too)",
                    ),
                };
                self.push(
                    tr!("工具详情密度 → {name}" | "Tool detail → {name}"),
                    Tone::Muted,
                );
            }
            "/find" => {
                if rest.is_empty() {
                    self.push(t("用法：/find <text>", "usage: /find <text>"), Tone::Muted);
                } else {
                    let id = serve.command("find", vec![("text", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Find));
                }
            }
            "/export" => {
                let format = if rest.trim() == "html" { "html" } else { "md" };
                let id = serve.command("export", vec![("format", Value::String(format.into()))]);
                self.pending.push((id, Pending::Export));
            }
            "/transcript" => {
                let id = serve.command("transcript", vec![]);
                self.pending.push((id, Pending::Transcript));
            }
            "/editlast" => {
                // same two-press rule as alt+e: the rewind is code-destructive
                if self.editlast_armed {
                    self.editlast_armed = false;
                    let id = serve.command("editlast", vec![]);
                    self.pending.push((id, Pending::EditLast));
                    self.push(
                        t(
                            "⟲ 打断并回滚上一句中 …",
                            "⟲ Interrupting and rewinding to before your last prompt …",
                        ),
                        Tone::Muted,
                    );
                } else {
                    self.editlast_armed = true;
                    self.push(
                        t("⚠ 将打断当前回合并回滚对话与代码到上一句之前 · 再按 alt+e 或 /editlast 执行 · esc 取消", "⚠ Interrupts the current turn and rewinds the conversation and the code to before your last prompt · alt+e or /editlast again to do it · esc cancels")
                            .to_string(),
                        Tone::Warning,
                    );
                }
            }
            "/login" => {
                let provider = rest.trim();
                let who = if provider.is_empty() {
                    "grok"
                } else {
                    provider
                };
                self.push(tr!("登录 {who}：浏览器里完成，这里会显示结果（/logout 退出）" | "Logging in to {who}: finish it in the browser; the result shows here (/logout leaves)"), Tone::Muted);
                let id = serve.command(
                    "login",
                    if provider.is_empty() {
                        vec![]
                    } else {
                        vec![("provider", Value::String(provider.to_string()))]
                    },
                );
                self.pending.push((id, Pending::Login));
            }
            "/logout" => {
                let id = serve.command(
                    "logout",
                    vec![(
                        "provider",
                        Value::String(if rest.trim().is_empty() {
                            "grok".into()
                        } else {
                            rest.trim().into()
                        }),
                    )],
                );
                self.pending.push((id, Pending::Login));
            }
            "/secret" => {
                let name = rest.trim();
                if name.is_empty() {
                    let names: Vec<String> = tango_core::env_file::env_file_values()
                        .keys()
                        .cloned()
                        .collect();
                    let msg = if names.is_empty() {
                        t(
                            "~/.tango/env 里还没有变量 · /secret <变量名> 用掩码输入设置（例如 LOCAL_192_168_1_20_11434_API_KEY）",
                            "No variables in ~/.tango/env yet · /secret <VAR> sets one with masked input (e.g. LOCAL_192_168_1_20_11434_API_KEY)",
                        )
                        .to_string()
                    } else {
                        tr!(
                            "~/.tango/env 里的变量（值不显示）：{} · /secret <变量名> 设置或更新" |
                            "Variables in ~/.tango/env (values hidden): {} · /secret <VAR> sets or replaces one",
                            names.join(" · ")
                        )
                    };
                    self.push(msg, Tone::Muted);
                } else if !tango_core::env_file::is_valid_env_name(name) {
                    self.push(
                        tr!(
                            "/secret：变量名 {} 无效 — 只能用字母、数字、下划线，且不以数字开头" |
                            "/secret: {} is not a valid variable name — use letters, digits and _, not starting with a digit",
                            name
                        ),
                        Tone::Error,
                    );
                } else {
                    self.secret = Some(SecretPrompt {
                        request: None,
                        name: name.to_string(),
                        prompt: t(
                            "输入这个变量的值（掩码输入，不回显）",
                            "Type the value for this variable (masked, not echoed)",
                        )
                        .to_string(),
                        value: String::new(),
                    });
                    self.ime_for_dialog();
                }
            }
            "/someday" => {
                // kept for reference only: never in the context, never picked up by the model
                let id =
                    serve.command("someday", vec![("text", Value::String(rest.trim().into()))]);
                self.pending.push((id, Pending::Someday));
            }
            "/alias" => {
                // /alias <alias> [session] sets it, /alias - [session] clears it, /alias shows it
                let mut parts = rest.split_whitespace();
                let first = parts.next().unwrap_or("").to_string();
                let target = parts.next().map(String::from);
                let shown = if self.session_alias.is_empty() {
                    if self.session_name.is_empty() {
                        self.session.clone()
                    } else {
                        self.session_name.clone()
                    }
                } else {
                    self.session_alias.clone()
                };
                if first.is_empty() {
                    let cur = if self.session_alias.is_empty() {
                        tr!("无" | "none")
                    } else {
                        self.session_alias.clone()
                    };
                    self.push(
                        tr!("当前会话：{shown} · 别名：{cur} · /alias <别名> [<会话 id>] 设置 · /alias - [<会话 id>] 清除" | "Current session: {shown} · alias: {cur} · /alias <alias> [<session id>] sets it · /alias - [<session id>] clears it"),
                        Tone::Muted,
                    );
                } else {
                    let (alias, target) = if first == "-" {
                        (String::new(), target)
                    } else {
                        (first, target)
                    };
                    let mut kv = vec![("alias", Value::String(alias))];
                    if let Some(t) = target {
                        kv.push(("session", Value::String(t)));
                    }
                    let id = serve.command("session_alias", kv);
                    self.pending.push((id, Pending::Alias));
                }
            }
            "/rename" | "/name" => {
                if rest.is_empty() {
                    let shown = if self.session_name.is_empty() {
                        self.session.clone()
                    } else {
                        self.session_name.clone()
                    };
                    self.push(
                        tr!("当前会话：{shown} · /name <新名字> 重命名（状态栏即显示）" | "Current session: {shown} · /name <new name> renames it (the status bar shows it at once)"),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("rename", vec![("name", Value::String(rest.into()))]);
                    self.session_name = rest.trim().chars().take(32).collect();
                    self.push(
                        tr!(
                            "✓ 会话已重命名：{}" | "✓ Session renamed: {}",
                            self.session_name
                        ),
                        Tone::Success,
                    );
                    self.pending.push((id, Pending::Rename));
                }
            }
            "/recap" => {
                let id = serve.command("recap", vec![]);
                self.pending.push((id, Pending::Recap));
                self.btw_id = Some(id);
                let title = t("一行总结", "One-line summary").to_string();
                self.btw_title = Some(title.clone());
                self.viewer = Some(Viewer::read_only(title, ""));
            }
            "/copy" => {
                let n: usize = rest.trim().parse().unwrap_or(1);
                let want = n.saturating_sub(1);
                let pick = self
                    .assistant_replies
                    .len()
                    .checked_sub(want)
                    .filter(|left| *left > 0)
                    .and_then(|left| self.assistant_replies.get(left - 1));
                if let Some(text) = pick {
                    let text = text.clone();
                    match self.copy_to_clipboard(&text) {
                        Ok(()) => self.toast(tr!(
                            "已复制助手回复（{n}）" | "Copied the assistant reply ({n})"
                        )),
                        Err(error) => self.push(
                            tr!("复制失败：{error}" | "Copy failed: {error}"),
                            Tone::Error,
                        ),
                    }
                } else {
                    self.push(
                        t("没有可复制的助手回复", "No assistant reply to copy"),
                        Tone::Muted,
                    );
                }
            }
            "/cost" => {
                let id = serve.command("status", vec![]);
                self.pending.push((id, Pending::Status));
            }
            "/budget" => {
                let id =
                    serve.command("budget", vec![("value", Value::String(rest.trim().into()))]);
                self.pending.push((id, Pending::Budget));
            }
            "/cache" => {
                let id = serve.command("cache", vec![]);
                self.pending.push((id, Pending::Cache));
            }
            "/diff" => {
                let staged = rest.split_whitespace().any(|part| part == "--staged");
                let mut paths: Vec<Value> = rest
                    .split_whitespace()
                    .filter(|part| *part != "--staged")
                    .map(|part| Value::String(part.into()))
                    .collect();
                if paths.is_empty() {
                    paths.push(Value::String(".".into()));
                }
                let id = serve.command(
                    "diff",
                    vec![
                        ("staged", Value::Bool(staged)),
                        ("paths", Value::Array(paths)),
                    ],
                );
                self.pending.push((id, Pending::Diff));
            }
            "/skill" | "/save-as-skill" => {
                let id = serve.command("save_skill", vec![("arg", Value::String(rest.into()))]);
                self.pending.push((id, Pending::Skill));
            }
            "/interrupt" => {
                serve.notify(json!({ "cmd": "interrupt" }));
            }
            "/model" => {
                if rest.is_empty() {
                    let id = serve.command("models", vec![]);
                    self.pending.push((id, Pending::Models));
                } else {
                    // /model <model…> [effort] [--session|-s]: a trailing effort level rides
                    // along; --session switches this session only, without a new global default
                    let mut session_only = false;
                    let mut tokens: Vec<&str> = rest.split_whitespace().collect();
                    tokens.retain(|w| {
                        if *w == "--session" || *w == "-s" {
                            session_only = true;
                            false
                        } else {
                            true
                        }
                    });
                    let mut effort: Option<&str> = None;
                    if let Some(&last) = tokens.last() {
                        if matches!(
                            last,
                            "off"
                                | "none"
                                | "minimal"
                                | "low"
                                | "medium"
                                | "high"
                                | "xhigh"
                                | "max"
                        ) {
                            effort = Some(last);
                            tokens.pop();
                        }
                    }
                    let model_id = tokens.join(" ");
                    if model_id.is_empty() {
                        self.push(
                            t(
                                "用法：/model <模型> [力度] [--session]",
                                "usage: /model <model> [effort] [--session]",
                            ),
                            Tone::Muted,
                        );
                    } else {
                        let mut args = vec![
                            ("modelId", Value::String(model_id)),
                            ("save", Value::Bool(!session_only)),
                        ];
                        if let Some(e) = effort {
                            args.push(("effort", Value::String(e.into())));
                        }
                        let id = serve.command("set_model", args);
                        self.pending.push((id, Pending::Model));
                    }
                }
            }
            "/smart" | "/fast" | "/lastmodel" => {
                if rest.is_empty() {
                    self.push(
                        t(
                            "用法：/smart <提示词> · /fast <提示词> · /lastmodel <提示词>",
                            "usage: /smart <prompt> · /fast <prompt> · /lastmodel <prompt>",
                        ),
                        Tone::Muted,
                    );
                } else {
                    let sel = if head == "/lastmodel" {
                        Some(self.last_one_shot_model.clone()).filter(|m| !m.is_empty())
                    } else {
                        Some(head.trim_start_matches('/').to_string())
                    };
                    let hist = format!("{head} {rest}");
                    match sel {
                        Some(s) => {
                            self.send_prompt_now(
                                serve,
                                rest.to_string(),
                                Vec::new(),
                                Some(s),
                                hist,
                                None,
                            );
                        }
                        None => {
                            self.push(
                                t(
                                    "还没有单次切换过的模型 · 这句用当前模型",
                                    "no one-shot model remembered yet · this prompt uses the current model",
                                ),
                                Tone::Warning,
                            );
                            self.send_prompt_now(
                                serve,
                                rest.to_string(),
                                Vec::new(),
                                None,
                                hist,
                                None,
                            );
                        }
                    }
                }
            }
            "/trust" => match rest {
                "" => {
                    let id = serve.command("trust_status", vec![]);
                    self.pending.push((id, Pending::TrustStatus));
                }
                "yes" | "no" => {
                    let id =
                        serve.command("set_trust", vec![("trusted", Value::Bool(rest == "yes"))]);
                    self.pending.push((id, Pending::Trust));
                }
                _ => self.push(
                    t("用法：/trust [yes|no]", "usage: /trust [yes|no]"),
                    Tone::Muted,
                ),
            },
            "/language" => {
                let arg = rest.trim();
                if arg.is_empty() {
                    let items = [
                        (
                            crate::lang::Language::Auto,
                            tr!("跟随系统 · 读 LC_ALL / LC_MESSAGES / LANG，中文 locale 用中文，其余英文" | "Follow the system · LC_ALL / LC_MESSAGES / LANG: a zh locale is Chinese, everything else English"),
                        ),
                        (crate::lang::Language::Zh, "中文".to_string()),
                        (crate::lang::Language::En, "English".to_string()),
                    ]
                    .into_iter()
                    .map(|(language, note)| PickItem {
                        group: String::new(),
                        id: language.name().into(),
                        label: match language {
                            crate::lang::Language::Auto => tr!("自动" | "Auto").to_string(),
                            crate::lang::Language::Zh => "中文".to_string(),
                            crate::lang::Language::En => "English".to_string(),
                        },
                        note,
                        warn: false,
                        current: language == self.language,
                    })
                    .collect();
                    self.picker = Some(Picker::new(PickerKind::Language, items));
                } else if let Some(language) = crate::lang::parse_language(arg) {
                    // stored as auto / zh / en whatever was typed (zh-CN, en_US…)
                    let id = serve.command(
                        "set_language",
                        vec![("language", Value::String(language.name().into()))],
                    );
                    self.pending.push((id, Pending::Language));
                } else {
                    self.push(
                        t(
                            "用法：/language [zh|en|auto]",
                            "usage: /language [zh|en|auto]",
                        ),
                        Tone::Muted,
                    );
                }
            }
            "/theme" => {
                if rest.is_empty() {
                    let items = ["dark", "light", "auto"]
                        .into_iter()
                        .map(|theme| PickItem {
                            group: String::new(),
                            id: theme.into(),
                            label: theme.into(),
                            note: match theme {
                                "dark" => t("深色背景", "Dark background"),
                                "light" => t("浅色背景", "Light background"),
                                _ => t(
                                    "跟随终端背景色（OSC 11，退回 COLORFGBG）",
                                    "Follows the terminal background (OSC 11, else COLORFGBG)",
                                ),
                            }
                            .into(),
                            warn: false,
                            current: false,
                        })
                        .collect();
                    self.picker = Some(Picker::new(PickerKind::Theme, items));
                } else if matches!(rest, "dark" | "light" | "auto") {
                    let id =
                        serve.command("set_theme", vec![("theme", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Theme));
                } else {
                    self.push(
                        t(
                            "用法：/theme [dark|light|auto]",
                            "usage: /theme [dark|light|auto]",
                        ),
                        Tone::Muted,
                    );
                }
            }
            "/mouse" => {
                let enabled = match rest {
                    "" => !self.mouse,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.push(
                            t("用法：/mouse [on|off]", "usage: /mouse [on|off]"),
                            Tone::Muted,
                        );
                        return;
                    }
                };
                let id = serve.command("set_mouse", vec![("mouse", Value::Bool(enabled))]);
                self.pending.push((id, Pending::Mouse));
                self.mouse_capture = Some(enabled);
            }
            "/bubble-fill" => {
                let want = match rest.trim() {
                    "on" | "true" => true,
                    "off" | "false" => false,
                    _ => !self.bubble_fill,
                };
                let id = serve.command("set_bubble_fill", vec![("fill", Value::Bool(want))]);
                self.pending.push((id, Pending::BubbleFill));
            }
            "/bubble" => {
                let enabled = match rest {
                    "" => !self.user_bubble,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.push(
                            t("用法：/bubble [on|off]（on=靠右气泡 off=全宽靠左）", "usage: /bubble [on|off] (on = right-aligned bubble, off = full width, left-aligned)"),
                            Tone::Muted,
                        );
                        return;
                    }
                };
                self.user_bubble = enabled;
                // serve persists it; the chat line below is the only feedback needed
                let _ = serve.command("set_bubble", vec![("bubble", Value::Bool(enabled))]);
                self.push(
                    if enabled {
                        t("用户消息：靠右气泡", "Your messages: right-aligned bubble")
                    } else {
                        t(
                            "用户消息：全宽靠左（Claude Code 式）",
                            "Your messages: full width, left-aligned (Claude Code style)",
                        )
                    }
                    .to_string(),
                    Tone::Muted,
                );
            }
            "/animations" => {
                let enabled = match rest {
                    "" => !self.animations,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.push(
                            t("用法：/animations [on|off]", "usage: /animations [on|off]"),
                            Tone::Muted,
                        );
                        return;
                    }
                };
                self.animations = enabled;
                // serve persists it, like /bubble
                let _ = serve.command("set_animations", vec![("animations", Value::Bool(enabled))]);
                self.push(
                    if enabled {
                        t("动画：开", "Animations: on")
                    } else {
                        t("动画：关（静态颜色）", "Animations: off (static colors)")
                    }
                    .to_string(),
                    Tone::Muted,
                );
            }
            "/clipboard" => {
                use crate::clipboard::{Mode, mode, set_mode};
                if rest.is_empty() {
                    self.push(
                        tr!(
                            "剪贴板：{}（auto：SSH 下走 OSC 52，本机用系统命令，失败再退到 OSC 52）· /clipboard auto|osc52|native" | "Clipboard: {} (auto: OSC 52 over SSH, the system command locally, falling back to OSC 52 if it fails) · /clipboard auto|osc52|native",
                            mode().name()
                        ),
                        Tone::Muted,
                    );
                    return;
                }
                let Some(m) = Mode::parse(rest) else {
                    self.push(
                        t(
                            "用法：/clipboard [auto|osc52|native]",
                            "usage: /clipboard [auto|osc52|native]",
                        ),
                        Tone::Muted,
                    );
                    return;
                };
                set_mode(m);
                let _ = serve.command(
                    "set_clipboard",
                    vec![("clipboard", Value::String(m.name().into()))],
                );
                self.push(tr!("剪贴板：{}" | "Clipboard: {}", m.name()), Tone::Muted);
            }
            "/ascii" => {
                let enabled = match rest {
                    "" => !self.ascii,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.push(
                            t("用法：/ascii [on|off]", "usage: /ascii [on|off]"),
                            Tone::Muted,
                        );
                        return;
                    }
                };
                self.ascii = enabled;
                // serve persists it, like /animations
                let _ = serve.command("set_ascii", vec![("ascii", Value::Bool(enabled))]);
                self.push(
                    if enabled {
                        t("ASCII 模式：开（emoji 与思考图标用 * ? + 等代替）", "ASCII mode: on (emoji and the thinking icon become * ? + and the like)")
                    } else {
                        t("ASCII 模式：关", "ASCII mode: off")
                    }
                    .to_string(),
                    Tone::Muted,
                );
            }
            "/vim" => {
                let enabled = match rest {
                    "" => !self.vim,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.push(
                            t("用法：/vim [on|off]", "usage: /vim [on|off]"),
                            Tone::Muted,
                        );
                        return;
                    }
                };
                self.set_vim(enabled);
                // the toggle lasts for the whole TUI process; a serve respawn must not
                // re-apply the persisted config's editor over the user's choice
                self.vim_override = Some(enabled);
            }
            "/nvim" => self.edit_draft(),
            "/editor" => self.edit_draft_generic(),
            "/multiline" => {
                self.multiline_enter = !self.multiline_enter;
                self.push(
                    tr!(
                        "Enter {} · alt+s 始终发送" | "Enter {} · alt+s always sends",
                        if self.multiline_enter {
                            t("换行（多行模式）", "inserts a newline (multiline mode)")
                        } else {
                            t("发送（默认）", "sends (default)")
                        }
                    ),
                    Tone::Muted,
                );
            }
            // /auto is short for /mode auto (same acknowledgement dialog)
            "/auto" => {
                if rest.is_empty() {
                    if self.mode == "auto" {
                        self.push(t("已经是完全放行（auto）· /mode ask 恢复确认", "Full access (auto) is already on · /mode ask brings confirmations back"), Tone::Muted);
                    } else {
                        self.full_access = Some(false);
                    }
                } else {
                    self.push(
                        t(
                            "用法：/auto（不带参数）",
                            "usage: /auto (it takes no argument)",
                        ),
                        Tone::Muted,
                    );
                }
            }
            "/mode" => {
                if rest.is_empty() {
                    self.open_mode_picker();
                } else if rest == "auto" {
                    // typed or picked: full access always goes through the acknowledgement
                    self.full_access = Some(false);
                } else {
                    let id = serve.command("set_mode", vec![("mode", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Mode));
                }
            }
            "/btw" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/btw <question>", "usage: /btw <question>"),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("btw", vec![("text", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Btw));
                    self.btw_id = Some(id);
                    let title = tr!(
                        "临时提问 · {}" | "By the way · {}",
                        rest.chars().take(40).collect::<String>()
                    );
                    self.btw_title = Some(title.clone());
                    self.viewer = Some(Viewer::read_only(title, ""));
                    self.busy = true; // ctrl+c must be able to abort a slow side question
                }
            }
            "/solo" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/solo <prompt>", "usage: /solo <prompt>"),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("solo", vec![("text", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Btw));
                    self.btw_id = Some(id);
                    let title = tr!(
                        "单独提问 · {}" | "Solo · {}",
                        rest.chars().take(40).collect::<String>()
                    );
                    self.btw_title = Some(title.clone());
                    self.viewer = Some(Viewer::read_only(title, ""));
                    self.busy = true; // ctrl+c must be able to abort a slow side question
                }
            }
            "/solo-sys" => {
                if rest.is_empty() {
                    self.push(
                        t("用法：/solo-sys <prompt>", "usage: /solo-sys <prompt>"),
                        Tone::Muted,
                    );
                } else {
                    let id = serve.command("solo_sys", vec![("text", Value::String(rest.into()))]);
                    self.pending.push((id, Pending::Btw));
                    self.btw_id = Some(id);
                    let title = tr!(
                        "带系统提示词 · {}" | "Solo (system) · {}",
                        rest.chars().take(40).collect::<String>()
                    );
                    self.btw_title = Some(title.clone());
                    self.viewer = Some(Viewer::read_only(title, ""));
                    self.busy = true; // ctrl+c must be able to abort a slow side question
                }
            }
            "/compact" => {
                let id = serve.command("compact", vec![]);
                self.pending.push((id, Pending::Compact));
            }
            "/resume" => {
                let target = rest.trim();
                if target.is_empty() {
                    // the session manager panel: project-scoped by default (ctrl+a shows all),
                    // newest activity first, one page of 200
                    let cwd = if self.serve_cwd.is_some() {
                        self.serve_cwd
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let args = App::sessions_args(200, 0, None, "", "activity", Some(&cwd), None, None);
                    let id = serve.command("sessions", args);
                    self.pending.push((id, Pending::Sessions));
                } else {
                    // a typed id/prefix: resolve it before tearing down this serve, so a
                    // miss or an ambiguous prefix is an error line instead of a dead child
                    let id = serve.command(
                        "session_resolve",
                        vec![("session", Value::String(target.to_string()))],
                    );
                    self.pending.push((id, Pending::ResumeResolve));
                }
            }
            "/status" => {
                let id = serve.command("status", vec![]);
                self.pending.push((id, Pending::Status));
            }
            other if other.starts_with('/') && other.chars().skip(1).any(|c| c == '/') => {
                // looks like a path, but nothing exists there
                self.push(
                    tr!(
                        "找不到文件或目录：{} · 命令见 /help"
                            | "No such file or directory: {} · the commands are listed in /help",
                        trimmed
                    ),
                    Tone::Error,
                );
            }
            other => {
                self.push(
                    tr!("未知命令 {other} · /help" | "unknown command {other} · /help"),
                    Tone::Error,
                );
            }
        }
    }
}
