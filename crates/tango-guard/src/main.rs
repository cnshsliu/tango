//! The repo guards, as one binary with no Node: `tango-guard <docs-check|docs-guard|hook-guard>`.
//! Development tooling for the tango checkout; the TUI does not depend on it.
mod docs_check;
mod docs_guard;
mod hook_guard;
mod util;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = match args.split_first() {
        Some((c, r)) => (c.as_str(), r),
        None => {
            eprintln!("usage: tango-guard <docs-check [--json] | docs-guard [--check] | hook-guard [--check]>");
            std::process::exit(2);
        }
    };
    let code = match cmd {
        "docs-check" => docs_check::main(rest),
        "docs-guard" => docs_guard::main(rest),
        "hook-guard" => hook_guard::main(rest),
        other => {
            eprintln!("tango-guard: unknown guard \"{other}\" (docs-check | docs-guard | hook-guard)");
            2
        }
    };
    std::process::exit(code);
}
