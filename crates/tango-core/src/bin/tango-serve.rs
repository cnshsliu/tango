//! The Rust serve (TANGO_CORE=rust): `tango-serve [-m model] [--cwd dir] [-r id] [-c] [--readonly] [--max-tool-rounds N] [--budget CNY]`.
fn main() {
    let mut a = tango_core::serve::Args {
        model: None,
        cwd: None,
        resume: None,
        cont: false,
        readonly: false,
        max_tool_rounds: None,
        budget: None,
        budget_hard: false,
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let next = argv.get(i + 1).cloned();
        match argv[i].as_str() {
            "serve" => {}
            "-m" | "--model" => {
                a.model = next;
                i += 1;
            }
            "--cwd" => {
                a.cwd = next.map(|d| {
                    tango_core::jsstr::js_resolve(
                        &std::env::current_dir()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        &d,
                    )
                    .to_string_lossy()
                    .into_owned()
                });
                i += 1;
            }
            "-r" | "--resume" => {
                a.resume = next;
                i += 1;
            }
            "-c" | "--continue" => a.cont = true,
            "--readonly" => a.readonly = true,
            "--max-tool-rounds" => {
                a.max_tool_rounds = next.and_then(|n| n.parse().ok());
                i += 1;
            }
            "--budget" => {
                a.budget = next.and_then(|n| n.parse().ok()).filter(|v| *v > 0.0);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    std::process::exit(tango_core::serve::run(a));
}
