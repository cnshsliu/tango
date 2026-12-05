//! JS string semantics for parity: UTF-16 lengths and slices, the JS whitespace set.

/// `\s` in JS regexes and what String.prototype.trim strips.
pub fn is_js_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_ws)
}

/// `.length`
pub fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `.slice(start, end)` with non-negative UTF-16 offsets (clamped; never splits a surrogate pair).
pub fn slice16(s: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut at = 0usize;
    for c in s.chars() {
        let w = c.len_utf16();
        if at >= end {
            break;
        }
        if at >= start {
            out.push(c);
        }
        at += w;
    }
    out
}

/// `.slice(0, n)`
pub fn take16(s: &str, n: usize) -> String {
    slice16(s, 0, n)
}

/// `.replace(/\s+/g, ' ')`
pub fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if is_js_ws(c) {
            if !in_ws {
                out.push(' ');
            }
            in_ws = true;
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// `process.platform`
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        o => o,
    }
}
