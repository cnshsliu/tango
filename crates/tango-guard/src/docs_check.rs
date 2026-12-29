//! Docs coverage: everything a user or another agent can touch must be named in the docs.
//! Inventories come from the Rust source. "Documented" means the name appears in backticks (or
//! in a fenced block) in the doc section listed for it. Hook-event tests are checked by
//! `hook_guard`.
//!
//! Two checks cover slash commands, and they are not the same question:
//! `slash_commands_stay_in_sync_with_help_and_docs` (a cargo test in the TUI) keeps `SLASH`,
//! `run_slash` and the handbook's `/todo`-style table rows in step; `tui_command_gaps` here keeps
//! the reference's `TUI commands:` list in step with `run_slash`, in both directions. The list is
//! prose, so the generic `mentions()` scan cannot answer that — a command named only in a nearby
//! sentence reads as documented while being missing from the list a reader actually scans. When
//! the reference's list was first checked this way it had silently dropped twelve commands.
//!
//!   tango-guard docs-check          → prints gaps, exit 1 when any
//!   tango-guard docs-check --json   → {gaps:[{kind,name,where}]}
//!
//! The inventories are read off the source by pattern (arms of `match name { … }`, `"type": "x"`
//! frames, `cfg["key"]` reads), so they are only as exact as those patterns. (Until 2026-12-07
//! this was `scripts/docs-check.mjs`; the two were compared output for output before the switch.)
use regex::Regex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use crate::util::has_word;

const CORE: &str = "crates/tango-core/src";

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("docs-check: a bad pattern")
}

fn grab(text: &str, re: &Regex) -> Vec<String> {
    re.captures_iter(text).map(|c| c[1].to_string()).collect()
}

/// names that are deliberately undocumented: test-only knobs, and the system's own variables
/// (read to detect the terminal or the editor; not configured by tango)
fn exempt_env(name: &str) -> bool {
    matches!(name, "TANGO_TEST_LOOP_FLOOR" | "EDITOR" | "HOME" | "STY" | "TERM" | "TMUX" | "VISUAL")
}

/// Text of `## title` up to the next `## ` heading (whole file when title is None).
pub fn section<'a>(md: &'a str, title: Option<&str>) -> &'a str {
    let Some(title) = title else { return md };
    let esc = regex::escape(title);
    let re = Regex::new(&format!(r"(?m)^## {esc}\s*$")).expect("docs-check: a bad heading pattern");
    let Some(m) = re.find(md) else { return "" };
    let rest = &md[m.start() + 3..];
    let end = re_next_heading().find(rest).map_or(rest.len(), |m| m.start());
    &rest[..end]
}

fn re_next_heading() -> Regex {
    re(r"(?m)^## ")
}

/// `name` in backticks, or a fenced block: between two backticks of one line (any two, the way
/// a reader's eye pairs them), or anywhere inside a ``` fence, as a word.
pub fn mentions(text: &str, name: &str) -> bool {
    for line in text.split('\n') {
        let spans: Vec<&str> = line.split('`').collect();
        if spans.len() > 2 && spans[1..spans.len() - 1].iter().any(|s| has_word(s, name)) {
            return true;
        }
    }
    // a fence: from one ``` up to the next, anywhere in the text (an unclosed one is none)
    let mut rest = text;
    while let Some(i) = rest.find("```") {
        let after = &rest[i + 3..];
        let Some(j) = after.find("```") else { break };
        if has_word(&after[..j], name) {
            return true;
        }
        rest = &after[j + 3..];
    }
    false
}

/// A Rust file without its test modules. `#[cfg(test)] mod x { … }` blocks are cut by brace
/// matching: a pattern "to the end of the file" would drop the code after a mid-file test module
/// (serve.rs has one near the top).
pub fn without_tests(src: &str) -> String {
    let re = re(r"\n#\[cfg\(test\)\]\nmod [a-z_]+ \{");
    let mut out = String::new();
    let mut at = 0;
    for m in re.find_iter(src) {
        if m.start() < at {
            continue;
        }
        let bytes = src.as_bytes();
        let mut j = m.end();
        let mut depth = 1i32;
        while j < bytes.len() && depth > 0 {
            match bytes[j] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        out.push_str(&src[at..m.start()]);
        at = j;
    }
    out.push_str(&src[at..]);
    out
}

fn read(root: &Path, p: &str) -> String {
    crate::util::read(&root.join(p))
}

fn rust_file(root: &Path, p: &str) -> String {
    without_tests(&read(root, p))
}

fn rust_dir(root: &Path, dir: &str) -> String {
    crate::util::walk(&root.join(dir))
        .iter()
        // Out-of-line #[cfg(test)] modules are invisible to without_tests().
        .filter(|f| f.ends_with(".rs") && !f.split('/').any(|part| part == "tests"))
        .map(|f| rust_file(root, &format!("{dir}/{f}")))
        .collect::<Vec<_>>()
        .join("\n")
}

fn serve_files(root: &Path) -> Vec<String> {
    crate::util::walk(&root.join(CORE)).into_iter().filter(|f| (f.starts_with("serve") && f.ends_with(".rs")) || f == "host.rs").collect()
}

/// Serve command names: the arms of every `match name { … }` / `match cmd["cmd"].as_str()
/// { … }` in serve*.rs whose body handles a `cmd` (listener blocks that dispatch on event
/// names are skipped), plus the `[..].contains(&n)` and `n == "x"` forms and the
/// `const …: &[&str]` lists the dispatcher in serve.rs uses.
pub fn serve_commands(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for f in serve_files(root).into_iter().filter(|f| f.starts_with("serve")) {
        let s = rust_file(root, &format!("{CORE}/{f}"));
        let head = re(r#"(?m)^[ \t]*match (?:name(?:\.as_str\(\))?|cmd\["cmd"\]\.as_str\(\)(?:\.unwrap_or\(" "\)|\.unwrap_or\(""\))?) \{\n"#);
        let arm = re(r#"(?m)^\s*(?:Some\()?(?:"([a-z_]+)"(?:\s*\|\s*"[a-z_]+")*)(?: if [^=>]*)?\)?\s*=>"#);
        let quoted = re(r#""([a-z_]+)""#);
        let contains = re(r#"\["([a-z_]+"(?:, "[a-z_]+")*)\]\.contains\(&n\)"#);
        let eq = re(r#"\bn == "([a-z_]+)""#);
        let bytes = s.as_bytes();
        for m in head.find_iter(&s) {
            let mut j = m.end();
            let mut depth = 1i32;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let body = &s[m.end()..j.saturating_sub(1).max(m.end())];
            if !body.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| w == "cmd") {
                continue; // an event listener, not a command handler
            }
            for a in arm.find_iter(body) {
                names.extend(grab(&body[a.start()..a.end()], &quoted));
            }
            for c in contains.captures_iter(body) {
                names.extend(grab(&c[1], &quoted));
            }
            names.extend(grab(body, &eq));
        }
    }
    let serve = rust_file(root, &format!("{CORE}/serve.rs"));
    let list = re(r"const [A-Z_]+: &\[&str\] = &\[([^\]]*)\]");
    for c in list.captures_iter(&serve) {
        names.extend(grab(&c[1], &re(r#""([a-z_]+)""#)));
    }
    uniq(names)
}

/// Serve frames: `"type": "x"` in serve*.rs and host.rs, minus the types of content blocks and
/// schema values nested inside events (not top-level frames). `permission_prompt` is a
/// Notification hook payload's notification_type, not a frame.
pub fn serve_frames(root: &Path) -> Vec<String> {
    let src: String = serve_files(root).iter().map(|f| rust_file(root, &format!("{CORE}/{f}"))).collect::<Vec<_>>().join("\n");
    let nested = ["string", "object", "number", "boolean", "array", "text", "thinking", "tool_use", "tool_call", "image", "permission_prompt"];
    uniq(grab(&src, &re(r#""type": "([a-z_]+)""#))).into_iter().filter(|t| !nested.contains(&t.as_str())).collect()
}

fn uniq(xs: Vec<String>) -> Vec<String> {
    let mut set: Vec<String> = xs;
    set.sort();
    set.dedup();
    set
}

/// One kind of thing the source exposes: where it must be documented and the names found.
#[derive(Debug, Clone, PartialEq)]
pub struct Kind {
    pub kind: &'static str,
    pub doc: &'static str,
    pub section: Option<&'static str>,
    pub names: Vec<String>,
}

/// What the source exposes, by kind.
pub fn inventory(root: &Path) -> Vec<Kind> {
    let core = rust_dir(root, CORE);
    let tui_rust = rust_dir(root, "tui/src");
    let schemas: Vec<Value> = serde_json::from_str(&read(root, &format!("{CORE}/tool_schemas.json"))).unwrap_or_default();
    let cli = rust_file(root, &format!("{CORE}/cli.rs"));
    let launch = rust_file(root, "tui/src/launch.rs");
    let hooks = read(root, &format!("{CORE}/hooks.rs"));
    let names = |patterns: Vec<(&str, &str)>| -> Vec<String> {
        let mut out = Vec::new();
        for (text, pat) in patterns {
            out.extend(grab(text, &re(pat)));
        }
        uniq(out)
    };
    let all = core.clone() + &tui_rust;
    let events: Vec<String> = re(r"HOOK_EVENTS: &\[&str\] = &\[([^\]]*)\]").captures_iter(&hooks).flat_map(|c| grab(&c[1], &re(r#""([A-Za-z]+)""#))).collect();
    vec![
        Kind { kind: "tool", doc: "docs/reference.md", section: None, names: uniq(schemas.iter().filter_map(|t| t["name"].as_str().map(String::from)).collect()) },
        // tango's own flags, as the two arg parsers quote them
        Kind { kind: "cli flag", doc: "docs/reference.md", section: Some("CLI"), names: names(vec![(&cli, r"'(--[a-z][a-z-]*)'"), (&cli, r#""(--[a-z][a-z-]*)""#), (&launch, r#""(--[a-z][a-z-]*)""#)]) },
        // `"task"`-style first arguments the CLI and the launcher take
        Kind { kind: "cli subcommand", doc: "docs/reference.md", section: Some("CLI"), names: names(vec![(&cli, r#"Some\(&"([a-z-]+)"\) => a\."#), (&launch, r#"Some\(&"([a-z-]+)"\) =>"#)]) },
        // keys read from ~/.tango/config.json (`cfg["key"]` in the core)
        Kind { kind: "config key", doc: "docs/reference.md", section: Some("Config"), names: names(vec![(&core, r#"(?:\A|[^0-9A-Za-z_])cfg\["([a-zA-Z]+)"\]"#)]) },
        Kind { kind: "serve command", doc: "docs/reference.md", section: Some("Serve protocol (the UI seam)"), names: serve_commands(root) },
        Kind { kind: "serve frame", doc: "docs/reference.md", section: Some("Serve protocol (the UI seam)"), names: serve_frames(root) },
        Kind { kind: "env var", doc: "docs/reference.md", section: None, names: names(vec![(&all, r#"env::(?:var|var_os)\("([A-Z][A-Z0-9_]+)""#)]).into_iter().filter(|n| !exempt_env(n)).collect() },
        Kind { kind: "hook event", doc: "docs/reference.md", section: Some("Hooks"), names: uniq(events) },
        Kind { kind: "key action", doc: "docs/reference.md", section: None, names: names(vec![(&read(root, "tui/src/keys.rs"), r#"Action::[A-Za-z]+ => "([a-zA-Z]+)""#)]) },
    ]
}

/// Every command the TUI dispatches: the `"/name"` arms of `run_slash` in `tui/src/app/slash.rs`,
/// including the aliases written as `"/a" | "/b" =>`.
///
/// The strings in those arms that do not start with `/` are the command's own arguments (`"append"`,
/// `"dark"`, `"on"`), matched by an inner `match` — they are not commands and must not be checked.
pub fn tui_commands(root: &Path) -> Vec<String> {
    let src = rust_file(root, "tui/src/app/slash.rs");
    let Some(at) = src.find("fn run_slash(") else { return Vec::new() };
    let body = src[at..].split("\n    fn ").next().unwrap_or("").to_string();
    let mut names: Vec<String> = Vec::new();
    for m in re(r#"(?m)^\s*("(?:/[a-z][a-z0-9-]*)"(?:\s*\|\s*"[^"]+")*)\s*=>"#).captures_iter(&body) {
        for q in grab(&m[1], &re(r#""([^"]+)""#)) {
            let q = q.to_string();
            if q.starts_with('/') && !names.contains(&q) {
                names.push(q);
            }
        }
    }
    let mut sorted = names;
    sorted.sort();
    sorted
}

/// The `TUI commands:` paragraph of the reference's command list, with the trailing prose cut at
/// the first blank line.
pub fn tui_command_list(root: &Path) -> Vec<String> {
    let md = read(root, "docs/reference.md");
    let section = section(&md, Some("Serve protocol (the UI seam)"));
    let Some(at) = section.find("TUI commands:") else { return Vec::new() };
    let para = section[at..].split("\n\n").next().unwrap_or("");
    let mut names: Vec<String> = grab(para, &re(r"`(/[a-z][a-z0-9-]*)`")).into_iter().collect();
    names.sort();
    names
}

/// Commands the TUI dispatches that the reference's list does not name, and names the list still
/// carries that the TUI no longer handles. The list is prose in a fixed shape, so `mentions()`
/// cannot answer this: a command used only in a sentence elsewhere in the section would read as
/// documented while being missing from the list a reader actually scans.
pub fn tui_command_gaps(root: &Path) -> (Vec<String>, Vec<String>) {
    let handled = tui_commands(root);
    let listed = tui_command_list(root);
    if handled.is_empty() || listed.is_empty() {
        // a parser that found nothing says nothing: an empty list would report every command missing
        return (Vec::new(), Vec::new());
    }
    let missing: Vec<String> = handled.iter().filter(|c| !listed.contains(c)).cloned().collect();
    let gone: Vec<String> = listed.iter().filter(|c| !handled.contains(c)).cloned().collect();
    (missing, gone)
}

/// The inventory: every group of names the docs must cover, with the doc and section to look in.
/// Config keys the reference's table names that the Rust source never mentions: documentation of
/// something gone.
pub fn stale_config_keys(root: &Path) -> Vec<String> {
    let src = rust_dir(root, CORE) + &rust_dir(root, "tui/src");
    grab(section(&read(root, "docs/reference.md"), Some("Config")), &re(r"(?m)^\| `([a-zA-Z]+)` \|")).into_iter().filter(|k| !src.contains(&format!("\"{k}\""))).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub kind: String,
    pub name: String,
    pub where_: String,
}

impl Gap {
    fn json(&self) -> Value {
        json!({"kind": self.kind, "name": self.name, "where": self.where_})
    }
}

pub fn gaps(root: &Path) -> Vec<Gap> {
    let mut docs: Vec<(&'static str, String)> = Vec::new();
    let mut out = Vec::new();
    for k in inventory(root) {
        if !docs.iter().any(|(d, _)| *d == k.doc) {
            docs.push((k.doc, read(root, k.doc)));
        }
        let text = section(&docs.iter().find(|(d, _)| *d == k.doc).unwrap().1, k.section);
        let where_ = k.section.map_or(k.doc.to_string(), |s| format!("{} \"## {s}\"", k.doc));
        for name in k.names {
            if !mentions(text, &name) {
                out.push(Gap { kind: k.kind.to_string(), name, where_: where_.clone() });
            }
        }
    }
    for name in stale_config_keys(root) {
        out.push(Gap { kind: "stale config key".to_string(), name, where_: "docs/reference.md \"## Config\"".to_string() });
    }
    let (missing, stale) = tui_command_gaps(root);
    for name in missing {
        out.push(Gap { kind: "tui command".to_string(), name, where_: format!("docs/reference.md \"The command list\"") });
    }
    for name in stale {
        out.push(Gap { kind: "stale tui command".to_string(), name, where_: format!("docs/reference.md \"The command list\"") });
    }
    out
}

/// The checkout the checks read: `DOCS_CHECK_ROOT`, or the one this binary was built in.
pub fn root() -> PathBuf {
    std::env::var_os("DOCS_CHECK_ROOT").map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."), PathBuf::from)
}

pub fn main(args: &[String]) -> i32 {
    let found = gaps(&root());
    if args.iter().any(|a| a == "--json") {
        println!("{}", json!({"gaps": found.iter().map(Gap::json).collect::<Vec<_>>()}));
    } else if found.is_empty() {
        println!("docs coverage ok");
    } else {
        println!("docs coverage: {} undocumented", found.len());
        for g in &found {
            println!("  {:<18} {:<22} → {}", g.kind, g.name, g.where_);
        }
    }
    if found.is_empty() { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command inventory reads the arms `run_slash` actually dispatches.
    #[test]
    fn tui_commands_reads_slash_arms_and_skips_argument_arms() {
        let src = r#"
    fn run_slash(&mut self, text: &str, serve: &mut Serve) {
        match head {
            "/cost" => self.show_cost(serve),
            "/exit" | "/quit" | ":q" => self.quit = true,
            "/subagent" | "/subtask" => self.subagent(serve, rest),
            "/theme" => {
                match rest {
                    "dark" | "light" => self.set_theme(rest),
                    _ => {}
                }
            }
            _ => {}
        }
    }
"#;
        // the same pattern the real function applies to the parsed body
        let mut names: Vec<String> = Vec::new();
        for m in re(r#"(?m)^\s*("(?:/[a-z][a-z0-9-]*)"(?:\s*\|\s*"[^"]+")*)\s*=>"#).captures_iter(src) {
            for q in grab(&m[1], &re(r#""([^"]+)""#)) {
                if q.starts_with('/') && !names.contains(&q.to_string()) {
                    names.push(q.to_string());
                }
            }
        }
        assert_eq!(names, vec!["/cost", "/exit", "/quit", "/subagent", "/subtask", "/theme"]);
        // ":q" is not a command form, and the inner `"dark" | "light"` arms are arguments
        assert!(!names.iter().any(|n| n.contains(':') || n == "dark" || n == "light"), "{names:?}");
    }

    /// Both directions of drift are reported, and a parser that found nothing reports nothing —
    /// an empty inventory would otherwise claim every command is undocumented.
    #[test]
    fn command_list_drift_is_reported_both_ways_but_an_empty_parse_is_silent() {
        let dir = std::env::temp_dir().join(format!("tango-guard-tuicmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mk = |app: &str, md: &str| {
            std::fs::create_dir_all(dir.join("tui/src/app")).unwrap();
            std::fs::create_dir_all(dir.join("docs")).unwrap();
            std::fs::write(dir.join("tui/src/app/slash.rs"), app).unwrap();
            std::fs::write(dir.join("docs/reference.md"), md).unwrap();
        };

        // a handled command missing from the list, and a listed command no longer handled
        mk(
            "    fn run_slash(&mut self, t: &str, s: &mut Serve) {\n        match head {\n            \"/keep\" => self.a(),\n            \"/newone\" => self.b(),\n            _ => {}\n        }\n    }\n",
            "## Serve protocol (the UI seam)\n### The command list\n\nTUI commands: `/keep`, `/gone`.\n\n### Next\n",
        );
        let (missing, stale) = tui_command_gaps(&dir);
        assert_eq!(missing, vec!["/newone".to_string()], "{missing:?}");
        assert_eq!(stale, vec!["/gone".to_string()], "{stale:?}");

        // fully in step
        mk(
            "    fn run_slash(&mut self, t: &str, s: &mut Serve) {\n        match head {\n            \"/keep\" => self.a(),\n            _ => {}\n        }\n    }\n",
            "## Serve protocol (the UI seam)\nTUI commands: `/keep`\n",
        );
        assert_eq!(tui_command_gaps(&dir), (Vec::new(), Vec::new()));

        // no run_slash at all (the pattern moved): stay silent rather than report everything
        mk("fn elsewhere() {}\n", "## Serve protocol (the UI seam)\nTUI commands: `/keep`\n");
        assert_eq!(tui_command_gaps(&dir), (Vec::new(), Vec::new()));
        // and a missing `TUI commands:` paragraph likewise
        mk(
            "    fn run_slash(&mut self, t: &str, s: &mut Serve) {\n        match head {\n            \"/keep\" => self.a(),\n            _ => {}\n        }\n    }\n",
            "## Serve protocol (the UI seam)\nnno list here\n",
        );
        assert_eq!(tui_command_gaps(&dir), (Vec::new(), Vec::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_section_runs_to_the_next_heading_of_its_level() {
        let md = "intro\n## CLI\n`tango serve`\n### Deeper\n## Config\n`model`\n## Hooks\n`Stop`\n";
        assert_eq!(section(md, Some("CLI")), "CLI\n`tango serve`\n### Deeper\n", "from the heading's title to the next `## `");
        assert_eq!(section(md, Some("Hooks")), "Hooks\n`Stop`\n");
        assert_eq!(section(md, Some("Nope")), "");
        assert_eq!(section(md, None), md);
        assert_eq!(section("## CLI\n\n`x`\n", Some("CLI")), "CLI\n\n`x`\n", "the heading's blank line stays in the section");
    }

    #[test]
    fn a_name_counts_in_backticks_or_a_fence_as_a_word() {
        assert!(mentions("run `tango build` now", "build"));
        assert!(mentions("```\ntango build\n```", "build"));
        assert!(mentions("```sh\ntango build\n```\nafter", "build"));
        assert!(!mentions("tango build now", "build"), "bare prose is not documentation");
        assert!(!mentions("`tango-build` and `rebuild`", "build"), "inside another word, in backticks or not");
        assert!(!mentions("a `b` c `d build e` f", "b c"), "one backtick span only");
        assert!(mentions("a `b` c build d `e` f", "build"), "the text between two spans pairs too, as the reader sees it");
        assert!(mentions("`b` c `d build e`", "build"));
        assert!(mentions("Frames: `hello` (session/model/tools/context, and `effort`) → `stream`", "context"));
        assert!(!mentions("```\nrebuild\n```", "build"));
    }

    #[test]
    fn test_modules_are_cut_and_what_follows_them_kept() {
        let src = "fn a() {}\n#[cfg(test)]\nmod t {\n    fn h() { if x { } }\n}\nfn b() {}\n#[cfg(test)]\nmod u {\n}\nfn c() {}\n";
        assert_eq!(without_tests(src), "fn a() {}\nfn b() {}\nfn c() {}\n");
        assert_eq!(without_tests("fn a() {}\n#[cfg(test)]\nmod t {\n}\n"), "fn a() {}\n");
    }

    #[test]
    fn a_gap_names_its_kind_and_section() {
        let root = std::env::temp_dir().join(format!("tango-guard-gaps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let w = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        w("docs/reference.md", "# t\n## CLI\n`--yes`\n\n## Tools\n`bash`\n\n## Config\n| `model` | default |\n| `gone` | old |\n");
        w(&format!("{CORE}/tool_schemas.json"), r#"[{"name":"bash"},{"name":"lsp"}]"#);
        w(&format!("{CORE}/cli.rs"), "let f = \"--yes\"; let g = \"--no\";");
        w(&format!("{CORE}/other.rs"), "let m = cfg[\"model\"]; env::var(\"TANGO_X\");");
        assert_eq!(
            gaps(&root),
            vec![
                Gap { kind: "tool".into(), name: "lsp".into(), where_: "docs/reference.md".into() },
                Gap { kind: "cli flag".into(), name: "--no".into(), where_: "docs/reference.md \"## CLI\"".into() },
                Gap { kind: "env var".into(), name: "TANGO_X".into(), where_: "docs/reference.md".into() },
                Gap { kind: "stale config key".into(), name: "gone".into(), where_: "docs/reference.md \"## Config\"".into() },
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The fixture every inventory pattern gets a chance at (tools, both flag quote styles, a
    /// test module hiding a flag and a key, a `match` block with `|`, a guard and `Some`, a
    /// `[..].contains(&n)` list, a listener block without `cmd`, a const list, nested `"type"`s,
    /// a file in a subdirectory, …); what it reported on 2026-12-07, the day the Node script
    /// `scripts/docs-check.mjs` it ports was compared with it, output for output.
    #[test]
    fn the_fixture_reports_what_the_node_script_reported() {
        let root = std::env::temp_dir().join(format!("tango-guard-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let w = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        w(&format!("{CORE}/tool_schemas.json"), r#"[{"name":"bash"},{"name":"lsp"},{"name":"read"}]"#);
        w(&format!("{CORE}/cli.rs"), r#"let a = "--yes"; let b = "--no";
match x { Some(&"serve") => a.run(), Some(&"tui") => {}, _ => {} }
#[cfg(test)]
mod t { #[test] fn x() { let z = "--hidden"; cfg["testOnly"]; } }
fn after() { env::var("TANGO_AFTER"); }
"#);
        w(&format!("{CORE}/hooks.rs"), r#"pub const HOOK_EVENTS: &[&str] = &["PreToolUse", "PostToolUse", "Stop"];"#);
        w(&format!("{CORE}/bin/other.rs"), r#"let m = cfg["zzz"]; env::var_os("TANGO_OS"); env::var("HOME");"#);
        w("tui/src/app/tests/rendering.rs", r#"env::var("TANGO_TEST_ONLY");"#);
        w(&format!("{CORE}/serve.rs"), "// serve");
        w(&format!("{CORE}/serve_more.rs"), r#"const IMMEDIATE: &[&str] = &["status", "queue"];
fn h(cmd: &Value) {
    match name {
        "login" | "logout" => self.ok(cmd),
        "init" if x => self.ok(cmd),
        Some("save") => ok(cmd),
        _ if ["a1", "a2"].contains(&n) => ok(cmd),
    }
    match name {
        "on_event" => { events.push(1); }
    }
    let t = json!({"type": "stream", "x": {"type": "text"}});
}
#[cfg(test)]
mod t { fn x() { json!({"type": "fake"}); } }
"#);
        w(&format!("{CORE}/host.rs"), r#"json!({"type": "result", "n": {"type": "number"}, "t": "thinking"});"#);
        w(&format!("{CORE}/other.rs"), r#"cfg["model"]; xcfg["nope"]; let s = "a cfg[\"str\"]";"#);
        w("tui/src/launch.rs", r#""--cwd" "--readonly"
match x { Some(&"doctor") => d(), Some(&"task") => t(), _ => {} }"#);
        w("tui/src/keys.rs", r#"Action::Save => "save", Action::Quit => "quit",
#[test] fn t() { Action::Fake => "fake"; }"#);
        w("tui/src/sub/deep.rs", r#"env::var("TANGO_DEEP");"#);
        w("docs/reference.md", "# t

## CLI
`tango --yes`

```sh
tango task
tango --readonly
```

## Config
| `model` | x |
| `gone` | y |

## Serve protocol (the UI seam)
`login`, `a1`, `stream`, `status`

## Hooks
`PreToolUse`

Tools: `bash` `lsp`. Env: `TANGO_OS`. Keys: `save`.
");
        let line = |k: &str, n: &str, w: &str| format!("{k:<18} {n:<22} → {w}");
        let expected: Vec<String> = [
            ("tool", "read", "docs/reference.md"),
            ("cli flag", "--cwd", "docs/reference.md \"## CLI\""),
            ("cli flag", "--no", "docs/reference.md \"## CLI\""),
            ("cli subcommand", "doctor", "docs/reference.md \"## CLI\""),
            ("cli subcommand", "serve", "docs/reference.md \"## CLI\""),
            ("config key", "zzz", "docs/reference.md \"## Config\""),
            ("serve command", "init", "docs/reference.md \"## Serve protocol (the UI seam)\""),
            ("serve command", "logout", "docs/reference.md \"## Serve protocol (the UI seam)\""),
            ("serve command", "save", "docs/reference.md \"## Serve protocol (the UI seam)\""),
            ("serve frame", "result", "docs/reference.md \"## Serve protocol (the UI seam)\""),
            ("env var", "TANGO_AFTER", "docs/reference.md"),
            ("env var", "TANGO_DEEP", "docs/reference.md"),
            ("hook event", "PostToolUse", "docs/reference.md \"## Hooks\""),
            ("hook event", "Stop", "docs/reference.md \"## Hooks\""),
            ("key action", "fake", "docs/reference.md"),
            ("key action", "quit", "docs/reference.md"),
            ("stale config key", "gone", "docs/reference.md \"## Config\""),
        ]
        .iter()
        .map(|(k, n, w)| line(k, n, w))
        .collect();
        let got: Vec<String> = gaps(&root).iter().map(|g| line(&g.kind, &g.name, &g.where_)).collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, expected);
    }

    #[test]
    fn the_checkout_this_binary_was_built_in_is_covered() {
        assert!(gaps(&root()).is_empty(), "{:#?}", gaps(&root()));
    }
}

