//! Reasoning levels per model family and how each API spells them. Mirrors src/core/models/reasoning.ts.
use regex::Regex;
use serde_json::{json, Map, Value};

pub const DEFAULT_EFFORTS: &[&str] = &["low", "medium", "high"];

pub fn effort_note(level: &str) -> &'static str {
    match level {
        "none" => "不思考",
        "minimal" => "几乎不推理",
        "low" => "轻度推理",
        "medium" => "中等推理",
        "high" => "增强推理",
        "xhigh" => "更强推理",
        "max" => "最深推理",
        "ultra" => "极致推理",
        _ => "",
    }
}

pub fn is_effort_off(level: &str) -> bool {
    level == "none" || level == "minimal"
}

fn both_off(levels: &[&str]) -> Vec<String> {
    if levels.iter().any(|l| is_effort_off(l)) {
        let mut v: Vec<String> = levels
            .iter()
            .filter(|l| !is_effort_off(l))
            .map(|s| s.to_string())
            .collect();
        v.push("none".into());
        v
    } else {
        levels.iter().map(|s| s.to_string()).collect()
    }
}

pub struct ClaudeInfo {
    pub family: String,
    pub major: u32,
    pub minor: u32,
    pub modern: bool,
}

pub fn claude_info(model: &str) -> Option<ClaudeInfo> {
    let id = model.to_lowercase();
    let id = id.rsplit('/').next().unwrap_or("");
    let re =
        Regex::new(r"(?:^|claude-)(opus|sonnet|haiku|fable|mythos)-(\d+)(?:[.-](\d+))?").unwrap();
    let re2 = Regex::new(r"claude-(\d+)(?:[.-](\d+))?-(opus|sonnet|haiku|fable|mythos)").unwrap();
    let (family, major, minor) = if let Some(m) = re.captures(id) {
        (
            m.get(1).unwrap().as_str().to_string(),
            m.get(2).unwrap().as_str().parse().unwrap_or(0),
            m.get(3)
                .map(|x| x.as_str().parse().unwrap_or(0))
                .unwrap_or(0),
        )
    } else if let Some(m) = re2.captures(id) {
        (
            m.get(3).unwrap().as_str().to_string(),
            m.get(1).unwrap().as_str().parse().unwrap_or(0),
            m.get(2)
                .map(|x| x.as_str().parse().unwrap_or(0))
                .unwrap_or(0),
        )
    } else {
        return None;
    };
    Some(ClaudeInfo {
        modern: major > 4 || (major == 4 && minor >= 6),
        family,
        major,
        minor,
    })
}

fn glm_info(model: &str) -> Option<(u32, u32)> {
    let id = model.to_lowercase();
    let id = id.rsplit('/').next().unwrap_or("");
    let m = Regex::new(r"^glm-(\d+)(?:[.-](\d+))?")
        .unwrap()
        .captures(id)?;
    Some((
        m.get(1).unwrap().as_str().parse().unwrap_or(0),
        m.get(2)
            .map(|x| x.as_str().parse().unwrap_or(0))
            .unwrap_or(0),
    ))
}

fn base_id(model: &str) -> String {
    let id = model.to_lowercase();
    let id = id.rsplit('/').next().unwrap_or("").to_string();
    id.trim_end_matches(":free").to_string()
}

pub fn efforts_for(spec: &Value) -> Vec<String> {
    if let Some(a) = spec["efforts"].as_array() {
        return a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
    }
    if spec["reasoning"] == json!(false) {
        return Vec::new();
    }
    let id = base_id(spec["model"].as_str().unwrap_or(""));
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    if let Some(c) = claude_info(&id) {
        return if c.modern {
            s(&["low", "medium", "high", "xhigh", "max"])
        } else {
            s(&["low", "medium", "high"])
        };
    }
    if let Some((major, minor)) = glm_info(&id) {
        if major > 5 || (major == 5 && minor >= 3) {
            return s(&["low", "high", "max"]);
        }
        if major == 5 && minor == 2 {
            return both_off(&["none", "minimal", "low", "medium", "high", "xhigh", "max"]);
        }
        return Vec::new();
    }
    let rules: &[(&str, &[&str])] = &[
        (r"^gpt-5\.5-pro", &["medium", "high", "xhigh"]),
        (
            r"^gpt-5(\.\d+)?-codex",
            &["none", "low", "medium", "high", "xhigh"],
        ),
        (r"^gpt-5", &["none", "low", "medium", "high", "xhigh"]),
        (r"^gpt-6", &["low", "medium", "high", "xhigh", "max"]),
        (r"^o[134](?:-|$)", &["low", "medium", "high"]),
        (r"^deepseek-(v4|flash)", &["low", "high", "max"]),
        (r"^deepseek", &[]),
        (r"^kimi-k3", &["low", "high", "max"]),
        (r"^kimi", &[]),
        (r"^grok-build", &[]),
        (r"^grok", &["low", "medium", "high", "xhigh"]),
        (r"^gemini", &["low", "medium", "high"]),
        (r"^qwen", &["low", "medium", "xhigh"]),
        (r"^minimax", &[]),
        (r"^mistral-large-4", &["low", "medium", "high"]),
    ];
    for (p, levels) in rules {
        if Regex::new(p).unwrap().is_match(&id) {
            return s(levels);
        }
    }
    s(DEFAULT_EFFORTS)
}

pub fn anthropic_effort(model: &str, level: &str, max_tokens: u64) -> Value {
    let off = is_effort_off(level);
    let claude = claude_info(model);
    if let Some(c) = &claude {
        if !c.modern {
            let mut budget: u64 = if level == "high" {
                16_000
            } else if level == "medium" {
                8_000
            } else {
                4_000
            };
            budget = budget.min(max_tokens.saturating_sub(1024).max(1024));
            let mut out = Map::new();
            out.insert("max_tokens".into(), json!(max_tokens.max(budget + 1024)));
            if !off {
                out.insert(
                    "thinking".into(),
                    json!({"type":"enabled","budget_tokens":budget}),
                );
            }
            return Value::Object(out);
        }
    }
    let mut out = Map::new();
    out.insert("max_tokens".into(), json!(max_tokens.max(2048)));
    out.insert("thinking".into(), json!({"type": if off { "disabled" } else if claude.is_some() { "adaptive" } else { "enabled" }}));
    if !off {
        out.insert("output_config".into(), json!({"effort": level}));
    }
    Value::Object(out)
}

pub fn openai_effort(model: &str, base_url: &str, level: &str) -> Value {
    let id = model.to_lowercase();
    let id = id.rsplit('/').next().unwrap_or("");
    let off = is_effort_off(level);
    let mut out = Map::new();
    if base_url.contains("openrouter.ai") {
        out.insert("reasoning".into(), json!({"effort": level}));
    } else {
        out.insert("reasoning_effort".into(), json!(level));
    }
    if Regex::new(r"deepseek|glm").unwrap().is_match(id) {
        out.insert(
            "thinking".into(),
            json!({"type": if off { "disabled" } else { "enabled" }}),
        );
    }
    if id.contains("qwen") {
        out.insert("enable_thinking".into(), json!(!off));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn families_and_levels() {
        assert_eq!(
            efforts_for(&json!({"model":"claude-opus-5-5"})),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            efforts_for(&json!({"model":"claude-sonnet-4-5"})),
            vec!["low", "medium", "high"]
        );
        assert_eq!(
            efforts_for(&json!({"model":"glm-5.4"})),
            vec!["low", "high", "max"]
        );
        assert_eq!(
            efforts_for(&json!({"model":"glm-5.2"})),
            vec!["low", "medium", "high", "xhigh", "max", "none"]
        );
        assert_eq!(
            efforts_for(&json!({"model":"gpt-5.5-pro"})),
            vec!["medium", "high", "xhigh"]
        );
        assert_eq!(
            efforts_for(&json!({"model":"qwen3.8-max"})),
            vec!["low", "medium", "xhigh"]
        );
        assert!(efforts_for(&json!({"model":"kimi-k2.7"})).is_empty());
        assert_eq!(
            efforts_for(&json!({"model":"unknown"})),
            vec!["low", "medium", "high"]
        );
        assert!(efforts_for(&json!({"model":"x","reasoning":false})).is_empty());
        assert_eq!(
            efforts_for(&json!({"model":"x","efforts":["a"]})),
            vec!["a"]
        );
    }
    #[test]
    fn effort_spellings() {
        assert_eq!(
            openai_effort("glm-5.4", "https://x/v1", "high"),
            json!({"reasoning_effort":"high","thinking":{"type":"enabled"}})
        );
        assert_eq!(
            openai_effort("qwen3.8-max", "https://x/v1", "none"),
            json!({"reasoning_effort":"none","enable_thinking":false})
        );
        assert_eq!(
            openai_effort("m", "https://openrouter.ai/api/v1", "low"),
            json!({"reasoning":{"effort":"low"}})
        );
        assert_eq!(
            anthropic_effort("claude-opus-5-5", "high", 8192),
            json!({"max_tokens":8192,"thinking":{"type":"adaptive"},"output_config":{"effort":"high"}})
        );
        assert_eq!(
            anthropic_effort("claude-sonnet-4-5", "high", 8192),
            json!({"max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":7168}})
        );
        assert_eq!(
            anthropic_effort("glm-5.4", "none", 8192),
            json!({"max_tokens":8192,"thinking":{"type":"disabled"}})
        );
    }
}
