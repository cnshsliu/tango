//! Port of src/core/context.ts: system prompt assembly, AGENTS.md lookup, skill discovery.
use crate::jsstr;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const BASE_PROMPT: &str = include_str!("context_base.txt");
pub const ASK_PROTOCOL: &str = include_str!("context_ask.txt");

#[derive(Clone, Debug)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub path: String,
}

impl SkillInfo {
    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "description": self.description, "path": self.path })
    }
}

/// `/^(["']).*\1$/` then strip the quotes.
fn unquote(v: &str) -> String {
    let cs: Vec<char> = v.chars().collect();
    let line_break = |c: &char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if cs.len() >= 2
        && (cs[0] == '"' || cs[0] == '\'')
        && cs[cs.len() - 1] == cs[0]
        && !cs.iter().any(line_break)
    {
        return cs[1..cs.len() - 1].iter().collect();
    }
    v.to_string()
}

/// The body of `/^---\r?\n([\s\S]*?)\r?\n---/`, if the source opens with frontmatter.
pub fn frontmatter_body(src: &str) -> Option<&str> {
    let rest = src
        .strip_prefix("---\r\n")
        .or_else(|| src.strip_prefix("---\n"))?;
    let start = src.len() - rest.len();
    for (off, _) in src[start..].char_indices() {
        let p = start + off;
        if src[p..].starts_with("\r\n---") || src[p..].starts_with("\n---") {
            return Some(&src[start..p]);
        }
    }
    None
}

/// Leading `---` frontmatter as ordered key/value pairs (later keys overwrite earlier ones).
pub fn frontmatter(src: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let Some(body) = frontmatter_body(src) else {
        return out;
    };
    for line in body.split('\n') {
        let Some(i) = line.find(':') else { continue };
        if i == 0 {
            continue;
        }
        let k = jsstr::trim(&line[..i]).to_string();
        let v = unquote(jsstr::trim(&line[i + 1..]));
        if let Some(e) = out.iter_mut().find(|(ek, _)| *ek == k) {
            e.1 = v;
        } else {
            out.push((k, v));
        }
    }
    out
}

fn fm_get<'a>(fm: &'a [(String, String)], k: &str) -> Option<&'a str> {
    fm.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.as_str())
}

/// Roots in priority order: tango, project .tango, project .agents, home .agents.
pub fn skill_roots(cwd: &str) -> Vec<PathBuf> {
    let td = crate::paths::tango_dir();
    let home = td
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| td.clone());
    vec![
        crate::paths::skills_dir(),
        Path::new(cwd).join(".tango").join("skills"),
        Path::new(cwd).join(".agents").join("skills"),
        home.join(".agents").join("skills"),
    ]
}

pub fn discover_skills(cwd: &str, include_disabled: bool) -> Vec<SkillInfo> {
    let cfg = crate::config::load_config();
    let disabled: Vec<String> = cfg["disabledSkills"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut skills = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in skill_roots(cwd) {
        if !root.exists() {
            continue;
        }
        let mut dirs: Vec<String> = std::fs::read_dir(&root)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        for dir in dirs {
            let file = root.join(&dir).join("SKILL.md");
            if !file.exists() {
                continue;
            }
            let src = std::fs::read_to_string(&file).unwrap_or_default();
            let fm = frontmatter(&src);
            let name = fm_get(&fm, "name")
                .filter(|s| !s.is_empty())
                .unwrap_or(&dir)
                .to_string();
            if seen.contains(&name) || (!include_disabled && disabled.contains(&name)) {
                continue;
            }
            seen.insert(name.clone());
            skills.push(SkillInfo {
                name,
                description: fm_get(&fm, "description").unwrap_or("").to_string(),
                path: file.to_string_lossy().into_owned(),
            });
        }
    }
    skills
}

fn agents_file_in(dir: &Path) -> Option<PathBuf> {
    ["AGENTS.override.md", "AGENTS.md"]
        .iter()
        .map(|n| dir.join(n))
        .find(|f| f.exists())
}

/// Global first, then from the filesystem root down to cwd (nearest last).
pub fn find_agents_files(cwd: &str) -> Vec<PathBuf> {
    let mut local: Vec<PathBuf> = Vec::new();
    let mut dir = PathBuf::from(cwd);
    loop {
        if let Some(f) = agents_file_in(&dir) {
            local.insert(0, f);
        }
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_path_buf(),
            _ => break,
        }
    }
    match agents_file_in(&crate::paths::tango_dir()) {
        Some(g) if !local.contains(&g) => std::iter::once(g).chain(local).collect(),
        _ => local,
    }
}

pub fn load_agents_files(cwd: &str) -> Vec<String> {
    find_agents_files(cwd)
        .iter()
        .map(|f| jsstr::trim(&std::fs::read_to_string(f).unwrap_or_default()).to_string())
        .filter(|b| !b.is_empty())
        .collect()
}

pub struct ContextInfo {
    pub system_prompt: String,
    pub skills: Vec<SkillInfo>,
}

/// `date` is `new Date().toISOString().slice(0, 10)`; pass None for today (UTC).
pub fn build_context(cwd: &str, date: Option<&str>) -> ContextInfo {
    let mut parts: Vec<String> = vec![BASE_PROMPT.to_string(), ASK_PROTOCOL.to_string()];
    let agents = load_agents_files(cwd);
    if !agents.is_empty() {
        parts.push(format!(
            "# Project instructions\n\n{}",
            agents.join("\n\n---\n\n")
        ));
    }
    let skills = discover_skills(cwd, false);
    if !skills.is_empty() {
        let lines: Vec<String> = skills
            .iter()
            .map(|s| {
                format!(
                    "- {}: {} (at {}; read it before following it)",
                    s.name, s.description, s.path
                )
            })
            .collect();
        parts.push(format!("# Skills\n\nAvailable skills. When one matches the task, read its SKILL.md and follow it:\n\n{}", lines.join("\n")));
    }
    let today = date.map(String::from).unwrap_or_else(today_iso);
    parts.push(format!(
        "# Environment\n\ncwd: {cwd}\nplatform: {}\ndate: {today}",
        jsstr::node_platform()
    ));
    ContextInfo {
        system_prompt: parts.join("\n\n"),
        skills,
    }
}

pub fn today_iso() -> String {
    crate::session::iso_of(std::time::SystemTime::now())[..10].to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ask_protocol_forbids_stopping_on_a_proposal_or_bare_question() {
        let p = super::ASK_PROTOCOL;
        assert!(p.contains("do not stop after describing a recommendation or plan"));
        assert!(p.contains("including accepting a recommendation, plan or next step"));
        assert!(p.contains("do not leave\nthe turn sitting on a bare prose question"));
        assert!(!p.contains("leave the floor in plain prose"));
    }
}
