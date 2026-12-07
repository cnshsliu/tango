//! Port of src/core/skills.ts: /save-as-skill drafts and their promotion to SKILL.md.
use crate::jsstr::{self, collapse_ws, is_js_ws, take16};
use crate::types::{ContentBlock, Message, Role};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn drafts_dir() -> PathBuf {
    crate::paths::tango_dir().join("skill-drafts")
}

/// kebab-case slug; keeps letters/digits of any script, other runs become single dashes.
pub fn slugify(name: &str) -> String {
    let lower = jsstr::trim(name).to_lowercase();
    static LN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ln = LN.get_or_init(|| regex::Regex::new(r"^[\p{L}\p{N}]$").unwrap());
    let mut out = String::new();
    let mut buf = [0u8; 4];
    for c in lower.chars() {
        let keep = c == '-' || ln.is_match(c.encode_utf8(&mut buf));
        let c = if keep && !(is_js_ws(c) || c == '_') {
            c
        } else {
            '-'
        };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    let s = out.trim_matches('-');
    if s.is_empty() {
        "skill".into()
    } else {
        s.into()
    }
}

const SUMMARY_CHARS: usize = 1_200;

fn text_of(m: &Message) -> String {
    let parts: Vec<&str> = m
        .content
        .iter()
        .filter_map(|b| {
            if let ContentBlock::Text { text } = b {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    jsstr::trim(&collapse_ws(&parts.join(" "))).to_string()
}

/// JSON.stringify of a tool input (serde with preserve_order matches for plain JSON values).
fn stringify(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn summarize_call(input: &Value) -> String {
    let empty = serde_json::Map::new();
    let i = input.as_object().unwrap_or(&empty);
    let key = ["command", "path", "url", "query", "pattern"]
        .into_iter()
        .find(|k| i.get(*k).map(Value::is_string).unwrap_or(false));
    let detail = match key {
        Some(k) => i[k].as_str().unwrap().to_string(),
        None => {
            if input.is_null() {
                "{}".into()
            } else {
                stringify(input)
            }
        }
    };
    let cut = if jsstr::len16(&detail) > 100 {
        take16(&detail, 100) + "…"
    } else {
        detail
    };
    jsstr::trim(&collapse_ws(&cut)).to_string()
}

/// Every user turn, plus the tool calls of each assistant turn.
pub fn extract_steps(messages: &[Message]) -> Vec<String> {
    let mut steps = Vec::new();
    let mut n = 0;
    for m in messages {
        match m.role {
            Role::User => {
                let t = text_of(m);
                if !t.is_empty() && !t.starts_with("<summary") {
                    steps.push(format!("用户: {}", take16(&t, 400)));
                }
            }
            Role::Assistant => {
                let calls: Vec<String> = m
                    .content
                    .iter()
                    .filter_map(|b| {
                        if let ContentBlock::ToolCall { name, input, .. } = b {
                            Some(format!("{name}({})", summarize_call(input)))
                        } else {
                            None
                        }
                    })
                    .collect();
                if calls.is_empty() {
                    continue;
                }
                n += 1;
                steps.push(format!(
                    "第 {n} 轮工具: {}",
                    take16(&calls.join(" → "), 600)
                ));
            }
        }
    }
    steps
}

pub fn render_draft(description: &str, steps: &[String], cwd: &str, date: &str) -> String {
    let _summary = take16(&steps.join("\n"), SUMMARY_CHARS);
    let list = if steps.is_empty() {
        "- （本次会话没有可提取的步骤）".to_string()
    } else {
        steps
            .iter()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "---\nname: {description}\ndescription: 由 tango 会话自动记录的工作流程草稿，补全触发场景和步骤后生效。\n---\n\n# {description}\n\n用户在 {cwd} 的会话中走过以下流程（于 {date} 保存）。\n补全下面的「步骤」，写清触发场景，然后运行 /save-as-skill 定稿。\n\n## 触发场景\n\n（何时该用这个技能？写清楚关键词，模型靠它匹配。）\n\n## 步骤\n\n{list}\n\n## 注意\n\n（容易出错的地方、依赖的命令、环境变量。）\n"
    )
}

pub fn save_draft(
    title: &str,
    description: Option<&str>,
    messages: &[Message],
    cwd: &str,
) -> Result<(String, String), String> {
    let slug = slugify(title);
    let dir = drafts_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{slug}.draft.md"));
    let fs = file.to_string_lossy().into_owned();
    if file.exists() {
        return Err(format!(
            "draft already exists: {fs}\nedit or rename it first"
        ));
    }
    let desc = description
        .map(jsstr::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(title);
    std::fs::write(
        &file,
        render_draft(
            desc,
            &extract_steps(messages),
            cwd,
            &crate::context::today_iso(),
        ),
    )
    .map_err(|e| e.to_string())?;
    Ok((fs, slug))
}

fn is_lt(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `/^key:\s*(.+)$/m.exec(body)?.[1]`, trimmed (\s* may cross line breaks, as in JS).
fn fm_line(body: &str, key: &str) -> Option<String> {
    let mut starts = vec![0usize];
    for (i, c) in body.char_indices() {
        if is_lt(c) {
            starts.push(i + c.len_utf8());
        }
    }
    let pat = format!("{key}:");
    for st in starts {
        let Some(rest) = body[st..].strip_prefix(&pat) else {
            continue;
        };
        let ws: Vec<char> = rest.chars().take_while(|c| is_js_ws(*c)).collect();
        let after: String = rest
            .chars()
            .skip(ws.len())
            .take_while(|c| !is_lt(*c))
            .collect();
        if !after.is_empty() {
            return Some(jsstr::trim(&after).to_string());
        }
        // backtrack: the last run of non-break whitespace before the end can be (.+)
        let tail: String = ws.iter().rev().take_while(|c| !is_lt(**c)).collect();
        let at_end = rest.chars().count() == ws.len();
        if !tail.is_empty() && at_end {
            return Some(String::new());
        }
    }
    None
}

fn is_absolute(p: &str) -> bool {
    Path::new(p).is_absolute()
}

pub fn promote_draft(draft_file: &str, root: &str) -> Result<(String, String), String> {
    let src = if draft_file.contains('/') || draft_file.contains('\\') || is_absolute(draft_file) {
        PathBuf::from(draft_file)
    } else {
        drafts_dir().join(draft_file)
    };
    let ss = src.to_string_lossy().into_owned();
    if !src.exists() {
        return Err(format!(
            "draft not found: {draft_file} (see {})",
            drafts_dir().to_string_lossy()
        ));
    }
    let body = std::fs::read_to_string(&src).map_err(|e| e.to_string())?;
    let fm = crate::context::frontmatter_body(&body);
    let desc = fm
        .and_then(|f| fm_line(f, "description"))
        .filter(|d| !d.is_empty());
    if desc
        .as_deref()
        .map(|d| d.starts_with("由 tango 会话"))
        .unwrap_or(true)
    {
        return Err(format!("{ss}: fill in a real \"description:\" first — it is how the model knows when to use this skill"));
    }
    let base = match ss.rfind('/') {
        Some(i) => &ss[i + 1..],
        None => ss.as_str(),
    };
    let base = base.strip_suffix(".draft.md").unwrap_or(base);
    let name = fm
        .and_then(|f| fm_line(f, "name"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| base.to_string());
    let slug = slugify(&name);
    let dir = Path::new(root).join(&slug);
    let ds = dir.to_string_lossy().into_owned();
    if dir.exists() {
        return Err(format!(
            "skill already exists: {ds}\nremove it first to overwrite"
        ));
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("SKILL.md");
    std::fs::write(&file, &body).map_err(|e| e.to_string())?;
    crate::fs_retry::rename_retry(&src, Path::new(&format!("{ss}.done")))
        .map_err(|e| e.to_string())?;
    Ok((ds, file.to_string_lossy().into_owned()))
}

pub fn list_drafts() -> Vec<String> {
    let d = drafts_dir();
    let mut names: Vec<String> = std::fs::read_dir(&d)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|f| f.ends_with(".draft.md"))
                .collect()
        })
        .unwrap_or_default();
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    names
        .into_iter()
        .map(|f| d.join(f).to_string_lossy().into_owned())
        .collect()
}
