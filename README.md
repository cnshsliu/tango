<p align="center">
  <img src="docs/assets/logo.svg" alt="tango" width="380">
</p>

# tango

**A light agent harness in one Rust binary.** Point it at a model, type a task — it reads and writes
files, runs commands, searches the web, navigates code, and works until the job is done.

```sh
# macOS / Linux
curl -fsSL https://raw.githubusercontent.com/cnshsliu/tango/main/install.sh | sh

# Windows (PowerShell)
irm https://raw.githubusercontent.com/cnshsliu/tango/main/install.ps1 | iex
```

Then set one API key and go:

```sh
export TKNET_API_KEY=sk-…   # create a key at https://tknet.ai
tango                      # the terminal UI
tango "list the files here and summarize the project"   # or one prompt, no TUI
```

No Node, no runtime, no config file required: one binary with the model catalog, the session store
and every interface compiled in.

---

## What you get

**🧱 Swarm Runtime** — the local `tango-swarm-runtime` coordinates teams for
the [Swarm roadmap](docs/superpowers/specs/swarm/040-roadmap.md): single-instance lifecycle,
versioned JSONL/RPC over Unix sockets or named pipes, transactional SQLite event log, content-
addressed objects, resumable event subscriptions with lag backpressure, process-tree supervision,
verified online backups, shadow restore and fail-safe upgrades. See the
[M0 runtime spec](docs/superpowers/specs/swarm/041-m0-runtime.md) and the "Swarm Runtime" section
of `docs/reference.md`. The runtime schedules workers, manages Git integration and reviews,
and exposes a local dashboard. Its **Tango HQ** view turns each Swarm into a walkable 3D office:
teleport straight to a desk, visit the task board, or open the live activity screen to filter
project history by member, task or denial. Press `C` or
use the CEO room screen to preview and create projects, diagnose progress, manage budgets and
approvals, pause, resume or cancel without leaving HQ. Babylon.js and
the procedural scenery run locally; the regular dashboard remains available without WebGL.
Non-Git teams deliver reports for research, documentation,
localization, product planning and operations. See [evidence memory](docs/swarm-memory.md),
[team learning](docs/swarm-team-learning.md), [cross-team disputes](docs/swarm-arbitration.md),
[remote transport](docs/swarm-remote-transport.md), [remote worker](docs/swarm-remote-worker.md),
and [organization design](docs/swarm-organization.md). The [three-phase acceptance record](docs/swarm-roadmap-acceptance.md)
identifies the tested builds, environments and limitations.

**🖥️ Terminal UI** — a full-screen TUI: streaming answers, live tool calls with their output,
a permission dialog for every risky call, session picker, model picker, time travel, all of it.

**💬 Every model that speaks** — Anthropic and OpenAI-compatible APIs behind one interface, with
three hosted gateways (Tknet, TokenHub, Ruaara) whose live model catalogs merge into the picker.
With `KIMI_CODE_API_KEY` set, Kimi Code models are listed the same way from
`https://api.kimi.com/coding/v1`. Add any other service in `~/.tango/models.json`. Local inference servers (Ollama, vLLM,
llama.cpp, LM Studio …) found by the `local-models` skill land in `~/.tango/local-models.json`
and appear as `local/…` ids. Fuzzy model matching: `sonnet` finds
`tknet/claude-sonnet-5-5`; a saved model that disappeared never bricks a start. On a model
group (`fast`, `smart`), a model that rereads the same file region over and over is skipped
and the next model in that group continues, without the repeated reads. A pinned model
stays, and those same repeats are still left out of the next request.

**🧰 22 built-in tools** — `read` `write` `edit` `bash` `grep` `find` `ls` `lsp` `web_search`
`web_fetch` `office_read` `office_write` `notify` `diff` `session_search`
`process_logs` `process_stop` `process_list` `schedule_list` `schedule_create` `schedule_remove`
`ask_secret`. `/secret <VAR>` and `ask_secret` take an API key through a masked prompt straight into
`~/.tango/env` — never echoed, never in the transcript or the model's context.
Language-server navigation, office-file parsing, scheduled tasks, background processes — no plugin
install needed. MCP servers and plugins slot in when you want more.

**🪝 Lifecycle hooks** — shell commands at 17 points of a session: refuse a tool call before it
runs (`PreToolUse`), inject context when a session starts (`SessionStart`), lint after every write
(`PostToolUse`), block a turn that ends with failing tests (`Stop`). A hook answering JSON steers
the session without exiting non-zero.

**⏪ Time travel** — every write is checkpointed in git first. `/rewind` restores code and/or
conversation, `/undo` `/redo` walk the turn history, `/fork` continues a point as a new session.
The log is append-only; nothing is lost going back.

**🤖 Sub-agents and background work** — `task` runs a reviewer (or any role) in a fresh context and
returns only its report; any agent except `reasoner` can run with `background: true`, streaming its
live stage and logs into the Background Center while the model keeps working; `/bg` and `/subagent`
work in a separate worktree while you keep typing;
the Background Center (`/tasks`) gathers all background work — shell processes, `/bg`,
`/subagent`, task workers — into one panel with running/unread/history sections, a restart-proof
history and an unread badge for the finishes that ask for you (a failure, or an unhandled
`notify` completion — a `continue` result, a task summary and a stop go straight to history); the
TUI pins a compact Running strip above the prompt input with their latest live stages; a
background finish marked `continue` is reconciled by one batched
model turn at the next safe idle boundary of the TUI, ACP adapter or desktop window, without
needing another "continue" from you (busy turns, drafts and dialogs wait; `notify` never starts
a turn); `/stop` stops what you point it
at (a `task` worker has no stop command, and its row says so instead of claiming a stop).
Background work is classified as `job` (default), `service`, `watcher` or `persistent`, and a
started resource may name `dependsOn` process ids; temporary `service`/`watcher` resources owned
by the serve are reclaimed after their dependencies exit and an idle grace period, while
`persistent` resources and `job`s are never auto-reaped. Services and watchers stay visible in
the Background Center but are counted as resources, not as running work. On Unix a backgrounded
bash command runs with `pipefail` so a failed pipeline stage is not hidden by a successful
consumer. While an explicit `/goal` is active, failed `continue` jobs trigger a bounded,
persisted supervisor recovery (at most 3 attempts, 10s apart, never before the first user prompt
after a restart); a model YES cannot clear an outstanding failure, and exhaustion pauses the goal
with a visible blocked reason. Model roles (`/agents`) put each on a model of its own.

**🔁 Scheduled tasks** — ask in plain words: "每两小时检查一次 CI，有失败发飞书". Stored in
`~/.tango/tasks.json`, run by any open tango window while it runs (one elected with a lock, so
several windows never double-run), reported to a Feishu/Lark webhook.

**🧠 Long sessions that stay sane** — automatic compaction that summarizes instead of truncating
and continues after a context-length rejection,
`/context` to see what fills the window, idle keep-alives that hold the provider's prompt cache
warm so a paused session is as cheap to resume as it was mid-flight.

**🖥️ A desktop window and an editor protocol** — `desktop/` is the same session in a Tauri window;
`tango acp` speaks the Agent Client Protocol, so Zed and other editors drive tango natively.
Everything rides one JSONL protocol (`tango serve`) — the TUI is just one of its clients.

**🤖 Built for agents to operate** — `tango "<prompt>" --format json` prints every event as a JSON
line for scripts and CI; hooks, ACP and the serve protocol make tango a component other software
can embed.

---

## Why tango

- **One binary, zero dependencies.** Rust, static-ish, installs in seconds. The whole system —
  agent loop, session store, TUI, hooks, scheduler, ACP, desktop — compiles into what you download.
- **The UI seam is a typed protocol, not a fork.** TUI, ACP face and desktop window are three
  clients of `tango serve`. A feature lands once and every interface has it.
- **Safe by default.** `ask` mode gates every write-effect call behind a dialog; `readonly` refuses
  writes and bash outright; `plan` mode vetoes them even against allow rules. Secret-shaped strings
  in tool output are redacted before they reach the session log.
- **It guards itself.** The repo runs its own guards as tango hooks: a commit with an undocumented
  tool, flag or hook event is refused, and every hook event has a test through the real event bus.
  Docs ship with the feature — `docs/reference.md` is what other agents read to learn tango.

## How it compares

| | tango | Claude Code / Codex CLI | Aider |
| --- | --- | --- | --- |
| Language / install | Rust, one binary | Node / Python runtime | Python, pip |
| Model backends | Anthropic + any OpenAI-compatible + 3 hosted gateways | vendor-locked | many, via LiteLLM |
| Interfaces | TUI + desktop (Tauri) + ACP + JSONL protocol | CLI (+ IDE plugins) | CLI |
| Hooks | 17 lifecycle events, JSON steering | limited | none |
| Time travel | git checkpoints, `/rewind` `/undo` `/redo` | session resume | git commits |
| Scheduled tasks | built-in leader among open windows + Feishu report | none | none |

## Docs

- **[docs/handbook.md](docs/handbook.md)** — the day-to-day guide: getting started, sessions,
  sub-agents, worktrees, permissions, and the full slash-command reference.
- **[docs/reference.md](docs/reference.md)** — the complete reference: every CLI flag and
  subcommand, tool, config key, hook event, serve command and frame, env var and key action.
- **[docs/gateways.md](docs/gateways.md)** — gateway keys, live catalogs, pricing tiers.
- **[产品方向与后续开发路线](docs/product-direction.md)** — durable priorities and product decisions; a roadmap, not a feature claim. This is the first place to reload direction after long or compacted sessions.
- **[Release workflow](docs/release-workflow.md)** — build locally, prepare versions and check all three lockfiles.
- **`docs/releases/`** — release notes; `AGENTS.md` — what agents working on this repo must know.

## Development

```sh
cargo test -p tango-core    # the core
(cd tui && cargo test)      # the TUI
cargo test -p tango-guard   # the repo guards (docs coverage, hook events)
```

## License

MIT © 2026 lucasliu
