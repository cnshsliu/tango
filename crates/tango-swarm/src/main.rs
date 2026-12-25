use tango_swarm::cli::{self, Command, ParseOutcome};
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{self, ServerOptions};
use tango_swarm::paths::{tango_home, SwarmRoot};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args) {
        ParseOutcome::Help => {
            print!("{}", cli::help_text());
        }
        ParseOutcome::Run(command) => match command {
            Command::Serve { root } => run_serve(root),
            other => {
                // Task 12 wires the remaining admin subcommands.
                eprintln!(
                    "tango-swarm-runtime: '{}' is not implemented yet",
                    other.label()
                );
                std::process::exit(1);
            }
        },
        ParseOutcome::UsageError(message) => {
            eprintln!("tango-swarm-runtime: {message}");
            eprintln!();
            eprint!("{}", cli::help_text());
            std::process::exit(2);
        }
    }
}

fn run_serve(cmd_root: Option<std::path::PathBuf>) {
    lifecycle::install_shutdown_flags();
    let home = tango_home();
    let config = match SwarmConfig::load_from_home(&home) {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("tango-swarm-runtime: {error}");
            std::process::exit(1);
        }
    };
    let root = SwarmRoot::resolve_with_config(cmd_root.as_deref(), config.root.as_deref(), Some(&home));
    let opts = ServerOptions::new(root, config);
    match lifecycle::serve(opts) {
        Ok(outcome) => std::process::exit(outcome.exit_code),
        Err(error) => {
            eprintln!("tango-swarm-runtime: serve failed: {error}");
            std::process::exit(1);
        }
    }
}
