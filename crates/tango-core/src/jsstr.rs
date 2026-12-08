//! JS string semantics for parity: UTF-16 lengths and slices, the JS whitespace set.

/// `\s` in JS regexes and what String.prototype.trim strips.
pub fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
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

/// Node's path.resolve(cwd, p) on POSIX: absolute, `.`/`..` folded, no trailing slash.
/// (Windows paths keep std semantics: join, then fold the components the same way.)
pub fn js_resolve(cwd: &str, p: &str) -> std::path::PathBuf {
    use std::path::{Component, Path, PathBuf};
    let joined = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        Path::new(cwd).join(p)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolve_like_node() {
        // a PathBuf speaks the host's separator; the expectations are written with slashes
        let slashes = |p: std::path::PathBuf| p.to_string_lossy().replace('\\', "/");
        assert_eq!(slashes(js_resolve("/a/b", "../c/./d/")), "/a/c/d");
        assert_eq!(slashes(js_resolve("/a", "/x/../../y")), "/y");
        assert_eq!(slashes(js_resolve("/a/b", "")), "/a/b");
        assert_eq!(slashes(js_resolve("/a/b", ".")), "/a/b");
        assert_eq!(len16("😀a"), 3);
        assert_eq!(slice16("a😀b", 1, 3), "😀");
    }
}

/// An approximation of `a.localeCompare(b)` (ICU root collation) for names: letters compare
/// case-insensitively first, digits before letters, lowercase before uppercase on a tie.
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| {
        s.chars()
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect::<String>()
    };
    key(a).cmp(&key(b)).then_with(|| {
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return if x.is_lowercase() && y.is_uppercase() {
                    std::cmp::Ordering::Less
                } else if x.is_uppercase() && y.is_lowercase() {
                    std::cmp::Ordering::Greater
                } else {
                    x.cmp(&y)
                };
            }
        }
        a.len().cmp(&b.len())
    })
}
