# tango repo notes for agents

- Release operations: use `scripts/release.sh build` (workspace + independent TUI, syncs
  the launcher copy), `install --bin-dir DIR` only on request. For a version release write
  bilingual notes, run `scripts/release.sh prepare X.Y.Z`, then `check X.Y.Z` before tagging.
  Do not hand-edit lockfiles. See `docs/release-workflow.md`.

- Rust is the only implementation (the TypeScript one was deleted on 2026-12-06; read it with
  `git show ts-final:<path>`, never add TS). Tests are `cargo test -p tango-core` and `cargo test`
  in `tui/`, and `cargo test -p tango-guard` for the repo guards; there is no parity harness
  and no Node any more (the guards are the `crates/tango-guard` binary).
- On macOS, overwriting a running `tui/target/release/tango-tui` in place SIGKILLs it
  (`killed`, crash report "Code Signature Invalid") and every later `tango` exec of that
  path. `tui/build.rs` unlinks the binary before each link so ld creates a new inode.
  If a binary is already poisoned: `codesign --force -s - tui/target/release/tango-tui`.
  Rebuild with `cargo build --release --manifest-path tui/Cargo.toml`.
- Hook events: adding one to `HOOK_EVENTS` in `crates/tango-core/src/hooks.rs` means adding a
  `#[test]` in `crates/tango-core/src` that names the event (a blocking exit-2 case and a payload
  case; `crates/tango-core/src/host_hook_tests.rs` has one per event, through the real bus),
  updating docs/reference.md "Hooks", then running `target/debug/tango-guard hook-guard --check` (build it
  first with `cargo build -p tango-guard`). The hook-guard hook blocks on an
  event without a test and on failing hook tests; don't work around it.
- Docs ship with the feature. Other agents compare tango by reading its docs, not its code, so
  every user-visible change updates them in the same turn:
  - `README.md` is the front page: what tango is, install, the feature tour, the docs index.
  - `docs/reference.md` is the reference: CLI flags and subcommands ("CLI"), tools, config keys
    (the "`config.json` keys" table under "Config"), env vars, serve commands and frames ("Serve
    protocol"), hook events ("Hooks"), TUI key actions.
  - `docs/handbook.md` is the user guide: workflows, and every slash command in its
    "Slash-command reference". A new slash command also goes into `SLASH` in `tui/src/app/commands.rs`,
    `run_slash` in `tui/src/app/slash.rs`,
    and docs/reference.md's "TUI commands" list (a cargo test checks all agree).
  - `target/debug/tango-guard docs-check` lists anything in the Rust source that the docs don't
    name, CI runs it, and the docs-guard Stop hook sends you back when a turn
    changes code without touching docs or leaves coverage gaps. If nothing user-visible
    changed, say so and finish.
