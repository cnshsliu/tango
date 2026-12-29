use super::*;

impl App {
    // ---------- input popups (slash commands + @file) ----------

    /// whitespace-delimited token containing the cursor
    pub(super) fn token_at_cursor(&self) -> (String, usize, usize) {
        let s: String = self.input.iter().collect();
        // step past the whole whitespace char: a full-width space (U+3000) is 3 bytes
        let start = s[..self.cursor_byte()]
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
        let rel_end = s[start..]
            .find(char::is_whitespace)
            .map(|i| start + i)
            .unwrap_or(s.len());
        (s[start..rel_end].to_string(), start, rel_end)
    }

    /// char index → byte index (tokens cut on byte boundaries need real byte offsets)
    pub(super) fn cursor_byte(&self) -> usize {
        self.input[..self.cursor].iter().map(|c| c.len_utf8()).sum()
    }

    pub(super) fn refresh_popup(&mut self) {
        let text: String = self.input.iter().collect();
        // slash palette: input is the command word only. Busy too: Enter runs slash
        // commands mid-turn (see run_slash), so completing them then is just as useful
        if self.pastes.is_empty() && text.starts_with('/') && !text.contains(' ') {
            let items: Vec<(&str, &str)> = slash_pairs()
                .into_iter()
                // renamed commands keep working but are not offered (desc ends "（旧名）")
                .filter(|(c, d)| c.starts_with(text.as_str()) && !d.ends_with(old_name()))
                .collect();
            if items.is_empty() || (items.len() == 1 && items[0].0 == text) {
                self.popup = None;
            } else {
                self.popup = Some(Popup {
                    items: items.iter().map(|(c, _)| c.to_string()).collect(),
                    descs: items.iter().map(|(_, d)| d.to_string()).collect(),
                    sel: 0,
                    kind: PopKind::Slash,
                    inserts: Vec::new(),
                    cycling: false,
                    arg_start: 0,
                    lines: Vec::new(),
                });
            }
            return;
        }
        // argument palette: "/mode a", "/model zhi glm 5.4" … (cursor at the end).
        // A space ends the argument for every command except /model, whose words
        // each filter the id ("zhi" and "glm" and "5.4" → zhipu-plan/glm-5.4).
        if self.pastes.is_empty() && self.cursor == self.input.len() {
            // `/worktree rm <partial>`: typing after the subcommand narrows the names menu
            if self.arg_worktrees_fetched
                && text.starts_with("/worktree ")
                && let Some(pop) = self.worktree_name_popup(&text)
            {
                self.popup = Some(pop);
                return;
            }
            if let Some((cmd, arg)) = text.split_once(' ')
                && (cmd == "/model" || !arg.contains(char::is_whitespace))
                && let Some(pop) = self.arg_popup(cmd, arg)
            {
                self.popup = Some(pop);
                return;
            }
        }
        // @file palette: cursor sits inside an @token. A bare `@` counts too: the list of the
        // working directory is there at once, before any letter of a name is typed
        let (tok, _, _) = self.token_at_cursor();
        if tok.starts_with('@') {
            let mut items = Self::file_candidates(&tok, self.serve_cwd.as_deref());
            // a bare name (no '/') also matches anywhere in the repo, fuzzily, after the
            // directory's own prefix matches
            let body = &tok[1..];
            if !body.is_empty() && !body.contains('/') && !body.contains('#') && items.len() < 12 {
                for hit in fuzzy_files(body, self.repo_files()) {
                    let hit = format!("@{hit}");
                    if !items.contains(&hit) {
                        items.push(hit);
                    }
                    if items.len() >= 12 {
                        break;
                    }
                }
            }
            if items.is_empty() {
                self.popup = None;
            } else {
                self.popup = Some(Popup {
                    items: items.clone(),
                    descs: vec![String::new(); items.len()],
                    sel: 0,
                    kind: PopKind::File,
                    inserts: Vec::new(),
                    cycling: false,
                    arg_start: 0,
                    lines: Vec::new(),
                });
            }
            return;
        }
        self.popup = None;
    }

    pub(super) fn model_ids(d: &Value) -> Vec<String> {
        d["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["id"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `/model` completion and the picker both ask serve, which rereads `models.json`.
    /// One request at a time; the reply fills `arg_models` and redraws the popup.
    pub(super) fn request_models_if_typing(&mut self, serve: &mut Serve) {
        let t: String = self.input.iter().collect();
        let head = t.trim_start();
        if head != "/model" && !head.starts_with("/model ") {
            return;
        }
        if self
            .pending
            .iter()
            .any(|(_, k)| matches!(k, Pending::ArgModels | Pending::Models))
        {
            return;
        }
        let id = serve.command("models", vec![]);
        self.pending.push((id, Pending::ArgModels));
    }

    /// `/worktree <sub> <name…>`: the subcommand and the partial name after it, when the
    /// name is one word.
    pub(super) fn worktree_words(text: &str) -> Option<(&str, &str)> {
        let rest = text.strip_prefix("/worktree ")?;
        let (sub, name) = rest.split_once(' ').unwrap_or((rest, ""));
        if !matches!(sub, "new" | "rm" | "remove" | "merge") || name.contains(char::is_whitespace) {
            return None;
        }
        Some((sub, name))
    }

    /// True while the open menu is `/worktree`'s list of subcommands.
    pub(super) fn worktree_sub_menu(&self) -> bool {
        self.popup
            .as_ref()
            .is_some_and(|p| p.kind == PopKind::Arg && p.items.first().is_some_and(|i| i == "new"))
    }

    /// `/worktree` + Tab: the subcommands. `/worktree <sub>` + Tab: the managed
    /// worktrees' names for `rm`/`remove`/`merge` (the list is fetched quietly once a
    /// session, and the menu opens when it arrives); `new` takes a fresh name, so no menu.
    /// Returns false when nothing applies (no `/worktree` prefix, or a third word).
    pub(super) fn worktree_popup(&mut self, serve: &mut Serve) -> bool {
        let text: String = self.input.iter().collect();
        let Some(rest) = text.trim_end().strip_prefix("/worktree") else {
            return false;
        };
        if rest.trim().is_empty() {
            // the bare command: its subcommands, inserted after the space that follows
            let Some(mut pop) = self.arg_popup("/worktree", "") else {
                return false;
            };
            pop.arg_start = text.chars().count();
            self.popup = Some(pop);
            return true;
        }
        if !self.arg_worktrees_fetched
            && !self
                .pending
                .iter()
                .any(|(_, k)| matches!(k, Pending::ArgWorktrees))
        {
            let id = serve.command("worktree_list", vec![]);
            self.pending.push((id, Pending::ArgWorktrees));
        }
        let Some(pop) = self.worktree_name_popup(&text) else {
            self.popup = None;
            return true;
        };
        self.popup = Some(pop);
        true
    }

    /// The names menu for `/worktree <rm|remove|merge> <partial>`: the worktrees whose
    /// name starts like the typed word (inserts replace that word only). None for `new`
    /// (a fresh name), a third word, or nothing to offer.
    pub(super) fn worktree_name_popup(&self, text: &str) -> Option<Popup> {
        let (sub, name) = Self::worktree_words(text)?;
        if sub == "new" {
            return None;
        }
        let mut pop = self.arg_popup("/worktree-name", name)?;
        // cycling replaces the name only: it starts after `/worktree <sub>`
        pop.arg_start = format!("/worktree {sub}").chars().count();
        for ins in &mut pop.inserts {
            *ins = format!(" {ins}");
        }
        if let Some(at) = pop.inserts.iter().position(|ins| ins.trim_end() == name) {
            pop.sel = at;
        }
        Some(pop)
    }

    /// A worktree path as a key for "is the session here": `~` expanded, no trailing slash.
    pub(super) fn worktree_key(path: &str) -> String {
        let mut p = match path.strip_prefix("~/") {
            Some(rest) => home_dir()
                .map(|h| format!("{h}/{rest}"))
                .unwrap_or_else(|| path.to_string()),
            None => path.to_string(),
        };
        while p.len() > 1 && p.ends_with('/') {
            p.pop();
        }
        p
    }

    /// An ISO timestamp as `3h`, `2d`, `刚刚`/`just now` — how long ago a worktree was made.
    pub(super) fn ago_text(iso: &str) -> String {
        let Some(secs) = tango_core::liveness::parse_iso_ms(iso).map(|ms| (ms / 1000.0) as u64)
        else {
            return String::new();
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let d = now.saturating_sub(secs);
        match d {
            0..=59 => t("刚刚", "just now").to_string(),
            60..=3599 => tr!("{} 分钟前" | "{}m ago", d / 60),
            3600..=86399 => tr!("{} 小时前" | "{}h ago", d / 3600),
            86400..=604_799 => tr!("{} 天前" | "{}d ago", d / 86400),
            _ => iso.get(..10).unwrap_or(iso).to_string(),
        }
    }

    /// candidates for the argument of `cmd`, filtered by the typed prefix `arg`:
    /// prefix matches first, then in-order subsequence ("glm54" → zhipu-plan/glm-5.4)
    pub(super) fn arg_popup(&self, cmd: &str, arg: &str) -> Option<Popup> {
        // (shown, desc, inserted)
        let all: Vec<(String, String, String)> = match cmd {
            "/mode" => [
                ("plan", t("只出计划 · 只研究、写计划，不改文件也不跑命令", "Plan only · research and write a plan; no file changes, no commands")),
                ("confirm", t("每步确认 · 改文件、跑命令前都先问", "Confirm each step · asks before changing files and running commands")),
                ("ask", t("风险确认（默认） · 项目内的改动直接做，高风险操作先问", "Confirm risks (default) · changes inside the project go through, risky operations ask first")),
                ("auto", t("完全放行 · 不再确认，全部直接执行", "Full access · no more confirmations, everything runs")),
                ("readonly", t("只读 · 只看不改，写入和命令都拒绝", "Read-only · look, don't touch: writes and commands are refused")),
            ]
            .iter()
            .map(|(m, d)| (m.to_string(), d.to_string(), m.to_string()))
            .collect(),
            // the levels differ per model (serve sends them with hello and /model); off is always there
            "/effort" => {
                let cur = self.effort.as_str();
                let mut all: Vec<(String, String, String)> = self
                    .efforts
                    .iter()
                    .map(|e| {
                        let shown = if e == cur { tr!("{e} (当前)" | "{e} (current)") } else { e.clone() };
                        (shown, effort_note(e).to_string(), e.clone())
                    })
                    .collect();
                let off = if cur == "off" { t("off (当前)", "off (current)") } else { "off" };
                all.push((off.to_string(), t("不发参数 · 用服务商的默认", "Sends no parameter · the provider's default").to_string(), "off".to_string()));
                all
            }
            "/model" => {
                let mut all: Vec<(String, String, String)> = self
                    .arg_groups
                    .iter()
                    .map(|g| {
                        let unset = self.arg_groups_missing.iter().any(|m| m == g);
                        (
                            g.clone(),
                            if unset {
                                t(
                                    "模型组 · 尚未配置，选中会告诉你怎么配",
                                    "model group · not set up; choosing it explains how",
                                )
                                .to_string()
                            } else {
                                t("模型组 · 按名单顺序切换", "model group · the list, in order").to_string()
                            },
                            g.clone(),
                        )
                    })
                    .collect();
                all.extend(self.arg_models.iter().map(|m| (m.clone(), String::new(), m.clone())));
                all
            }
            "/cd" => {
                // path completion: remembered dirs that match, then filesystem dirs under the prefix
                let mut all: Vec<(String, String, String)> = Vec::new();
                for d in &self.cwds_cache {
                    if d.starts_with(arg) {
                        all.push((d.clone(), t("用过的目录", "used before").to_string(), d.clone()));
                    }
                }
                for c in Self::file_candidates_limited(&format!("@{arg}"), self.serve_cwd.as_deref(), 40) {
                    if c.ends_with('/') {
                        let p = c[1..].to_string();
                        if !all.iter().any(|(s, _, _)| *s == p) {
                            all.push((p.clone(), String::new(), p));
                        }
                    }
                }
                all
            }
            "/worktree" => [
                ("new", t("新建 <名字> · 建好后会话进入该 worktree", "new <name> · the session moves into it")),
                ("merge", t("合并 <名字> · 并回当前分支", "merge <name> · merge its branch into the current one")),
                ("rm", t("删除 <名字>", "remove <name>")),
                ("remove", t("删除 <名字>", "remove <name>")),
            ]
            .iter()
            .map(|(c, d)| (c.to_string(), d.to_string(), format!(" {c} ")))
            .collect(),
            "/worktree-name" => self
                .arg_worktrees
                .iter()
                .map(|(name, branch, dirty)| {
                    let state = if *dirty > 0 {
                        tr!("未提交 {dirty}" | "{dirty} uncommitted")
                    } else if *dirty == 0 {
                        t("干净", "clean").to_string()
                    } else {
                        String::new()
                    };
                    let note = match (branch.is_empty(), state.is_empty()) {
                        (false, false) => format!("{branch} · {state}"),
                        (false, true) => branch.clone(),
                        _ => state,
                    };
                    (name.clone(), note, name.clone())
                })
                .collect(),
            "/send" | "/resume" => self
                .arg_sessions
                .iter()
                .filter(|(_, _, current)| !current)
                .map(|(id, label, _)| {
                    let short = short_session(id).to_string();
                    // an alias is what the user expects to type (and all of /send, /share,
                    // /takeover, /resume accept it); the short id stands in when there is none
                    let shown = self.session_ref(id, &short);
                    // /send's message follows the target
                    let ins = if cmd == "/send" { format!("{shown} ") } else { shown.clone() };
                    (shown, label.clone(), ins)
                })
                .collect(),
            _ => return None,
        };
        let needle = arg.to_lowercase();
        // /model "zhi glm 5.4" : each word is its own subsequence of the id, so the
        // spaces do not have to occur in "zhipu-plan/glm-5.4"
        let words: Vec<&str> = if cmd == "/model" {
            needle.split_whitespace().collect()
        } else {
            vec![needle.as_str()]
        };
        let subseq = |hay: &str| {
            words.iter().all(|word| {
                let mut it = word.chars().peekable();
                for c in hay.chars() {
                    if it.peek() == Some(&c) {
                        it.next();
                    }
                }
                it.peek().is_none()
            })
        };
        let mut hits: Vec<&(String, String, String)> = all
            .iter()
            .filter(|(s, _, _)| s.to_lowercase().starts_with(&needle))
            .collect();
        if hits.is_empty() {
            hits = all
                .iter()
                .filter(|(s, d, _)| subseq(&s.to_lowercase()) || subseq(&d.to_lowercase()))
                .collect();
        }
        // nothing to offer, or the argument is already exactly the only candidate (a
        // worktree's name still gets its menu: Tab then completes the typed prefix)
        if hits.is_empty()
            || (cmd != "/worktree-name" && hits.len() == 1 && hits[0].2.trim_end() == arg)
        {
            return None;
        }
        Some(Popup {
            items: hits.iter().map(|h| h.0.clone()).collect(),
            descs: hits.iter().map(|h| h.1.clone()).collect(),
            sel: 0,
            kind: PopKind::Arg,
            inserts: hits.iter().map(|h| h.2.clone()).collect(),
            cycling: false,
            arg_start: 0,
            lines: Vec::new(),
        })
    }

    /// Tab on an argument popup, zsh menu-complete: a single candidate is inserted and
    /// the popup closes; several: the first Tab inserts the selected one and keeps the
    /// menu open, each further Tab (Shift+Tab backwards) swaps in the next
    pub(super) fn cycle_arg(&mut self, step: isize) {
        let Some(p) = self.popup.as_mut() else { return };
        let n = p.items.len();
        if n == 0 {
            return;
        }
        if p.cycling {
            p.sel = ((p.sel as isize + step).rem_euclid(n as isize)) as usize;
        }
        p.cycling = true;
        let ins: Vec<char> = p.inserts[p.sel].chars().collect();
        let single = n == 1;
        let text: String = self.input.iter().collect();
        let start = if p.arg_start > 0 {
            p.arg_start
        } else {
            text.split_once(' ')
                .map_or(0, |(c, _)| c.chars().count() + 1)
        };
        let end = self.input.len();
        self.replace_input_range(start, end, &ins);
        self.cursor = self.input.len();
        if single {
            self.popup = None;
        }
    }

    /// tracked + untracked-but-not-ignored files of serve_cwd, cached for 30 s; empty outside git
    pub(super) fn repo_files(&mut self) -> &[String] {
        let dir = self
            .serve_cwd
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let fresh =
            matches!(&self.file_index, Some((d, t, _)) if *d == dir && t.elapsed().as_secs() < 30);
        if !fresh {
            let files = Command::new("git")
                .args(["ls-files", "-co", "--exclude-standard"])
                .current_dir(&dir)
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .take(50_000)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            self.file_index = Some((dir, std::time::Instant::now(), files));
        }
        &self.file_index.as_ref().unwrap().2
    }

    pub(super) fn file_candidates(token: &str, base: Option<&Path>) -> Vec<String> {
        Self::file_candidates_limited(token, base, 12)
    }

    pub(super) fn file_candidates_limited(token: &str, base: Option<&Path>, limit: usize) -> Vec<String> {
        let body = &token[1..];
        let (dir, frag) = match body.rfind('/') {
            Some(i) => (&body[..=i], &body[i + 1..]),
            None => ("", body),
        };
        let base = match (base, dir.is_empty()) {
            (Some(b), true) => b.to_path_buf(),
            (Some(b), false) => {
                let d = Path::new(dir);
                if d.is_absolute() {
                    d.to_path_buf()
                } else {
                    b.join(d)
                }
            }
            (None, true) => Path::new(".").to_path_buf(),
            (None, false) => Path::new(dir).to_path_buf(),
        };
        let mut out: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(base) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !frag.is_empty() && !name.starts_with(frag) {
                    continue;
                }
                let is_dir = e.path().is_dir();
                out.push(format!("@{dir}{name}{}", if is_dir { "/" } else { "" }));
                if out.len() >= limit {
                    break;
                }
            }
        }
        out.sort();
        out
    }

    /// replace the current token (or the whole input for slash) with the selected item
    /// Enter (or a click) on a row of the command completion: run that row's command as if
    /// typed in full — "/mo" ⏎ runs /model, the first match; ↑↓ picks another row first.
    /// Tab still only completes the word into the input. Other popups accept as before.
    pub(super) fn run_popup_row(&mut self, serve: &mut Serve) {
        let Some(word) = self
            .popup
            .as_ref()
            .filter(|p| p.kind == PopKind::Slash)
            .and_then(|p| p.items.get(p.sel))
            .and_then(|item| item.split(' ').next())
            .map(str::to_string)
        else {
            self.accept_popup();
            return;
        };
        self.popup = None;
        // the same sequence as a submitted slash command: the draft survives
        let draft = self.take_history_draft();
        self.clear_input();
        self.run_slash(&word, serve);
        self.restore_draft(draft);
    }

    /// the argument menus whose Enter picks the highlighted row: /effort and /mode (one
    /// argument, nothing after) — "/effort h" ⏎ sets high. On an empty argument the row must
    /// have been chosen first (↑↓, Tab): "/effort " ⏎ right after completing the command is
    /// the bare command, not "the first level"
    pub(super) fn arg_row_runs(&self) -> bool {
        let text: String = self.input.iter().collect();
        let Some((cmd, arg)) = text.split_once(' ') else {
            return false;
        };
        // these take the highlighted row as the whole argument
        if matches!(cmd, "/cd" | "/share" | "/handoff" | "/model") {
            return self.popup.is_some();
        }
        if cmd == "/worktree" {
            // the names menu: Enter on a row completes the name and runs the command (the
            // subcommand menu is one-shot: Enter there runs what is typed, as usual)
            return self.popup.is_some() && !self.worktree_sub_menu();
        }
        if !matches!(cmd, "/effort" | "/mode") {
            return false;
        }
        !arg.trim().is_empty() || self.popup.as_ref().is_some_and(|p| p.sel != 0 || p.cycling)
    }

    /// Tab on "/effort " (or "/effort max") with no menu open — it was closed with Esc: open
    /// the whole argument menu with the current argument highlighted, so the next Tab moves on
    /// from it (the menu as it would show while typing narrows to what is typed)
    pub(super) fn open_arg_popup(&mut self) {
        let text: String = self.input.iter().collect();
        // /orch (bare or with a partial subcommand) + Tab: the collaboration family picker
        if self.pastes.is_empty() && self.cursor == self.input.len() && self.popup.is_none() {
            let t = text.trim();
            if t == "/orch" {
                self.open_orch_picker("");
                return;
            }
            if let Some(arg) = t.strip_prefix("/orch ")
                && !arg.contains(char::is_whitespace)
            {
                self.open_orch_picker(arg);
                return;
            }
        }
        // /share <session> + Tab: the argument list (--full / --run); /share <partial> + Tab
        // completes the session id. Inserts keep the session so cycling replaces only the tail.
        if self.pastes.is_empty() && self.cursor == self.input.len() && self.popup.is_none() {
            if let Some(rest) = text
                .strip_prefix("/share ")
                .or_else(|| text.strip_prefix("/handoff "))
            {
                if rest.ends_with(' ')
                    && !rest.trim().is_empty()
                    && !rest.trim_end().contains(char::is_whitespace)
                {
                    let session = rest.trim_end().to_string();
                    let rows: [(&str, &str); 3] = [
                        (
                            "--full",
                            t(
                                "完整对话记录（不含工具输出）",
                                "the full transcript (tool output left out)",
                            ),
                        ),
                        (
                            "--run",
                            t(
                                "请求对方自动开工并反馈",
                                "ask the target to auto-start and feedback",
                            ),
                        ),
                        (
                            "--full --run",
                            t("完整记录 + 自动开工", "full transcript + auto-start"),
                        ),
                    ];
                    self.popup = Some(Popup {
                        items: rows.iter().map(|(f, _)| f.to_string()).collect(),
                        descs: rows.iter().map(|(_, d)| d.to_string()).collect(),
                        sel: 0,
                        kind: PopKind::Arg,
                        inserts: rows
                            .iter()
                            .map(|(f, _)| format!("{session} {f} "))
                            .collect(),
                        cycling: false,
                        arg_start: 0,
                        lines: Vec::new(),
                    });
                    return;
                }
                if !rest.is_empty() && !rest.contains(char::is_whitespace) {
                    if let Some(pop) = self.arg_popup("/send", rest) {
                        self.popup = Some(pop);
                        return;
                    }
                }
            }
        }
        if self.pastes.is_empty()
            && self.cursor == self.input.len()
            && let Some((cmd, arg)) = text.split_once(' ')
            && !arg.contains(char::is_whitespace)
            && self.popup.is_none()
            && let Some(mut pop) = self.arg_popup(cmd, "")
        {
            if let Some(at) = pop.inserts.iter().position(|ins| ins.trim_end() == arg) {
                pop.sel = at;
            }
            self.popup = Some(pop);
        }
    }

    /// Enter on a row of the /effort or /mode argument menu: insert that row, run the command
    pub(super) fn run_arg_row(&mut self, serve: &mut Serve) {
        if let Some(pp) = self.popup.as_mut() {
            pp.cycling = false; // insert the row highlighted, don't step
        }
        self.cycle_arg(1);
        self.popup = None;
        let text: String = self.input.iter().collect();
        // the same sequence as a submitted slash command: the draft survives
        let draft = self.take_history_draft();
        self.clear_input();
        self.run_slash(&text, serve);
        self.restore_draft(draft);
    }

    pub(super) fn accept_popup(&mut self) {
        let Some(p) = &self.popup else { return };
        let Some(item) = p.items.get(p.sel).cloned() else {
            return;
        };
        let kind = p.kind;
        match p.kind {
            PopKind::Slash => {
                // never insert the "<id>"-style placeholder; commands with args get a trailing space
                let word = item.split(' ').next().unwrap_or(&item);
                let mut replacement: Vec<char> = word.chars().collect();
                if item.contains(' ') {
                    replacement.push(' ');
                }
                let end = self.input.len();
                self.replace_input_range(0, end, &replacement);
            }
            PopKind::File => {
                let (_tok, start, end) = self.token_at_cursor();
                let s: String = self.input.iter().collect();
                let cb = self.cursor_byte();
                let sb: usize = s[..min(start, cb)].chars().count();
                let eb: usize = s[..min(end, s.len())].chars().count();
                let replacement: Vec<char> = item.chars().collect();
                self.replace_input_range(sb, eb, &replacement);
            }
            PopKind::Arg => {
                // a click: insert that one and close (Tab cycles instead, see cycle_arg)
                if let Some(pp) = self.popup.as_mut() {
                    pp.cycling = false;
                }
                self.cycle_arg(1);
            }
            PopKind::History => {
                // each item knows its chat line: scroll that line to the top of the view
                let line = p.lines.get(p.sel).copied();
                if let Some(line) = line {
                    self.jump_to_line(line);
                }
            }
        }
        self.popup = None;
        // completing a command word that takes an argument ("/effort" Tab → "/effort ") opens
        // the argument menu at once: the next Tab cycles the levels, as after typing the
        // space by hand
        if kind == PopKind::Slash {
            self.refresh_popup();
        }
    }
}
