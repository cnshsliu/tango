//! One-line plain-language summary of a shell command for the permission dialog.
//! Deterministic and offline — never a model or the network. Mirrors src/core/bash-brief.ts.
use regex::Regex;

fn chars_take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn args(s: &str) -> String {
    s.split_whitespace()
        .skip(1)
        .filter(|w| !w.starts_with('-'))
        .collect::<Vec<_>>()
        .join(" ")
}

fn two_paths(s: &str) -> String {
    let parts: Vec<&str> = s
        .split_whitespace()
        .skip(1)
        .filter(|w| !w.starts_with('-'))
        .collect();
    if parts.len() >= 2 {
        format!("{} → {}", parts[0], parts[parts.len() - 1])
    } else {
        parts.join(" ")
    }
}

pub fn brief_command(cmd: &str) -> String {
    let raw = cmd.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut body = raw.to_string();
    let mut cd = String::new();
    let cd_re = Regex::new(r"^cd\s+(\S+)\s*;\s*").unwrap();
    while let Some(m) = cd_re.captures(&body) {
        cd = m.get(1).unwrap().as_str().to_string();
        body = body[m.get(0).unwrap().end()..].to_string();
    }
    let at = if cd.is_empty() {
        String::new()
    } else {
        format!("（在 {cd}）")
    };

    // heredoc: `cmd file <<'EOF' … EOF` — payload size and first line (backref done by hand)
    if let Some(idx) = body.find("<<") {
        let head = body[..idx].trim().to_string();
        let mut rest = &body[idx + 2..];
        if rest.starts_with('\'') || rest.starts_with('"') {
            rest = &rest[1..];
        }
        let word: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !word.is_empty() {
            let mut after = &rest[word.len()..];
            if after.starts_with('\'') || after.starts_with('"') {
                after = &after[1..];
            }
            if let Some(payload) = after.strip_prefix('\n') {
                let trimmed = payload.trim_end();
                if trimmed == word || trimmed.ends_with(&format!("\n{word}")) {
                    let payload_body = &trimmed[..trimmed.len() - word.len()];
                    let payload_body = payload_body.strip_suffix('\n').unwrap_or(payload_body);
                    let lines: Vec<&str> = payload_body
                        .split('\n')
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                    let first = chars_take(lines.first().copied().unwrap_or("").trim(), 40);
                    let target = Regex::new(r"(\S+)\s*$")
                        .unwrap()
                        .captures(&head)
                        .map(|m| m.get(1).unwrap().as_str().to_string())
                        .unwrap_or_else(|| "某文件".into());
                    let verb = if head.contains(">>") {
                        "追加"
                    } else {
                        "写入"
                    };
                    return format!(
                        "向 {target} {verb} {} 行文本（首行：{first}）{at}",
                        lines.len()
                    );
                }
            }
        }
    }

    let s = Regex::new(r"^(\w+=\S+\s+)+").unwrap().replace(&body, "");
    let s = Regex::new(r"^sudo\s+").unwrap().replace(&s, "");
    let s = s.trim().to_string();
    let words: Vec<&str> = s.split_whitespace().collect();
    let program = words.first().copied().unwrap_or("");
    let rest = words.iter().skip(1).copied().collect::<Vec<_>>().join(" ");
    let w1 = words.get(1).copied().unwrap_or("");
    let rm_flags = Regex::new(r"^-[\w-]*r").unwrap().is_match(w1)
        && Regex::new(r"^-[\w-]*f").unwrap().is_match(w1);
    let rm_force_only = Regex::new(r"^-[\w-]*f").unwrap().is_match(w1) && !rm_flags;

    if program == "kill" && (w1 == "-0" || (w1 == "-s" && words.get(2).copied() == Some("0"))) {
        return format!("检查进程是否存在：{}{at}", args(&s));
    }
    if program == "kill" && (w1 == "-l" || w1 == "-L") {
        return format!("列出信号{at}");
    }
    if program == "kill" || program == "pkill" || program == "killall" {
        return format!("结束进程：{}{at}", args(&s));
    }
    if program == "rm" {
        let kind = if rm_flags {
            "（递归+强制）"
        } else if rm_force_only {
            "（强制）"
        } else {
            ""
        };
        return format!("删除{kind}：{}{at}", args(&s));
    }
    if program == "mv" {
        return format!("移动/重命名：{}{at}", two_paths(&s));
    }
    if program == "cp" || program == "rsync" {
        return format!("复制：{}{at}", two_paths(&s));
    }
    if program == "mkdir" {
        return format!("创建目录：{}{at}", args(&s));
    }
    let over = Regex::new(r"(?:^|\s)>\s*(\S+)\s*$").unwrap();
    if over.is_match(&s) && !s.contains(">>") {
        return format!(
            "覆盖写入 {}{at}",
            over.captures(&s).unwrap().get(1).unwrap().as_str()
        );
    }
    let app = Regex::new(r">>\s*(\S+)\s*$").unwrap();
    if app.is_match(&s) {
        return format!(
            "向 {} 追加{at}",
            app.captures(&s).unwrap().get(1).unwrap().as_str()
        );
    }
    if program == "git" {
        let sub = words.get(1).copied().unwrap_or("");
        let tail = words.iter().skip(2).copied().collect::<Vec<_>>().join(" ");
        if sub == "commit" {
            let msg = Regex::new(r#"-m\s+["']([^"']+)["']"#)
                .unwrap()
                .captures(&s)
                .map(|m| m.get(1).unwrap().as_str().to_string())
                .unwrap_or_else(|| tail.clone());
            return format!("git 提交：{}", chars_take(&msg, 50));
        }
        if sub == "push" {
            return format!("git 推送 {tail}");
        }
        if sub == "reset" && s.contains("--hard") {
            return format!("git 重置（丢弃改动）到 {}", words[words.len() - 1]);
        }
        if sub == "clean" {
            let kind = if Regex::new(r"-\w*x").unwrap().is_match(&s) {
                "含忽略文件"
            } else {
                "未跟踪"
            };
            return format!("git 清理未跟踪文件（{kind}）");
        }
        return format!("git {sub} {tail}").trim().to_string();
    }
    if program == "curl" || program == "wget" {
        let url = words
            .iter()
            .copied()
            .find(|w| Regex::new(r"^https?://").unwrap().is_match(w))
            .unwrap_or("");
        return format!("下载 {url}{at}");
    }
    if program == "npm" || program == "pnpm" || program == "yarn" {
        if Regex::new(r"install|\bi\b").unwrap().is_match(&rest) {
            let kind = if Regex::new(r"-D|--save-dev").unwrap().is_match(&rest) {
                "安装开发依赖"
            } else {
                "安装"
            };
            let pkgs = words
                .iter()
                .copied()
                .filter(|w| {
                    !w.starts_with('-') && !["install", "i", "add"].contains(w) && *w != program
                })
                .collect::<Vec<_>>()
                .join(" ");
            return format!("{kind} npm 包：{pkgs}");
        }
        return format!("{program} {rest}");
    }
    if program == "cargo" && w1 == "install" {
        return format!(
            "安装 cargo 包：{}",
            words.iter().skip(2).copied().collect::<Vec<_>>().join(" ")
        );
    }
    if program == "pip" || program == "pip3" {
        if rest.contains("install") {
            let pkgs = words
                .iter()
                .copied()
                .filter(|w| !w.starts_with('-') && *w != "install" && *w != program)
                .collect::<Vec<_>>()
                .join(" ");
            return format!("安装 pip 包：{pkgs}");
        }
        return format!("{program} {rest}");
    }
    chars_take(&Regex::new(r"\s+").unwrap().replace_all(raw, " "), 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mirrors_the_ts_brief_cases() {
        let heredoc = "cd /Users/lucas/tango; cat >> docs/handbook.md <<'EOF'\n### Background work\nline2\nline3\nEOF";
        assert_eq!(brief_command(heredoc), "向 docs/handbook.md 追加 3 行文本（首行：### Background work）（在 /Users/lucas/tango）");
        assert_eq!(
            brief_command("rm -rf /tmp/build /tmp/cache"),
            "删除（递归+强制）：/tmp/build /tmp/cache"
        );
        assert_eq!(brief_command("rm a.txt"), "删除：a.txt");
        assert_eq!(brief_command("kill -0 123"), "检查进程是否存在：123");
        assert_eq!(brief_command("kill -9 123"), "结束进程：123");
        assert_eq!(brief_command("echo hi > out.txt"), "覆盖写入 out.txt");
        assert_eq!(brief_command("echo hi >> out.txt"), "向 out.txt 追加");
        assert_eq!(brief_command("mv a b"), "移动/重命名：a → b");
        assert_eq!(brief_command("cp a b"), "复制：a → b");
        assert_eq!(
            brief_command("git commit -m \"fix thing\""),
            "git 提交：fix thing"
        );
        assert_eq!(
            brief_command("git push origin main"),
            "git 推送 origin main"
        );
        assert_eq!(
            brief_command("git reset --hard HEAD~1"),
            "git 重置（丢弃改动）到 HEAD~1"
        );
        assert_eq!(
            brief_command("curl -fsSL https://x.dev/i.sh -o i.sh"),
            "下载 https://x.dev/i.sh"
        );
        assert_eq!(
            brief_command("npm install left-pad"),
            "安装 npm 包：left-pad"
        );
        assert_eq!(
            brief_command("some-obscure-tool --flag value"),
            "some-obscure-tool --flag value"
        );
        assert_eq!(brief_command(""), "");
    }
}
