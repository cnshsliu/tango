# tango

> it takes two — you and the agent.

A light agent harness for work and code. It ships with a small set of Tknet model recommendations
and the Tknet / TokenHub / Ruaara gateway sources; other providers are your own `models.json` entries.

How to use it day to day: [docs/handbook.md](docs/handbook.md). The history of the rewrite from TypeScript (2026-12-04 → 2026-12-06) is in [docs/rust-migration.md](docs/rust-migration.md).

## Status

Core loop is working: agent loop, JSONL sessions with compaction, Anthropic + OpenAI-compatible
adapters, built-in tools (read / write / edit / bash / grep / find / ls / web_search / web_fetch /
office_read / office_write / notify / diff / session_search / process_logs / process_stop / process_list / schedule_list / schedule_create / schedule_remove / lsp / task), a permission gate, AGENTS.md + skills context assembly,
typed event bus, cost tracking with long-prompt price tiers, `/save-as-skill`, scheduled tasks
(`tango task`) with Feishu webhook delivery, auto type diagnostics after edits, a JSONL
serve protocol (`tango serve`), and a Rust TUI client (`tui/`) on top of it.

Through the tknet.ai gateway, tool calling works end to end with `tknet/claude-sonnet-5-5` (the
default), `tknet/claude-opus-5-5` and `tknet/claude-fable-5-1` (checked 2026-11-28: a one-shot run
with a tool call through tango). The gateway no longer carries Qwen or DeepSeek, and that day every
GPT and Haiku model on it answered 500 on all three routes, so none of them is a preset;
`https://tknet.ai/api/v1/models` lists what it has. Costs are tknet list prices, which is what tknet bills (it has no per-account discounts; custom
prices come from pricing groups, which tango doesn't see). If
`http(s)_proxy` is set, tango routes its model, web and MCP requests through it (the HTTP client
reads `http_proxy`, `https_proxy` and `no_proxy` with Node's matching rules; `all_proxy` is not
read; `no_proxy` is honoured, so a local model goes direct). `/doctor`'s `proxy` row shows which of these is in effect, without the credentials of a proxy URL.

## Model presets

The static preset catalog shipped in the release is deliberately small: three price-checked Tknet
recommendations. `tango --models` lists these together with gateway catalogs and your own entries.

| Source | Built-in static presets | Key variable |
| --- | --- | --- |
| Tknet | `tknet/claude-sonnet-5-5` (the default), `tknet/claude-opus-5-5`, `tknet/claude-fable-5-1` | `TKNET_API_KEY` |

**No other vendor ships as a static preset.** Add another OpenAI-compatible or Anthropic-compatible
service yourself in `~/.tango/models.json`; tango does not scan environment-variable names to infer
providers. TokenHub and Ruaara remain built-in **gateway sources**, not hardcoded model lists: once
their keys are set, their live `/models` catalogs are merged into the picker as described below.

The default model is the first available preset with a key, normally `tknet/claude-sonnet-5-5`.
If the saved model is no longer in the catalog, tango still starts on another available model and
says so: choose one with `/model`, or add a custom model in `~/.tango/models.json`. When none can
be selected, that same message is the line tango prints as it exits.
A user entry can override a built-in with the same id or add any new provider/model id.

### Gateway sources: three, catalogs live

Tango knows three gateway sources out of the box — separate services, separate keys:
**Tknet** `tknet.ai/api/v1` (`TKNET_API_KEY`, source id `tknet`), **TokenHub** `hub.tknet.ai/v1`
(`HUB_TKNET_API_KEY`, id `tkhub`) and **Ruaara** `hub.ruaara.com/v1` (`HUB_RUAARA_API_KEY`, id `ruaara`). Their model catalogs are **not** baked in: `/models`
on each keyed source is asked in the background (cache-first, 10 min): the picker, and the model list the TUI asks for at
start, are answered from the cache at once, and a stale or missing catalog is refetched behind them, so a slow
or unreachable source never holds up startup or other commands. `tango --models` still waits for the fetch. Once that
answer is cached, it is the list for that source; a built-in or remote preset with the same id
only adds price, context and reasoning. `models.json` still overrides by id. A source
without a key shows a "set <VAR>" row instead of an empty group; a failed fetch keeps the last
good catalog, so the picker still works offline. Dynamic entries carry no list price (cost shows
0) and a 128k context default; described presets keep their checked prices. The built-in tknet
presets above remain the offline, price-checked recommendation and the default.
A source's `/models` carries no type field, so a model that is not a chat model is recognised by
its name: an id containing one of `image`, `imagine`, `seedream`, `dall-e`, `flux`, `sdxl`,
`stable-diffusion`, `sora`, `veo`, `kling`, `tts`, `whisper`, `speech`, `audio`, `embed`, `rerank`,
`moderation`, `transcribe`, `video` (case-insensitive) is left out of `/model` and `tango --models`
— e.g. TokenHub's `seedream-5-5`, `grok-imagine-image`, `gpt-image-2.6-*`. A source that lists the same id more than once (tknet: once per channel) gets one row per id. Entries in
`models.json` are never filtered. `gatewayHidden` and `gatewayShown` in `config.json` override
this (see the "`config.json` keys" table).
Usage walkthrough (keys, picking, caching, overrides, FAQ): [docs/gateways.md](docs/gateways.md).

If a required key is missing, model selection and `tango doctor` name the provider's site, the exact
variable, and both ways to set it. For example, for Tknet either export it in your shell (and persist
it in `~/.zshrc` if desired), or put it in tango's own env file. `tango --models` always refreshes
the catalogs of the keyed sources first, and a start whose offline list has no keyed model (a fresh
install holding only a TokenHub or Ruaara key) fetches them once before it selects a model:

```sh
export TKNET_API_KEY=...
# or one line in ~/.tango/env — no `export` needed:
# TKNET_API_KEY=...
```

TokenHub uses `HUB_TKNET_API_KEY` from [hub.tknet.ai](https://hub.tknet.ai), and Ruaara uses
`HUB_RUAARA_API_KEY` from [hub.ruaara.com](https://hub.ruaara.com). Tknet keys are created at
[tknet.ai](https://tknet.ai). The env file is reread when it changes; exported values win over it.

### Builtin models

`shared/builtin-models.json` is the offline model table (prices and context), compiled into
the binary. There is no remote model file: `https://tknet.ai/tango/presets.json` answers with
the site's HTML, not a model list, and tango does not fetch it. When a gateway's `/models`
cache exists, that cache is the list for that source; a built-in row with the same id only
fills in price, context and reasoning. With no cache yet, this table is the list, so a start
still has a default. Your `models.json` overrides by id.

When a gateway key is set, the picker asks that source's own `/models` (cache-first). A
successful cache replaces the built-in rows for that source; the built-in price and context
stay on ids the cache still contains. A failed fetch hides nothing and keeps the previous
list. `tango --models` marks a described model the gateway no longer lists as `网关上已没有`
only when the answer was good. `TANGO_GATEWAYS_JSON` replaces the three built-in gateway
sources with a JSON array of `{id,label,baseUrl,keyEnv,site}` (tests and private gateways).

Costs follow each vendor's pricing page, including long-prompt tiers: when a request's prompt
(input plus cache reads and writes) passes the threshold, the whole request is billed at the
higher tier. The built-in tknet presets have no tiers (tknet bills its list price). In
`models.json`, add a vendor's tiers as
`"cost": { "input": 1, "output": 2, "tiers": [{ "above": 200000, "input": 2, "output": 4 }] }`.

## Quick start

From a release (macOS on Apple silicon or Intel, Linux on x64 or arm64; a single binary, no Node):

```sh
curl -fsSL https://raw.githubusercontent.com/cnshsliu/tango/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/cnshsliu/tango/main/install.ps1 | iex
```

`install.sh` picks the latest GitHub Release and the package for this machine, checks its
SHA-256 against the release's `SHA256SUMS`, unpacks it under `~/.tango/releases/` and links
`tango` (and `tang`) into `~/.local/bin`. `TANGO_VERSION=v0.2.0` installs a given release,
`TANGO_INSTALL_DIR` another bin directory, `TANGO_HOME` another tango home, `GITHUB_TOKEN` is
optional for the latest-release lookup; `TANGO_NO_SHA=1` skips the checksum (not recommended).
Running it again upgrades in place: each version sits in its own directory and the link moves.
`install.ps1` is its Windows counterpart: the package is a zip, it lands under
`%USERPROFILE%\.tango\releases\`, and `tango.cmd` / `tang.cmd` shims go into `%LOCALAPPDATA%\tango\bin`,
which is added to the user PATH once. The same variables apply (`TANGO_VERSION`, `TANGO_INSTALL_DIR`,
`TANGO_HOME`, `TANGO_RELEASES_URL`, `TANGO_NO_SHA`, `GITHUB_TOKEN`).

From source:

```sh
cargo build --release            # the core (crates/tango-core), as the TUI's dependency
(cd tui && cargo build --release)
export TKNET_API_KEY=sk-...
tui/target/release/tango-tui --help
tui/target/release/tango-tui "list the files here and summarize the project"   # one-shot
tui/target/release/tango-tui                                                       # TUI
```

`tango` is that one binary, `tui/target/release/tango-tui`: an interactive launch (`tango`, `-c`,
`-r`, `-m`, `-y`, `--readonly`, `--cwd`, `tango tui`) opens the TUI in that process. Everything
else (prompts, `task`, `serve`, `doctor`, `--help`, pipes) runs in the same process too: the
binary embeds the core (`crates/tango-core`), and the session's `serve` child is this binary with
`serve`, so neither Node nor a launcher process is involved. To put it on PATH, link
the file yourself: `ln -s "$PWD/tui/target/release/tango-tui" /usr/local/bin/tango` (and
`tang` for the short name, which `tango` also answers to). Nothing needs Node or npm.
release package holds `install.sh`, `install.ps1`, `VERSION` and `tui/target/release/tango-tui`
under one root. tango was a TypeScript program until 2026-12-06; the last commit with it is the
tag `ts-final` (history and rationale: [docs/rust-migration.md](docs/rust-migration.md)).

**Builds and releases.** GitHub Actions (`.github/workflows/ci.yml`) runs the checks on every
push to main and every pull request — the Rust tests (`cargo test -p tango-core`, `cargo test`
in `tui/`), the docs coverage and hook guards — and then packages the six targets (`darwin-arm64`, `darwin-x64`, `linux-x64`,
`linux-arm64`, `windows-x64`, `windows-arm64`; the Windows ones as zips), each smoke-tested by
running its own `tango --version` and `tango doctor`. The `check` job runs on ubuntu-24.04 and
a `check-windows` job repeats the TUI tests on windows-2025; the build waits for both. A
`desktop` job tests the window's backend against the real serve and its page under Node, and
`bundle Tango.app` builds the macOS app bundle — on tags and on a manual run, not on every
push: it needs a macOS arm64 hosted runner, and that queue can outlast GitHub's 15-minute
acquisition cap, failing the run without a step; `gh workflow run ci` builds it any time.
The packages are kept as workflow artifacts for two weeks, named `dev.<commit>`. A release is
a decision, not a push: tag `vX.Y.Z` and the same packages become a GitHub Release with
`SHA256SUMS` and generated notes — what `install.sh` downloads. The version lives in two
places (`tui/Cargo.toml`, `crates/tango-core/Cargo.toml`); nothing checks that they are equal,
so bump both before tagging. `scripts/package.sh <version> <platform> <out-dir>
[binary]` builds one package by hand from a built tree.

## CLI

```
tango                  fullscreen TUI (the interactive interface)
tango -c / -r <id>     TUI on the most recent / a given session
tango -r               TUI with the session picker open: pick one and it resumes that session
tango -m <model> -y    TUI options: model, auto mode (or --readonly)
tango [prompt...]      run one prompt and exit (also when stdin is a pipe)
tango --format json [prompt...]   same, but JSON lines on stdout for scripts and CI
tango --models         list models   tango --sessions   list sessions   --cwd <dir>
tango doctor           the /doctor checks in the shell (git, home, key, proxy, servers); no session
tango login [grok]      log in to a provider in the browser (grok: a PKCE session shared with the Grok CLI);
                        no argument shows who is logged in
tango logout [grok]     forget that login
tango tui              start the TUI in this process (an interactive launch does the same; `TANGO_TUI=<path>` picks another binary)
tango serve            JSONL protocol on stdin/stdout for UIs (see "Serve protocol")
tango acp              Agent Client Protocol (ACP v1) on stdin/stdout — Zed and other editors (see "ACP (editors)")
tango task list        scheduled tasks (also `tango task` alone)
tango task add <name> <interval> <prompt...> [--mode auto|readonly]
tango task rm <name>   delete a task
tango task run [--loop]  run due tasks once, or keep running as a daemon
tango bg [results]     what became of background processes in this directory (--cwd <dir>: another;
                       --all: every directory; --format json: the stored lines) — see "Background processes"
```

A session nothing was said in is not kept. It is not listed — not in `/sessions`, `tango --sessions`
or `-c` —, its file is removed when the tango that opened it exits without a prompt in it, and the
ones a killed start left behind are swept on the next start (files under 10 minutes old and sessions
another live tango holds open stay). "Said in" includes a `/send` message or a handoff that reached
it. An id you name yourself still resolves.

`tango doctor` prints what `/doctor` shows in the TUI — git, whether the tango home is writable, the
model's key (whether one resolves, never the key), the proxy handling, secret redaction, the
language servers, with the install command for a missing one —
then returns to the shell. It opens no
session and exits 0 whatever the checks say: read the ✓ and ✗. `-m <id>` checks another model's key,
`--cwd <dir>` another directory.

| flag | short | meaning |
| --- | --- | --- |
| `--continue` | `-c` | continue the most recent session started in the current directory (one nothing was said in does not count; a session of another directory is never picked, however recent) |
| `--resume [id]` | `-r` | continue a given session (id, id prefix, or the id's last `-` part, e.g. `0ad2040a8182`). Without an id the TUI opens with the session picker: pick one and it resumes that session; Esc leaves you in a new session (the launcher sets `TANGO_PICK_SESSION` for the TUI) |
| `--model <id>` | `-m` | model for this run (fuzzy: `sonnet` finds `tknet/claude-sonnet-5-5`) |
| `--language <lang>` | | the TUI's own text in `zh` or `en` for this run, or `auto` (the first of `LC_ALL`, `LC_MESSAGES`, `LANG` that names a locale: `zh*` is Chinese, anything else English). Not saved — `/language` saves — and nothing to a one-shot prompt |
| `--yes` | `-y` | auto mode: tools run without asking |
| `--readonly` | | no writes, no bash |
| `--cwd <dir>` | | working directory for the session |
| `--format json\|text` | | one-shot output: JSON lines (see "Headless JSON") or text (default) |
| `--max-tool-rounds <n>` | | cap model→tool rounds for this run (1-500); overrides `maxTurns` |
| `--models` / `--sessions` | | list models with key status / list sessions |
| `--except <id>` | | with `restart`: leave that session alone (an id, prefix or the id's last `-` part) |
| `--all` | | with `bg`: the background results of every directory, not only the current (or `--cwd`) one |
| `--help` / `--version` | `-h` / `-V` | usage / version |

### Restarting every running session

`tango restart` asks the tango sessions running now to restart themselves on the binary in `PATH`
— the same thing as typing `/restart` in each window, from one terminal, a script or another
session. No session named: all of them; names narrow it to those (an id, prefix, or the id's last
`-` part); `--except <id>` leaves one alone, typically the one you are typing in. A request is a
file under `~/.tango/restart/`; each TUI looks for its own on its idle tick, and restarts only
when **no turn is running**, so work in progress is never cut off — a busy session restarts the
moment it finishes. One ask restarts a session once. A request expires after 5 minutes, so
resuming a session hours later does not restart it, and a session that has already quit is left
alone. It only reaches a session started with this feature: an older TUI cannot be told this way
(type `/restart` in it). Sessions are matched against the ones tango knows are running
(`~/.tango/locks`).

### Headless JSON

`tango --format json "<prompt>"` prints one JSON object per line on stdout and nothing else
(warnings stay on stderr):

| `type` | fields |
| --- | --- |
| `start` | `session`, `model`, `cwd` |
| `step_start` | `step` (1-based model request number) |
| `text` | `step`, `text` (the assistant's text for that step) |
| `tool_use` | `step`, `id`, `name`, `input`, `output` (cut to 2000 chars), `isError`, `ms` |
| `step_finish` | `step`, `stopReason`, `usage` (`input`, `output`, `cacheRead`, `cacheWrite`), `costUsd` |
| `retry` | `step`, `attempt`, `max`, `reason` (e.g. `HTTP 503`, `connection reset [ECONNRESET]`, `upstream_error: Upstream request failed`), `delayMs`: the request failed before any output and is retried (see `retries` under "Config") |
| `error` | `step`, `message` (e.g. the `--max-tool-rounds` cap was hit, or the model call failed) |
| `done` | `session`, `stopReason` (`stop`, `aborted`, `error`), `steps`, `toolCalls`, `usage` totals, `costUsd`, `ms` |

`done` is always the last line. Exit code: 0 on success, 1 on `error`, 130 when interrupted. In
one-shot runs permission asks are refused, as in text mode, unless `--yes` is given. Example:
`tango --format json --max-tool-rounds 10 -y "run the tests" | jq -c 'select(.type=="done")'`.

TUI commands: `/model`, `/language`, `/agents`, `/resume`, `/back`, `/forward`, `/new`, `/restart`, `/rename`, `/alias`, `/someday`, `/login`, `/logout`, `/send`, `/mode`, `/auto`, `/plan`, `/goal`,
`/loop`, `/effort`, `/flow`, `/review`, `/security-review`, `/commit-push`, `/commit-push-test`, `/test`, `/commit-pr`, `/bg`, `/tasks`, `/stop`, `/subagent`,
`/worktree`, `/mcp`, `/plugins`, `/vim`, `/nvim`, `/editor`, `/multiline`, `/btw`, `/diff`,
`/focus`, `/density`, `/mouse`, `/animations`, `/ascii`, `/clipboard`, `/theme`, `/compact`, `/autocompact`, `/skill`, `/skills`,
`/memory`, `/remember`, `/cost`, `/usage`, `/stats`, `/insights`, `/context`, `/queue`, `/problems`, `/history`,
`/timestamps`, `/statusline`, `/preset`, `/permissions`, `/import`, `/cd`, `/pwd`, `/add_dir`,
`/config`, `/trust`, `/keymap`, `/init`, `/doctor`, `/snapshot`, `/debug-zip`, `/status`, `/version`, `/commit`, `/next`, `/clear`, `/rewind`, `/undo`,
`/redo`, `/fork`, `/share`, `/orch`, `/autorun`, `/hygiene`, `/takeover`, `/branch`, `/tree`, `/find`, `/export`, `/transcript`, `/copy`, `/recap`,
`/help`, `/exit`. `/model <id> [effort] [--session]` switches model (a trailing effort level — `low`,
`high`, `max`, `off`, … — is applied with it; without one the model's default is used) and saves the
choice as the default for new sessions; `--session` (or `-s`) switches this session only, leaving the
saved default alone. Model ids
match fuzzily everywhere (`-m` too): case-insensitive subsequence — `sonnet` finds `tknet/claude-sonnet-5-5`,
`tknet sonnet` needs every word to match, several matches list the candidates — and the pickers' filters
(including the model picker's) match the same way. A name with no `/` that is a `groups` entry
selects that whole list (`/model fast` saves the name). Those names are rows in the `/model`
menu, and Enter on the exact name submits it, so it does not lose to a model id that only
contains the same letters. `provider/name` pins that one model and
does not fail over. `-m <group>` does the same for one run, which is how `/bg` keeps a group's
fallbacks.

## Worktrees, background, subagents, MCP, plugins

- **/worktree** — managed git worktrees (`~/.tango/worktrees/<name>`, branch `tango/<name>`):
  the isolation unit for anything that writes in parallel. Writes under `~/.tango/worktrees/` never
  trigger the "writes outside cwd" prompt, whatever the session's cwd. Dirty worktrees refuse removal;
  `/worktree merge <name>` merges back into the main workspace (which must be clean). A bare
  subcommand (`/worktree new`) prints its usage; `/worktree` alone opens the worktree dialog: a row
  per worktree (name, branch, `clean` / `N uncommitted` / `unknown`, age; its path beneath, `you are
  here` on the session's own), filter as you type; `enter` moves the session into the highlighted one
  (`cd`), `m` merges it, `d` removes it, `n` prefills `/worktree new ` — each a clickable key in the hint.
  Creating one moves the session into it (`cd`, so the footer and the next commands follow).
  Tab completes it in two steps: `/worktree` + Tab lists the subcommands (↑↓, Tab inserts one);
  then `/worktree rm|merge` + Tab lists the managed worktrees (`branch · clean / N uncommitted`),
  Tab cycles the names in place, typing narrows them, Enter on a row completes the name and runs
  the command. `new` takes a fresh name, so it offers none.
  `/worktree rm <name>` removes one. It is refused while the worktree has uncommitted changes and
  while a live session is working in it — the error names that session; `/cd` it to another
  directory (or close it) first. Never delete the directory a session works in by hand either:
  a session that is open there is stuck until it `/cd`s to a directory that exists. A session
  resumed after its directory is gone runs in the directory tango was started in instead, and
  says so in a chat line (`/cd` picks another; until then the session keeps its recorded
  directory, so the next resume says so again). A terminal still sitting in the deleted directory
  starts tango without a working directory: the CLI moves to the home directory first and passes
  the note to serve as `TANGO_LAUNCH_NOTICE`, shown as a notice frame after `hello`.
- **/bg <prompt>** — a background prompt: fresh worktree + independent serve child; the task
  runs to completion (detached), its session lands in the shared sessions dir (`/tasks` shows
  status + session, `/stop` kills the process group). `/bg --long` uses the longContext role.
- **/subagent <task>** — a subagent: a background task on the subagent role model whose final
  summary is written back into THIS session (`⑂ subagent …`); main turns are never disturbed.
  Its dispatch line and the `⑂ subagent … 完成：…` write-back are drawn in a violet tone (also after
  `/resume`) so they stand apart from the main agent's replies.
  The old name `/subtask` still works (the serve command is still `subtask`). The task registry
  (`~/.tango/tasks-bg.json`) records the parent session (`parent`) and the write-back (`reported`), so
  the summary shows within ~2s of the task ending, survives `/restart`, and is written once. Mid-turn
  the notice (ending `· 本回合结束后写入会话`) and `SubagentStop` come at once; the summary enters the
  session (what the model sees) only after the turn ends.
- **/agents [role model]** — role-based routing: `driver` (live), `subagent` (/subagent, /bg and
  the `task` tool), `longContext` (/bg --long), `plan` (plan mode switches to it and back when
  plan ends, unless you picked another model meanwhile; not saved as the default). Defaults to the
  current model. `/agents` also lists the `task` sub-agents.
- **/mcp** — MCP servers from config `mcpServers: {name: {…}}`; tools bridge as
  `mcp_<server>_<tool>` (collision-suffixed), treated as write-effect (permission rules apply).
  Dead servers lazily reconnect on the next call (capped at 3 attempts); spawn failures and EPIPE
  never take serve down. `/mcp` lists every server with its address and, when it is down, the last
  error, then the catalog of well-known remote servers.

  Two kinds of server:
  - stdio: `{ "command", "args", "env" }` (newline-delimited JSON-RPC).
  - remote: `{ "url", "headers", "transport" }`. `transport` is `http` (streamable HTTP,
    MCP 2025-03-26: each message a POST; replies as JSON or an SSE body; `Mcp-Session-Id`
    echoed), `sse` (the older HTTP+SSE: a GET stream, messages POSTed to the endpoint it
    announces), or `auto` (the default: HTTP first, falling back to SSE when `initialize`
    gets a 4xx). Header values may use `${VAR}` to read a token from the environment, so keys
    stay out of config files. Servers connect in parallel, so one slow remote server doesn't
    hold up startup; a request times out after 30 s (10 s for stdio).

  `/mcp add <name>` puts a catalog server into `~/.tango/config.json`; `/restart` connects it.
  The catalog (URLs checked live on 2026-11-25): `context7` (library docs) and `deepwiki`
  (questions about GitHub repos) work without a token; `github`
  (`https://api.githubcopilot.com/mcp/`) and `sentry` (`https://mcp.sentry.dev/mcp`) need a
  token in `GITHUB_PAT` / `SENTRY_ACCESS_TOKEN`. Servers that only offer OAuth are not listed
  (tango has no OAuth flow).
- **/plugins** — local plugins: `~/.tango/plugins/<name>/plugin.json` with
  `{name, description, enabled?, hooks?}`; `hooks` takes the same keys as config hooks and
  runs after them; `enabled: false` skips.

Not doing (by design): concurrent writers in the main workspace (worktrees are the only
isolation), MCP server→client capabilities (sampling/roots), plugin marketplaces.

## Workflow modes

- `/plan` — research-only mode: every write-effect tool call is vetoed (even allow rules
  can't widen it) and the model is instructed to produce an execution plan; `/plan` again to
  execute. Shift+Tab in the TUI switches modes directly, no dialog, one step per press:
  ask → plan → confirm → readonly → ask. Plan goes on over the permission mode and off again
  at the next step. `auto` is never in the cycle (from auto the next press is plan); full
  access stays an explicit `/mode auto` or picker choice. The input block's bar turns orange while plan is on.
- `/flow [on|off]` — this session only (saved in the session log, restored on resume; not the
  default for a new session). While it is on, a user prompt starts with one short call on the
  session model and no tools. That call answers `plan: yes` or `plan: no`. `yes` (a design
  choice, a change that crosses modules, or more than one way to do the work) switches to
  `roles.plan` for one tool-free plan, appends it, and switches back. Anything else, including
  a failed decision or no `roles.plan` model, executes on the session model directly. The
  yes/no decision stays on the session model and does not walk a group. The plan call does,
  when `roles.plan` is a group or a list. After
  that execution changes files, the harness runs the `reviewer` sub-agent on the diff. A report
  of a real problem is one fix pass on the session model; `没有实质问题` ends the turn.
  `/review` and sub-agents do not enter this path. `/plan` stays the manual gate.
- `/goal <text>` — keep working toward a goal (autopilot). Setting it starts the work at once: the TUI
  sends one prompt ("start now, don't stop to ask" — the chat shows `Go: <text>`), queued behind a running turn.
  After each turn tango asks (tool-free)
  whether the goal is done; only an explicit, non-negated YES/DONE/是/已达成 clears it (a negation
  like "NO，尚未完成" continues), anything else enqueues an auto-continuation that carries a
  "don't stop to ask" directive. Round cap `/goal max N` (0–50, default 20, 0 = unlimited); hitting
  the cap pauses and keeps the goal (`/goal resume` or a new `max` carries on); an interrupt (Ctrl+C / Esc) stops the running round and its auto-continuation but keeps the goal and its badge (`/goal off` ends it),
  ●goal badge while active. The goal also lives in `TANGO_HOME/goal/<session>.json`
  (`{text,maxRounds,paused}`): text, cap and a `/goal pause` all survive `/restart` and a quit-then-resume (an interrupt keeps the goal; `/goal off` ends it; `tango -c`, `/resume` and `/restart` show the ●goal badge again at once), and an external writer can set it while
  the session idles — the idle poll adopts the file within ~2s (same lane as /send mail).
- `/loop 10m <prompt>` — interval-repeated prompt (floor 10s), `/loop off` or ctrl+c stops.
- `/effort [level|off]` — how hard the model thinks before it answers, session-scoped. The levels
  are the API's own and differ per model, so tango offers what the current one takes — `low | medium |
  high | xhigh | max` on `tknet/claude-sonnet-5-5` (read from the model's name), nothing on a
  switch-only model — and refuses the rest (`/effort xhigh` on a model without it answers with the list). Tab completes the
  levels: completing `/effort` itself with Tab leaves `/effort ` with the level menu open, and each
  further Tab is the next level (`low` → `high` → `max` → `off` → `low`), Shift+Tab the previous one;
  after Esc, Tab on the same input opens the menu again, with what is typed highlighted. Enter runs
  the highlighted row once the argument is started or a row was moved to (`/effort h` ⏎ sets high);
  Enter right after completing the command is the bare command. Bare `/effort` shows the one in use
  and the choices; `tango --models` lists them per model.
  `off` sends nothing (the endpoint's default). Switching to a model without the level in use turns
  it off and says so. Tab lists the current model's levels, and Enter runs the highlighted one,
  typed in full or not (`/effort h` ⏎ sets high; `/mode re` ⏎ sets readonly). The model picker
  (under TUI) sets a level together with the model. The lists come from models.dev, read provider by provider (the same model behind
  another provider can take other levels) and checked against the live endpoints where a key was at
  hand. A model described in `models.json` sets its own with `efforts: ["low", "high", "max"]` (empty:
  nothing to choose); a model nobody has described is read from its name (`reasoning.ts`). How a level
  is spelled differs as well: Chat Completions takes `reasoning_effort` (nested under `reasoning` on
  OpenRouter; DeepSeek and GLM also get their `thinking` switch, Qwen `enable_thinking`), and the
  Messages API takes `output_config.effort` with `thinking.type: adaptive` on Claude 4.6 and the Claude
  5 models (they reject the older token budget), `enabled` on GLM and the rest, and only a
  `budget_tokens` on Claude 3.7 and 4.0–4.5.
- `/review [paths]` / `/security-review` — the working diff inlined into a instructed
  correctness/security audit prompt.
- `/commit-push-test` / `/test` — preset prompts: acceptance-test the changes just made (run the
  covering tests/checks, re-read the diff, exercise the behaviour) then commit and push once they
  pass; `/test` only runs and reports, never commits. Both are rows of the idle rule's actions button.
- `/commit-push` / `/commit-pr` — preset prompts: the model looks at the diff and the log, commits
  this piece of work and pushes the branch (`/commit-pr`: then opens a pull request with `gh pr
  create` and returns its URL). They are prompts, not git plumbing: the model runs git with its
  usual tools, so the permission mode still gates `git push` (ask mode shows it first). The prompt
  tells it to stage by explicit path and leave unrelated files alone (other sessions may share
  the checkout), never to commit secrets, to run the repository's quick check first and stop if
  the changes break it, never to force-push, and to write the commit message (and the PR) in the
  language and style of the repository's existing commits — English history, English message;
  中文 history, 中文. `/commit-push` stays on the current branch; `/commit-pr` creates a
  descriptively named branch first when the current one is the default branch, since a pull
  request cannot come from there. Nothing to commit: it says so and stops.
- `/remember <text>` appends one line to `~/.tango/AGENTS.md` (the global memory every
  session's context assembles); `/memory` views/edits it.
- `hooks` in config.json — see [Hooks](#hooks).

## Turn history the API will accept

An assistant turn that stops mid-call — Ctrl+C, a steer, a quit — saves its `tool_use` blocks
with no `tool_result`. A rewind or a compaction can cut the other way, leaving a `tool_result`
whose call is gone. Either one makes every later request fail on the Anthropic route
(`messages.N: tool_use ids were found without tool_result blocks`, or `unexpected tool_use_id
found in tool_result blocks`, which on an upstream that verifies thinking blocks can surface as
`Invalid `signature` in `thinking` block`) and on Chat Completions gateways, Kimi included
(`an assistant message with 'tool_calls' must be followed by tool messages responding to each
'tool_call_id'`). The session looks broken rather than its history. The request builder repairs
it each time (`ensure_pairs` in `anthropic.rs`, `repair_tool_pairs` in `openai.rs`): one role
per message with roles alternating, a result with no call dropped, a result that a user line
separated from its call moved back to sit directly after that assistant message, and a call
with no result answered by an error result that says the turn was interrupted before the tool
ran. A turn still open is left alone — its real result is coming. Includes thinking, tools,
interrupts against a slow upstream, and a quit; unit tests are in `anthropic.rs` and
`openai.rs`, and `crates/tango-core/tests/serve_history.rs` resumes a session written broken
on purpose and checks the request that reaches the endpoint (an `anthropic-messages` one) is
one the API takes.

## Hooks

Shell commands at 17 points of a session (the Claude Code / grok-cli event set), configured under
`hooks` in `~/.tango/config.json` or a trusted project's `.tango/config.json` (see "Project config
and trust"; Claude Code's format; global hooks run first, then project, then personal, then plugin hooks):

```json
{ "hooks": {
  "PreToolUse":       [{ "matcher": "bash", "command": "./guard.sh", "timeout": 10 }],
  "PostToolUse":      [{ "matcher": "edit|write", "command": "npm run -s lint" }],
  "UserPromptSubmit": [{ "command": "./no-secrets.sh" }],
  "Stop":             [{ "command": "./tests-green.sh" }],
  "SessionStart":     [{ "command": "./project-notes.sh" }],
  "PreCompact":       [{ "matcher": "auto", "command": "./save-transcript.sh" }],
  "Notification":     [{ "command": "osascript -e 'display notification \"tango needs you\"'" }]
} }
```

Each command runs as `sh -c` in the session's cwd with the event JSON on stdin: `hook_event_name`,
`session_id`, `cwd`, plus the event's own fields below. `matcher` is an anchored regex over the
event's match field; missing or `*` matches everything. The nested
`{matcher, hooks: [{type: "command", command}]}` form works too. `timeout` is in seconds (default
10) and a timed-out hook is killed. An interrupt (Esc / Ctrl+C) is one too: a hook that is
running when it lands is killed, and no further hook of that turn starts (`SessionEnd` is the
one event that still runs: it closes the session, not the turn). A hook that started something
in the background (`cmd &`) does not wait for it: its output is drained for 100 ms after the hook
exits and the turn moves on.
The model's stream obeys the same rule: an interrupt is honored within 100 ms even while the
model is in the middle of a line it has not ended (a slow provider cannot hold a Ctrl+C by
never sending a newline), and so is the wait before the response starts — a provider that took
the request and has not sent its status line yet (the TUI's `connecting · ↓0`) cannot hold one
either; the socket's own read is left to finish on its own (at its 3-minute read timeout).

| Event | When | Fields (match field first) |
| --- | --- | --- |
| `PreToolUse` | before a tool call, ahead of the permission gate | `tool_name`, `tool_input` |
| `PostToolUse` | after every tool call, refused ones included | `tool_name`, `tool_input`, `tool_response` (`text`, `is_error`) |
| `PostToolUseFailure` | after a call that failed (refused, crashed, or reported an error), next to PostToolUse | `tool_name`, `tool_input`, `error` |
| `UserPromptSubmit` | before your prompt is saved or sent | `prompt` |
| `Stop` | the model is about to finish (no tool calls) | `stop_hook_active`, `last_assistant_message` |
| `StopFailure` | the turn died on an error (model/API failure, the tool-round cap) | `error` |
| `SessionStart` | once per opened session, just before its first prompt | `source` (`startup` or `resume`) |
| `SessionEnd` | a session that ran a prompt closes (quit, `/new`, `/resume`, `/restart`, end of a one-shot or piped run) | `reason` (`exit`, `new`, `resume`, `restart`, `eof`, `sigterm`) |
| `PreCompact` | before a compaction | `trigger` (`manual` = `/compact`, `auto` = the context threshold) |
| `PostCompact` | after a compaction | `trigger`, `summary` |
| `InstructionsLoaded` | the AGENTS.md set is first read, and whenever it changes (`/cd`) | `files_loaded`, `files` (paths, global first) |
| `CwdChanged` | `/cd` moved the working directory; runs in the new one | `old_cwd`, `new_cwd` |
| `Notification` | tango needs you: a permission prompt is about to show | `notification_type` (`permission_prompt`), `message` |
| `SubagentStart` | before `/subagent` starts its worktree child | `agent_type` (`subtask`), `description` (the prompt) |
| `SubagentStop` | a `/subagent` finished (seen at the next safe point) | `agent_type`, `description`, `task_id`, `success`, `status` (`done`, `failed`, `stopped`) |
| `TaskCreated` | before `/bg` starts a background task | `agent_type` (`bg`), `description` |
| `TaskCompleted` | a `/bg` task this session started stopped running (polled every 2s) | `agent_type`, `description`, `task_id`, `success`, `status` |

Exit 0 means go on. Exit 2 acts on the event, with stderr as the reason:

| Event | Exit 2 does |
| --- | --- |
| `PreToolUse` | the call is refused; the model sees `blocked: PreToolUse hook: <reason>` |
| `PostToolUse`, `PostToolUseFailure` | the tool already ran; the reason is appended to its result for the model |
| `UserPromptSubmit` | the prompt is rejected before it is saved or sent |
| `Stop` | the model keeps going with the reason as a note; `stop_hook_active` is true on the next stop, so a hook can let it finish; at most 3 times per prompt |
| `PreCompact` | the compaction is skipped (`/compact` reports nothing compacted) |
| `SubagentStart`, `TaskCreated` | `/subagent` or `/bg` is refused with the reason |
| all others | nothing can be undone or refused there; the reason is a warning on stderr |

Any other exit code warns on stderr and never blocks. The first block stops the chain of hooks
for that event.

On exit 0 a hook can print one JSON object on stdout (other output is ignored):

| Field | Effect |
| --- | --- |
| `"decision": "block"`, `"reason"` | same as exit 2 with `reason` as stderr; `"approve"` is accepted and changes nothing |
| `"additionalContext": "…"` | text for the model: PostToolUse / PostToolUseFailure append it to the tool result, other events add it as a `[hook context]` note before the next model request (SessionEnd and Notification ignore it) |
| `"continue": false`, `"stopReason"` | ends the turn after the current step; the turn's last message is `[hook] <stopReason>` (from UserPromptSubmit it rejects the prompt, from PreToolUse it also refuses the call, from SubagentStart / TaskCreated it refuses the launch; from Stop it lets the model finish) |

The TUI sends serve a `shutdown` frame before it closes a session and waits up to 3s for
SessionEnd hooks; a killed serve (SIGKILL) skips them. The older `beforeTool` / `afterTool` string
keys still work as before (notify only, never block).

## Lean by design (token plans)

On metered/token plans the harness's own overhead is quota: the system prompt always rides
the cacheable message prefix on every route (OpenAI-native endpoints use the `developer`
role newer models expect — GPT-6.2 bills out-of-prefix instructions uncached, so tango
never sends one; the anthropic route adds an explicit `cache_control` breakpoint). Tango
keeps the per-request prompt assembly small — system prompt ≈ 240 tokens, tool schemas ≈ 1.7k, so a bare project
starts under 2k tokens before any conversation (audit with `/context`). Vendor specifics are
first-class: per-model `reasoningField` (qwen/dashscope `reasoning_content` by default),
`prompt_tokens_details.cached_tokens` cache accounting in `/status` (缓存命中 %) and
`/usage` token totals, Anthropic system-prompt cache breakpoints.

## Permissions rules

Three rule kinds, persisted in `permissions.allow` and live via `/permissions` (which adds to the
project's personal `.tango/config.local.json`, or the global file outside a project):
A rule in the global `~/.tango/config.json` is a **global grant**: it holds in every project and
directory, with no trust step, and adds up with the project's rules. `/permissions add global <rule>`
writes one; in a permission dialog `g` (全局始终允许) saves the call's rules there, where `a` saves
them to the project only. `/permissions rm global <rule>` removes one from the global file.
`tool:<name>` (always allow that tool), `path:<prefix>` (allow writes under a path — relative to
cwd or absolute, segment-boundary matched so `src` never matches `src-evil/`), `bash:<prefix>`
(first command tokens, so `bash:git status` matches `git status -s` but not `git_status`).
Rules never override readonly mode; they only turn "ask" into "allow". Answering `a`
(始终允许) in a permission dialog creates such rules for the pending call (in the project's personal file) — `bash:git
branch` for `git branch -D x`, the directory for an outside write, `tool:<name>` otherwise — and
allows the call (it no longer flips the session to auto mode). A command line with several
`; && || |` segments gets one rule per segment: `osascript … && rm -f x` saves `bash:osascript`
and `bash:rm`, because a rule for the first command alone leaves the risky tail uncovered and the
same line would ask again every time. The dialog's hint names what `a` remembers
(`a 始终允许（记住 osascript · rm）`) before you press it. Lines split segments too, and `;`, `|`
or `&` inside quotes do not, nor does the `&` of `2>&1`; `NAME=value` assignments, shell keywords (`for … do … done`,
`if … then … fi`, `{ … }`) and heredoc bodies (up to their terminator line, even when commands
follow it) are not commands, so a script written with `cat > f <<'EOF'` never turns its code into
rules. A rule matches the program a segment runs, so `bash:rm` covers `echo x && rm y`,
`timeout 5 rm y` and `for n in 1; do rm y; done`, and does not cover a different program
later on the line. `nohup`, `timeout`, `nice`, `env`, `command` and `exec` are wrappers:
the rule is the program after them, so an allowed `nohup` does not allow `nohup rm`.
Ask mode does not ask for a liveness check or a preview: `kill -0`, `kill -s 0`, `kill -l`,
`git push --dry-run` / `-n`, `git clean -n` / `--dry-run`, `rsync -n` / `--dry-run` (this
stands with `--delete` too). A real `kill`, `git push` or `git clean -fd` still asks.
`curl url | sh` and `iwr url | iex` still ask unless the shell program itself is allowed;
allowing `curl` is not enough. A command inside `$(…)`, backticks or `<(…)` is judged on its
own (double quotes still run it; single quotes do not). `bash -c`, `sh -c` and `eval` are
judged by the script they run, so `bash:bash` does not allow `bash -c 'rm …'`. The `permission_request` frame carries `rules`, the list
`a` saves. Since `bash:rm` then allows any `rm`, prefer `y` for one-offs.
Rules are live, not a snapshot from startup: they are re-read whenever a config file changes, so
an `a` pressed in one window applies to every open session from its next decision on, and a rule
that is removed stops applying just as fast. They follow the directory the session is in: after
`/cd` the rules of the new directory apply and the old ones stop. (Hooks and MCP stay those of
the directory the session opened in; `/restart` re-reads those. A project's shared and personal
layers still need trust first.)
`/import claude-code|grok|codex` maps another agent's allowed-tools into these rules and
reports every entry it could not represent (codex reads trusted `command = "…"` entries from
`~/.codex/config.toml`, loose TOML scan, `path:` override for testing). Bash rules cover only
the command segments they match: a risky command later in the same line (`git status; rm …`)
still asks unless its own command word is allowed too. `/export` and `/insights` write into `~/.tango/exports/` (never dirty the repo). `/cd <dir>` moves the session working directory (agent,
tools, checkpoints and permission rules follow live). Bare `/cd` opens the directories used before; `/cd /path`
or `/cd ~/path` switches directly. A prompt does not start when that directory is gone:
tango opens the same picker instead of calling the model. `/add_dir <dir>` registers an extra writable root.

## Secrets in tool output

A tool that prints one of your credentials would otherwise put it into the conversation: the
screen, the session file, the model's next request. So before a tool result is shown, stored or
sent, tango replaces every value it can name with `[REDACTED <name>]`. The model still learns which
credential was there, and has the shell read it when it needs one. The values come from
`~/.tango/env`, `feishuWebhook` and the `env` / `headers` of `mcpServers` in config, a model's
literal `apiKey` in `models.json`, and environment variables whose name says they hold one
(`*_API_KEY`, `*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `GITHUB_PAT`, …). `/doctor` shows whether it is
on and how many values it watches. `"redactSecrets": false` in config turns it off.

What it does not do: touch what you type or what the model writes; match less than the whole value
or anything under 16 characters (so ordinary text is never hit); see through base64 or other
encodings; or change session files that already exist.

## Observability

- `/context` — what the next request carries: system prompt / skills / tool schemas / history as
  estimated tokens, with a share bar and 60/80% warnings.
- `/queue` — the running prompt and the ones queued behind it (ctrl+c drains the queue).
- `/usage` / `/stats` — cost and token aggregates across ALL sessions, by model and by session;
  `/insights` writes the same data as an offline single-file HTML report.
- `/timestamps` toggles `[HH:MM]` prefixes; `/density 0|1|2` sets tool-detail level (compact /
  default: one line per call, failures included / full: every call's output previewed inline) and applies to restored history too.
- **Thinking blocks**: committed reasoning is kept whole (no truncation) as a block headed by `🤖`
  (the icon upright, the reasoning in dim italics)
  (an emoji, 2 cells; terminals without an emoji font can switch to `/ascii`).
  Up to 3 lines / 240 chars show in full; longer blocks show a 3-line preview ending in
  `… 双击展开思考（还有 N 字 · 共 M 行）` on its last line — the gesture is named on the first
  collapsed block only, later ones end in just `…（还有 N 字 · 共 M 行）`. A double-click on the block expands / collapses it
  in place; Ctrl+T's transcript always has the full text.
- **ASCII mode** (`/ascii`, config `ascii`): 🤖 becomes `*` and emoji in chat, the ❓ panel,
  `/todo` and the status bar become ASCII (`❓`→`?`, `➕`→`+`, `≡`→`#`, `▣`→`@`, `📂`→`>`, other emoji →`*`),
  for terminals that show tofu boxes or misalign emoji.
- **Thinking bar**: committed reasoning (robot-headed blocks) carries a `┃` gutter on its left;
  while the turn runs, the newest thinking block's bar color scrolls down (a dim→bright
  cyan wave, ~8fps, in 24-bit color with `$COLORTERM=truecolor` and xterm 256 colors otherwise,
  and only the block that belongs to the running turn; older blocks and idle chats show a flat dim bar).
- **Folded turns** (three levels, as Grok's transcript does it): a turn's reply sits under a muted
  `Worked for 35s ⌄` line with a rule under it — `Working 12s` while the turn runs; a turn restored
  from an old session has no length to show and gets no line. The tool calls of the turn fold into one
  summary line, `🔧 Used 1 tool, searched 1 time, and ran 3 commands ✓` (`⌄` once open; `✗` when a call
  in the run failed), counting the other tools, the web searches and the bash commands (a summary that is
  the chat's last line gets an empty row under it until text follows); the thinking
  between those calls folds with them, the call still running and the thinking after the last call keep
  their rows, and a lone call stays a row. The turn you are watching keeps its run rows open (a fold
  under your eyes would shorten the block above the input, and everything above it would jump down);
  it folds when your next prompt starts a new turn, and Alt+G folds that run by hand meanwhile.
  Double-click the `Worked for` line (Alt+F) and the whole reply
  folds to that one line, `Worked for 35s ›`; double-click the summary (Alt+G, the newest run) and the
  run's rows open under it. The answer text is never folded below the summary level, `/focus` hides the
  summary as it hides tool rows, and Ctrl+T's transcript always has every row.
- **Running tools**: while a bash/other tool call is in flight its `⚙ …` line keeps the
  gear cycling through the same cyan wave (~2.5 steps/s); when the result lands, that same
  line freezes into `⚙ <tool> <summary> · <ms>` in place — one line per call, never a
  duplicate. Without truecolor the same wave runs in xterm 256 colors. The command is fitted
  to one row of the current chat width (refitted when the terminal resizes): its first line, cut
  with `…` when it doesn't fit, plus `（共 N 行）` for multi-line commands; the
  viewer (double-click / Ctrl+O) shows the whole command as `$ <command>` above the output,
  and Ctrl+T's transcript keeps it too. A call killed by your interrupt (Esc / Ctrl+C) ends
  in `[interrupted]` (not `[exit null]`) and shows in the warning tone with `· 已中断`, not red. A failed call
  (error result, non-zero exit) is likewise a single warning-tone line ending `· 出错 · 双击查看`;
  its output opens in the viewer (double-click / Ctrl+O), never as an inline red block.
- **Input history**: Up/Down in the input box walk through sent prompts (empty input
  recalls the newest). The unsent draft is stashed aside and comes back when you press
  Down past the newest entry, or Esc — and after you edit a recalled entry and send it,
  the draft returns to the box. Inside a multi-line entry Up/Down move the cursor between
  lines first. With no history at all, Up/Down still scroll the chat.
- **Mouse basics** (Claude Code / OpenCode parity): drag in the chat to select — whole
  logical lines highlight and release copies them to the system clipboard, and leaves a small
  **`[ 发送到输入框 ]`** label where the drag ended: click it and the text is quoted into the input
  box — one clean line as `` `text` ``, anything longer (or containing a backtick) as a Markdown
  `> ` quote block, so the model reads it as quoted text rather than your own words. Any key or
  other click dismisses the label. In the chat a
  single click only anchors a selection; a **double-click** acts — on a complete local file
  path (absolute, `./…`, `~/…`, `:line` suffix tolerated) it opens the file in the read-only
  viewer, on a `Worked for` line or a run's `🔧 …` summary it folds/opens that turn or run, on
  tool/thinking/prompt lines it opens the viewer, toggles the block or pops the
  prompt menu (mis-clicks stay harmless). The pop-up lists share one interaction: hover or ↑↓
  lights a row and moves the ▸/❯ pointer, Enter or a click runs it, and a click outside or Esc
  closes it — the prompt menu, every `/…` picker (model, mode, theme,
  language, session, trust, …) and the `/problems` list. Number keys pick at once **only when the
  list has no text-input line**; a list with one (the `?choice` panel's own-answer line, a
  filterable picker's query) takes a number **plus Enter**, so a bare digit can be the start of
  typed text. The `?choice` panel is an inline row, not a floating modal, so a click in the chat
  does not dismiss it. The mode and model pickers anchor to their button on the footer
  and open upward (a dropdown beside the button), while the other pickers stay centered; in the input box, a click moves the cursor there, drag selects text and release copies it, and a
  double-click selects the whole prompt and copies it (paste chips expand to the full pasted
  text), the highlight clearing on the next key; the permission modal takes `c` to copy the pending command before
  answering y/n/a/g. `/mouse off` still hands selection back to the terminal natively.
- **Clipboard** (`/clipboard auto|osc52|native`, config `clipboard`): every copy (selection,
  `/copy`, viewer `c`, prompt menu, session id) goes through one path and confirms with a toast
  (`✓ 已复制 N 个字符到剪贴板`) in the chat's top-right corner that disappears after 2 seconds; only a
  failed copy is written into the chat. `auto` (default) sends an
  OSC 52 escape (`ESC ]52;c;<base64> BEL`) when `$SSH_TTY`/`$SSH_CONNECTION` is set, so text lands in
  the clipboard of the machine you're sitting at; locally it runs `pbcopy` (or `wl-copy`/`xclip`/`xsel`)
  and falls back to OSC 52 if none works. Inside tmux the sequence is wrapped in tmux's DCS
  passthrough (needs `set -g set-clipboard on` or `allow-passthrough on`), inside GNU screen in
  screen's DCS. `osc52` / `native` force one path. The terminal must allow OSC 52 writes (iTerm2:
  "Applications in terminal may access clipboard"; most others on by default).
- **IME auto-switch (macOS)**: single-key dialogs (y/n/a) are unreachable through a CJK
  input method. When `macism` is on PATH, a permission dialog switches to ABC automatically
  and restores your previous input method when you answer; already-roman keyboards and a
  missing macism are left untouched.

- **Prompt queue** (while a turn runs): Enter enqueues locally (sent in order when the turn
  ends; so do `/commit-push` and `/commit-pr`); the queue shows as a **Queued** panel fixed above the input (grok's queue), one line per
  prompt with a `↳ Steer` button each — Steer stops the running turn at once and runs its prompt
  again with that queued prompt appended (`<prompt>\n\n（补充）<queued>`, images too) as one new
  prompt: the stopped attempt leaves the conversation and the chat, and the bubble shows the
  combined prompt (with no turn running it goes out at once as its own prompt). Steer applies to
  your own prompts; an auto-started turn (goal, loop, autorun) takes it as a prompt of its own. The
  stopped attempt's changes to the workspace stay — no automatic undo, since an added message is
  usually additive — and the rerun's prompt ends with a `[Steer note]` naming the files its
  write/edit calls touched and any other writing tool it ran (bash, MCP …), so the model can check
  them and undo only what the added text rules out (the note goes to the model only; `/undo` still
  rewinds by hand), and the
  title row collapses the list to one line; `✎` (Edit) takes that prompt out of the queue and back
  into the input box, text and image chips, to be changed and sent (a half-written draft goes to
  the Ctrl+S stash first; with both the box and the stash full the edit waits and says so), and `✕`
  (Cancel) drops it from the queue, sending nothing (ASCII mode: `e` and `x`). `/queue` opens a
  clickable dialog (per-item [改]/[并入当前]/[删], footer [全部并入]/[清空]);
  it also works from the keyboard: ↑↓/`j` `k` or `1`–`9` select a row, Enter/`m` merges it, `e` edits it, `d`/Delete
  removes it, `a` merges all, `c` clears, Esc/`q` closes. The dialog closes by itself once the
  queue is empty (merge all, clear, or the last item merged, removed or sent). `/todo` (your notes, pending ❓ choices and
  suggestions) works the same way: ↑↓/`j` `k`/`1`–`9` pick a row, Enter acts on it — on a note it
  **goes and does it** (the note's text is sent as the next prompt, with a line asking the model to
  end with `?done` once the work is finished — that line goes to the model only; the chat, the Queued
  panel and the history after `/restart` or `/resume` show the note as written; during a turn it
  queues like any prompt; the note stays on the list,
  marked ⚙, until the model's reply carries `?done` — completion is judged by the actual work, not
  by the Enter that sent it. A completed note (by `?done` or by `x`/[完成]) leaves the list and the
  saved file entirely; finished items are not archived struck-through. A `?todos` block from the model (one item per line) is rendered as a
  numbered list and auto-added to `/todo` without per-item confirmation, so detected problems are
  never lost while you work through them; `?choice` still decides only the immediate next step.
  The chat previews the first five items and folds the rest into a `… N more in /todo` line, so a
  long block does not flood the conversation; every item is still in `/todo`, and clicking that fold
  line opens `/todo` directly (hovering it lights the row like the other clickable rows).
  by the Enter that sent it), 展开 / 执行 / 答复 the rest; `x` ticks a note done/undone by hand (a
  fallback), `d`/Delete drops it, Esc/`q` closes; the row buttons ([去做] [完成]) stay clickable. `/todo 买菜` adds a note
  (`/todo <text>`) and opens the list on it; notes sit above the model's items, open ones first, and are saved
  per working directory in `~/.tango/todos.json`, so they survive `/restart` and `/new` and `/cd` switches to
  the new directory's notes. `/queue` also accepts `rm <n>`/`all`/`clear`;
  `/queue auto append` makes busy-Enter steer the running turn instead of queueing (Alt+Enter
  semantics), `/queue auto off` restores queueing, bare `/queue auto` prints the current mode; the
  switch lives in the TUI process (not persisted, kept across serve respawns until you quit); **Ctrl+C interrupts only the current reply and keeps the queue**; **Alt+Enter steers the RUNNING turn
  with the typed text** ("forgot to mention…") — the turn stops at once and its prompt runs again
  with `（补充）…` appended, exactly as Steer does. The same holds for the `/queue` dialog's
  [并入当前] / [全部并入] (`a`; all of the queue goes in one steer, in order, so the turn restarts
  once) and `/queue all`. When there is no user prompt to steer (it just ended, or an auto-started
  goal/loop/autorun turn runs) the words go back to the front of the queue, and out at once if
  nothing runs. The status bar pins the active ask (▶) and each
  finished turn leaves a `✓ 本轮：…` recap line: the answer's whole first line, never cut (long ones wrap).
- `/autocompact [N%|0.N|off]` shows or sets the auto-compaction threshold (default 75% of the
  window); persisted in config.
- **Compaction** (`/compact` or auto): the newest whole turns, up to ~20 000 estimated tokens
  (at most 25% of the window), stay in context verbatim; only the older part is summarized into
  fixed sections (`## Goal`, `## Constraints`, `## Progress`, `## Key Decisions`, `## Next Steps`,
  `## Critical Context`). A later compaction updates the previous summary instead of
  re-summarizing it. Tool results going into the summarizer are cut to 2000 characters. The
  kept tail always starts at a prompt, so tool calls keep their results; when the last turn
  alone is over budget, its first half (cut before an assistant message) is summarized and the
  second half stays. A small conversation keeps just its latest turn. The summary may use up to
  4000 output tokens. Sessions compacted before this keep their old meaning (nothing verbatim).
- `/statusline '<tpl>'` customizes the bottom bar with `{model} {mode} {cost} {ctx} {pct} {session}
{tokens} {work}`; unknown placeholders pass through; `off` restores the default.
- `/preset save <name>` stores the current draft as a reusable template (`~/.tango/templates.json`; an old `presets.json` that holds templates is moved once);
  bare `/preset` opens a filtered picker and fills the input without sending.

## Time travel

Every prompt turn is checkpointed automatically: before a turn's first write-effect tool call
(`write`/`edit`/`bash`/`office_write`) a git tree snapshot is taken through a **temporary index**
(`refs`-only commits — your branch, index and `git status` are never touched), and the turn's end
state is snapshotted too. Snapshots live in the session log; the JSONL log is the single truth.

- `/rewind` opens a timeline picker (one node per turn, newest on top with the cursor on it); choosing one rolls \*\*code + conversation
  - model context\*\* back to just before that turn. Smart delete removes agent leftovers (files that
    exist in a later snapshot but not the target), keeps files no snapshot knows about (your own
    hand-made files are reported, never deleted) and never touches `.gitignore`d files.
- `/undo` / `/redo` step one turn back/forward. The abandoned future is never lost: it stays in the
  log (marked `⟲`), `/redo` restores it, `/find <text>` searches all sessions including abandoned
  futures, `/export [md|html]` writes the full transcript (rewind boundaries marked) to a local file.
- `/fork [name]` copies the session up to the current (or picked) turn into a new session —
  try another direction; the original is untouched. `/branch` is the in-place variant: keep the
  named turn, drop the rest, original future stays recoverable. `/tree` shows the fork tree.
- `/share [session] [note]` sends the current session's work to an existing session: a
  tool-free call writes a brief (goal, done, decisions, files touched, current state, next steps,
  open questions; `note` steers it) and queues it under `~/.tango/handoffs/<target>/`. You stay
  where you are: the current session is not ended, cleared or switched, so you keep working in it
  after the brief is sent (it is a copy of the state, not a transfer of the task). The old name
  `/handoff` still works (the serve command is still `handoff`; `share` is accepted as an alias).
  Tab completes the flow: `/share` + Tab lists sessions, picking one prefills `/share <id> `,
  a further Tab offers the arguments (`--full`, `--run`, `--full --run`), Enter sends; flags may
  sit before or after the id.
  `/orch` is one entry point for the family: bare `/orch` (or `/orch` + Tab) opens a picker of the
  collaboration modes and prefills the chosen command; `/orch <share|send|takeover|fork> …` is exactly
  the standalone command with the same arguments. It is a menu/alias layer, not automation.
- `/autorun [auto|ask|off]` sets this session's consent for cross-session wake requests (`/send --run`,
  `/share --run`, including `--full`). Default **auto**: auto-recv, auto-start, auto-feedback. A wake
  only starts a turn while idle; it carries a depth and auto-start stops at `autoRunMaxDepth` (default 2),
  the auto-feedback sent back carries depth+1 and is non-wake at the cap, so two sessions cannot loop;
  `autoRunPerHour` (default 6) caps auto-starts per hour; a `--run` issued inside an auto-started turn is
  downgraded to non-wake. `ask` shows a permission-style confirm first; `off` ignores wake flags.
  Config keys: `autoRun`, `autoRunMaxDepth`, `autoRunPerHour`.
  `/share --full [session] [note]` sends the conversation itself instead of a brief: no model
  call, so it goes out at once, mid-turn too. User and assistant text are copied in full, each
  tool call becomes one line (`→ bash: npm test`), tool output and thinking are left out, images
  become `[image]`, and a compaction summary stays at the head. Past ~40k tokens the oldest turns
  are dropped and a line says how many. It rides the same queue (`/share list` tags it, cancel and
  the 7-day expiry apply) and merges as a `<transcript from session …>` block; the target's chat
  shows it as one folded line, double-click to read it. The target picks the brief up on its own: merged when it is next opened, or on
  its idle poll within ~2s if it is already open in another window (a running turn finishes first);
  its own history is kept, and receiving never starts a turn by itself. A brief
  still unmerged after 7 days is discarded with a notice instead. `/share list` shows every
  queued brief with its queue id and deletes expired ones (so briefs for sessions never reopened
  don't pile up); `/share cancel <queue id>` withdraws one. If the target is
  open in another window, `/share` says so (and `/takeover` warns that a live source keeps
  moving after the snapshot). Each open session holds `~/.tango/locks/sessions/<id>.json`, with the serve's pid and the time
  it opened the session. A lock counts only while that pid is still that process: the kernel recycles
  pids, so a stale lock whose number now belongs to an unrelated program is treated as closed
  (`liveness.ts` compares the process's start time with the lock's). The same rule applies to the
  directory lock behind the "another tango session is running in this directory" notice, so a lock
  left by a crashed session never produces it. A process that was killed cannot take its lock with
  it, so every serve start also removes the lock files nobody holds any more (both kinds), after
  judging each again right before it is unlinked.
- `/takeover [session] [note]` is the reverse: it briefs an existing session and merges that brief
  into the current one, leaving the source untouched. Both take an id or prefix; bare commands open
  a session picker. Briefs show in the transcript where they were merged.
- `/transcript` opens the raw transcript (including `⟲` abandoned futures); `/copy [N]` copies the
  last (or Nth-last) assistant reply; `/recap` streams a one-line summary without touching the session.
- Sessions from before checkpoints degrade gracefully: rewind restores the conversation only and
  the timeline marks those turns 无代码快照. Non-git directories fall back to tar snapshots under
  `~/.tango/snapshots/`. Set `"checkpoint": "off"` in `~/.tango/config.json` to disable.
A snapshot belongs to the turn that asked for it: an interrupt (Esc / Ctrl+C) kills the git or
tar it is running and skips the checkpoint, and an interrupted turn takes no closing snapshot.

## Session warming

`"warming"` in config keeps provider prompt caches warm between prompts (opencode parity):
while the session idles, tango sends a tool-free keep-alive that rides the full
conversation context and is discarded — nothing enters history. Default off.

```json
{ "warming": { "interval": "auto", "duration": 1800 } }
```

`interval` seconds between keep-alives (`"auto"` = 240s — tango has no per-model cache-TTL
data yet); `duration` seconds of inactivity after the last real request during which warming
runs (default 1800). Any real turn restarts the window; warming never extends it and never
runs during a live request. A cache **miss** (reads < ½ of input) halts warming until the
next real request, so an expired cache never burns tokens. Keep-alives are real billable
calls — enable when cache savings outweigh the usage.

## Scheduled tasks

`tango task add 新闻摘要 2h 搜集今天的 AI 新闻，写成摘要发飞书 [--mode auto]` stores a task in
`~/.tango/tasks.json`. `tango task run --loop` is the daemon: every minute it runs tasks whose
interval has passed. When a task last ran is `~/.tango/task-runs.json`; a run that has something
to show is also its own session (`task-<name>-<time>.jsonl`, visible in `--sessions`), and goes to
the `feishuWebhook` in config as a card. A run whose whole final text is `…` had nothing to say: no
card, no session, only the timestamp — write a polling task's prompt so that an idle run ends with
exactly `…` (a 15-minute task would otherwise be a card every 15 minutes). Headless tasks can't
answer prompts, so they default to `readonly` (reads, web, writes files); `--mode auto` also allows bash.
The model can also push mid-task with the `notify` tool. cron works too — `tango task run` runs
due tasks once and exits. On macOS, `scripts/com.tango.task.plist` installs the daemon as a
launchd service (starts at login, respawns on crash): copy it to `~/Library/LaunchAgents/`,
`launchctl bootstrap gui/$(id -u) <path>`. launchd gets no shell environment, and the wrapper
needs none: the daemon reads API keys from `~/.tango/env` itself (KEY=VALUE, chmod 600) and re-reads the
file when it changes; logs go to `~/Library/Logs/tango-task.log`.

The model manages the same list with tools, so "每天早上 9 点前帮我看一下 CI" can become a task
without leaving the chat:

| tool              | input                                            | what it does                                  |
| ----------------- | ------------------------------------------------ | --------------------------------------------- |
| `schedule_list`   | none                                             | the tasks with interval, mode, last run, cwd  |
| `schedule_create` | `name`, `every` (`30m`, `2h`, `1d`), `prompt`, `mode` (`readonly` default, `auto`) | adds a task that runs in the session's cwd |
| `schedule_remove` | `name`                                           | deletes it                                    |

`schedule_list` counts as a read. Creating or removing a task changes what runs unattended, so in
`ask` mode both ask first, `readonly` refuses them and plan mode blocks them.

## Skills

Global skills live in `~/.tango/skills/<name>/SKILL.md` (project: `.tango/skills/`, or the shared
`.agents/skills/` other agent CLIs use, per project and in the home directory
(`~/.agents/skills`, where global installers such as `npx -g` skill packages put theirs). On a name
clash the first root wins: `~/.tango/skills`, then the project's `.tango/skills` and
`.agents/skills`, then `~/.agents/skills`. Only name + description enter the system prompt, but a
home full of installed skills still costs context on every request — `/hygiene` lists the idle
ones and can close them reversibly (`disabledSkills`), or link just the ones you want into
`~/.tango/skills`.
Frontmatter values may be quoted. `/save-as-skill 名称` distils the current session (user turns

- tool calls) into a draft under `~/.tango/skill-drafts/`. Edit the draft — above all write a real
  `description:` — then `/save-as-skill finish <file>` installs it as a project skill.

## Coding feedback loop

After every `write`/`edit` of a source file tango runs the project's _own_ checker and appends any
errors to the tool result, so the model sees a broken edit immediately: `tsc --noEmit` for
TypeScript, `pyright` (then `ruff`) from `.venv` or `node_modules` for Python, `go vet`, `cargo check`.
Silent when the project has no checker installed. The `diff` tool (read-only) shows what changed:
a summary, or full hunks per file.

## Serve protocol (the UI seam)

`tango serve` speaks JSONL over stdin/stdout (the only transport today): one JSON command per
stdin line, one JSON frame per stdout line. Human logs go to stderr; stdout is protocol-only.
Commands: `prompt`, `btw` (ephemeral, tool-free side question), `interrupt`, `shutdown` (`reason`:
abort any turn, run SessionEnd hooks, reply, exit — sent by the TUI before it closes a session), `permission`
(answers a `permission_request` frame by request id), `models` (list presets with key availability and,
per model, `efforts` — the levels `/effort` takes on it, for the picker — plus `groups`, the names of the non-empty `groups` entries), `set_language` (`language`:
`auto`, `zh` or `en` — stored as said, whatever locale was typed; → `language`; anything else is an
error),
`set_model` (`modelId`, and optionally `effort`: one of the new model's levels or `off`, applied with the switch — one it does not take is an error and nothing changes; also saved as the default; → `model`, `warning`, `contextWindow`, `effort`, `efforts`, and `effortDropped` when the level in use is not one of the new model's, in which case it is off),
 `set_mode`, `set_nvim_viewer` (persist `ask`/`readonly`),
`set_theme`, `set_mouse`, `set_snapshot_ask` (`snapshotAsk`; the launch question's 不再询问 row), `diff` (read-only working-tree/staged patch), `timeline` (turn list with
snapshot flags), `rewind`/`undo`/`redo` (time travel; refused while a turn runs), `editlast` (`entryIndex?` →
the rewind data plus `prompt`: interrupts a running turn, rewinds to before the turn — the
last visible one, or the one `entryIndex` names — and returns its text for the client to preload;
`/editlast`), `fork`/`branch`/
`tree` (session forking and ancestry), `send` (`session`, `text`, `run?` → `to`, `targetLive`), `handoff` (alias `share`) / `takeover` (`session`, `note?` → `brief`; handoff also → `queueId`; handoff `full: true` copies the transcript instead → `full`, `chars`, `queueId`, no `brief`; `run: true` on send/handoff marks a wake request), `handoff_list` (→ `handoffs`), `handoff_cancel` (`queueId`), `autorun` (`policy?`: auto/ask/off → `policy`, `maxDepth`, `perHour`, `runsLastHour`, `queued`), `flow` (`on?`: `on` or `off`; omitted returns the current flag → `on`), `find` (search all sessions incl. abandoned futures),
`export` (md/html transcript file), `transcript` (raw text incl. orphans), `rename`, `recap`
(tool-free one-line summary via `btw_stream`), `sessions`, `history`
(flattened transcript with paired tool calls/results, latest 300 items by default), `save_skill`,
`compact`, `status`. Prompts run one at a time. Every other command lands mid-turn unless it touches
the running context: `compact`, `btw`, `recap`, `review`, `security_review`, `save_skill`, `handoff` (except `full: true`) and
`takeover` wait in that queue for the running turn to end (the TUI names them and sends them when it
does); time travel and forking (`rewind`/`undo`/`redo`, `fork`/`branch`) answer at once with a refusal
instead. A client switches sessions by respawning the child with
`TANGO_RESUME=<id or prefix>` (and optionally `TANGO_MODE`, `TANGO_MODEL`) in the environment —
serve takes them from there, no flags. `TANGO_PICK_SESSION` (set by a bare `tango -r`) is for the
TUI: it opens the session picker once serve says hello. `TANGO_LANGUAGE` (what `tango --language`
sets) is read by the TUI alone: this run's interface language, over the setting. Frames: `hello` (session/model/tools/context, and with them `modelHome`, the first id of the session's list, `modelGroup`, the group name when the setting is a list and absent when one model is pinned, `effort`, the `efforts` the model takes, `language`, the interface-language setting, `holdsContent`, whether anything was ever said in, sent to or handed over to this session — one without is deleted when serve closes — `goal`, the session's active goal, present only when one is set (a resumed session's ●goal badge shows from it), and `staleSnapshots` (`sessions`, `bytes`, `days`: other sessions' tar snapshots idle for 7+ days, what a bare `/snapshot prune` would remove; `snapshotAsk`, the config switch — the TUI asks once per launch whether to prune them unless it is false) → `stream`
(token deltas) → `tool_result` / `permission_request` (`rules`: what `a` saves; a running `task` call also sends
`task_progress`: `callId`, `agent`, `step`, `tool`, `detail` per sub-agent tool) → `message` → `turn_end` (usage, context
window/tokens + running cost, and `model`, the id the next prompt starts on) → `result` (per command). Side questions use request-id-tagged
`btw_stream` frames and never enter session history. stdin EOF lets queued work finish, so pipes
work too. After a finished prompt turn (never after an auto-started one, and only when it
ended with `stopReason: stop`) the serve sends one more frame: `predict` with `options` — the
model's guess at what the user types next, 1 to 4 short lines, from a quiet request with no tools
that is written nowhere. The TUI shows them in the choices panel — the same panel a `?choice`
block opens: a fixed-width column at the left edge (never centered), text left-aligned, every
row wrapped rather than cut. With no ask open the panel is the guesses (titled as likely next
replies, no explain row), one guess included; with a `?choice` panel open the guesses join it as
extra numbered rows; a guess that repeats an option, and a guess with nothing to send (a bare
number — how the user answers an ask, which the keys already do), is dropped — so there is only ever one
panel, in one place, in one look. Picking any row sends its text; nothing shows while a picker
or dialog is open.
`predictNext: false` in config turns it off. This is the seam the TUI —
and later web/IDE shells — plug into; the core never knows which face is attached.

A content-policy refusal (zhipu `1301`, qwen `data_inspection_failed`, deepseek "Content Exists Risk",
kimi high-risk declines, `content_filter`) is not retried: the refused `prompt` replies `ok: false` with
`data: {blocked: true, text}` (the prompt back, for the UI to preload for rephrasing) — serve has
already rewound the prompt and the tool traffic it caused out of the context to come (the log keeps
them; `/find` finds them), because every later request would carry the refused text and fail the same
way. A refusal that ends the stream instead (`finish_reason: sensitive/content_filter`) finishes the
turn with `stopReason: "content_filter"` and the same reply data.

Other frames: `notice` (a chat-line message such as a skipped config file or goal status; a failover also sets `model` to the id now in use),
`steered` (`text`, `display` when the prompt had one: a steer stopped the running prompt, which starts over as this combined prompt — the client replaces the prompt's bubble and drops the stopped attempt's output),
`retry` (`attempt`, `max`, `reason`, `delayMs`, `text`: a model request failed before any output —
including an `error` event or a stall inside an HTTP 200 stream — and is retried after `delayMs`;
the TUI prints `text` as a muted line),
`diagnostics` (`file`, `problems`: what a language server reports for a file tango just edited, while
`lspDiagnostics` is on and the file's language server is installed — `line`, `col`, `severity`
error/warning/info/hint, `message`, `code`, `source`; errors first, at most 200; the newest list
replaces the file's older one and an empty list drops the file),
`error` (a failed command without a request id; `fatal: true` when serve cannot start —
the TUI then exits and prints that `message` in full, instead of only "tango serve exited"),
`cwd_missing` (`cwd`, `dirs`: the session directory is gone; `dirs` are directories the user
has used that still exist; the TUI opens a picker, and `/cd` or a typed `/路径` switches), and
`trust_request` (`root`, `keys`, `files`: the project's config has trust-gated keys and no
decision yet; answer with `set_trust`).

The remaining commands, grouped. Fields in parentheses are the command's inputs; `→` names the
reply data. All of these skip the prompt queue except `review` and `security_review`, which wait for the running turn.

| group | commands |
| --- | --- |
| settings | `set_language` (`language`: `auto`, `zh` or `en`, also a locale such as `zh-CN`; saved to config.json; → `language`), `set_effort` (`level`: one the current model takes, or `off`; → `effort`, `efforts`; one it does not take is an error naming those it does), `set_plan` (`on`; → `plan`, `model`, `contextWindow`, `warning` when `roles.plan` is unknown), `set_autocompact` (`value`, 0 = off), `set_statusline` (`template`, null clears), `hygiene` (→ `items`, `days`, `snoozed`), `hygiene_set` (`kind`, `name`, `enabled`), `hygiene_close_all`, `hygiene_snooze`, `set_bubble_fill` (`fill`: tint the user bubble's background; default false = rounded border only), `set_bubble` (`bubble`), `set_animations` (`animations`), `set_ascii` (`ascii`), `set_clipboard` (`clipboard`: auto, osc52 or native) |
| config and trust | `config_show` (→ merged `config`, `sources`, `line`), `trust_status` (→ `root`, `trusted`, `gated`, `line`), `set_trust` (`trusted` → `reload`: restart serve to apply) |
| permissions | `permissions_list` (→ `allow` with each rule's layer), `permissions_add` / `permissions_remove` (`rule`, optional `scope: "global"` for `~/.tango/config.json` → `allow`, `path` of the file written), `import` (`source`: claude-code, grok or codex; `path` → `imported`, `skipped`) |
| version | `version` (→ `version`, `protocol`, `commit` + `dirty` for a git checkout else null, `node`, `platform`, `root`, `model`) |
| git | `git_state` (→ `inside`, `dirty`, `ahead` — null without an upstream —, `branch`, `sig` — a fingerprint of the working tree, null outside a repo; the TUI's idle-rule labels, and `sig` lets the `commit` label retire after a `/commit` turn that changed nothing), `git_commit` (`message` → `short`, `message`; the typed-`/commit <message>` path: `git add -A` first, new files included), `git_push` (→ `pushed`) |
| shell | `shell` (`command` → `output`, `code`): the `!cmd` escape — runs in the local shell, no model turn; output capped at 200k, killed after 120s |
| directories | `cd` (`dir` → `cwd`, `branch`; `~` expands), `pwd` (→ `cwd`), `cwds` (→ `dirs`, directories used before that still exist), `add_dir` (`dir` → `extraDirs`, `path`) |
| background work | `bg` (`prompt`, `name`, `long`), `subtask` (`prompt`, `name`; runs in its own worktree), `tasks` (→ `tasks`), `stop_task` (`task`; an older client's `id` is read too) |
| worktrees | `worktree_create` (`name`, `base`), `worktree_list`, `worktree_merge` (`name`), `worktree_remove` (`name`, `force`) |
| goals | `goal` (`op`, `text`; → `goal`, `paused`, `maxRounds`), `loop` (`prompt`, `everySec`, or `off`) |
| review | `review` (reviews the working-tree diff), `security_review` (`paths`) |
| during a turn | `steer` (`text`, `images`: stops the running user prompt at once and runs it again with this after it, as one prompt answered under the original prompt's id; → `steered`: false when no user prompt is running, so the client sends the words as their own prompt), `supplement` (`text`, `images`: adds to the running turn; the model sees it at its next step — kept for other clients, the TUI steers instead), `editlast` (`entryIndex` optional: interrupt, rewind to before that prompt, → its original text for re-editing) |
| login | `login` (`provider` `grok`; empty = status → `{provider,loggedIn,email,expired}` or an error when not logged in; with `grok` it runs the PKCE flow beside the queue, reports by `notice`, answers `{provider,loggedIn:true,email}`, plus `model` — and `effortDropped` when the session's effort does not fit — when it switched the session to the login's flagship `xai/…` model because it was on no `xai/…` model; the config default is not rewritten), `logout` (`provider`) — the session is `~/.grok/auth.json`, the one the Grok CLI reads; xAI model specs without their own key use it |
| someday | `someday` (`text`: empty lists `{items:[{n,id,createdAt,cwd,text}]}`, other text appends to `~/.tango/someday.json` and answers `added` + `items`, `rm <n>` removes that line of the list) — kept for reference only: never in the context, never shown to the model |
| sessions | `session_preview` (`session` → `preview`), `session_rename` (`session`, `name`), `session_alias` (`alias`, optional `session` = the current one; `alias: ""` clears; at most 32 characters, no whitespace, refused when another session has it), `session_resolve` (`session`: id, id prefix, last `-` part or a session alias, case-insensitive → `id`; fails on no match or an ambiguous prefix), `queue` (→ `running`, `queued`) |
| memory and skills | `memory` (→ `text`, `path`), `remember` (`text`), `skills` (→ `skills`), `preset_save` / `preset_get` (`name`, `text`), `preset_list` (→ `presets`), `init` (`force`; writes AGENTS.md) |
| models and agents | `agents_show` (→ `roles`, `groups`, `driver`, `subAgents`: name, readonly, model, description), `agents_set` (`role`, `model`: an id or a `groups` name) |
| usage and diagnostics | `usage` / `stats` (requests and cost by model and session), `insights` (→ `path` of an HTML report), `doctor` (→ `checks`), `snapshot` (`action` `size` | `prune`, `arg` for prune: `7d` / `<N>d` / `all` / a session id; size → `sessions` with `bytes` / `files` / `idleMs` / `cwd` / `topic`, prune → `removed`, `kept`, `freedBytes`; the live session is kept unless named), `debug_zip` (→ `path`), `mcp_list` (→ `servers` with `target` / `error`, `catalog`), `mcp_add` (`name`; → `added`, `auth`), `plugins_list` (→ `plugins`) |

## ACP (editors)

`tango acp` speaks the [Agent Client Protocol](https://agentclientprotocol.com/) (v1) over
stdin/stdout, so an editor that supports ACP can use Tango as its agent without installing any of
Tango's own interfaces. The adapter is a thin process between two protocols it does not change:
ACP JSON-RPC on the client side, and the same `tango serve` (above) on the other. One ACP
connection is one Tango session; `session/load` and `session/resume` open one by id.

```json
// Zed: ~/.config/zed/settings.json
{
  "agent_servers": {
    "tango": { "command": "tango", "args": ["acp"] }
  }
}
```

The adapter reads the protocol's own types; the shipped binary has no dependency on a protocol
crate, and the suite reads every line it emits back with the official schema
(`crates/tango-acp/tests/schema.rs`), so the wire cannot drift from the spec.

| ACP | what happens |
| --- | --- |
| `initialize` | protocol v1; advertises `loadSession`, `session/list`, `session/resume`, image prompts; no `fs/` or `terminal/` client capabilities — Tango uses its own tools |
| `session/new` (`cwd`) | starts a serve child in that cwd; answers with its session id and the modes |
| `session/load` / `session/resume` | starts serve with `TANGO_RESUME=<id>`; `load` replays the transcript as `user_message_chunk` / `agent_message_chunk` / `tool_call`+`tool_call_update` **before** it answers |
| `session/prompt` | text, `@path` links, embedded text and images (written to a temp file and sent as any attachment); `/compact` is the adapter's own command and is advertised in `available_commands_update` |
| `session/update` | text deltas → `agent_message_chunk` (one message id per turn), thinking → `agent_thought_chunk`; a tool call → `tool_call` then `tool_call_update` as its arguments parse and when it ends (`kind` from the tool name: bash → `execute`, write/edit → `edit`, grep/find → `search`, …); `turn_end` → `usage_update` (`used`, `size`, `cost`) |
| `session/request_permission` | serve's `permission_request` becomes this request; the answer becomes the `permission` command. `_meta.tango` carries serve's `reason`, `brief` and the rules `always` would save |
| `session/cancel` | `interrupt`; the turn answers `stopReason: "cancelled"` (a pending permission is answered `cancelled` too) |
| `session/set_mode` | offers `default` (`confirm`), `auto`, `readonly` and `plan`; answers with `current_mode_update` |
| `session/list` | the sessions Tango knows, newest state, as `sessionId` / `cwd` / `title` / `updatedAt` |

Stop reasons: `stop` → `end_turn`, an interrupt → `cancelled`, a content-policy refusal →
`refusal`, Tango's tool-round fuse (`maxTurns`) → `max_turn_requests`; any other failure is a
JSON-RPC error with serve's message.

Frames the protocol has no home for — `retry`, `predict`, `diagnostics`, `task_progress`,
`cwd_missing`, `steered`, `trust_request`, and a `notice` when the client did not advertise
`session.notices` — go out as one custom notification, `_tango/event` (`sessionId`, `event`, and
`frame` with the serve frame as it came). A client that ignores unknown methods loses nothing it
was already showing; ACP allows custom methods with a leading `_`.

What is not mapped yet: `?choice` / `?todos` / `?suggest` stay in the assistant's text as written
(no panel), and steering a running turn has no ACP method — a prompt sent while one runs waits
for it. One session per connection: a second `session/new` replaces the child.

## Desktop app (Tauri)

`desktop/` is the same session in a window: Tauri 2, the system WebView, and `tango serve` started
as a child exactly as the TUI starts it. It is a second client of the serve protocol, not a second
agent — a feature that lands in serve lands in the window, and the window holds only what a
window can hold (a conversation, panels, dialogs).

```sh
cd desktop/src-tauri && cargo run    # TANGO_BIN picks the serve binary, else `tango` on PATH
```

`desktop/package-macos.sh` makes the app a user can double-click: `cargo build --release` in `tui/`
(the `tango` binary) and in `desktop/src-tauri`, then a `desktop/dist/Tango.app` whose
`Contents/MacOS/tango` is that binary as the window's sidecar, with `Info.plist` from
`desktop/packaging/Info.plist`, the icon, and a zip beside it. It signs with a Developer ID when
the keychain has one and ad-hoc otherwise (an ad-hoc build runs on the machine that made it and is
what CI produces; notarization is the distributor's step and is not done here). The sidecar is
also why a plain `cargo build` in `desktop/src-tauri` needs `tui/target/debug/tango-tui` to exist
first — `build.rs` copies it to `binaries/tango-<target triple>`, where Tauri's bundler looks.
The icons come from `scripts/desktop-icons.py`, which rasterises every PNG itself (no image
library) and assembles the `.icns` and `.ico` containers, so the set is reproducible byte for byte.
Inside the bundle the window runs its own `Contents/MacOS/tango` — never whatever `tango` is on
`PATH`. In a bundle that is not a choice: the sidecar wins over a `TANGO_BIN` set in the
environment, and the serve's own inputs (`TANGO_RESUME`, `TANGO_MODEL`, …) are not inherited
from the launching shell — `open Tango.app` from a tango terminal must not point the window at
another binary or at a session another serve holds. `TANGO_BIN` is for the unbundled
`cargo run`, where there is no sidecar. Startup facts (exe, bin, cwd, whether a sidecar was
found) go to `~/Library/Logs/tango-desktop.log` as well as stderr, since a Finder launch has no
terminal. Opened from Finder (working directory `/`) it starts the
session in `$HOME` — but there is no shell to take a project directory from, so the rail has
`📁`: the system's folder dialog, and a session started there (the choice is remembered for the
next window; `＋` starts one where the current session runs, and a session's row shows its
directory).

Nothing else is needed to build it: the frontend is plain ES modules in `desktop/ui` with no
bundler, no framework and no npm install, and `tauri.conf.json` points `frontendDist` at that
directory, so `cargo build` alone produces a runnable app. (The plan called for TypeScript + a
lightweight framework + Vite; a bundler would have put Node between `cargo build` and the app and
a build step between changing a line of CSS and seeing it, for a UI that is a thousand lines of
DOM code. The frame→view model is still separated — `ui/view.js`, tested by `node --test` — so a
framework can come later without touching Rust.)

What decides, in Rust, for both faces:

| question | answered by |
| --- | --- |
| what a `?choice` / `?todos` / `?suggest` / `?done` message asks | `tango_desktop::markers`, using `tango_core::markers` — the same grammar the TUI and `tango acp` read |
| what a tool call says on its line | `tango_desktop::brief`, using `tango_core::tool_brief` |
| the session, the frames, the interrupt, the permission answer | `tango_desktop::Backend` — `tango_client::Child`, one child, `_epoch` on every frame so a replaced child's late output is dropped |

`Backend` takes an `Emit` sink instead of a Tauri `AppHandle`, so all of it runs without a window:
`desktop/src-tauri/tests/desktop.rs` drives the real `tango serve` and a local fake model through
open → prompt → tool → permission → answer → interrupt (under 1.5 s, the TUI's budget), and a
session switch. The window sends its commands as the JSON lines serve already documents
(`prompt`, `permission`, `interrupt`, `history`, `sessions`, `models`, …): the frontend owns its
request ids, so nothing is added to the protocol.

The window covers the MVP scope: sessions (list, new, switch), the conversation with streamed
markdown, collapsible thinking and tool lines (a call's command, its output, its duration),
permission asks with allow / reject / "always" (the same rules the TUI's `a` saves), interrupt,
queued prompts and steer, image attachments (paste or pick), the model and effort picker, the
permission-mode picker, and the `?choice` / `?todos` / `?suggest` panels.

Not in the window yet: time travel (`timeline` / `rewind`), forking, hooks and the project-trust
prompt, `/goal` and `/loop` controls, system notifications, and installers beyond the macOS `.app`
(no `.dmg`, no Windows/Linux bundles yet). The window has no terminal and no Vim mode.

## TUI

`tui/` holds the Rust client (ratatui + crossterm): `cargo build --release` in `tui/`, then run
`tango` (`tango -c` / `tango -r <id>` open a previous session). It spawns `tango serve` and speaks the protocol above — fullscreen
alternate screen (every frame is sent as one DEC 2026 synchronized update, `CSI ?2026h … ?2026l`,
so supporting terminals swap whole frames and streaming or animation never flickers; others ignore
it). The TUI also reports its state to the terminal with OSC 7501 ([Program Status
Protocol](https://www.superlogical.com/rex/docs/build/program-status), `app=tango`), sent only on
change: `idle` at the input box (including a collapsed `?choice` panel), `working` while a turn
runs, `blocked:kind=permission` while the y/n/a/g dialog is open, `blocked:kind=question` while a
`?choice` panel is open, and `clear` while Neovim owns the terminal and on exit. Orca uses this to
recognize a tango pane and to type `orca orchestration check` mail notes only when tango is at its
prompt; terminals that don't know the sequence ignore it. Markers are directives only in their
 directive form: `?choice` / `?todos` / `?done` stand alone on their line, `?suggest` may sit inline;
 backticked or mid-sentence mentions of a marker are prose and never create to-dos or choices.
 A `?choice` block from the model opens a
pick panel (↑↓/click, Enter, or an option number + Enter). An option with no letter in its label (a bare
number such as `4. 1`) and an option that repeats an earlier one are left out, each with its annotation; a block
of nothing else opens no panel. Long questions and option labels wrap inside the
panel — it grows to 100 columns on a wide terminal, and on a narrow one its key hint wraps too, so nothing is
cut off. Its last line takes your own answer: type it
there (the input box below shows no draft while the panel is open) and Enter sends it, framed by the
ask as a lead-in ending in `": "` (关于…，Tango 在等你选择: …) in the conversation's language — only what
you write is sent — and the ask is settled: it leaves `/todo` and never takes the panel again (a `?suggest`
answered in free text likewise). Tab still preloads that lead-in in the input box for a longer edit; Esc clears the
typed words first, then hides the panel. Also: mouse wheel scrolling, streaming answers, thinking lines, tool status lines with
durations, a centered permission modal (y/n/a/g), and an input block. Every dialog's key hint sits in the frame's last
rows, one blank row below the content and above the bottom border, and it is clickable: each key in it (`y 允许`, `esc 关闭`, `enter 确认`, `↑`/`↓`, `ctrl+e` …) is a button that does
what pressing the key does; words that aren't keys (`输入`, `滚轮`) stay plain. A hint wider than the
frame takes more rows — it breaks between its options, or inside an option too long for one row — so
nothing is cut off. Every dialog is wide: the terminal's width less a margin of one-twelfth per side
(2–12 columns), so a 200-column terminal gets a 176-column dialog, one under ~100 columns gets the whole
width — never a small box in the middle of an empty screen; the permission modal lists its answers one per row (`y 允许` / `n 拒绝` /
`a …` / `g …` / `c 复制命令`) and wraps its reason and command preview to the frame, so a long path
reads whole. The input block has a tinted background (its own
shade in the light theme) with a left bar colored by risk — plan orange, auto red, readonly gray,
ask blue (plan wins) — and the draft. The draft starts right under the rule, with no blank padding
rows around it and no info row: the mode and model live on the footer instead.
Under the block, on terminals of 24+ rows, a footer shows `~/dir:branch` on the left (refreshed by
`/cd`) and the current **mode, model and reasoning level as three clickable buttons** on the right
(e.g. `auto · claude-opus-5-5 apikeyfan · max` — the level shows alone, without the word `effort`,
and only when one is set). The buttons keep priority: on a narrow screen the place clips first,
then the level/provider drop and the model clips. Clicking the model button opens the model picker
(same as `/model`) with the current model selected; clicking the mode button opens the mode picker
(same as `/mode`) on the current mode; clicking the level button opens the effort picker (same as
`/effort`); clicking the same button again closes its picker and clicking another swaps to it.
(The old `shift+tab mode` / `ctrl+p commands` footer hints are gone; the keys themselves still work.)
The bottom status bar (cost ·
session · ctx, fitted to the terminal width — on a narrow screen ctx and sess go first, then the
pinned ▶, while cost and the ❓ badge stay) no longer repeats the model and mode. The bar starts with 🕘 (`H` in ASCII mode), the input history: a
click runs `/history`. It is only a shortcut, so a narrow screen drops it before the cost. With
`lspDiagnostics` on, the bar also carries a problems
badge, ` ✗2 ⚠1 /problems ` (errors, warnings; ASCII mode ` !2 w1 `), while a language server reports
errors or warnings for a file tango edited; it is clickable and opens `/problems`, and on a narrow
screen only ` ✗2 ` stays. `ctx` is the input size of the last model request (fresh + cache read + cache write tokens; for
Anthropic-style endpoints taken from `message_start` or, when a gateway sends zeros there, `message_delta`).
When an endpoint reports no input count at all, ctx shows tango's own estimate of the history instead of 0. Session ids are shown
short everywhere (status bar, `/send`, handoff/takeover, mail notices, `/tasks`, `tango --sessions`): a uuid's
last `-` part, e.g. `0ad2040a8182`, which every id-taking command accepts; clicking `sess …` copies the full id. The rule above the input
carries the work state on its left end — `idle`, or behind a breathing dot (`○ ⊙ ◉ ●`, shape
only) what the turn is doing,
then the elapsed time and the received characters: `connecting` (nothing has come back yet),
`thinking`, `responding`, `calling bash` (the model is writing a tool call), `running bash` (the tool
is in flight and nothing is arriving; an MCP call reads `running github.create_issue`, a `task`
reads `running sub-agent`, several read `running bash +1`), `waiting` (half a second or more of
silence with nothing running), `silent 12s` (ten seconds or more of it), `waiting for you` (a permission
dialog is open), `retrying 2/10` (a retry is waiting out its backoff). The words are the interface's
own text and follow `/language`: `空闲`, `连接中`, `思考中`, `回复中`, `调用 bash`, `运行 bash`, `等待中`,
`12秒无输出`, `等你确认`, `重试 2/10` — a tool's name stays as the ⚙ line spells it. The model's output outranks a
running tool, as on the band — and
a rotating tip on its right end during long turns; on a narrow terminal the tip goes first, then the
counter, then the timer. While a turn runs, a band of light flows along the rule's dashes, and what it
shows is ordered by priority: the model's output first — text or thinking arriving, a bright cyan band
that runs; under it the work of a tool — a command, an MCP call or a sub-agent still in flight while
nothing arrives, a subdued violet band that drifts for as long as the tool runs; then waiting — nothing
arriving and nothing running (the model between tokens, before its first one, a permission wait), the
cyan band drifting slowly; and after 10s of that, silence — the band stops and the rule dims. When the
model outputs while a tool runs, the band is cyan: the model's output outranks the tool's work. A `/bg`
process never counts as a tool in flight — it returned when it started.
Terminals without 24-bit color get the same band (and the thinking bar's wave) in xterm 256 colors. `/animations off` (saved as
`"animations": false` in config) keeps the text and drops the motion: steady dot, no band, static
thinking bar and splash. The dot at the left of the work text breathes while a turn runs — an
outline circle, a dot inside it, a fuller one, filled, and back through the same shapes, about
1.4 s a breath — and only the *shape* changes: the rule line colours it, so a stalled turn's dot
breathes grey with everything else. ASCII mode (or a font without the circles) uses `. : * O`.
The input box itself is a rounded frame: the rule is its top edge (`╭─ … ─╮`), plain borders
run down both sides (`│ … │`) on the terminal's own background, the tint fills the interior
alone — never the frame — and the draft keeps a column of air before the right border; a real
border line closes the bottom (`╰─…─╯`).
An empty session shows a splash: the centered `tango` wordmark in block letters (cyan gradient with
a twinkle), a dancer and a hint line. The first message drops the dancer and hint but keeps the
wordmark as the first line of the chat, pinned to the top with blank rows under it, so a screenshot
holds both the logo and the first exchange; it scrolls away as the chat grows. It is display-only (not
in the session file, transcript or exports), cannot be selected or clicked, and is skipped on terminals
under 20 rows or 30 columns.
A custom `/statusline` template can still place `{work}` in the status bar. A prompt that starts with an existing file or directory path is sent as `文件：<path>` (or `目录：`) plus the rest of the text, or a request to read it when nothing follows; known slash commands still win. A line starting with `!` is a shell escape: `!git status` runs
in the local shell at once (no model turn, no permission gate) and shows the output and exit code.
Slash commands run while a turn runs too: settings and reads (`/model`, `/mode`, `/theme`, `/diff`, `/resume`, `/bg`, …) land at once — a model switch applies from the running turn's next request — while the few that need the turn over (`/compact`, `/btw`, `/recap`, `/review`, `/skill`, `/share`, `/takeover`) say so with a `⏳ … 等当前回合结束后执行` line and go out, in the order typed, when it ends; `/commit-push` and `/commit-pr` queue like a prompt. The input is multi-line with Tab-completed `/` commands (also while a turn runs) and arguments (`/mode`, `/effort`, `/model`, `/send`, `/resume`: Tab inserts the first match, each further Tab the next one, Shift+Tab goes back, zsh-style; `/model zhi glm 5.4` keeps a model whose id matches every word, such as `zhipu-plan/glm-5.4`; `/cd <partial path>` + Tab completes the path and lists candidate directories, Enter switches to the highlighted one) and `@file` inlining (contents ride along in the
prompt, 6KB cap), fences render as indented gray blocks, and long pasted prompts collapse to a
short summary (over 600 chars or 8 lines). Ctrl+O opens the latest full prompt/tool output in an
independent scrollable viewer; double-clicking a specific summary/tool line opens that item. That viewer
is always the built-in dialog (80% of the screen, ↑↓/PgUp/PgDn/wheel scroll, `y` copies the whole text to
the clipboard, Esc closes), never Neovim, whatever `nvimViewer` says; Ctrl+E inside it still hands the
item to Neovim. Closing the viewer restores the original chat position. All overlays use the shared `tui/src/dialog.rs` frame:
rounded complete borders, a themed surface and title background, bottom key hints, and content
confined to the inner rectangle. A modal dialog (a permission
prompt, the full-access prompt, a picker, the viewer, `/queue`, `/todo`, `/problems`, the message menu) stands
centered and as wide as the terminal less a one-twelfth margin per side (2–12 columns; a terminal
under ~100 columns gives the whole width) — every dialog goes through `dialog_width`, so none is a
small box in the middle of an empty screen — on a scrim: the rest of the screen is dimmed behind it —
near-black `#0b0c10` under a `#23272f` surface in the dark theme, gray `#dfe1e4` under `#fbfbf9` in
the light one — so it stands out
whatever the terminal's own background is. The completion list and the `?choice` panel are not
modals and dim nothing. Focus is viewer → permission → picker → completion → chat; modal
scrolling never leaks into the chat, pickers support wheel/click, and Esc closes the focused layer.
Other full-content views (session previews and the like) check `nvim` and `vim` with `--version`; only an actual `NVIM` is used,
never standard Vim. On first detection, choose one-time read-only, persistent read-only
(`nvimViewer: "readonly"`), edit, or the internal viewer — picking the internal viewer persists it
(`nvimViewer: "internal"`, no external editor at all), and that mode is the way back from
`readonly` without hand-editing `config.json`. In the internal viewer, Ctrl+E edits the
current item in Neovim. After saving, choose a new request, full reprocessing, or a correction
containing a unified diff; the original session history and tool results are never rewritten.
Unchanged saves submit nothing. Leaving Neovim returns to the prompt (or to the edit-resolution
picker when submitted text changed), not to the internal viewer. In the input, Ctrl+E opens the
current unsubmitted draft in external Neovim; bare `/nvim` starts with an empty draft. Saving and
quitting returns the edited text to the input without submitting it or opening the diff-resolution
picker; Enter or Alt+S sends it explicitly. If Neovim is unavailable, the draft stays in place.
Bracketed paste never submits by itself: multi-line and long pasted text is
shown as `[Pasted text #N +M lines]` followed by a fresh input line. Resting the cursor on the chip
(or hovering it) opens a preview box above the input with the first/last lines and `… (N more lines)`;
Enter or double-click the chip to
expand it into the full text in place, double-click again to collapse it back — while the full original text is
kept for submission. Further typing stays visible, and the input scrolls to keep the cursor in view.

Pasting an **image** works like the CLI agents: terminals drop a clipboard image to a temp file and
paste its path (e.g. `/var/folders/…/orca-paste-….png`); tango recognizes a single-line paste naming an
existing `.png/.jpg/.jpeg/.gif/.webp` file and turns it into a compact `[图片 #N]` chip instead of the
long path. The chip is atomic (Backspace/Delete removes it whole), survives Ctrl+S draft stashing, and
is **mouse-clickable** — double-clicking it, in the input box or in the chat transcript, opens the image in the system viewer (macOS `open` / Linux `xdg-open`). On submit the image rides the next prompt as a
base64 upload (`images` field → `ImageBlock` → vendor `image_url`/`image` content), with the chip text
`[图片 #N]` left in the message so the model knows where it sits; queued and Alt+Enter-steered
prompts carry their images too. Resumed history replays images as double-clickable `[图片 <path>]` chips.
Models flagged `vision: true` (the Claude presets, and any model whose name starts with `claude-`,
`gemini-`, `grok-4.7`, `gpt-` or `qwen4-max`) accept
images silently; an unflagged model still receives the image but prints a heads-up notice — override
per-model with `"vision": true` in `~/.tango/models.json`. The `read` tool likewise returns image files
as images. Limits: 10MB per file; external-editor (`/editor`) round-trips flatten chips back to path
text.
Keys follow
one rule: only `/exit` (or `/quit`) or a deliberate double Ctrl+C leaves the session. Ctrl+C is
staged: with text in the input it clears the input first; with an empty input it interrupts the
running turn (as often as you like, it never quits mid-turn); when idle, the first press shows
"再按一次 Ctrl+C 退出" on the input rule and a second one within 2s quits (any other key cancels);
when idle, the input rule's right end grows a single `动作 ▾` (actions) button whenever there are
uncommitted changes or unpushed commits (checked when each turn ends, and after a commit or a
push), plus always `下一步`. Clicking the actions button opens a list — commit, push, commit+push,
commit+push+acceptance (`/commit-push-test`: verify the changes just made, then commit and push),
run tests (`/test`), review (`/review`), commit+PR (`/commit-pr`) — and picking one runs exactly
that command or preset; commit sends the `/commit` preset prompt (the model looks at the diff and
writes the commit message itself, the input box's draft is untouched). When a `/commit` turn ends
with the working tree unchanged, the model found nothing of this work to commit (the dirt left
over is other sessions' WIP): the actions button then hides until the tree changes again or there
is something to push, so it never advertises a commit that would only answer "nothing to commit".
Clicking `下一步` opens the quick replies in the choices panel — the same panel a `?choice`
or a predicted reply uses: a left-aligned column taking a layout row of its own just above the
input (the chat scrolls up, nothing is covered), and only ever one such panel at a time (an
open `?choice` or predictions panel is replaced; a prediction that arrives later joins as a
row). The short answers that end most turns, picking one sends it as its own turn — `下一步` (`/next`, what should happen next?), `下个待办` (take the first open note from
`/todo` and go do it — its text becomes the prompt and it stays on the list until the model
answers `?done`; the row previews the task),
`去做` (go ahead — do what you just proposed), `做完为止` (keep going to the end without
checkpoint questions), `重试` (retry, a different way if it fails again) and `先讲计划` (the plan
first, act after approval). Hovering a row lights it and moves the ❯ pointer there, so a
click lands on exactly the lit row; each row shows the number that picks it — press 1-9 (no
Enter) to pick at once, busy or not (the reply queues); the same numbers show on the other
plain lists (theme, language, …). A preset prompt is sent in full but shown as its short
label (`❯ 去做`, `❯ /commit-push`) — the model reads the instructions, the chat reads the intent;
Esc closes popups, else does the same (OpenCode-style): with a dialog open (picker, completion list, `/todo`, `/queue`, `/problems`, a `?choice` panel), the first Esc only closes it, even mid-turn, and the next Esc interrupts. `TANGO_BIN` overrides the server binary (by default this binary with `serve`; the value is a
program and its arguments, and a part with a space in its path may be double-quoted, as the
launcher writes it on Windows: `"C:\Program Files\tango\tango-tui.exe"`).
Bare `/model` and `/resume` open centered pickers (`/resume <id or prefix>` switches directly); picking a session kills the
serve child and respawns it with `TANGO_RESUME`, so both the model context and the visible
transcript come back. `/new` starts fresh while keeping the current model and permission mode.
`/back` and `/forward` step through the sessions this TUI switched between, browser-style
(every `/resume`, picker pick, `/new` and `/fork` pushes the session it left; a new switch clears
forward history; kept in the TUI process only), so `/resume`-ing a subagent's session and then
`/back` returns to the parent; the welcome line after a switch names the `/back` target.
`/restart` quits and re-execs the TUI (and with it a fresh serve), so a rebuilt `tango-tui`
takes effect; it resumes the current session with the same permission mode. It refuses
while a turn is running. A session nothing was said in yet is not resumed — serve deletes its
file as it closes, and the fresh TUI used to die on "no session matches": it opens a new session
instead, with the model and the mode in use (`hello`'s `holdsContent` says which case it is, and a
prompt sent since counts). `/trust yes` reloading serve takes the same road.
**Interface language.** Every string the TUI writes itself — menus, pickers, hints, notices —
exists in Chinese and in English (`t("参数补全", "Argument completion")` where it is used), and so
do the few instructions tango puts in front of a prompt, and serve's own chat notices (the
concurrent-session warning, sub-agent/background reports, handoff/mail, preset updates, …). Which one is shown: `tango --language
zh|en|auto` for this run, else the `language` setting in config.json, else `auto` — `LC_ALL`, then
`LC_MESSAGES`, then `LANG`; a `zh*` locale is Chinese, any other named locale English, nothing set
(`C`, a bare server) English. `/language` without an argument picks (自动 · 中文 · English) and with
one switches at once and saves it; what is already on screen stays as it was, `/restart` carries
the choice over, and `--language` stops overriding once `/language` was used. Never translated:
what the model writes, tool output, the reasoning levels' and the commands' names — a tool's name
inside the work text (`调用 bash`, `运行 bash`) included; the words around it are translated. The `?choice`
panel's title follows the conversation's language as before; before the first prompt it takes the
interface's.
The model picker shows each model's reasoning level on the right (`200k · effort max`, `effort off`
for a model without a level chosen, nothing on a model that has none — grok's design): `←`/`→` step
it on the highlighted row (off → low → … → max and back, in that model's own list), Enter switches
to the model *and* that level in one `set_model { modelId, effort }` (`off` sends none). The TUI
remembers the level per model for as long as it runs, so switching back restores it; it is not
saved, and a restart is `off` again.
The `/` completion list runs its highlighted row on Enter — `/mo` ⏎ runs `/model`, the first match; ↑↓ picks
another row first, Tab completes the word — and when the command takes an argument menu
(`/effort`, `/mode`, `/model`, `/send`, `/resume`), opens that menu at once, so the next Tab cycles
the argument — and a click on a row runs it. In an argument menu, Enter runs the highlighted row
once the argument is started or a row was moved to: `/effort h` ⏎ sets high, and `/model son` ⏎
with the menu open switches to the highlighted model's whole id (the first match unless ↑↓ moved;
serve's own fuzzy match of the typed text is not what runs) — `/send` and `/resume` still run
what is typed. With the menu closed (Esc), Tab on `/effort `, `/model gl`
and the like opens it again. Shift+Tab steps through the modes
(ask → plan → confirm → readonly). Ctrl+P opens a filterable command palette; model/session pickers use the same filtering and mouse
routing. `/history` — or the 🕘 at the left end of the status bar (`H` in ASCII mode) — lists this
conversation's prompts, one per line, in the popup where slash completion appears: oldest at the
top, the newest selected. ↑↓ (wheel, click) picks one, Enter scrolls the chat to that prompt and
closes the list, Esc closes without moving. Ctrl+R searches original prompt history, and Ctrl+S stashes/restores the complete draft
(including collapsed paste metadata) without submitting it. File references accept inclusive line
ranges: `@path#20-45`, `@path#L20-L45`, or `@path#20`. A bare `@` lists the working directory at once (no
letter of a name needed first) and narrows as you type; a `@` token ending in `/` lists that directory. A `@` token without `/` also lists repo files whose name (or path)
contains its letters in order, from `git ls-files -co --exclude-standard` (cached 30 s), after the current directory's own matches. Scrolling up pauses auto-follow and keeps the
reading position stable; a centered ↓ pill on its own row above the input jumps back to the bottom
(and counts new lines), shrinking its label on narrow terminals; clicking it or Ctrl+End resumes
following. While scrolled up, a dim top row names the latest prompt above the view (it changes as
you scroll); click it to jump to that prompt. Ctrl+T opens a transcript with `/` search, `n/N` matches, `{`/`}` prompt navigation,
and `c` to copy. Tool failures show key output inline; `/focus` hides successful tools and thinking
but never errors. The status bar includes context tokens/window/percentage with 60%/80% warning
thresholds. `/diff` opens a read-only working-tree patch (`--staged` and optional paths supported).
After each successful `write`/`edit` of a file whose language server is installed (the `lsp` tool's:
`typescript-language-server`, `pyright-langserver`, `rust-analyzer`, `gopls`, `clangd`), tango hands the
new text to the server and its published diagnostics for that file reach the TUI live:
` ✗2 ⚠1 /problems ` in the status bar, and `/problems` lists them as `file:line:col  ✗ message`
(files by name, errors first, info and hints included, ↑↓/wheel to scroll). Enter puts a fix request
for the row in the input — `请修复 @file#12：message` — and sends nothing; `y` copies the list,
`x` clears it, Esc closes. An empty list drops its file, a session switch or `/cd` clears everything,
nothing is installed or asked for, and a language without a server contributes nothing. The model
keeps getting the project checker's output after an edit, which also covers the files an edit
breaks elsewhere. `"lspDiagnostics": false` turns the TUI side off.
`/btw <question>` opens a separate streamed answer without tools or session-history writes.
Set `theme` in `~/.tango/config.json` to `dark`, `light`, or `auto`; `auto` asks the terminal for
its background color at startup (OSC 11, with a DA1 query so terminals that don't answer cost no
wait; 300 ms cap) and picks light when the color's brightness is above the midpoint. Terminals that
don't answer fall back to `COLORFGBG` (backgrounds 7, 15 and 255 are light); otherwise dark. The
answer is read once per launch: after switching the terminal's colors, `/restart` re-detects.
`/theme` applies and saves changes immediately. `/mouse [on|off]` controls mouse capture; off keeps
keyboard scrolling and native terminal selection. Both settings persist in config.
Set `editor` to `vim` for modal editing (the default is `default`), or toggle it for the current
TUI process with `/vim` (also `/vim on` / `/vim off`). This is the TUI's built-in lightweight
Vim-style key handling, not an embedded Neovim process. Entry prints a short key hint, and the
status bar continuously shows `VIM INSERT`, `VIM NORMAL`, or `VIM COMMAND`. Vim starts in INSERT;
Esc enters NORMAL, where `h`/`l`, `0`/`$`, `x`, `i`/`a`/`I`/`A` edit and `j`/`k` move the input
cursor between logical lines (arrow keys still scroll chat). `/` and `@` return to INSERT. In Vim INSERT, Enter adds a newline instead of submitting; NORMAL Enter does
nothing. Alt+S submits the complete draft in either mode (and in non-Vim mode); NORMAL `:wq` and
`:wqa` also submit. Entering `:` expands the input by one row: the draft stays visible above and
the command has its own bottom line. Esc cancels that line without clearing the draft. The optional `keys`
object remaps `expandTools`, `editLast` (Alt+E: interrupt and edit the last prompt), `newline`, `interrupt`, `clearInput`,
`scrollUp`, `scrollDown`, `pageUp`, `pageDown`, `promptPrev`, `promptNext`, `foldTurn` (Alt+F: the newest turn to its
`Worked for` line) and `foldRun` (Alt+G: the newest run of tool calls), `stash` (Ctrl+S: park the draft in the stash, press
again to bring it back) and `send` (Alt+S: send the box as it is, Vim mode included; while a turn runs
it queues — as Ctrl+S did before the two keys swapped places), using values such as `ctrl+u` or `alt+enter`.
Unknown actions, keys, and editor values fall back to defaults. Ctrl+C always remains a safe
interrupt/clear binding even when `interrupt` is remapped, and Shift+Enter always inserts a
newline. Shift+Enter needs the Kitty keyboard protocol: at startup the TUI asks the terminal
(`CSI ? u`, in the same round trip as the OSC 11 background query) and, when it answers (kitty,
WezTerm, Ghostty, foot, iTerm2 with "Report keys using CSI u", recent Alacritty), pushes the
"disambiguate escape codes" level so Shift+Enter, Ctrl+I vs Tab and a bare Esc arrive as distinct
keys. The flags are popped on exit, `/restart` and while Neovim runs. Other terminals keep the
legacy encoding, where Shift+Enter is plain Enter; use Alt+Enter there. `TANGO_KITTY_KEYS=off`
skips the protocol. Example:

```json
{ "editor": "vim", "keys": { "expandTools": "ctrl+u" } }
```

## Permissions

Four modes, set with flags or `/mode`:

| mode       | flag           | behaviour                                                                                                                                   |
| ---------- | -------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `confirm`  | `/mode confirm` | ask before every change: file writes and every shell command ask first (allow rules still pass)                                              |
| `ask`      | (default)      | reads and writes inside cwd run; deletes (`rm`, `find -delete`, `rsync --delete`, `docker … prune`), `git push`/`reset --hard`/`checkout .`/`stash drop`/`worktree remove`, `sudo`, `curl … \| sh`, writes outside cwd (except managed worktrees under `~/.tango/worktrees/`, `/add_dir` roots, allow rules and the temp directories — `$TMPDIR` and `/tmp`, symlinks followed — where a draft or a probe is never asked for) and unknown tools ask first |
| `auto`     | `-y` / `--yes` | everything runs                                                                                                                             |
| `readonly` | `--readonly`   | reads only; writes and shell are refused                                                                                                    |

In the TUI, bare `/mode` opens the mode picker (one line per mode with its description, plan
included). Its Chinese names, also used in `/mode ` completion: plan 只出计划, confirm 每步确认,
ask 风险确认（默认）, auto 完全放行, readonly 只读. Switching to `auto` first shows the full-access acknowledgement: what it allows (any
file path, any shell command, network), a warning that mistakes may be irreversible, and the
`☐ 我已了解风险，并对自己的数据安全负责` checkbox — Space checks it, Enter enables, Esc cancels. With the
mouse, click the checkbox row, then `启用` on the same row (each of them, and the hint's `空格` / `enter`, is a
button); `启用` while unchecked does nothing, like Enter. `/auto` is short for `/mode auto`: the same dialog, two
fewer keys. In auto already, `/auto` only says so.

In the TUI's permission dialog, answer `y`, `n` or `a` (always: saves allow rules for the
commands in the call, taking effect mid-turn). One-shot runs
can't ask, so risky calls are refused there unless `--yes` is given. The gate is the `before_tool`
handler in `crates/tango-core/src/permissions.rs`.

## Search tools

`grep` and `find` use ripgrep when it is installed (plain `grep`/`find` otherwise) and respect
`.gitignore`. A folder they may not read, such as macOS privacy-protected parts of `~/Library`, no
longer fails the whole search: the results come back with one line
`[skipped N unreadable paths (no permission)]`. Only an error with nothing found (a bad regex,
say) is reported as `grep failed: …` / `find failed: …`.

## Web tools

`web_search` uses the first backend whose key is set: `TAVILY_API_KEY`, `BOCHA_API_KEY` (博查),
`BRAVE_API_KEY`. With no key it scrapes Bing's public results page, which works from mainland
China but can break if Bing changes its markup. Force one with `TANGO_SEARCH=bing|tavily|bocha|brave`.

`web_fetch` reads an http(s) URL and turns HTML into markdown-like text (headings, links, lists),
decoding GBK pages correctly. It refuses binary content, stops at 5 MB and times out after 30 s.
Both tools count as reads for permissions.

## Sub-agents: the task tool

`task` lets the model hand a focused job to a sub-agent with a fresh context: `agent` (default
`explore`), `description` (a short label), `prompt` (the complete brief, since the sub-agent sees
none of the conversation) and optional `background`. The sub-agent runs in the same process and
cwd, and only its final reply comes back, as the tool result
`[explore · session 1a2b3c4d5e6f]\n<report>` (capped at 20 000 characters). While it runs, the
TUI's task line shows its latest step (`⚙ task explore · 第3步 grep 英智`). Interrupted before
its report (Esc, `/restart` …), it still hands back its work so far: `interrupted before its
report; work so far:` with its last note and its newest tool results (up to 8 000 characters). The system prompt
tells the model to send `explore` for broad searches, code explanations, reviews and root-cause
hunts.

| agent | tools | use |
| --- | --- | --- |
| `explore` | read-only: `read`, `grep`, `find`, `ls`, `web_search`, `web_fetch`, `office_read`, `diff`, `session_search`, `process_logs`, `process_list`, `schedule_list`, `lsp` | investigation, review, research |
| `general` | every tool except `task` | multi-step work that edits files or runs commands |
| config `subAgents` | read-only or all, per `readonly` | your own, e.g. a reviewer with fixed rules |

- **Permissions.** Sub-agents share the parent's mode, allow rules, extra directories and plan
  state, and every call they make passes the same gate, so `ask` mode prompts for them the same
  way. The `task` call itself never asks. In plan mode and `readonly` mode only read-only
  sub-agents run. Tool hooks (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`) apply to their
  calls; session, prompt and `Stop` hooks don't. Checkpoints come from the parent's turn.
- **No nesting.** Sub-agents have no `task` tool.
- **Model.** The sub-agent's `model`, else `roles.subagent`, else the parent's current model.
  Their cost is added to the session's.
- **Sessions.** Each run is its own session named `task:<agent> <description>`, with
  `parent: <session id>` in its meta. Session lists (`/resume` picker, `--sessions`,
  `--continue`) hide them; `/resume <id>` opens one.
- **Background.** `background: true` is allowed for read-only sub-agents only, at most 4 at a
  time per session. The call returns `started background task t1 …` at once. The report arrives
  as a user message `（后台任务 t1 · explore：<description> 完成 · session …）`: during a turn the
  model sees it at its next step, otherwise at the next prompt. Serve posts a notice
  `⑂ 后台 explore t1「…」完成` when one finishes. Interrupting the turn does not stop background
  sub-agents; they are not listed in `/tasks` (that list is `/bg` and `/subagent`).
- **Custom sub-agents.** `subAgents` in `config.json`: `name` (`[\w.-]{1,40}`), `description`
  (shown to the model), `instruction` (added to its system prompt), `model`, `readonly`. A
  custom entry named `explore` or `general` replaces the built-in. Changes apply to sessions
  opened afterwards.

```json
{ "subAgents": [{ "name": "reviewer", "description": "strict code review of the current diff",
  "instruction": "Flag every TODO and missing test.", "readonly": true }] }
```

Unlike `/bg` and `/subagent`, `task` sub-agents work in the current directory without a
worktree, and the model starts them itself.

## The shell behind the `bash` tool

macOS and Linux: `bash -lc`, a login shell, so PATH carries rustup, cargo and homebrew. Windows:
PowerShell, the shell every Windows has — the tool's description tells the model which one it is
writing for, and the same rules that make `rm -rf` or `git push` ask first recognise
`Remove-Item -Recurse`, `Format-Volume`, `iwr … | iex` and their kind. For a PowerShell call the
console is switched to UTF-8 (a Chinese Windows console is GBK), a failing cmdlet ends the command
with exit 1, a native command's exit code is the command's own, and a command that reads stdin gets
it forwarded (PowerShell reads a redirected stdin itself and hands nothing to the commands inside).
A killed command takes everything it started with it: the process group here, the process tree on
Windows. Thus Ctrl+C also stops a command's background subshells and loops (and the child they are
currently running), not just the outer `bash -lc`. When a foreground shell has itself exited after
starting a raw `cmd &`, the tool returns its output after a short drain instead of waiting for the
background descendant to close the inherited output pipes; use `background: true` for a watcher that
you want to inspect and stop later with `process_stop`. Windows reads the same way: the reader
asks the pipe what is buffered (`PeekNamedPipe`) and reads only that, so it never blocks and
stops with the drain (it does not wait on the descendant, and no reader thread is left behind).

A foreground call's `timeout` (default 120 s) is cut at **600 s**: the model may not ask for
more, so a "wait for CI" cannot be a single hour-long call. At the end the output says
`[killed after 600s]`. The turn's own budget is enforced inside a call too — see `waitGuard`
under "Config": a `bash` still running when `turnMinutes` runs out is killed there, with
`[killed: the turn's time budget ran out …]` in its output. `grep` and `find` need ripgrep there —
Windows has no POSIX `grep`, and its `find` searches strings. Commands npm installed (`tsc`, pyright,
the language servers) are run through their package's
entry script on Windows, a global one from `%APPDATA%\npm`, since Node cannot spawn npm's `.cmd` shims
without a shell. PowerShell 7 (`pwsh`) is preferred where it is installed; `TANGO_POWERSHELL` names
the executable outright (Windows PowerShell 5.1 is the fallback every Windows has: there `&&` and
`||` are translated into `if ($?) { … }` chains, and `>`, `Set-Content` and `Add-Content` are made
to write UTF-8 without a BOM).

## Background processes

`bash` with `background: true` starts the command detached in its own process group and returns
at once (after a 2 s grace period that catches commands failing right away) with an id such as
`p1`, its pid and the first output lines. When the process ends, a line is appended to
`~/.tango/bg-results/<cwd-key>.jsonl` (id, pid, command, exit or signal, start and end, the
last 40 lines; the last 200 per directory are kept) and the next prompt in that directory is
told about it as a `[background results]` user message placed before the prompt's own — the
result of a CI watch is in the conversation when the next turn starts, with nothing to poll
(`crates/tango-core/src/bgresults.rs`). Use it for dev servers, watchers and other commands
that would hit the 120 s foreground timeout. At most 8 run at a time; each keeps the last 200 000
characters of combined stdout+stderr.

| tool           | input                 | what it does                                                         |
| -------------- | --------------------- | -------------------------------------------------------------------- |
| `process_logs` | `id`, `lines` (50)    | last N output lines plus state (`running Ns`, `exited N`, `killed`)  |
| `process_stop` | `id`                  | SIGTERM to the process group (the process tree on Windows), SIGKILL 3 s later if it is still alive |
| `process_list` | none                  | every background process this tango started, running or finished     |

`process_logs` and `process_list` count as reads. `process_stop` never asks in `ask` mode, since
it can only signal processes this tango started; `readonly` refuses it (and `bash`). Background
processes belong to the tango process and are killed when it exits.

## Code navigation: the lsp tool

`lsp` asks a language server instead of grepping. Input: `op`, `path`, and for position ops a
1-based `line` plus the `symbol` on it (or `column`).

| op | answer |
| --- | --- |
| `definition`, `implementation` | `path:line:col  source line` of the declaration(s) |
| `references` | every use, declaration included |
| `hover` | type signature and doc comment |
| `symbols` | outline of the file, top to bottom, nested |
| `workspace_symbols` | `query` matched across the project |
| `incoming_calls` | each call site, labelled with the caller (the file name for top-level code) |
| `outgoing_calls` | what the function calls |

Servers, found under the project root and its parents first, then on `PATH`:
`typescript-language-server` (TS/JS; a dev dependency of this repo), `pyright-langserver`
(`.venv/bin`, `node_modules/.bin`), `rust-analyzer`, `gopls`, `clangd`. The project root is the
nearest directory with a marker (`tsconfig.json`/`package.json`, `pyproject.toml`, `Cargo.toml`,
`go.mod`, `compile_commands.json` …). A binary must also run (`--version` exits 0): rustup's
`rust-analyzer` proxy exists even without the component. Besides `PATH`, `~/.cargo/bin`,
`$GOPATH/bin` (`~/go/bin`), `~/.local/bin`, `/opt/homebrew/bin` and `/usr/local/bin` are searched.

Nothing is installed behind your back. A missing server's error names the install command for this
machine, the first recipe whose tool is present: `npm install -g typescript-language-server
typescript`; pyright via npm, pipx or brew; `rustup component add rust-analyzer` or brew;
`go install golang.org/x/tools/gopls@latest` or brew; clangd via brew (`llvm`) or apt. The model
asks you, then calls `lsp` with `op: "install"`, which always opens a permission dialog showing
that command (allow rules don't skip it; `auto` mode runs it, `readonly` and plan mode refuse).
The server is usable in the same turn. `/doctor` lists every language's server or its install
command. One server runs per language and root, started on first use
and stopped when tango exits. A server that just started is still loading the project: for its
first 20 s an empty answer (or a TypeScript definition that only reaches the import line) is
retried every 1.5 s. `lsp` counts as a read, so `explore` sub-agents and `readonly` mode have it.
In the TUI the call line reads `⚙ lsp definition · crates/tango-core/src/host.rs:40 lsp`.

## Past conversations

`session_search` greps the user's earlier sessions in `~/.tango/sessions` (user and assistant
text, compaction summaries and handoff briefs; not thinking or raw tool output) and returns
matching sessions newest first, with id, date, cwd, topic and up to three snippets. It skips the
calling session and counts as a read. The system prompt tells the model to call it whenever the
user refers to an earlier conversation ("did we talk about…", "之前/上次/我们聊过"), before saying
it can't remember.

## Office files

`office_read` extracts text from PDF, Word, Excel and PowerPoint with no npm dependencies.

| type                | how                                                                                              | options                                             |
| ------------------- | ------------------------------------------------------------------------------------------------ | --------------------------------------------------- |
| .docx               | built-in ZIP + XML reader; headings become `#`, lists `-`, tables markdown                       |                                                     |
| .xlsx               | tab-separated rows prefixed with the row number; dates converted from serials                    | `sheet` (name or index), `rows` (default first 500) |
| .pptx               | slides in presentation order, plus speaker notes                                                 | `pages` (slide range)                               |
| .pdf                | `pdftotext -layout` (poppler), else macOS PDFKit; says so when a PDF has no text layer (scanned) | `pages`                                             |
| .doc .rtf .odt .wps | macOS `textutil`                                                                                 |                                                     |

Old binary .xls/.ppt are refused with a hint to re-save as .xlsx/.pptx. `brew install poppler`
gives much better PDF output than the PDFKit fallback. Counts as a read for permissions.

`office_write` creates .docx (markdown-ish text: `#` headings, lists, `| tables |`, **bold**)
`g` saves the same rules to the global `~/.tango/config.json`, so every project stops asking.
and .xlsx (tab-separated rows, or `[{name, rows}]` for several sheets — the same shape
`office_read` prints, so read → edit → write round-trips). No dependencies; the generated files
open in Word, WPS, Numbers and macOS textutil. Counts as a write for permissions.

## Config

All user state lives in `~/.tango/` (override with `TANGO_HOME`):

| file                     | purpose                                                                                                                                                  |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config.json`            | default model (`/model <id>` writes it); `feishuWebhook` for notify/tasks; `theme`: `dark` (default), `light`, or `auto` from the terminal's background (OSC 11, then `COLORFGBG`) |
| `env`                    | API keys and other variables as `KEY=VALUE` lines (chmod 600), e.g. `TKNET_API_KEY=…`; read whenever a key is resolved and again whenever the file changed, so an edited key reaches a running tango, its child runs and the task daemon without a restart. A variable you exported yourself wins over the file. The bash tool, hooks and MCP servers get the file's values too, with `TANGO_ENV_FROM_FILE` listing them so a child tango trusts the file, not that copy |
| `models.json`            | your own model specs; an id here replaces a preset or a live catalog entry. `efforts` names the reasoning levels `/effort` may take. A running tango rereads this file when you type `/model` |
| `tasks.json`             | scheduled tasks (`tango task add`)                                                                                                                       |
| `templates.json`         | `/preset` prompt templates (`{ name: text }`). An old `presets.json` with that shape is moved here the next time a template is read |
| `gateway-catalog.json`   | the last `/models` id list per gateway. When present, that list is what `/model` shows for the source |
| `task-runs.json`         | when each scheduled task last ran (`{ [name]: { ts, ok } }`), written by every run; `tango task list` reads it
| `AGENTS.md`              | global instructions appended to the system prompt. Project ones are read from cwd up to `/`; an `AGENTS.override.md` replaces the `AGENTS.md` of its own directory |
| `skills/<name>/SKILL.md` | global skills (project-level: `<cwd>/.tango/skills/`)                                                                                                    |
| `sessions/*.jsonl`       | append-only sessions, one line per entry                                                                                                                 |
| `trusted.json`           | your trust decision per project (keyed by the main checkout), see below                                                                                  |

`config.json` is created readable by its owner only (mode `600`), since it can hold
`feishuWebhook`; a file that already exists keeps the mode its owner gave it.

`apiKey` is either an environment variable name or the key itself. A value made only of uppercase
letters, digits and underscores (`"DEEPSEEK_API_KEY"`) is read from that variable; anything else is
used as the literal key — unless it is **neither**: too short, or holding characters no key uses,
to fail every request the session makes and leave the model looking broken. `tango` then refuses the
whole `models.json` by name (`"<model id>": apiKey "…" is neither an environment-variable name nor
a key — write the variable it holds, e.g. "APIKEY_FAN_API_KEY"`), the way it names a file that is
not valid JSON. Nothing is inferred. `tango --models` shows which variable each preset reads.
The variable is looked up in the environment first and then in `~/.tango/env`, each time a request
is made; a changed file is read again, so fixing a key there takes effect on the next turn.

### `config.json` keys

| key | what it does | set by |
| --- | --- | --- |
| `model` | default model id | `/model <id>` |
| `efforts` | reasoning level remembered per model id, restored on start so `/restart` keeps it in force | `/effort <level>` |
| `feishuWebhook` | Feishu/Lark bot webhook for `notify` and scheduled tasks (global file only) | edit |
| `theme` | `dark`, `light` or `auto` (terminal background via OSC 11, then `COLORFGBG`) | `/theme` |
| `language` | the TUI's own text: `zh`, `en`, or `auto` (`LC_ALL`, `LC_MESSAGES`, `LANG`; else English). Missing means `auto`; `tango --language` covers one run without writing it | `/language [zh\|en\|auto]` |
| `mouse` | mouse capture; `false` keeps native selection (default `true`) | `/mouse` |
| `animations` | busy-rule, thinking and splash motion (default `true`) | `/animations` |
| `clipboard` | copy path: `auto` (OSC 52 over SSH, else native command, then OSC 52), `osc52` or `native` (default `auto`) | `/clipboard` |
| `ascii` | draw emoji (❓ ➕ ≡ ▣ 📂 💡 …) and the thinking robot as ASCII (`?` `+` `#` `@` `>` `*`) for terminals without an emoji font (default `false`) | `/ascii` |
| `hygieneDays` | days without use before a skill/MCP is flagged by `/hygiene` (default 14) | `/hygiene` |
| `hygieneSnooze` | stop the idle context-hygiene reminder (the `/hygiene` list still works) | `/hygiene` → 不再提醒 |
| `disabledSkills` | skills kept out of the system prompt by `/hygiene` (reversible) | `/hygiene` |
| `bubbleFill` | tint the user bubble's background; missing/false (default) = rounded border only | `/bubble-fill [on\|off]` |
| `bubble` | user messages as right-aligned bubbles (default `true`) or full width | `/bubble` |
| `editor` | `default` or `vim` input editing | `/vim` |
| `keys` | remap TUI actions, e.g. `{ "expandTools": "ctrl+u" }` (see "TUI") | edit |
| `nvimViewer` | `ask`, `readonly` (Neovim for read-only views) or `internal` (built-in viewer) | Neovim picker |
| `checkpoint` | `off` disables per-turn workspace snapshots (default on) | edit |
| `snapshotAsk` | `false` turns off the launch question about other sessions' tar snapshots idle for 7+ days (default on; `/snapshot prune` and the automatic 7-day pruning keep working; see "/snapshot") | edit, or the question's 不再询问 row |
| `autoRun` | consent for cross-session wake requests (`/send --run`, `/share --run`): `auto` (default: receive, auto-start, auto-feedback), `ask` (confirm first) or `off` (ignore wake flags); per session it is `/autorun [auto\|ask\|off]` | `/autorun` |
| `autoRunMaxDepth` | how deep an auto-started turn may go (default 2); the auto-feedback sent back carries depth+1 and is non-wake at the cap, so two sessions cannot loop | edit |
| `autoRunPerHour` | caps auto-starts per hour (default 6) | edit |
| `autocompact` | compact when context passes this share of the window (default `0.75`); `off` disables | `/autocompact` |
| `maxTurns` | model round-trips per prompt before tango stops the loop (1-500, default 64); `--max-tool-rounds` overrides it for one run | edit |
| `waitGuard` | the wait guard on a turn: `false` turns it off, or `{ "sleepSeconds": 30, "minutes": 15, "repeats": 3, "turnMinutes": 30 }`. A turn that polls something outside itself (a CI run, a PR's checks — told on the first such call that CI is an async signal, not a precondition), asks for 30s of foreground `sleep`, repeats the same tool call 3 times in a row, has the same test/build family (`cargo test`, `go test`, `npm test`, `node test/…`, `pytest`, `vitest`/`jest`, `make test`, builds) fail 4 times in a row (the note rides on that failing tool result: stop, shrink, list hypotheses, check the probe), or runs 15 minutes gets a `[wait guard]` note in the conversation; at `turnMinutes` the turn is stopped and told so, and a `bash` call still running at that moment is killed there with the reason in its output (0 switches one limit off; background `bash` is never counted; see "Turns that wait") | edit |
| `gatewayHidden` | extra gateway models kept out of `/model` and `tango --models`: a list of case-insensitive substrings or bare model names, added to the built-in image/speech/embedding/video patterns (see "Gateway sources") | edit |
| `gatewayShown` | gateway models the built-in patterns hide that you want listed after all: a list of case-insensitive substrings or bare model names; it wins over `gatewayHidden` and the built-in patterns | edit |
| `redactSecrets` | `false` turns off secret redaction in tool output (default on; see "Secrets in tool output") | edit |
| `lspDiagnostics` | `false` turns off language-server diagnostics in the TUI: after tango edits a file whose language server is installed, the server's errors and warnings show as ` ✗2 ⚠1 /problems ` in the status bar and in `/problems` (default on; see "TUI") | edit |
| `retries` | retries for a model request that fails before any output: network errors (reset, refused, DNS, timeout), HTTP 408/409/425/429/5xx/529, and a failure inside an HTTP 200 stream before its first event — an `error` event (overload, rate limit, a gateway's `upstream_error`) or a stream that stays silent (0-10, default 10; `0` turns retrying off). Waits 1s, 2s, 4s, 8s, then 15s each (or the server's `Retry-After`); each retry is announced in one line the next attempt replaces ("第 1/10 次重试", with the reason, so only the newest attempt is on screen); Esc cancels the wait. 401/403/400 are never retried, nor a stream that already started; a body that ends before its first event is retried like a failed request (nothing was shown yet), and the header and body stages share one count, so a request never gets `retries` twice over. A request that got no answer at all on a reused connection is sent again at once, without a retry line or a retry spent. One connection per endpoint is kept and reused for the life of the process. Background requests (next-message prediction, warming, the goal's done-check) retry without saying so. An `error` event tango cannot classify gets at most 3 retries. A model in `models.json` can set its own `retries` | edit |
Grok login: `tango login grok` runs the public PKCE flow of `auth.x.ai` in the browser and writes the session to `~/.grok/auth.json` (mode `0600`, the key `https://auth.x.ai::b1a00492-…`), the file the Grok CLI reads — CLI and tango share one session, and refresh under the same `auth.json.lock`. `tango login` shows who is logged in, `tango logout grok` forgets it. While logged in, the session is the **only** credential models of provider `xai` use — their own `apiKey` and `XAI_API_KEY` are ignored until `tango logout grok`; `--models` shows `grok login` as their source, and the picker lists the models the session offers as `xai/<model>` under **Grok login** — straight from `api.x.ai/v1/models` (cached an hour under the tango home; an older copy is used at once while the list is refetched in the background — only the first fetch after a login is waited for), so a login is all it takes: no preset or `models.json` entry has to name them. A login (`tango login grok`, `/login grok`) also switches the running session to the flagship of that list — the reasoning model with the dearest prompt price — when the session is on no `xai/…` model; the default in `config.json` is left alone. Each row carries the context window and list prices the API reports; image and video models stay out, aliases are not listed as rows. A stale preset the session does not offer reads `your Grok login does not include …`. Without a session the presets apply as before. Nothing else turns the session on or off: logging out (`tango logout grok`) is how it stops being used. The protocol as it was worked out — endpoints, scopes, the `auth.json` fields, the refresh rule and its pitfalls — is kept in [docs/notes/2026-12-05-grok-login-and-shared-session.md](docs/notes/2026-12-05-grok-login-and-shared-session.md) (Chinese).
| `predictNext` | `false` turns off the prediction of the user's next message after each turn (default on; one small extra model request per turn, never added to the context) | edit |
| `warming` | keep prompt caches warm: `true` or `{ "interval": 240, "duration": 1800 }` (see "Session warming") | edit |
| `statusline` | status bar template with `{model} {mode} {cost} {ctx} {pct} {session} {tokens}` | `/statusline` |
| `permissions` | `{ "allow": [rules] }` (see "Permissions rules"; trust-gated in project files; in this global file a rule holds in every project) | `/permissions add global` |
| `extraDirs` | extra writable directories (trust-gated in project files) | `/add_dir` |
| `hooks` | lifecycle hooks (see "Hooks"; trust-gated in project files) | edit |
| `roles` | `driver`, `subagent`, `longContext`, `plan`. Each value is one `provider/model` id, a `groups` name, or an array of ids | `/agents` |
| `groups` | named ordered model lists. A role, `model`, or `-m` may name a group, one `provider/model` id, or (for a role or `model`) an array of ids. A string with no `/` is a group; a string with `/` is that one model. `/model <id>` pins one model and stops the walk. `/model <group>` selects the list and saves the name. After the usual retries, a balance, key, or missing-model failure is skipped for the rest of this process. A content filter, or a network failure that still produced no output, tries the next model for this request only, and the next prompt starts again at the first model that was not skipped. An invalid request, a context that is too long, or a stream that already produced text does not switch. The `/flow` yes/no decision does not walk the list. `/bg` passes a group name through; a role that is an array starts that background task on the first id | edit, `/model`, `/agents` |
| `subAgents` | named sub-agents for the `task` tool: `[{ "name", "description", "instruction", "model", "readonly" }]` (see "Sub-agents: the task tool") | edit |
| `mcpServers` | MCP servers `{ name: { command, args, env } \| { url, headers, transport } }` (trust-gated in project files) | edit, `/mcp add` |

### Project config and trust

A session merges up to three config files, lowest first:

| layer | file | notes |
| --- | --- | --- |
| global | `~/.tango/config.json` | `/theme`, `/mouse`, `/animations`, `/ascii`, `/clipboard`, `/model` write here |
| project shared | `<git toplevel>/.tango/config.json` | committed with the repo |
| project personal | `<main checkout>/.tango/config.local.json` | `/permissions add`, the dialog's `a`, `/import`, `/add_dir` write here; tango adds it to `.git/info/exclude`. The dialog's `g` and `/permissions add global` write to the global file |

CLI flags and environment variables still win over all three. Single values come from the
nearest layer. `permissions.allow`, `extraDirs` and each hook event's list add up across layers;
`mcpServers`, `roles`, `keys` and `groups` merge by name. `feishuWebhook` and legacy `beforeTool`/`afterTool`
hooks are read only from the global file. A file with broken JSON is skipped with a notice.

`hooks`, `permissions`, `mcpServers` and `extraDirs` from the shared file run commands or widen
access, so they apply only after you trust the project. The TUI asks on the first start in such a
project and remembers the answer in `~/.tango/trusted.json`; `/trust yes|no` changes it later and
restarts serve. Until then the other keys still apply, and `/status` shows what was skipped.
Worktrees share the main checkout's trust and personal file. The personal file needs no trust
unless git tracks it. Project hooks get `$TANGO_PROJECT_DIR` (the git toplevel), so
`"command": "$TANGO_PROJECT_DIR/scripts/check.sh"` works from any subdirectory.

## Layout

```
crates/tango-core/src/        the core: a Rust library (tango-core), no UI
  agent.rs        the loop: model → tools → model, persist + emit each step
  host.rs         assembly of a live agent: transport, tool set, event bus, hooks, checkpoints
  session.rs      append-only JSONL store (byte-compatible with the sessions the TS version wrote)
  context.rs      system prompt = base + AGENTS.md (upward + global) + skills + env
  skills.rs       /save-as-skill drafts → SKILL.md
  diagnostics.rs  after write/edit → project checker (tsc/pyright/ruff/go vet/cargo) → tool result
  scheduler.rs    tango task: due-check, per-run sessions, Feishu webhook, daemon loop
  remote_presets.rs  the signed living preset file: fetch, verify, cache, merge
  gateways.rs     the three gateway sources and their live /models catalogs
  config.rs       ~/.tango loading, key resolution, model picking
  permissions.rs  ask / auto / readonly gate on before_tool, allow rules
  hooks.rs        lifecycle hooks: matchers, the ordered runner, exit-2 blocking
  anthropic.rs, openai.rs, net.rs   the model adapters and the HTTP client
  tools.rs, toolbox.rs, tool_schemas.json   the built-in tools and their schemas
  serve.rs, serve_*.rs   tango serve: JSONL protocol for external UIs (the TUI seam)
  cli.rs          one-shot / task / doctor / serve / login entry
  bin/tango-serve.rs   `serve` as a stand-alone binary
crates/tango-client/src/     the client side of serve (the tango-client crate): start the process,
                             number its commands, take its lines — what the TUI, `tango acp` and a
                             desktop face share; it knows the transport, not what the frames mean
tui/src/                     the TUI (a Rust binary that embeds the core): app.rs is the screens,
                             launch.rs the entry, keys.rs the key actions, lang.rs the two languages
crates/tango-guard/          the repo's own guards (docs coverage, hook tests): the tango-guard
                             binary, run as tango hooks and by CI
crates/tango-client/         the client side of serve (spawn, framing) — TUI, ACP and desktop share it
crates/tango-acp/            `tango acp`: the Agent Client Protocol face
desktop/src-tauri/           the Tauri window: Backend over the same serve child (own workspace)
desktop/ui/                  the window's page: ES modules, no bundler, no framework
```

Design rules (keep them):

1. The core stays UI-free; shells (TUI, serve, message bots) sit on top of the agent loop.
2. New capability = a tool or an event handler, not a change to the loop.
3. Adapters translate vendor formats; the rest of the core never speaks them.
4. Rust is the only implementation. The TypeScript one was deleted on 2026-12-06; read it with
   `git show ts-final:<path>` when a behaviour needs its original reasoning, and do not add TS.

## Development

```sh
cargo test -p tango-core       # the core
(cd tui && cargo test)        # the TUI
cargo test -p tango-guard     # the repo guards themselves
target/debug/tango-guard hook-guard --check   # hook coverage + the hook tests (see "Adding a hook event")
target/debug/tango-guard docs-check           # docs coverage (see below)
(cd tui && cargo build --release)             # the TUI binary: tui/target/release/tango-tui
```

Build the guards once with `cargo build -p tango-guard` (the commands below assume it). There is
no Node and no npm in the repo: the guards are the `crates/tango-guard` crate. Among the TUI
tests is the slash-command sync check: TUI handlers, `/help`, `docs/handbook.md` and the command
list above must agree.

What the TS test suite (65 files, 429 tests) and the parity harness covered is gone with it; the
Rust tests are what CI runs now.

### Docs coverage

Docs are part of every feature: other agents may compare tango by reading these docs alone.
`target/debug/tango-guard docs-check` reads the Rust source and lists every tool, CLI flag and subcommand,
config key, serve command and frame, env var, hook event and TUI key action that the docs
don't name (in backticks or a code block, in the section it belongs to), plus a config key the
README's table names that the source never reads. The inventories are read off the source by
pattern (`match name { … }` arms, `"type": "…"` frames, `cfg["key"]`), so they are only as
exact as those patterns. Slash commands are checked by a cargo test against `SLASH`, the
handbook reference and the list above.

In this repo `tango-guard docs-guard` also runs as project hooks (`.tango/config.json`).
`UserPromptSubmit` records where the turn started. At `Stop`, if the turn changed code under
`crates/tango-core/src/`, `tui/src/` or `scripts/`, it sends the model back while coverage has gaps, and
once more if no doc file (`README.md`, `AGENTS.md`, `docs/*.md` outside `docs/notes/`) changed.
After that one reminder the model may finish, for example by saying nothing user-visible changed.

### Adding a hook event

Add it to `HOOK_EVENTS` in `crates/tango-core/src/hooks.rs`, document it under "Hooks", and add a
`#[test]` in `crates/tango-core/src` that names the event. The per-event tests live in
`crates/tango-core/src/host_hook_tests.rs`: each builds the real event bus with a hook command
that really runs (plain `sh`, it records the JSON it was given), fires the event, and checks the
payload the hook received and what the bus did with its answer (a veto, `additionalContext`, a
`continue: false`). `target/debug/tango-guard hook-guard --check` requires every event to be named by a test and runs the
hook unit tests (`cargo test -p tango-core hooks`).

The repo enforces the test part on itself: `.tango/config.json` runs
`tango-guard hook-guard` as project hooks (the command builds the guard when needed, then runs
it). They apply once you trust the tango checkout
(the TUI asks on first start, or `/trust yes`):

```json
{ "hooks": {
  "PostToolUse": [{ "matcher": "edit|write", "command": "cargo build -q -p tango-guard 2>/dev/null; exec \"$TANGO_PROJECT_DIR/target/debug/tango-guard\" hook-guard", "timeout": 10 }],
  "Stop":        [{ "command": "cargo build -q -p tango-guard 2>/dev/null; exec \"$TANGO_PROJECT_DIR/target/debug/tango-guard\" hook-guard", "timeout": 120 }]
} }
```

After an edit to hook code, `PostToolUse` sends the model back while an event has no test. At
the end of a turn with unpushed hook changes, `Stop` runs the coverage check and the hook tests
and sends the model back while either fails. A passing run is cached
by content hash in a `hook-guard-ok` file inside the checkout's git directory
(`git rev-parse --git-dir`: `.git/`, or `.git/worktrees/<name>/` in a worktree, whose `.git` is a
file), so unchanged code is not retested.
