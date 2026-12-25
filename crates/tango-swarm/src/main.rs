use tango_swarm::cli::{self, ParseOutcome};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args) {
        ParseOutcome::Help => {
            print!("{}", cli::help_text());
        }
        ParseOutcome::Run(command) => {
            // Task 1 stub: each subcommand's real dispatch lands in later tasks.
            eprintln!(
                "tango-swarm-runtime: '{}' is not implemented yet",
                command.label()
            );
            std::process::exit(1);
        }
        ParseOutcome::UsageError(message) => {
            eprintln!("tango-swarm-runtime: {message}");
            eprintln!();
            eprint!("{}", cli::help_text());
            std::process::exit(2);
        }
    }
}
