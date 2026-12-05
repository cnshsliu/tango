//! stdin: one JSON string per line (a shell command) → stdout: its brief as a JSON string.
//! Driver for the M1 leaf parity check (parity/leaf-brief.mjs).
use std::io::{BufRead, Write};
fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let cmd: String = serde_json::from_str(&line).unwrap_or_default();
        let brief = tango_core::bash_brief::brief_command(&cmd);
        let _ = writeln!(out, "{}", serde_json::to_string(&brief).unwrap());
    }
}
