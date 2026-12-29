use super::*;

impl App {
    /// The user's notes live in `<tango home>/todos.json`, keyed by working directory, so they
    /// survive `/restart` and `/new`. Other todo kinds belong to the conversation.
    pub(super) fn notes_file(&self) -> Option<std::path::PathBuf> {
        Some(self.tango_home()?.join("todos.json"))
    }

    pub(super) fn tango_home(&self) -> Option<std::path::PathBuf> {
        if let Some(d) = &self.notes_home {
            return Some(d.clone());
        }
        // unit tests never touch the real ~/.tango: without an explicit notes_home, notes stay in memory
        if cfg!(test) {
            return None;
        }
        match std::env::var_os("TANGO_HOME") {
            Some(d) => Some(std::path::PathBuf::from(d)),
            None => Some(std::path::PathBuf::from(home_dir()?).join(".tango")),
        }
    }

    pub(super) fn notes_key(&self) -> String {
        self.serve_cwd
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string())
    }

    pub(super) fn save_notes(&self) {
        let Some(file) = self.notes_file() else {
            return;
        };
        let notes: Vec<(String, bool)> = self
            .todos
            .iter()
            .filter_map(|t| match &t.kind {
                TodoKind::Note { text, done } => Some((text.clone(), *done)),
                _ => None,
            })
            .collect();
        let mut all: serde_json::Map<String, Value> = fs::read_to_string(&file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if notes.is_empty() {
            all.remove(&self.notes_key());
        } else {
            all.insert(
                self.notes_key(),
                Value::Array(
                    notes
                        .into_iter()
                        .map(|(t, d)| json!({ "text": t, "done": d }))
                        .collect(),
                ),
            );
        }
        let _ = fs::write(
            &file,
            serde_json::to_string_pretty(&Value::Object(all)).unwrap_or_default(),
        );
    }

    /// Load this directory's saved notes (once, when the serve cwd is first known).
    /// The panel's on/off, kept beside the notes in `todos.json` under a key of its own (the
    /// per-directory note lists are untouched).
    /// Once per session, when the standing panel first has something in it: say that it is
    /// there and how to stop it.
    pub(super) fn maybe_announce_panel(&mut self) {
        if !self.todo_persist
            || self.todo_panel_hinted
            || (!self.todos.is_empty() || !self.someday_items.is_empty()) == false
        {
            return;
        }
        self.todo_panel_hinted = true;
        self.push(
            t(
                "待办和备查显示在输入框上方 · /todo hide 关掉（会记住）",
                "to-dos and kept notes show above the input · /todo hide closes it (remembered)",
            ),
            Tone::Muted,
        );
    }

    pub(super) fn save_panel_flag(&self, on: bool) {
        let Some(file) = self.notes_file() else {
            return;
        };
        let mut all: serde_json::Map<String, Value> = fs::read_to_string(&file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        all.insert("panel".into(), json!({"on": on}));
        if let Some(dir) = file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(
            &file,
            serde_json::to_string(&Value::Object(all)).unwrap_or_default(),
        );
    }

    pub(super) fn load_notes(&mut self) {
        let Some(file) = self.notes_file() else {
            return;
        };
        if self.notes_loaded {
            return;
        }
        self.notes_loaded = true;
        let all: serde_json::Map<String, Value> = fs::read_to_string(&file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if let Some(on) = all.get("panel").and_then(|v| v["on"].as_bool()) {
            self.todo_persist = on;
        }
        let Some(list) = all.get(&self.notes_key()).and_then(|v| v.as_array()) else {
            return;
        };
        let mut at = note_slot(&self.todos);
        let mut purged = false;
        for n in list {
            if let (Some(text), Some(done)) = (n["text"].as_str(), n["done"].as_bool()) {
                // finished notes are gone for good: skip old done entries and clean the file
                if done {
                    purged = true;
                    continue;
                }
                self.todos.insert(
                    at,
                    TodoItem {
                        kind: TodoKind::Note {
                            text: text.to_string(),
                            done,
                        },
                    },
                );
                at += 1;
            }
        }
        if purged {
            self.save_notes();
        }
    }

    /// A /todo row button (click or key): expand / run / reply, or drop.
    /// What "go do this row" means for each kind of entry: a note is worked, a suggestion is
    /// run, a question is answered, a choice is expanded.
    /// `/todo update`: ask the model to review the standing list against what actually happened
    /// during the work, and to retire the rows that are done or moot (`?prune`) while adding the
    /// ones the work surfaced (`?todos`).
    ///
    /// Why a review at all: a to-do list goes stale in the middle of a session. A note gets
    /// solved as a side effect of something else, an `?suggest` the model made an hour ago is now
    /// irrelevant, and the work turns up new steps nobody wrote down. Nothing notices that, so the
    /// panel fills up with rows that mean nothing.
    ///
    /// The list is sent **numbered**, in the order the panel shows it, because a number points at
    /// the row the person is looking at; row text can drift (edited, truncated, repeated) and then
    /// a text match would delete the wrong thing. The reply is applied by row identity resolved
    /// through those numbers, so a list that changed underneath cannot shift a deletion onto
    /// another row.
    pub(super) fn todo_update(&mut self, serve: &mut Serve) {
        if self.todos.is_empty() {
            self.push(
                t(
                    "待办是空的 · /todo <内容> 先记一条",
                    "nothing on the list · /todo <text> adds one",
                ),
                Tone::Muted,
            );
            return;
        }
        let mut list = String::new();
        for (i, item) in self.todos.iter().enumerate() {
            let kind = match &item.kind {
                TodoKind::Note { .. } => "",
                TodoKind::Choice { .. } => "  ← 待你回答的问题",
                TodoKind::Suggest { .. } => "  ← 模型的建议",
            };
            let text = self.todo_head(i);
            list.push_str(&format!("{}. {}{}\n", i + 1, text.replace('\n', " "), kind));
        }
        let prompt = tr!(
            "请复核下面这份待办清单，对照我们到目前为止实际做过的事，判断每一条的状态。

{list}
判断标准：
- 已经完成、或者因为后续工作而不再需要的 —— 收进 `?prune` 块，每行写一个**编号**。
- 做完的工作又暴露出来的新步骤 —— 收进 `?todos` 块，每行一条，写清楚要做什么。
- 其余的保持原样，不要写进任何块里。

然后简短说明你为什么这么判断（哪几条其实已经在过程中解决了、是怎么解决的）。
两个块都是单独一行的标记，下面紧跟条目；没有要移出的就不要输出 `?prune`，没有要新增的就不要输出 `?todos`。" |
            "Review this to-do list against what we have actually done so far in this session, and judge each row.

{list}
How to judge:
- Already finished, or made unnecessary by work since — put those rows in a `?prune` block, one **number** per line.
- New steps the work itself revealed — put those in a `?todos` block, one clear action per line.
- Leave the rest alone; do not mention them in either block.

Then say briefly why you decided that way (which rows were already solved along the way, and how).
Both blocks are a marker alone on its line followed by its entries; emit `?prune` only if something should go, and `?todos` only if something should be added."
        );
        self.todo_review = self.todos.clone();
        self.commit_prompt(
            serve,
            &prompt,
            Some(t("更新待办", "update to-dos").to_string()),
        );
    }

    /// Apply a `?prune` block: retire the rows the review named.
    ///
    /// Numbers name the list **as the review prompt sent it**, so they are resolved against that
    /// snapshot (`todo_review`) and then removed by identity, not by index. Both halves matter:
    /// sending any prompt retires the heuristic question rows, so the live list can be shorter
    /// than the one the model saw (index-based removal would then delete shifted rows), and a list
    /// that changed underneath must not move a deletion onto an innocent row.
    ///
    /// The snapshot is cleared here, which is also what makes a replay harmless: `/resume` re-parses
    /// a stored reply through this same code, and without it a second `?prune 3` would delete
    /// whatever happens to sit at position 3 now. A `?prune` with no review pending is therefore
    /// ignored rather than obeyed — deleting rows the user never asked to review is the worse error.
    pub(super) fn prune_todos(&mut self, nums: &[usize]) {
        if self.todo_review.is_empty() {
            self.push(
                t(
                    "跳过 ?prune：没有待复核的清单（/todo update 才会生成）",
                    "ignored ?prune: no review is pending (/todo update starts one)",
                ),
                Tone::Muted,
            );
            return;
        }
        let mut doomed: Vec<TodoItem> = Vec::new();
        let mut missed = 0usize;
        for &n in nums {
            match self.todo_review.get(n.saturating_sub(1)) {
                Some(item) if !doomed.iter().any(|d| d.kind == item.kind) => {
                    doomed.push(item.clone())
                }
                Some(_) => {}
                None => missed += 1,
            }
        }
        self.todo_review.clear();
        if doomed.is_empty() {
            let n = nums.len();
            self.push(
                tr!("`?prune` 里的编号都不在那份清单里（{n} 个编号）"
                    | "none of the `?prune` numbers were on that list ({n} numbers)"),
                Tone::Warning,
            );
            return;
        }
        let mut gone: Vec<String> = Vec::new();
        for item in &doomed {
            // first unconsumed row matching that snapshot row, so duplicate text still removes
            // exactly as many rows as the review named
            if let Some(pos) = self.todos.iter().position(|t| t.kind == item.kind) {
                gone.push(self.todo_head(pos));
                self.todos.remove(pos);
            }
        }
        self.save_notes();
        self.todo_sel = self.todo_sel.min(self.todos.len().saturating_sub(1));
        if self.todos.is_empty() {
            self.todo_manage = false;
            self.todo_buttons.clear();
        }
        let count = gone.len();
        self.push(
            tr!("🧹 复核后移出 {count} 条待办" | "🧹 Removed {count} to-dos after the review"),
            Tone::Success,
        );
        for (k, head) in gone.iter().take(TODOS_RENDER_CAP).enumerate() {
            self.push(format!("  {}. {}", k + 1, head), Tone::Muted);
        }
        if missed > 0 {
            self.push(
                tr!("  （{missed} 个编号不在清单上，已忽略）"
                    | "  ({missed} numbers were off the list and ignored)"),
                Tone::Muted,
            );
        }
    }

    /// The one-line label of the i-th row, for a message that names what it removed.
    pub(super) fn todo_head(&self, i: usize) -> String {
        let s = match self.todos.get(i).map(|t| &t.kind) {
            Some(TodoKind::Note { text, .. }) => text.clone(),
            Some(TodoKind::Choice { question, .. }) => question.clone(),
            Some(TodoKind::Suggest { text }) => text.clone(),
            None => String::new(),
        };
        s.chars().take(40).collect()
    }

    pub(super) fn todo_primary(&self, i: usize) -> TodoAction {
        match self.todos.get(i).map(|t| &t.kind) {
            Some(TodoKind::Suggest { .. }) => TodoAction::Run(i),
            Some(TodoKind::Choice { .. }) => TodoAction::Expand(i),
            _ => TodoAction::Work(i),
        }
    }

    pub(super) fn todo_action(&mut self, serve: &mut Serve, action: TodoAction) {
        self.todo_action_with_supplement(serve, action, "");
    }

    pub(super) fn todo_action_with_supplement(&mut self, serve: &mut Serve, action: TodoAction, extra: &str) {
        let supplemented = |text: &str| {
            if extra.is_empty() {
                text.to_owned()
            } else {
                tr!("{text}\n补充：{extra}" | "{text}\nSupplement: {extra}")
            }
        };
        match action {
            TodoAction::Expand(i) => self.expand_choice(i),
            TodoAction::Run(i) => {
                if let Some(TodoKind::Suggest { text }) = self.todos.get(i).map(|t| t.kind.clone()) {
                    let display = supplemented(&text);
                    self.todos.remove(i);
                    // Match an identical saved note by its original text, not the supplement.
                    let prompt = tr!("请执行这条建议：{display}" | "Please carry out this suggestion: {display}");
                    if self.busy {
                        self.local_queue.push(QueuedPrompt {
                            text: prompt,
                            images: vec![],
                            label: None,
                            choice: None,
                            todo: Some(text),
                        });
                        self.open_queue_on_arrival();
                    } else {
                        self.working_todo = Some(text);
                        self.submit_text(serve, prompt, vec![]);
                    }
                }
            }
            TodoAction::Done(i) => {
                // a finished note leaves the list entirely — no struck-through archive
                if matches!(
                    self.todos.get(i).map(|t| &t.kind),
                    Some(TodoKind::Note { .. })
                ) {
                    let head: String = match &self.todos[i].kind {
                        TodoKind::Note { text, .. } => text.chars().take(40).collect(),
                        _ => String::new(),
                    };
                    self.todos.remove(i);
                    self.save_notes();
                    self.push(
                        tr!("✓ 待办完成，已移出列表：{head}"
                            | "✓ To-do done, removed from the list: {head}"),
                        Tone::Success,
                    );
                }
            }
            TodoAction::Work(i) => {
                if let Some(TodoKind::Note { text, .. }) = self.todos.get(i).map(|t| t.kind.clone()) {
                    let display = supplemented(&text);
                    let prompt = tr!(
                        "{display}\n\n（待办任务：请实际完成它；完成后在回复末尾输出 ?done —— 单独一行或放在句子末尾都行；未完成不要输出。）"
                            | "{display}\n\n(To-do task: actually complete it; when it is done, put `?done` at the end of your reply — on its own line or closing a sentence; do not emit it if it is not done.)"
                    );
                    if self.busy {
                        self.local_queue.push(QueuedPrompt {
                            text: prompt,
                            images: vec![],
                            label: Some(display),
                            choice: None,
                            todo: Some(text),
                        });
                        self.open_queue_on_arrival();
                    } else {
                        self.working_todo = Some(text);
                        self.submit_prompt_display(serve, prompt, Some(display), vec![]);
                    }
                }
            }
            TodoAction::SomedayUp(i) => {
                let Some((_, id, _, text)) = self.someday_items.get(i).cloned() else {
                    return;
                };
                // it becomes a note here and is removed from the global list; the note is
                // saved with this directory's others, so the idea is not lost in the move
                self.todos
                    .insert(note_slot(&self.todos), TodoItem::note(&text));
                self.save_notes();
                let id2 = serve.command("someday", vec![("removeId", Value::String(id))]);
                self.pending.push((id2, Pending::Someday));
                self.push(
                    tr!("已转入待办：{text}" | "Moved to the to-do list: {text}"),
                    Tone::Success,
                );
            }
            TodoAction::SomedayDrop(i) => {
                let Some((_, id, _, text)) = self.someday_items.get(i).cloned() else {
                    return;
                };
                let id2 = serve.command("someday", vec![("removeId", Value::String(id))]);
                self.pending.push((id2, Pending::Someday));
                self.push(
                    tr!("已移除备查：{text}" | "Removed from the kept list: {text}"),
                    Tone::Muted,
                );
            }
            TodoAction::Drop(i) => {
                if i < self.todos.len() {
                    let was_note = matches!(self.todos[i].kind, TodoKind::Note { .. });
                    self.todos.remove(i);
                    if was_note {
                        self.save_notes();
                    }
                    if self.todos.is_empty() {
                        self.todo_manage = false;
                        self.todo_buttons.clear();
                    }
                }
            }
        }
        // keep the selection on a real row (the someday section may now be shorter)
        let n = self.todos.len();
        let m = self.someday_items.len();
        let last = if m > 0 { n + m } else { n.saturating_sub(1) };
        if self.todo_sel > last || (m == 0 && self.todo_sel > n.saturating_sub(1)) {
            self.todo_sel = last;
        }
    }

    /// /todo dialog keys: ↑↓/j k pick a row, 1-9 jump to one, enter acts on it (the
    /// row's first button: ✓ 完成 / 展开 / 执行 / 答复), d/delete drops it, esc/q close.
    /// Keys for the /todo dialog. `false` means the key was not the dialog's (a command
    /// started): the caller lets it through to the input box.
    pub(super) fn todo_key(&mut self, serve: &mut Serve, k: crossterm::event::KeyEvent) -> bool {
        let n = self.todos.len();
        let m = self.someday_items.len();
        // selectable rows: the entries, then (after a section rule that is never selected)
        // the kept ideas, whose index is sel - n - 1
        let last = if m > 0 { n + m } else { n.saturating_sub(1) };
        let sel = self.todo_sel.min(last);
        let on_someday = m > 0 && sel > n;
        let someday_idx = sel.saturating_sub(n + 1);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.todo_manage = false;
                self.todo_buttons.clear();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let mut t = sel.saturating_sub(1);
                if m > 0 && t == n && n > 0 {
                    t = n - 1; // the section rule is not a row
                }
                self.todo_sel = t;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let mut t = sel + 1;
                if m > 0 && t == n {
                    t += 1;
                }
                self.todo_sel = t.min(last);
            }
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < n {
                    self.todo_sel = i;
                }
            }
            KeyCode::Enter if n > 0 || m > 0 => {
                if on_someday {
                    self.todo_action(serve, TodoAction::SomedayUp(someday_idx));
                } else {
                    // a note: go do it (send its text), not tick it done; the rest act on their row
                    let act = self.todo_primary(sel);
                    self.todo_action(serve, act);
                }
            }
            // x completes a note (the [完成] button) and removes it; enter works on it instead
            KeyCode::Char('x') if n > 0 && !on_someday => {
                self.todo_action(serve, TodoAction::Done(sel))
            }
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace if n > 0 || m > 0 => {
                if on_someday {
                    self.todo_action(serve, TodoAction::SomedayDrop(someday_idx));
                } else {
                    self.todo_action(serve, TodoAction::Drop(sel))
                }
            }
            // typing a command wins over the dialog: `/` closes it and the key reaches the
            // input box. Before this the dialog ate everything — `/todo hide` typed with it
            // open ran its own keys instead, and its `d` deleted the selected row.
            KeyCode::Char('/') => {
                self.todo_manage = false;
                self.todo_buttons.clear();
                return false;
            }
            _ => {}
        }
        true
    }

    /// Act on a suggestion from todo: send it as the next prompt, drop the entry.
    /// ?done arrived: the note being worked is actually finished — take it off the list.
    pub(super) fn complete_working_todo(&mut self) {
        if let Some(text) = self.working_todo.take() {
            if let Some(i) = self
                .todos
                .iter()
                .position(|t| matches!(&t.kind, TodoKind::Note { text: t, .. } if *t == text))
            {
                self.todos.remove(i);
                self.save_notes();
                let head: String = text.chars().take(40).collect();
                self.push(
                    tr!("✓ 待办完成：{head}" | "✓ To-do done: {head}"),
                    Tone::Success,
                );
            }
        }
    }
}
