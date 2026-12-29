use super::*;

impl App {
    /// The rule for one `; && || |` segment of a bash command: the command word
    /// plus its subcommand for known multi-word tools (`git branch -D x` →
    /// `bash:git branch`; `rm -rf /tmp` → `bash:rm`). Grammar, assignments and
    /// quote fragments are not commands (`for …; do echo` remembers `echo` only).
    pub(super) fn bash_segment_rule(seg: &str) -> Option<String> {
        const SUBCOMMAND_TOOLS: &[&str] = &[
            "git",
            "npm",
            "pnpm",
            "yarn",
            "bun",
            "npx",
            "pip",
            "pip3",
            "uv",
            "brew",
            "cargo",
            "go",
            "docker",
            "kubectl",
            "helm",
            "apt",
            "apt-get",
            "dnf",
            "yum",
            "systemctl",
            "service",
            "gh",
            "tango",
        ];
        const KEYWORDS: &[&str] = &[
            "for", "in", "do", "done", "while", "until", "if", "then", "else", "elif", "fi",
            "case", "esac", "select", "function", "time", "!", "{", "}", "(", ")", "((", "))",
            "[[", "]]", "&",
        ];
        let trimmed = seg
            .trim()
            .trim_start_matches(['(', '{'])
            .trim_end_matches([')', '}']);
        let mut toks = trimmed.split_whitespace();
        // leading `NAME=value` assignments are settings, not the command
        // (`F="a.docx" && python3 …` is a python3 segment, not an `F=` one)
        let cmd = loop {
            let t = toks.next()?;
            if t == "for" || t == "select" || t == "case" {
                return None;
            }
            let name = t.split('=').next().unwrap_or("");
            if t.contains('=')
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            if KEYWORDS.contains(&t) || t.starts_with(['(', '{', ')']) {
                continue;
            }
            // a flag, a quote fragment or a `2>&1` leftover is not a program
            let ok = t.chars().next().is_some_and(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '~' | '+' | '_')
            }) && t.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '.' | '/' | '~' | '+' | '_' | '@' | ':' | '-')
            });
            if !ok {
                return None;
            }
            break t;
        };
        let mut rule = cmd.to_string();
        if SUBCOMMAND_TOOLS.contains(&cmd) {
            if let Some(sub) = toks.next().filter(|t| {
                !t.starts_with('-')
                    && t.chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                    && t.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            }) {
                rule = format!("{cmd} {sub}");
            }
        }
        Some(format!("bash:{rule}"))
    }

    /// Explain what a project's config wants to switch on, then ask yes/no.
    pub(super) fn ask_trust(&mut self, root: &str, keys: &[String], files: &[String]) {
        self.push(
            tr!("项目配置 · {root}" | "Project config · {root}"),
            Tone::Selected,
        );
        for f in files {
            self.push(format!("  {f}"), Tone::Muted);
        }
        self.push(
            tr!(
                "  含 {}：会执行命令或放宽权限，信任前不生效（其他配置已生效）" | "  Includes {}: these run commands or widen access and stay off until trusted (the rest of the config is in effect)",
                keys.join(", ")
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
                "yes",
                t("信任", "Trust"),
                t(
                    "启用这些配置并重启 serve（会话保留）",
                    "Enables them and restarts serve (the session is kept)",
                ),
            ),
            item(
                "no",
                t("不信任", "Don't trust"),
                t(
                    "记住选择，以后不再询问",
                    "Remembers the choice; never asks again",
                ),
            ),
        ];
        self.picker = Some(Picker::new(PickerKind::Trust, items));
    }
    /// The bash command's segments (`; && || |` and newlines), heredoc bodies dropped.
    /// `2>&1` stays one redirect: its `&` is not a separator (that used to save `bash:1`).
    pub(super) fn bash_segments(command: &str) -> Vec<String> {
        let stripped = Self::strip_heredocs(command);
        let chars: Vec<char> = stripped.chars().collect();
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if let Some(q) = quote {
                cur.push(c);
                if c == '\\' && q != '\'' && i + 1 < chars.len() {
                    i += 1;
                    cur.push(chars[i]);
                } else if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if c == '\\' && i + 1 < chars.len() {
                cur.push(c);
                i += 1;
                cur.push(chars[i]);
                i += 1;
                continue;
            }
            if c == '\'' || c == '"' || c == '`' {
                quote = Some(c);
                cur.push(c);
                i += 1;
                continue;
            }
            if c == '&' && i > 0 && chars[i - 1] == '>' {
                cur.push(c);
                i += 1;
                continue;
            }
            if c == ';' || c == '|' || c == '&' || c == '\n' {
                let t = cur.trim().to_string();
                if !t.is_empty() {
                    out.push(t);
                }
                cur.clear();
                i += 1;
                continue;
            }
            cur.push(c);
            i += 1;
        }
        let t = cur.trim().to_string();
        if !t.is_empty() {
            out.push(t);
        }
        out
    }

    /// Drop the body of a heredoc that ends the command (`cat > f <<EOF … EOF`,
    /// the server's stripHeredocs shape): the body is data written to a file, so
    /// its words must never be taken for commands to remember. Other text is kept.
    pub(super) fn strip_heredocs(cmd: &str) -> String {
        // walk right to left: the last `<<NAME` followed by a newline opens a body
        // that runs to a final `NAME` line
        let mut from = cmd.len();
        while let Some(at) = cmd[..from].rfind("<<") {
            let mut i = at + 2;
            let bytes = cmd.as_bytes();
            if i < bytes.len() && bytes[i] == b'-' {
                i += 1;
            }
            let quote = |c: u8| c == b'\'' || c == b'"';
            let q = i < bytes.len() && quote(bytes[i]);
            if q {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let name = &cmd[start..i];
            if q && i < bytes.len() && quote(bytes[i]) {
                i += 1;
            }
            let opens = !name.is_empty() && cmd[i..].starts_with('\n');
            let body = &cmd[i + 1..];
            let terminator = format!("\n{name}");
            let closed = opens
                && body
                    .rfind(&terminator)
                    .is_some_and(|e| body[e + terminator.len()..].trim().is_empty());
            if closed {
                return format!("{}<<{name}", &cmd[..at]);
            }
            // not a heredoc opener that runs to the end: keep looking further left
            from = at;
        }
        cmd.to_string()
    }

    /// The rules "a 始终允许" saves for a pending permission (Rust mirror of
    /// core/permissions.ts suggestRule): bash → one rule per `; && || |` segment
    /// (`osascript … && rm -f x && python3 …` → `bash:osascript`, `bash:rm`,
    /// `bash:python3`), so the whole command is covered; a write outside cwd →
    /// its directory; anything else → the tool itself. Empty when there is
    /// nothing sensible to remember.
    pub(super) fn always_rules(p: &Permission) -> Vec<String> {
        if !p.rules.is_empty() {
            return p.rules.clone();
        }
        if p.name == "bash" {
            let mut out: Vec<String> = Vec::new();
            for seg in Self::bash_segments(&p.detail) {
                if let Some(rule) = Self::bash_segment_rule(&seg)
                    && !out.contains(&rule)
                {
                    out.push(rule);
                }
            }
            return out;
        }
        if matches!(p.name.as_str(), "write" | "edit" | "office_write") {
            let path = p.detail.trim();
            if path.is_empty() {
                return Vec::new();
            }
            let dir = std::path::Path::new(path)
                .parent()
                .and_then(|d| d.to_str())
                .filter(|d| !d.is_empty())
                .unwrap_or(".");
            return vec![format!("path:{dir}")];
        }
        vec![format!("tool:{}", p.name)]
    }

    /// What "a" will remember, for the dialog's hint: "记住 osascript · rm · python3"
    /// (the rule prefixes without their `bash:` kind). None when there is nothing.
    pub(super) fn always_hint(p: &Permission) -> Option<String> {
        let rules = Self::always_rules(p);
        if rules.is_empty() {
            return None;
        }
        let names: Vec<String> = rules
            .iter()
            .map(|r| r.split_once(':').map_or(r.as_str(), |(_, v)| v).to_string())
            .collect();
        Some(names.join(" · "))
    }

    pub(super) fn answer(&mut self, serve: &mut Serve, allow: bool) {
        self.ime_restore_prev();
        if let Some(p) = self.permission.take() {
            serve.notify(json!({ "cmd": "permission", "request": p.request, "allow": allow }));
            self.push(
                format!(
                    "{} {} — {}",
                    if allow { "✓ allowed" } else { "✗ denied" },
                    p.name,
                    p.reason
                ),
                if allow { Tone::Muted } else { Tone::Error },
            );
        }
    }

    /// Enter on the masked secret prompt: hand the value over (to the waiting tool, or write
    /// it into ~/.tango/env for `/secret`). Only the variable name is printed.
    pub(super) fn submit_secret(&mut self, serve: &mut Serve) {
        let Some(sp) = self.secret.take() else { return };
        self.ime_restore_prev();
        let value = sp.value.trim().to_string();
        if value.is_empty() {
            if let Some(req) = sp.request {
                serve.notify(json!({ "cmd": "secret_answer", "request": req, "value": Value::Null }));
            }
            self.push(
                tr!("未输入任何内容，{name} 未改动" | "Nothing entered — {name} is unchanged", name = sp.name),
                Tone::Muted,
            );
            return;
        }
        if let Some(req) = sp.request {
            serve.notify(json!({ "cmd": "secret_answer", "request": req, "value": value }));
            self.push(
                tr!(
                    "🔒 已提交 {name}（值不回显，保存结果见工具结果）" |
                    "🔒 Submitted {name} (value hidden; the tool result says whether it was saved)",
                    name = sp.name
                ),
                Tone::Muted,
            );
            return;
        }
        match tango_core::env_file::set_env_var(&sp.name, &value) {
            Ok(path) => self.push(
                tr!(
                    "🔒 已保存 {name} 到 {path}（值不回显，也不写入会话记录）" |
                    "🔒 Saved {name} to {path} (value hidden and not written to the session)",
                    name = sp.name,
                    path = path.display()
                ),
                Tone::Muted,
            ),
            Err(e) => self.push(
                tr!("保存 {name} 失败：{e}" | "Could not save {name}: {e}", name = sp.name),
                Tone::Error,
            ),
        }
    }

    /// Esc on the masked secret prompt: tell a waiting tool there is no value.
    pub(super) fn cancel_secret(&mut self, serve: &mut Serve) {
        let Some(sp) = self.secret.take() else { return };
        self.ime_restore_prev();
        if let Some(req) = sp.request {
            serve.notify(json!({ "cmd": "secret_answer", "request": req, "value": Value::Null }));
        }
        self.push(
            tr!("已取消 {name}（未保存）" | "Cancelled {name} (nothing saved)", name = sp.name),
            Tone::Muted,
        );
    }
}
