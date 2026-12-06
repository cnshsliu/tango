//! `tango` — the native command line (src/cli.ts): one-shot prompts, --models, --sessions,
//! task, doctor, repl, serve. The TUI binary embeds the same `cli::run` with its TUI in-process.
fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(tango_core::cli::run(argv, None));
}
