//! LSP answer formatting ported from src/core/tools/lsp.ts (positionOn / formatLocations /
//! formatSymbols / formatHover / notReady). The JSON-RPC client itself lands with M5; these
//! pure formatters are what parity pins against the TS today.
use serde_json::Value;

const SYMBOL_KINDS: &[&str] = &[
    "",
    "file",
    "module",
    "namespace",
    "package",
    "class",
    "method",
    "property",
    "field",
    "constructor",
    "enum",
    "interface",
    "function",
    "variable",
    "constant",
    "string",
    "number",
    "boolean",
    "array",
    "object",
    "key",
    "null",
    "enum member",
    "struct",
    "event",
    "operator",
    "type parameter",
];

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// 0-based character offset: column (1-based) when given, else whole-word start of symbol,
/// else plain indexOf, else first non-space char.
pub fn position_on(line_text: &str, symbol: Option<&str>, column: Option<u64>) -> Option<usize> {
    let chars: Vec<char> = line_text.chars().collect();
    if let Some(c) = column {
        if c > 0 {
            return Some(((c - 1) as usize).min(chars.len()));
        }
    }
    if let Some(sym) = symbol {
        if !sym.is_empty() {
            let mut from = 0usize;
            while let Some(pos) = line_text[from..].find(sym) {
                let at = from + pos;
                let before_ok = at == 0 || !is_word(chars[at - 1]);
                let after = at + sym.len();
                let after_ok = after >= chars.len() || !is_word(chars[after]);
                if before_ok && after_ok {
                    return Some(at);
                }
                from = at + sym.len().max(1);
            }
            return line_text.find(sym);
        }
    }
    Some(chars.iter().position(|c| !c.is_whitespace()).unwrap_or(0))
}

pub fn file_url_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = if rest.starts_with('/') {
        rest.to_string()
    } else {
        // file://localhost/path or file://host/path — only localhost is local
        let slash = rest.find('/')?;
        if &rest[..slash] != "localhost" {
            return None;
        }
        rest[slash..].to_string()
    };
    Some(percent_decode(&path))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn show(file: &str, cwd: &str) -> String {
    let f = std::path::Path::new(file);
    let c = std::path::Path::new(cwd);
    match pathdiff_relative(c, f) {
        Some(r) if !r.starts_with("..") && !std::path::Path::new(&r).is_absolute() => r,
        _ => file.to_string(),
    }
}

fn pathdiff_relative(base: &std::path::Path, target: &std::path::Path) -> Option<String> {
    let b: Vec<_> = base.components().collect();
    let t: Vec<_> = target.components().collect();
    let mut i = 0;
    while i < b.len() && i < t.len() && b[i] == t[i] {
        i += 1;
    }
    let mut out: Vec<String> = Vec::new();
    for _ in i..b.len() {
        out.push("..".to_string());
    }
    for c in &t[i..] {
        out.push(c.as_os_str().to_string_lossy().into_owned());
    }
    Some(out.join("/"))
}

fn line_of(file: &str, line0: usize) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let lines: Vec<&str> = text.split('\n').collect();
    lines
        .get(line0)
        .copied()
        .unwrap_or("")
        .trim()
        .chars()
        .take(160)
        .collect()
}

fn start_of(loc: &Value) -> Option<(u64, u64)> {
    let range = loc
        .get("targetSelectionRange")
        .or(loc.get("targetRange"))
        .or(loc.get("range"))?;
    let s = range.get("start")?;
    Some((s.get("line")?.as_u64()?, s.get("character")?.as_u64()?))
}

/// Location | LocationLink | arrays → "path:line:col  source line", deduped.
pub fn format_locations(result: &Value, cwd: &str, limit: usize) -> Vec<String> {
    let list: Vec<&Value> = match result {
        Value::Array(a) => a.iter().collect(),
        Value::Null => vec![],
        other => vec![other],
    };
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for loc in list {
        let uri = loc
            .get("targetUri")
            .or(loc.get("uri"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !uri.starts_with("file:") {
            continue;
        }
        let (line, ch) = match start_of(loc) {
            Some(x) => x,
            None => continue,
        };
        let file = match file_url_to_path(uri) {
            Some(f) => f,
            None => continue,
        };
        let key = format!("{file}:{line}:{ch}");
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        out.push(format!(
            "{}:{}:{}  {}",
            show(&file, cwd),
            line + 1,
            ch + 1,
            line_of(&file, line as usize)
        ));
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn sym_at(s: &Value) -> u64 {
    s.get("selectionRange")
        .or(s.get("range"))
        .or(s.get("location").and_then(|l| l.get("range")))
        .and_then(|r| r.get("start"))
        .and_then(|st| st.get("line"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

pub fn format_symbols(result: &Value, cwd: &str, depth: usize, with_path: bool) -> Vec<String> {
    let mut out = Vec::new();
    let empty = vec![];
    let list = result.as_array().unwrap_or(&empty);
    let mut ordered: Vec<&Value> = list.iter().collect();
    if !with_path {
        ordered.sort_by_key(|s| sym_at(s));
    }
    for s in ordered {
        let kind = s
            .get("kind")
            .and_then(Value::as_u64)
            .and_then(|k| SYMBOL_KINDS.get(k as usize).copied())
            .unwrap_or("symbol");
        let name = s.get("name").and_then(Value::as_str).unwrap_or("");
        let range = s
            .get("selectionRange")
            .or(s.get("range"))
            .or(s.get("location").and_then(|l| l.get("range")));
        let where_ = match (
            s.get("location")
                .and_then(|l| l.get("uri"))
                .and_then(Value::as_str),
            with_path,
        ) {
            (Some(uri), true) => format!(
                "{}:",
                file_url_to_path(uri)
                    .map(|f| show(&f, cwd))
                    .unwrap_or_default()
            ),
            _ => String::new(),
        };
        let line = match range
            .and_then(|r| r.get("start"))
            .and_then(|st| st.get("line"))
            .and_then(Value::as_u64)
        {
            Some(l) => format!("{where_}{}", l + 1),
            None => where_,
        };
        let container = s.get("containerName").and_then(Value::as_str).unwrap_or("");
        let in_ = if !container.is_empty() && with_path {
            format!(" (in {container})")
        } else {
            String::new()
        };
        out.push(format!("{}{kind} {name}{in_}  {line}", "  ".repeat(depth)));
        if let Some(children) = s.get("children").and_then(Value::as_array) {
            if !children.is_empty() {
                out.extend(format_symbols(
                    &Value::Array(children.clone()),
                    cwd,
                    depth + 1,
                    with_path,
                ));
            }
        }
    }
    out
}

pub fn format_hover(result: &Value) -> String {
    let c = match result.get("contents") {
        Some(c) => c,
        None => return String::new(),
    };
    let part = |x: &Value| match x {
        Value::String(s) => s.clone(),
        other => other
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    let parts: Vec<String> = match c {
        Value::Array(a) => a.iter().map(part).collect(),
        other => vec![part(other)],
    };
    parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
        .trim()
        .to_string()
}

/// An answer a still-loading server gives: "no …", or a definition that only reaches imports.
pub fn not_ready(op: &str, out: &str) -> bool {
    if out.starts_with("no ") {
        return true;
    }
    if op != "definition" {
        return false;
    }
    let import = regex::Regex::new(r"^\s*(import\b|export\s+(\*|\{[^}]*\})\s+from\b)").unwrap();
    out.split('\n').all(|l| {
        let body = match l.find("  ") {
            Some(i) => l[i + 2..].to_string(),
            None => l.chars().skip(1).collect::<String>(),
        };
        import.is_match(&body)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn positions() {
        assert_eq!(
            position_on("export const need = 1;", Some("need"), None),
            Some(13)
        );
        assert_eq!(
            position_on("export const need = 1;", Some("need"), Some(3)),
            Some(2)
        );
        assert_eq!(position_on("  foo(bar)", None, None), Some(2));
        assert_eq!(position_on("none here", Some("need"), None), None);
        assert_eq!(position_on("a$needb need", Some("need"), None), Some(8));
    }
    #[test]
    fn readiness() {
        assert!(not_ready("definition", "no definition found"));
        assert!(not_ready("definition", "a.ts:1:1  import { x } from 'y'"));
        assert!(!not_ready("definition", "a.ts:1:1  export const need = 1;"));
        assert!(!not_ready("hover", "something"));
    }
    #[test]
    fn hover() {
        assert_eq!(
            format_hover(&serde_json::json!({"contents":["a",{"value":"b"},""]})),
            "a\n\nb"
        );
        assert_eq!(format_hover(&serde_json::json!(null)), "");
    }
}
