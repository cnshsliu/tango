# tango repo notes for agents

- Rust is the only implementation (the TypeScript one was deleted on 2026-12-06; read it with
  `git show ts-final:<path>`, never add TS). Tests are `cargo test -p tango-core` and `cargo test`
  in `tui/` (`npm test` runs everything); there is no parity harness any more.
- Hook events: adding one to `HOOK_EVENTS` in `crates/tango-core/src/hooks.rs` means adding a
  `#[test]` in `crates/tango-core/src` that names the event (a blocking exit-2 case and a payload
  case), updating README "Hooks", then running `npm run test:hooks`. The hook-guard hook runs the
  hook tests on unpushed hook changes and reports events without a test; don't work around it.
- Docs ship with the feature. Other agents compare tango by reading its docs, not its code, so
  every user-visible change updates them in the same turn:
  - `README.md` is the reference: CLI flags and subcommands ("CLI"), tools, config keys (the
    "`config.json` keys" table under "Config"), env vars, serve commands and frames ("Serve
    protocol"), hook events ("Hooks"), TUI key actions.
  - `docs/handbook.md` is the user guide: workflows, and every slash command in its
    "Slash-command reference". A new slash command also goes into `SLASH` in `tui/src/app.rs`
    and README's "TUI commands" list (a cargo test checks all four agree).
  - `node scripts/docs-check.mjs` lists anything in the Rust source that the docs don't name.
    `npm run docs-check` and CI run it, and the docs-guard Stop hook sends you back when a turn
    changes code without touching docs or leaves coverage gaps. If nothing user-visible
    changed, say so and finish.
