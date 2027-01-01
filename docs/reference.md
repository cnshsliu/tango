# tango reference

The full reference: every CLI flag and subcommand, tool, config key, hook event, serve command and
frame, environment variable and TUI key action tango has. The day-to-day guide is
[docs/handbook.md](handbook.md); the front page — what tango is, how to install it — is the
[README](../README.md).

- [CLI](#cli)
- [Status](#status)
- [Model presets](#model-presets)
- [Workflow modes](#workflow-modes)
- [Turn history the API will accept](#turn-history-the-api-will-accept)
- [Hooks](#hooks)
- [Serve protocol (the UI seam)](#serve-protocol-the-ui-seam)
- [Config](#config)
- [Tools](#tools)
- [Environment variables](#environment-variables)
- [Observability](#observability)
- [Search tools](#search-tools)
- [Web tools](#web-tools)
- [Sub-agents: the task tool](#sub-agents-the-task-tool)
- [The shell behind the `bash` tool](#the-shell-behind-the-bash-tool)
- [Background processes](#background-processes)
- [Code navigation: the lsp tool](#code-navigation-the-lsp-tool)
- [Past conversations](#past-conversations)
- [Office files](#office-files)
- [Lean by design (token plans)](#lean-by-design-token-plans)
- [Permissions rules](#permissions-rules)
- [Secrets in tool output](#secrets-in-tool-output)
- [Permissions](#permissions)
- [Time travel](#time-travel)
- [Session warming](#session-warming)
- [Scheduled tasks](#scheduled-tasks)
- [Skills](#skills)
- [Coding feedback loop](#coding-feedback-loop)
- [ACP (editors)](#acp-editors)
- [Desktop app (Tauri)](#desktop-app-tauri)
- [Swarm Runtime](#swarm-runtime)
- [Layout](#layout)
- [Development](#development)

## CLI

```
tango                  fullscreen TUI (the interactive interface)
tango -c / -r <id>     TUI on the most recent / a given session
tango -r               TUI with the session picker open: pick one and it resumes that session
tango -m <model> -y    TUI options: model, auto mode (or --readonly)
tango [prompt...]      run one prompt and exit (also when stdin is a pipe)
tango --format json [prompt...]   same, but JSON lines on stdout for scripts and CI
tango --models         list models   tango --sessions   list sessions   --cwd <dir>
tango --sessions [--idle 7d] [--since 7d] [--state live|closed|archived|trash|pinned]
       [--cwd <dir>] [--search <text>] [--sort created|activity|messages|size]
       [--limit N] [--offset N] [--json]
tango sessions list    the same list as a subcommand
tango sessions gc --idle 7d [--cwd <dir>] [--dry-run | --trash | --purge --yes] [--no-keep-latest]
tango sessions trash <id|alias>…      move sessions to the recycle bin
tango sessions restore --last | <id>  take back the last trash/archive, or one session
tango sessions purge --trash <id>…    permanently delete from the recycle bin
tango doctor           the /doctor checks in the shell (git, home, key, proxy, servers); no session
tango login [grok]      log in to a provider in the browser (grok: a PKCE session shared with the Grok CLI);
                        no argument shows who is logged in
tango logout [grok]     forget that login
tango tui              start the TUI in this process (an interactive launch does the same; `TANGO_TUI=<path>` picks another binary)
tango serve            JSONL protocol on stdin/stdout for UIs (see "Serve protocol")
tango acp              Agent Client Protocol (ACP v1) on stdin/stdout — Zed and other editors
tango task list        scheduled tasks (also `tango task` alone)
tango task add <name> <interval> <prompt...> [--mode auto|readonly] [--timeout 30m|2h]
tango task rm <name>   delete a task
tango task run [--loop]  run due tasks once, or keep running in the foreground
tango bg [results]     what became of background processes in this directory (--cwd <dir>: another;
                       --all: every directory; --format json: the stored lines)
tango restart [ids]    ask every running session to restart on the binary in PATH, each when its
                       turn ends (an id, prefix or alias; --except <id> leaves one alone)
```

A session nothing was said in is not kept. It is not listed — not in `/sessions`, `tango --sessions`
or `-c` —, its file is removed when the tango that opened it exits without a prompt in it, and the
ones a killed start left behind are swept on the next start (files under 10 minutes old and sessions
another live tango holds open stay). "Said in" includes a `/send` message or a handoff that reached
it. An id you name yourself still resolves.

`tango doctor` prints what `/doctor` shows in the TUI — git, whether the tango home is writable, the
model's key (whether one resolves, never the key), the proxy handling, secret redaction, the
language servers, with the install command for a missing one — then returns to the shell. It opens
no session and exits 0 whatever the checks say: read the ✓ and ✗. `-m <id>` checks another model's
key, `--cwd <dir>` another directory.

| flag | short | meaning |
| --- | --- | --- |
| `--continue` | `-c` | continue the most recent session started in the current directory (one nothing was said in does not count; a session of another directory is never picked, however recent) |
| `--resume [id]` | `-r` | continue a given session (id, a unique prefix of the id or of its last `-` part, e.g. `0ad2040a8182`; extra characters after a unique last part still resolve). Without an id the TUI opens with the session picker: pick one and it resumes that session; Esc leaves you in a new session (the launcher sets `TANGO_PICK_SESSION` for the TUI) |
| `--model <id>` | `-m` | model for this run (fuzzy: `sonnet` finds `tknet/claude-sonnet-5-5`; a name with no `/` that is a `groups` entry selects the whole list) |
| `--language <lang>` | | the TUI's own text in `zh` or `en` for this run, or `auto` (the first of `LC_ALL`, `LC_MESSAGES`, `LANG` that names a locale: `zh*` is Chinese, anything else English). Not saved — `/language` saves — and nothing to a one-shot prompt |
| `--yes` | `-y` | auto mode: tools run without asking |
| `--readonly` | | no writes, no bash |
| `--cwd <dir>` | | working directory for the session |
| `--format json\|text` | | one-shot output: JSON lines (see "Headless JSON") or text (default) |
| `--max-tool-rounds <n>` | | cap model→tool rounds for this run (1-500); overrides `maxTurns` |
| `--models` / `--sessions` | | list models with key status / list sessions (newest 40, as always) |
| `--idle <days>` | | with `--sessions` / `sessions list` / `sessions gc`: only sessions whose last activity is at least that many days old (`7d` or `7`). Activity is the newest `ts` in the log — a rename (a meta line with no `ts`) does not count |
| `--since <days>` | | only sessions active within that many days |
| `--state <s>` | | `live` (holding a lock), `closed` (neither live nor archived), `archived`, `pinned`, `trash` (the recycle bin) |
| `--search <text>` | | metadata search over name, alias, topic, cwd, branch and id (case-insensitive) |
| `--sort <s>` | | `created` (default), `activity`, `messages`, `size` |
| `--limit <n>` / `--offset <n>` | | page the list |
| `--json` | | with the session commands: one JSON array / object on stdout |
| `--except <id>` | | with `restart`: leave that session alone (an id, prefix, its last `-` part or an alias) |
| `--all` | | with `bg`: the background results of every directory, not only the current (or `--cwd`) one |
| `--budget <CNY>` | | this run's session cap in CNY: the pause line (warn line = half of it). Overrides `budget` in `config.json` |
| `--budget-hard` | | a headless run (`--format json`, a pipe, `tango task`) stops at the pause line instead of only warning |
| `--help` / `--version` | `-h` / `-V` | usage / version |

### Restarting every running session

`tango restart` asks the tango sessions running now to restart themselves on the binary in `PATH`
— the same thing as typing `/restart` in each window, from one terminal, a script or another
(`**/restart now**` inside a window skips that rule: it interrupts the running round and restarts at once)
session. No session named: all of them; names narrow it to those (an id, prefix, the id's last
`-` part, or a `/alias`); `--except <id>` leaves one alone, typically the one you are typing in. A request is a
file under `~/.tango/restart/`; each TUI looks for its own on its idle tick, and restarts only when
**no turn is running**, so work in progress is never cut off — a busy session restarts the moment
it finishes. One ask restarts a session once. A request expires after 5 minutes, so resuming a
session hours later does not restart it, and a session that has already quit is left alone. It only
reaches a session started with this feature: an older TUI cannot be told this way (type `/restart`
in it). Sessions are matched against the ones tango knows are running (`~/.tango/locks`); a stale
lock whose pid the kernel recycled is not taken for a live one.

### How scheduled tasks run

Scheduled tasks need no daemon and no launchd/cron entry: the TUI's `serve` process (and a
standalone `tango serve`) checks for due tasks on its idle poll. Whoever finds a task due takes
the leader lock — an `flock` on `~/.tango/locks/task-leader.lock` — and starts `tango task run`
as a detached worker that inherits the lock and holds it for the whole run. Any other tango
process that sees the lock taken leaves the work alone, so several open windows never run the
same task twice; when the leader exits (or is killed) the kernel releases the lock and the next
idle tick of another window takes over within seconds. A worker spawned by one window keeps
running if that window closes.
On a clean exit the holder removes `locks/task-leader.lock` while it still owns the flock — an
inherited worker removes it at the end of its sweep. A holder killed hard leaves the small
file behind; its flock died with the process, so the next tango takes the lock and overwrites
the stale pid. Nothing needs cleaning up.

Tasks only fire while at least one tango process is open. One that came due while tango was
closed (or the machine was off) is still due when tango next starts and runs then, at most one
run per task regardless of how long the gap was. `tango task run` runs what is due once and
exits (it steps aside when another tango holds the lock); `--loop` does the same every minute in
the foreground for scripts or tests. A worker started by the scheduler is found through
`TANGO_BIN` or the binary itself (the standalone `tango-serve` face falls back to `tango` on
`PATH`).

### Headless JSON

`tango --format json` prints one JSON object per line on stdout — the event stream of the run:
`start`, model `step`s, each tool `call` with its output and duration, `usage` and `cost`,
`error`s — and the last line is always a `done` summary. Its `usage` and `costUsd` include completed
sub-agents, including `reasoner`; do not add the child session a second time. The same `done` line
also carries the split: `mainUsage` / `mainCostUsd` for the parent turn and `subAgentUsage` /
`subAgentCostUsd` for sub-agents (the legacy `usage` / `costUsd` stay their sum). `steps`,
`toolCalls` and individual `step_finish` records describe the parent. Price totals require configured
model rates.
A script filters with jq:

```sh
tango --format json --max-tool-rounds 10 -y "run the tests" | jq -c 'select(.type=="done")'
```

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
providers, except the built-in live catalogs below. TokenHub and Ruaara remain built-in **gateway
sources**, not hardcoded model lists: once their keys are set, their live `/models` catalogs are
merged into the picker as described below. Kimi Code works the same way from `KIMI_CODE_API_KEY`.

The default model is the first available preset with a key, normally `tknet/claude-sonnet-5-5`.
If the saved model is no longer in the catalog, tango still starts on another available model and
says so: choose one with `/model`, or add a custom model in `~/.tango/models.json`. When none can
be selected, that same message is the line tango prints as it exits.
A user entry can override a built-in with the same id or add any new provider/model id —
except an id named by a keyed gateway source's live `/models` answer, which wins over the
`models.json` row whole (see "Gateway sources" below). The sole policy exception is an explicit
`billing` value, which is retained by id.

**Billing kinds.** A model row may declare how it is charged:

```json
[
  { "id": "vendor/free-model", "billing": "free" },
  { "id": "vendor/plan-model", "billing": "quota" },
  { "id": "vendor/paid-model", "billing": "metered" }
]
```

Omitting `billing` means `metered`. Only `free`, `quota`, and `metered` are accepted; any other
value is a load error naming the model and file. `free` and `quota` both have **zero marginal
cost**, even if a stale nonzero `cost` table remains, and bypass the monetary budget gate while
selected; token usage and request counts are still recorded. Historical metered spend is retained
and applies again when a metered model is selected. `free` imposes no billing cap, but ordinary
provider rate limits, timeouts and other failures still use the normal error policy. A `quota`
model that explicitly reports an exhausted allowance is not retried internally: it uses the next
model in the chain for the rest of the current prompt, including subsequent tool round trips, and
is preferred again on the next prompt so a restored allowance resumes use. An ordinary 429 without
exhaustion evidence retains the configured retry behavior. A metered model keeps the existing
price table, budget and process-permanent dead-balance behavior.

**Local inference models** live in their own file, `~/.tango/local-models.json`: tango reads it on
every model load (start, `/model`, `tango --models`) and never merges it into `models.json`. A
missing, unreadable or malformed file simply means no local models. Rows use the `models.json`
shape with ids under `local/` (`provider` `local`, `model` the served model name, `baseUrl`
ending in `/v1`, `apiKey` either the literal `local` for open servers or the name of the variable
holding the key, `cost` zero), e.g. `local/qwen3-32b`; when two discovered endpoints serve the
same model name, each id carries its location after the name (`local/qwen3-32b@192.168.1.20:11434`).
The local-models skill (`~/.tango/skills/local-models`) scans a subnet and writes this file;
re-running it refreshes the list (unreachable services drop out, new ones are added). A hand
written row with the same id in `models.json` wins over the local row.

Aliyun Token Plan (`token-plan.<region>.maas.aliyuncs.com`, and the retired host
`token-plan.maas.qianwenaiapi.com`) is rewritten to the protocol path before the request.
OpenAI-compatible calls go to `https://<host>/compatible-mode/v1` (`/chat/completions`).
Anthropic calls go to `https://<host>/apps/anthropic/v1` (`/messages`). The console's
Anthropic base stops at `/apps/anthropic` because other clients append `/v1/messages`;
tango appends `/messages`, so it adds the `/v1` itself. A Beijing Token Plan entry can
use either published URL. Coding Plan (`coding.dashscope.aliyuncs.com`) and pay-as-you-go
(`dashscope.aliyuncs.com`) are not rewritten. The retired host is sent to
`token-plan.cn-beijing.maas.aliyuncs.com`.

### Gateway sources: three, catalogs live

Tango knows three gateway sources out of the box — separate services, separate keys:
**Tknet** `tknet.ai/api/v1` (`TKNET_API_KEY`, source id `tknet`), **TokenHub** `hub.tknet.ai/v1`
(`HUB_TKNET_API_KEY`, id `tkhub`) and **Ruaara** `hub.ruaara.com/v1` (`HUB_RUAARA_API_KEY`, id
`ruaara`). Their model catalogs are **not** baked in: `/models`
on each keyed source is asked in the background (cache-first, 10 min): the picker, and the model list the TUI asks for at
start, are answered from the cache at once, and a stale or missing catalog is refetched behind them, so a slow
or unreachable source never holds up startup or other commands. `tango --models` still waits for the fetch. Once that
answer is cached, it is the list for that source: a fetched row **replaces a `models.json`
row with the same id whole** (the key's own answer wins; the user's fields neither win nor
backfill it), except that the user's explicit `billing` policy is preserved by id. A built-in
or remote preset with the same id only adds price, context, reasoning and vision. A `models.json` row whose id the fetched list does not name stays
untouched. The `models.json` file itself is never edited. A source
without a key shows a "set <VAR>" row instead of an empty group; a failed fetch keeps the last
good catalog, so the picker still works offline. A source's `/api/v1/pricing` metadata (when it
answers) fills each live row's context window, max output, USD price and `vision` mark; without
it the row stays at a 128k context default and no list price. Described presets keep their
checked prices. The built-in tknet presets above remain the offline, price-checked recommendation
and the default.

**Kimi Code** is a fourth live catalog, not a tknet-family gateway. With `KIMI_CODE_API_KEY` set,
tango asks `https://api.kimi.com/coding/v1/models` the same cache-first way and lists the answer
as `kimi-code/…` (platform **Kimi Code**, region `cn`, OpenAI completions, key variable
`KIMI_CODE_API_KEY`). That `/models` body already carries `context_length`, `supports_reasoning`,
`supports_image_in` and `think_efforts.valid_efforts`, so those fields are copied onto the row;
output is capped at 32768 because the endpoint does not publish a max. A fetched Kimi row
replaces a `models.json` row with the same id whole, the same rule as the gateways. Without the
key, existing `models.json` Kimi rows stay as written. `TANGO_GATEWAYS_JSON` still replaces only
the three gateway sources; Kimi Code stays on its own key.

A source's `/models` carries no type field, so a model that is not a chat model is recognised by
its name: an id containing one of `image`, `imagine`, `seedream`, `dall-e`, `flux`, `sdxl`,
`stable-diffusion`, `sora`, `veo`, `kling`, `tts`, `whisper`, `speech`, `audio`, `embed`, `rerank`,
`moderation`, `transcribe`, `video` (case-insensitive) is left out of `/model` and `tango --models`
— e.g. TokenHub's `seedream-5-5`, `grok-imagine-image`, `gpt-image-2.6-*`. A source that lists the same id more than once (tknet: once per channel) gets one row per id. Entries in
`models.json` are never filtered. `gatewayHidden` and `gatewayShown` in `config.json` override
this (see the "`config.json` keys" table).
Usage walkthrough (keys, picking, caching, overrides, FAQ): [gateways.md](gateways.md).

If a required key is missing, model selection and `tango doctor` name the provider's site, the exact
variable, and both ways to set it. For example, for Tknet either export it in your shell (and persist
it in `~/.zshrc` if desired), or put it in tango's own env file. `tango --models` always refreshes
the catalogs of the keyed sources first, and a start whose offline list has no keyed model (a fresh
install holding only a TokenHub, Ruaara, or Kimi Code key) fetches them once before it selects a model:

```sh
export TKNET_API_KEY=...
# or one line in ~/.tango/env — no `export` needed:
# TKNET_API_KEY=...
```

TokenHub uses `HUB_TKNET_API_KEY` from [hub.tknet.ai](https://hub.tknet.ai), and Ruaara uses
`HUB_RUAARA_API_KEY` from [hub.ruaara.com](https://hub.ruaara.com). Tknet keys are created at
[tknet.ai](https://tknet.ai). Kimi Code uses `KIMI_CODE_API_KEY` from
[kimi.com/code](https://www.kimi.com/code). The env file is reread when it changes; exported values win over it.
When a hub or Kimi Code key is found, tango says so at start — a TUI notice (under the splash) and a one-shot
stderr line: `Found env HUB_RUAARA_API_KEY, HUB_TKNET_API_KEY, KIMI_CODE_API_KEY — will load models from
hub.ruaara.com / hub.tknet.ai / api.kimi.com automatically` — naming the keys present and the
hosts whose catalogs will be fetched without further setup. A start whose offline list has no
keyed model also fetches Kimi Code once when `KIMI_CODE_API_KEY` is the only key.

### Builtin models

`shared/builtin-models.json` is the offline model table (prices and context), compiled into
the binary. There is no remote model file: `https://tknet.ai/tango/presets.json` answers with
the site's HTML, not a model list, and tango does not fetch it. When a gateway's `/models`
cache exists, that cache is the list for that source; a built-in row with the same id only
fills in price, context, reasoning and vision. With no cache yet, this table is the list, so a start
still has a default. Your `models.json` overrides by id, except an id a keyed gateway's live
`/models` list names — the fetched row wins there, with only your explicit `billing` policy kept.

When a gateway key is set, the picker asks that source's own `/models` (cache-first). A
successful cache replaces the built-in rows for that source; the built-in price, context,
reasoning and vision stay on ids the cache still contains. A failed fetch hides nothing and keeps the previous
list. `tango --models` marks a described model the gateway no longer lists as `网关上已没有`
only when the answer was good. `TANGO_GATEWAYS_JSON` replaces the three built-in gateway
sources with a JSON array of `{id,label,baseUrl,keyEnv,site}` (tests and private gateways).

Costs follow each vendor's pricing page, including long-prompt tiers: when a request's prompt
(input plus cache reads and writes) passes the threshold, the whole request is billed at the
higher tier. The built-in tknet presets have no tiers (tknet bills its list price). In
`models.json`, add a vendor's tiers as
`"cost": { "input": 1, "output": 2, "tiers": [{ "above": 200000, "input": 2, "output": 4 }] }`.
Those tables apply only to metered models: an explicit free/quota `billing` value always computes
zero cost, regardless of any stale rates.

## Workflow modes

### 中英对照 (the words the screens use)

The Chinese below is literal UI text: copy it when implementing, do not invent a phrasing on the spot.

| 中文 | English | where it lives | why this word |
| --- | --- | --- | --- |
| 上交 | escalate / hand off | moving the round's own work up: `task{agent:"reasoner"}`, `/flow auto model` | new — no existing string uses 上交 / 委派 / 转交, so the verb is free |
| 上交提醒 | nudge | one transcript line, once per round: `[flow] 上交提醒 · 已连续失败 3 次:这活可能超出当前模型,可用 task{agent:"reasoner"} 把难点上交(更强的模型,只回结论)。也可以先 `/plan` 写计划再动手。` | `提醒` is already the word for a harness-initiated notice (`/hygiene`: `已不再自动提醒`, `自动提醒：关`); the line rides the existing `[flow]` prefix, like `[model]` and `[hook]`. Its tail names **only doors that exist**: no hard-end sub-agent in the roster means it suggests `/plan` and `/model` and quotes no name. A refused call (plan mode, read-only, `user declined`) is not a stumble and never starts the count |
| 按难度自动 | round routing | the level name for `/flow auto` (effort only) and `/flow auto model` (also switches model) | **not** 自动档位: 档位 already means the model's effort level |
| 档位 | effort level | `/effort [档位\|off]`, the footer, config `efforts`, `这个模型没有可选档位` | existing meaning, untouched. The distinction is exactly this: 档位 is the lever, 按难度自动 is what moves it |
| 完全放行 | permission `auto` | `/mode auto`, `/auto`, the mode picker | never shortened to 自动 beside 按难度自动 — 完全放行 and 按难度自动 are two different axes (authority vs. model choice) |
| 讨论 / 规划 / 复查 | discuss / plan / review | `/discuss`, `/plan`, `/flow review` (`正在复查中`) | existing terms, unchanged |

A sub-agent's name stays as written in `config.json` (`reasoner`, `reviewer`) and is never translated
on screen: the roster, `/subagent` output and the config file have to match character for character or
the name cannot be typed back.

### Worktrees, background, subagents, MCP, plugins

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
  The catalog: `context7` (library docs) and `deepwiki`
  (questions about GitHub repos) work without a token; `github`
  (`https://api.githubcopilot.com/mcp/`) and `sentry` (`https://mcp.sentry.dev/mcp`) need a
  token in `GITHUB_PAT` / `SENTRY_ACCESS_TOKEN`. Servers that only offer OAuth are not listed
  (tango has no OAuth flow).
- **/plugins** — local plugins: `~/.tango/plugins/<name>/plugin.json` with
  `{name, description, enabled?, hooks?}`; `hooks` takes the same keys as config hooks and
  runs after them; `enabled: false` skips.

Not doing (by design): concurrent writers in the main workspace (worktrees are the only
isolation), MCP server→client capabilities (sampling/roots), plugin marketplaces.

- `/plan` — research-only mode: every write-effect tool call is vetoed (even allow rules
  can't widen it) and the model is instructed to produce an execution plan; `/plan` again to
  execute. Shift+Tab in the TUI switches modes directly, no dialog, one step per press:
  ask → plan → confirm → readonly → ask. Plan goes on over the permission mode and off again
  at the next step. `auto` is never in the cycle (from auto the next press is plan); full
  access stays an explicit `/mode auto` or picker choice. The input block's bar turns orange while plan is on.
- `/flow [on|off|auto|auto effort|auto model|review]` — this session only (off by default; bare `/flow` reports
  the level). `/flow on` checks whether to plan. `/flow auto` and `/flow auto effort` add an effort
  decision to **the same** tool-free check. The judge returns `effort: up`, `down` or `keep` in
  addition to the plan line. Up/down move one step on the execution model's supported ladder, with
  disabled reasoning at the low end. Without a saved setting, step from `medium` or the middle
  entry. Keep, an invalid effort verdict or fewer than two levels leaves the baseline untouched.
  A change is announced once and logged as `gear`. It applies to this prompt's execution calls,
  not planning or fallback models, and never overwrites `/effort` or model preferences. Auto skips
  open discussions. The `◆按难度` / `◆flow auto` badge indicates the policy, not a permission change.
  `/flow auto model` adds `model: fast`, `smart` or `keep` to that same judgment. A single
  classifier request selects all three dimensions. Unlike the other levels, a failed fast call
  does not trigger a second classification: execute on the session model. Missing or malformed
  model votes also keep it. Explicit `/plan` and `/discuss` take precedence. A target is resolved
  only against `groups.fast` or `groups.smart`, in order, skipping unavailable credentials and
  skipped ids. If the current model belongs to the requested group, or no usable target exists,
  it stays in place. Otherwise the selected group serves this prompt's execution and tool turns,
  with normal in-group failover. Effort is relative to the selected model's own saved baseline.
  The original model and effort are not overwritten; temporary routing ends even on error or abort.
  `judge.model` logs the vote (or `invalid`); `flow_route` logs a switch by id. `judge.modelId`
  remains the classifier. The optional plan still uses `roles.plan`.
  **That judgment runs on fast, as a rule, not as a preference**: `groups.fast` answers it — the
  session model when it is already one of the group's usable ids, otherwise the group's head. Only
  when there is no fast model to ask (`groups.fast` undefined, none of its ids in the catalog, or
  every one of them a model this process gave up on) does the session model answer it instead. So a
  session pinned to a strong model never pays a strong price for a yes/no, and a dead fast group
  means the question is asked on the session model rather than re-asked on a model known to be down.
  That call
  answers `plan: yes` or `plan: no`. `yes` (a design
  choice, a change that crosses modules, or more than one way to do the work) switches to
  `roles.plan` for one tool-free plan, appends it, and switches back. Anything else, including
  a failed decision or no `roles.plan` model, executes on the session model directly. The
  decision uses one model and does not walk a group; when the cheap-end call fails it is asked
  once more on the session model, so a dead cheap channel cannot silently skip the question, and a
  quiet failure there never benches a model. The plan call does walk a group,
  when `roles.plan` is a group or a list. The harness does not review that diff. `/flow review`
  runs the `reviewer` sub-agent on the current diff whether or not flow is on. The screen says
  `正在复查中` (`Reviewing` in English) when that review starts. Ctrl+C during the review stops it
  and does not start the fix pass. A report of a real problem is one fix pass on the session
  model; `没有实质问题`, an empty diff, or no `reviewer` sub-agent ends with one line and no fix.
  `/review` is a separate audit by the session model. `/plan` stays the manual gate.
- `/goal <text>` — keep working toward a goal (autopilot). Setting it starts the work at once: the TUI
  sends one prompt ("start now, don't stop to ask" — the chat shows `Go: <text>`), queued behind a running turn.
  After each turn tango asks (tool-free)
  whether the goal is done; the check is four-way: an explicit, non-negated YES/DONE/是/已达成 clears it (a negation
  like "NO，尚未完成" continues), **BLOCKED** (everything left waits on an external condition — an authorization,
  a credential, missing real data, a human input — and no executable step can advance it) or **STALLED** (the last
  rounds only repeat the same read-only lookups or rephrase one conclusion, no real progress) **pauses and keeps
  the goal**, announced once — the autopilot never spends round after round on a blocked or stalled goal, even
  with the cap at 0; `/goal resume` carries on. Anything else (NO) enqueues an auto-continuation that carries a
  "don't stop to ask" directive. Round cap `/goal max N` (0–50, default 20, 0 = unlimited); hitting
  the cap pauses and keeps the goal (`/goal resume` or a new `max` carries on); an interrupt (Ctrl+C / Esc) stops the running round and its auto-continuation but keeps the goal and its badge (`/goal off` ends it),
  ●goal badge while active; on an explicit YES/DONE completion verdict the server clears the goal and sends a `notice` with `goalCleared: true`, so every connected TUI drops its cached badge immediately without waiting for `/goal` or a restart. The goal also lives in `TANGO_HOME/goal/<session>.json`
  (`{text,maxRounds,paused,rounds,supervisor}`): text, cap, round state, supervisor state and a `/goal pause` all survive `/restart` and a quit-then-resume (an interrupt keeps the goal; `/goal off` ends it; `tango -c`, `/resume` and `/restart` show the ●goal badge again at once), and an external writer can set it while
  the session idles — the idle poll adopts the file within ~2s (same lane as /send mail). A queued
  auto-continuation is retired by `/goal off`, `pause`, a new goal or an external adopt: it carries the
  goal's generation, and one whose generation is stale is dropped at the head of the queue without a
  model call, so `off` really ends the goal. Goal supervision: while an explicit goal is active,
  background `job`s with the `continue` policy are tracked by stable process uid (command+cwd is kept
  only as a hash, never raw; `service`/`watcher` resources are tracked separately and released on
  goal done/off/new; `notify` jobs and `persistent` resources are skipped). The done-check is
  suppressed while supervised jobs are active or failed. A failed verdict itself can be checked
  again. While a replacement job runs, retries do not consume another attempt. A YES cannot clear an outstanding
  failure; only a later successful job with the exact same command+cwd fingerprint clears it. A
  failure schedules bounded recovery on the 2s idle slot through the serial queue (3 attempts,
  10s apart, counter persisted before dispatch, never before the first user prompt after a restart,
  no duplicate in-flight turn), and exhaustion pauses the goal with `state: "blocked"` and a
  `blockedReason`. `?choice` questions, budget pauses, `/goal pause`, interrupt, pending permission
  or secret gates and `/discuss` all hold recovery. Restored active work is marked unknown/failed
  pending verification and commands are never blindly re-run. Limitations: verification only sees
  background `job` processes registered by this serve instance; a foreground re-run does not clear
  a failure, and services/watchers are not counted as goal work or blockers.
- `/loop 10m <prompt>` — interval-repeated prompt (floor 10s), `/loop off` or ctrl+c stops.
- `/effort [level|off]` — how hard the model thinks before it answers, session-scoped. The levels
  are the API's own and differ per model, so tango offers what the current one takes — `low | medium |
  high | xhigh | max` on `tknet/claude-sonnet-5-5` (read from the model's name), nothing on a
  switch-only model — and refuses the rest (`/effort xhigh` on a model without it answers with the list). Tab completes the
  levels: completing `/effort` itself with Tab leaves `/effort ` with the level menu open, and each
  further Tab is the next level (`low` → `high` → `max` → `off` → `low`), Shift+Tab the previous one;
  after Esc, Tab on the same input opens the menu again, with what is typed highlighted. Enter runs the
  highlighted row once the argument is started or a row was moved to (`/effort h` ⏎ sets high);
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
  tells it to stage by explicit path and leave unrelated files alone (other sessions may share the
  checkout), never to commit secrets, to run the repository's quick check first and stop if the
  changes break it, never to force-push, and to write the commit message (and the PR) in the
  language and style of the repository's existing commits — English history, English message;
  中文 history, 中文. `/commit-push` stays on the current branch; `/commit-pr` creates a
  descriptively named branch first when the current one is the default branch, since a pull
  request cannot come from there. Nothing to commit: it says so and stops.
- `/remember <text>` appends one line to `~/.tango/AGENTS.md` (the global memory every
  session's context assembles); `/memory` views/edits it.
- `hooks` in config.json — see [Hooks](#hooks).

## Turn history the API will accept

The session log is trimmed for the API in two places, both reversible and both visible: compaction
(`PreCompact` hook, `/compact`, `/autocompact`) replaces the old turns with a summary entry, and
the summary carries the decisions and file states a running task needs. Auto-compaction runs at
the configured fraction of the model's `contextWindow` (default 75%, `/autocompact`). The fraction
uses the larger of two numbers: the provider's last reported input-token count that came *after*
the latest compaction plus the messages added since that reply (the report already includes the
system prompt and the tool schemas), and a local estimate of the messages, the system prompt and
the tool schemas. A report from before the latest compaction describes context that was summarized
away, so it never counts. A rejection that says the prompt exceeds the context length
(`maximum context`, `context length`, `prompt is too long`) compacts once and sends the request
again — a quota or validation 400 that merely mentions a token count is not treated as one. The
turn ends when that second request is also rejected, or when compaction itself fails.
A model answer with no tool call ends the turn, but a reply that carried only reasoning — no
answer text and no tool call — is not taken as an answer: the harness appends one nudge note
asking for the answer itself and sends the request once more; a second such reply fails the turn
with `model replied with reasoning only …` instead of ending it silently with nothing on screen.
`/transcript` always shows the raw log, orphans and all; `/export` writes it out as Markdown or
HTML; nothing is ever deleted from the session file — compaction only changes what is *sent*.
So does a stuck model: five reads of one file region stay in the log and on screen, and are
left out of later requests, including a run already in the middle or at the end of the
transcript. The first read stays. A pinned model continues once on that shorter context; a
second run in the same turn stops. In a group the next model continues the turn (`elide`).

## Hooks

Lifecycle hooks run shell commands at points in the session: before a tool runs
(`PreToolUse` — exit 2 refuses the call), after one ran (`PostToolUse`; `PostToolUseFailure` only
for failed calls), when the user submits a prompt (`UserPromptSubmit`), at turn end (`Stop`;
`StopFailure` when the turn died on an error), when a session starts (`SessionStart`) or ends
(`SessionEnd`), before (`PreCompact` — exit 2 skips the compaction; its `trigger` field is
`auto`, `overflow` or `manual`) and after (`PostCompact`) a
compaction, when instructions load (`InstructionsLoaded`), when `/cd` changes the directory
(`CwdChanged`), when tango notifies (`Notification`), and around sub-agents and background runs
(`SubagentStart` / `SubagentStop` — exit 2 on the start events refuses the launch —
`TaskCreated` / `TaskCompleted`).

A hook is a command in `config.json` under the event's list, with an optional matcher (a tool name
for the tool events), a timeout, and the session JSON on stdin:

```json
{ "hooks": { "PreToolUse": [ { "matcher": "bash", "command": "~/.tango/hooks/no-rm.sh" } ] } }
```

Instead of an exit code, a script can print JSON on stdout: `{"additionalContext": "…"}` hands the
model extra text, `{"decision": "block", "reason": "…"}` works like exit 2, and
`{"continue": false, "stopReason": "…"}` ends the turn. Hook payloads carry the event's fields
(tool name, input, session id, cwd, …); the shapes are in `crates/tango-core/src/hooks.rs`, and
`crates/tango-core/src/host_hook_tests.rs` has one test per event through the real bus — a new
event needs one (see "Adding a hook event" below).

### Likely next replies

With `predictNext` enabled (the default; `false` turns it off), Likely next replies are derived
locally from the assistant's latest final message by rules only: no model or judge request, no
network call, and no fallback model. A closing suggestion (for example `我建议先跑测试`,
`我的建议是…`, `I suggest…`, `I recommend…` or a `?suggest` line) pins **Go ahead with your
suggestion** as the first predicted reply; Tango checks the last 300 characters of the reply's
prose, ignoring fenced code, block quotes and inline-code examples. Offers become direct
acceptances (for example `要不要我顺手补个回归测试？` → `好，顺手补个回归测试`, `Shall I run the
tests?` → `Yes, run the tests`), and an explicit next-step cue (`下一步：运行测试`,
`Next step: run cargo test`, or a `Next steps:` list) becomes a row with the action text. An
explicit multi-branch question (`要我现在接着做 P1，还是先起栈把 E2E 跑一遍验收 P0?`,
`Should I run the tests or update the docs?`, or numbered alternatives under a choice question)
becomes **one full sendable reply per branch**, in the original order, with no four-row cap; the
panel scrolls so the selected branch stays reachable. Bare
imperatives (`Run the tests`), general advice (`You can run…`, `请检查…`) and recaps of finished
work do **not** become rows: a turn with no genuine predicted reply leaves the panel hidden rather
than filling it with generic actions. Replies with an explicit `?choice` block get no additions —
the choice panel owns those rows. Ordinary offer/next-step rows are capped at four, deduplicated
after filtering; explicit branches are all kept. Nothing is approved or sent until the user picks
a reply. These rules add no model call, cost nothing, and cannot verify facts; the suggested
replies never enter the context.

### Checking which model answered a judgment

The session JSONL records one `judge` entry per completed model attempt for the `/flow` plan
check (`purpose: flow`). Likely next replies are local and record no `judge` entry. Inspect the
log directly:

```sh
jq -c 'select(.kind == "judge")' "${TANGO_HOME:-$HOME/.tango}/sessions/<session-id>.jsonl"
```

`ts` timestamps the attempt, `modelId` identifies the model called. `route` is `fast` (borrowed),
`session_fast` (already in fast), `no_fast` (no usable fast model), or `session_retry` (after a
failed fast call). `status` is `ok`, `error`, `blocked` or `aborted`; `ok` means a response came
back, not that the answer parsed. A retry has its own entry. Successful `flow` attempts include
`plan` (`yes` or `no`, defaulting to `no` for unrecognized text). In `/flow auto` they also include
`effort` (`up`, `down`, `keep`, or `invalid` for a missing, malformed or incomplete response).
The `/flow` classifier requests non-thinking output, including on a session-model fallback.
Successful `flow` attempts also log `stopReason`, `outputTokens`, `textChars` and `thinkingChars`.
Chat Completions uses `enable_thinking: false` on Qwen, `thinking.type: disabled` on GLM and
DeepSeek, `reasoning.enabled: false` on OpenRouter, or `reasoning_effort: none` when the model
explicitly lists `none` in `efforts`. Other Chat Completions models retain provider defaults.
Messages API requests use `thinking.type: disabled`. The classifier sends no `thinking_budget`;
providers may ignore the switch. Planning, execution, warming and goal checks are unaffected.
The flow classifier receives its own instructions and the last six nonempty text messages as
JSON data (up to 4,000 characters each, keeping both ends). Images are marked, not sent. The
execution model still receives its normal context. `stopReason`, `outputTokens`, `textChars` and
`thinkingChars` help distinguish truncation (`length`) from malformed text (`stop` with `invalid`);
character counts measure returned blocks, not unreported internal reasoning.
This is the judge's decision **before** clamping to supported levels: a `gear` entry records an
actual change. Failed attempts have no verdict fields. The records contain no raw
prompts, answers, error bodies or credentials. They neither enter chat history nor select a model on resume.

## Serve protocol (the UI seam)

`tango serve` speaks a typed JSONL protocol on stdin/stdout: one JSON frame per line. The TUI, the
ACP face and the desktop window are all clients of it — a feature that lands in serve lands in
every UI. A client respawns the serve child with `TANGO_RESUME=<id>` (and optionally `TANGO_MODE`,
`TANGO_MODEL`); `TANGO_PICK_SESSION` (set by a bare `tango -r`) opens the session picker once serve
says hello.

The `flow` command accepts `on` values `on`, `off`, `auto`, `auto effort` or `auto model`; omitting it queries
state. Its reply retains boolean `on` and adds `level` (`off`, `on`, `auto`, `auto-model`). `hello` retains the
boolean `flow` and adds `flowLevel`. All enabled levels read as true to old clients. Sessions
without a level restore from the old boolean. Automatic effort changes use a `notice` frame.

Frames: `hello` (session/model/tools/context, `effort`, `language`, `goal`, `flow`, `discuss`, `modelBefore`, `lastOneShotModel`, `staleSnapshots`, …) →
`stream` (token deltas) → `tool_result` / `permission_request` (a running `task` call also sends
`task_progress`, whose `model` is the resolved model id the child runs on — sent once at start with
`tool: "start"`, again on every step, and with the new id after a `model_switch` failover.
Every `task_progress` carries `taskId` (the host's per-run id, `t1`, `t2`, …) and `callId` (the
parent's `task` tool-call id), plus `kind`: `start`, `step` (a tool call, `tool` = tool name),
`output` (that call's text result), `text` (the child's public assistant text) or `model` (a
failover, `detail` = `from → to`). `background` is true for a detached (`background: true`) run,
and `sessionId` is the child's own session id. `log` holds the full redacted text of a `step`, `output` or
`text` event without a separate task-log character limit; `detail` stays the short one-line gist (also
redacted). `output` and `text` events only append to the TUI's inline log — they never replace
the live `⚙ task` step line. Private reasoning (`thinking` / `reasoning_content`), `tool_use`
blocks and non-text tool payloads (images, structured data) are never emitted in `task_progress`;
a background run's progress updates its launch row and the Background Center row (with its live
stage and inline log), never another foreground task line. ACP
passes these fields through as the `_meta.tango.task_progress` extension. →
`message` → `turn_end` (usage, context window/tokens, running cost, plus `main` — false for a quiet
harness call on a borrowed lane — `seconds`, that model request's own wall time, and `modelId`) →
`result`
(per command). A `turn_end`'s `seconds` and `usage.output` are what a client divides for its
tokens-per-second readout: the speed of one main-turn request, never of the whole turn (tool time
between requests is not the model's). `task_done` carries the same `model`. Side questions use request-id-tagged `btw_stream` frames and never enter session
history. After automatic or manual compaction a `notice` carries fresh `contextTokens`/`contextWindow`, so the meter updates without waiting for `turn_end`. Other frames: `notice`, `steered`, `retry`, `error`, `predict`, `diagnostics`,
`trust_request`, `secret_request`, `cwd_missing`. A `secret_request` (from the `ask_secret` tool)
carries `request`, `name` and an optional `prompt`: the client shows a masked input and answers
with a `secret_answer` command (`request`, plus `value` — or null when cancelled). The value never
appears in any other frame. The `background` frame tells the UI a live Background Center
transition — `{type: "background", event: "started"|"finished", item: <the item as
`background_list` returns it>, pendingReconcile}` — For every kind of background work (a shell
process, a `bg`/`subagent` task, a `task` worker): the started frame when the book takes the item,
the finished frame when it lands its final status. The TUI pins a compact `▶ 后台运行中 (N)` strip
above the prompt input box with the Running rows, an animated spinner, each item's elapsed time
and latest live stage; the TUI's heartbeat runs at ~120ms while background work is running and
animations are on. Clicking the strip sends
`background_list` with `open: true` (the same as `/tasks`), and the strip hides while the Center
inside the box or another manager/pending question is open. Each fires exactly once per item (a shell
process's frames come from the process book's own listeners, real time; a task's completion is
diffed by the 2s check; for a shell process the finished frame is its one chat notice — the 2s
poll sends no second one), and a serve restart replays nothing for old history — only a live
transition is an event.
The TUI applies the frame at once, without a prompt: `started` puts the item (running) in the
cache, the badge and the panel (no notice); `finished` updates it and appends one chat notice,
`✓` for `done` or `✗` for `failed`/`stopped`/`unknown`,
with the display id and a one-row preview of the redacted title, never the log. Single-click the notice or press Ctrl+O for the latest expandable entry to view the full redacted command; Esc closes it (only for a shell process or a `/bg`
task: `/subagent` and `task` workers keep the serve's own richer notice — `⑂ subagent … 完成：…`
summary, `⑂ 后台 … 完成 · … /resume …` — as the single line, so a completion never prints two). A `finished` frame for an item not
seen live (old-history replay) updates the cache/history quietly, and a repeated `finished` frame
for the same uid adds no second notice and never re-marks a row already read. Whether a live
finish is unread is serve's call, not the TUI's (`background::finish_needs_attention`): only a
failure (`✗`), or an unhandled `notify` completion of a process/`bg` item, is marked unread in
persisted coordination (`background-state.json`) before the frame goes out, and the frame's item
carries that same `unread` answer — a done `continue` result (folded into the model's next
turn), a `/subagent`/`task` worker (its summary is written back into the session) and a stop go
straight to History with `unread: false`. The TUI takes the frame's `unread` as given (never
dropping a persisted marker the cache already holds), shows an unread row in 新的完成, counts it
in the input rule's `BG` label — `BG ▶2 · ✗1 · ✓1`: running tasks everywhere, then this
directory's unread failures (`✗`) and unhandled `notify` completions (`✓`), whichever are
non-zero, joined by `·` (foldable `continue` results are left to the `⏳` status line) — and
`background_list`/`background_show` carry `unread: true` too, so a
TUI cache refresh (`d`, `/tasks`, a new `/bg`) and a serve/TUI restart keep the marker.
Unread changes only on such a live finish and on an explicit `background_mark_read` (the row's
已读 / `r`, which clears the cache and the badge at once and both the memory marker and the file).
Old history (a restart) is never marked unread by serve. `pendingReconcile` is true when the item's `onComplete` is
`continue`, i.e. the model channel still owes the item its reconciliation; the reconciliation
runs as serve's `background_reconcile` (the TUI, the ACP adapter and the desktop window send
it automatically at their safe boundaries — after the user's first prompt in this serve with no
turn or queued prompt; TUI additionally idle with empty input/images and no modal/picker/popup/
permission/unanswered `?choice`/manager, ACP idle between prompts with no pending permission ask
or load/spawn, desktop connected idle with empty draft/images and no permission dialog/picker/
choice panel/queue — batching live `continue` finishes and showing one mutable status line
`⟳ 正在处理 N 项后台结果…` → `✓ 后台结果已处理 · 仍在运行 M 项` in the TUI, a notice extension in
ACP, and a notice line in the desktop chat). The badge, the panel and the notice never wait for
it; other clients can send the same command themselves when ready. Accepting a
discussion is an ordinary `prompt`, not a `discuss off`
command, so its successful hand-back first emits a `notice` with `discuss: false` and the restored
`mode`, `model`, `effort` and `efforts`; clients leave read-only and clear the discussion badge before
the implementation turn starts. A `steered` frame's `text` is the new sentence alone: the turn
keeps the work already done, and that sentence is the next user message. `steer` stops the
running model call so the sentence is handled now.

A `stream` frame's `event.type` is `text`, `thinking`, `tool_call_start`, `tool_call_delta` or
`reset`. `reset` (carrying `reason`) says the request is being sent again after the model had
already begun answering — `transport::stream` emits it for a transient error that lands mid-stream
on `hub.tknet.ai` / `hub.ruaara.com` (or any model whose `models.json` row sets
`"retryMidStream": true`). Whatever that attempt showed is void: a client drops the text and
thinking it has buffered and the tool rows whose call never ran, then shows the retry's answer on
its own. A model spec's `retryMidStream` bool overrides the host check either way.

A model that writes its reasoning inside the `content` field wrapped in XML think tags
(`<think>…</think>`, or `<thinking>…</thinking>`) is split before the events are emitted: the text
inside the tags goes out as `thinking` deltas (shown collapsed like any reasoning) and the tags
themselves never reach the reply — the tags may be cut across deltas, and a stray closing tag with
no opener is dropped. The folded message carries the reasoning as a `thinking` block and the
answer as `text`, so history is clean too. Already-persisted messages are not rewritten, but a
`history` reply splits an old `text` block the same way: the reasoning goes out as its own
`{"kind":"thinking","text":…}` item ahead of the clean `{"kind":"assistant","text":…}` item,
`transcript` prefixes it with `(thinking):`, and `session_preview` previews the answer. A TUI
resuming such a session shows the reasoning as the collapsed `🤖` block instead of the tags.

Commands (stdin): `prompt` (may carry `oneShotModel` — a model id or a `groups` name — to run that one round on it; the notice names the resolved id, `hello` carries `lastOneShotModel`, and the turn's `model` is the session model again; optional `display` is the short text session history replays instead of `text`; optional `choiceQuestion` marks `text` as the answer to a `?choice`, so the model receives the question and answer together while the option list stays out of the conversation), `btw`, `solo` (a side question with NO context: the request carries only the user's text — no history, no system prompt, no tools — streamed back as `btw_stream` frames and not written to the session), `solo_sys` (the same with the system prompt, still no history or tools), `interrupt`, `shutdown` (may carry `discard`: `trash` moves the session file to the recycle bin, `purge` deletes it together with its `snapshots/<id>/` checkpoints and `goal/<id>.json` — applied after the session is closed and its lock released; `/exit --discard` / `/exit --purge` send it), `permission`, `secret_answer`, `models`, `set_language`,
`set_model`, `set_mode`, `set_plan`, `discuss` (`on`, plus `text` — with a topic following it, a configured id or group, a suggested `fast`/`smart` group, or a provider/model-shaped first word is treated as a selector and validated — or `model`; the reply carries `topic`, the words to submit with the selector removed, plus `model`, `modelBefore`/`modelBack` and `modeBefore`), `set_effort`, `set_theme`, `set_mouse`,
`set_clipboard`,
`set_ascii`, `set_animations`, `set_bubble`, `set_bubble_fill`, `set_statusline`,
`set_autocompact`, `set_nvim_viewer`, `set_snapshot_ask`, `set_trust`, `cd`, `cwd`, `cwds`, `pwd`,
`budget` (bare: the lines and what the session has spent, in CNY; `value` as a number sets the pause line and `hard on|off` the headless behavior), `cache` (the prompt-cache hit-rate curve over the recent requests, the totals, and the verdict), `shell`, `rewind`/`undo`/`redo`, `fork`/`branch`/`tree`, `send`, `handoff` (alias `share`) /
`takeover`, `handoff_list`, `handoff_cancel`, `autorun`, `flow`, `find`, `export`, `transcript`,
`rename`, `recap`, `cleanup_plan` (the `/storage` dry run: `categories` — `empty`, `trash`, `snapshots`, `locks`, `goals` — each with `count`, `bytes` and up to 20 `items`, plus `count`, `bytes`, `trashRetentionDays`), `cleanup_run` (`categories`: a list of bucket ids or `["all"]`; replies `removed` per bucket with `count`/`bytes`, plus totals), `sessions` (the manager's list: `limit`, `offset`, `idleDays`, `sinceDays`, `state` = `live`/`closed`/`archived`/`pinned`/`trash` (the recycle bin), `cwdFilter`, `branchFilter`, `modelFilter`, `tagFilter`, `search`, `sort` = `created`/`activity`/`messages`/`cost`/`size`, `includeArchived`; rows carry `idleDays`, `lastActivityAt`, `tokens`, `costUsd`, `costKnown`, `pinned`, `archived`, `tags`, `live`, `hasGoal`, `size`, `health`; replies with `total`/`limit`/`offset`), `session_detail` (the detail pane: row plus `models`, `usageByModel`, `forkOf`, `parent`, `model`, `snapshots`, `goalText`, `lockPid`, `path`), `session_pin` (`pinned`), `session_tags` (`tags`, at most 16 of up to 24 chars), `session_archive` (`archived`), `session_trash` (`sessions`: ids moved to the recycle bin), `session_restore` (an id back from the trash, or bare: undo the last trash/archive), `session_undo` (undo the last trash/archive), `session_purge` (`sessions`, `fromTrash`; live ids always pass the guard rails), `sessions_bulk` (`action` = `trash` | `archive` | `unarchive` | `purge`, the list filters as above, `dryRun` default true, `keepLatest` default true; never the current session, a live one, a pinned one, one with a goal, or the newest per cwd), `sessions_rebuild` (throw the index away and rescan), `history`, `save_skill`, `queue`, `review`, `flow_review`,
`security_review`, `goal`, `loop`, `bg`, `tasks`, `stop_task`, `subtask`, `supplement`, `steer`,
`background_list` (every Background Center item — live shell processes, `bgresults` history, the `bg`/subagent task registry, persisted `task` worker sessions — one entry per `uid`, with `running` and `unread` counts; `allDirs: true` widens the read to every directory — and is the only one that assembles the whole catalog: show, mark-read and stop resolve just the one `uid`), `background_show` (one item by `uid` plus a bounded, redacted log tail in `log`: at most the last 40 lines from at most the last 64 KB of the item's own log; a shell process's tail is its own `bgresults` output, never the shared per-directory history file), `background_mark_read` (`uid`, or every unread item when omitted; saved before replying, and a save failure leaves the marker in memory too), `background_stop` (one item by `uid`; a finished process or a task worker is a no-op that returns its status, a running process no longer in the live book says it is no longer live, a reused pid is never killed),
`background_reconcile` (the model channel's Background Center request, never immediate; optional `uids` restricts the batch, absent = every finished `continue` item not yet handled in this serve's cwd; replies `{started: false, reason}` — `"notify-only"` (no eligible `continue` item; nothing marked), `"busy"` (a turn in flight, queued prompts or the agent busy; if a user prompt was dispatched first it wins and the batch rides that prompt, if the reconcile claimed first the prompt queues behind it with no duplicate batch), `"restart"` (no prompt yet since this serve started: a restart never starts an automatic turn), `"unavailable"` — or `{started: true, batch: [uids], count}` after claiming under the flow lock and sending ONE normal prompt job on the worker lane whose text is the enumerated batch — each item's command/prompt, status, timestamps, bounded redacted result tail and how to open the full log — asking for a proactive summary of success, failure or partial completion, evidence, remaining work and next steps, reserving `…` for internal noise or already reported outcomes; that turn's user message is `display: "后台结果处理"`, `displayKind: "background"` (a muted system notice, not a user bubble: `history` items carry `displayKind`), `auto: true`, `reconcile: [uids]`. With `waitForOutcome: true` (what the TUI, ACP adapter and desktop window send) the immediate `started: true` reply is withheld; the same request id receives one final result when the turn ends: `{started: true, batch, completed: bool, interrupted: bool}`; `completed` is true only for a successful turn, `interrupted` marks a user abort, and a failed/aborted turn leaves the receipt pending. Receipts are marked handled in `background-state.json` and the `[background results]` watermark advances only when the turn's outcome is recorded as success — an error, abort or hook block leaves them pending for the next offer; a user prompt that claims a batch rides it as the same enumerated harness context before its message (serve no longer appends the legacy `[background results]` note alongside a claimed batch); a queued prompt never releases the running turn's claim).
`worktree_create`/`worktree_list`/`worktree_merge`/`worktree_remove`, `mcp_list`, `mcp_add`,
`plugins_list`, `agents_show`, `agents_set`, `usage`, `stats`, `insights`, `doctor`, `snapshot`,
`debug_zip`, `context`, `config_show`, `permissions_add`/`permissions_list`/`permissions_remove`,
`import`, `init`, `memory`, `remember`, `skills`, `preset_save`/`preset_get`/`preset_list`,
`someday` (`text` lists or adds; `rm <n>` by number; `addText` stores the words verbatim; `removeId` deletes by uuid), `session_preview`, `session_rename`, `session_alias`, `session_resolve`, `trust_status`,
`git_state`, `git_commit`, `git_push`, `hygiene` (every skill/MCP with scope, description, idle age
and token cost), `hygiene_set`, `hygiene_close_all`, `hygiene_open_all` (reopen every closed skill
and MCP server), `hygiene_days` (`days`, a whole number 1–365: set the idle threshold at runtime;
answers with the full hygiene payload), `hygiene_snooze` (`snoozed`, default true: toggle the idle
reminder both ways), `timeline`, `cut_context` (starts the model's context at a user message; the
chat history, JSONL log and files stay), `editlast`, `status`, `version`, `on`, `off`, `true`, `false`.

The per-frame field tables and the per-command result tables are long; the shapes are typed in the
client (`crates/tango-client/src/frame.rs`), emitted in `crates/tango-core/src/serve*.rs`, and
`--format json` one-shot runs and the TUI are working examples of both ends. Commands served
mid-turn (immediately, without waiting for the running turn) are the ones a turn cannot answer:
`interrupt`, `shutdown`, `status`, `queue`, the `set_*` family, `hygiene*`, `cleanup_plan`,
`cleanup_run`, `on`/`off` and `true`/`false`.

### The TUI's key actions

The named actions the TUI's keys resolve to (what `/keymap` shows and rebinds, and what the keymap
config file names): `send` (send the box as it is, in Vim mode too; queues while a turn runs),
`newline` (Shift+Enter), `editLast`, `expandTools`, `interrupt`, `clearInput`, `scrollUp`,
`scrollDown`, `pageUp`, `pageDown`, `promptPrev`, `promptNext`, `foldTurn`, `foldRun` and
`stash` (Ctrl+S: push a non-empty draft onto the session-local stack; with an empty box, pop the
newest one. Each entry keeps its cursor, collapsed pastes and image chips; the stack is not persisted).
Plain ↑/↓ in the input box walk the
sent history — prompts and sent slash commands alike (left out: exits and context resets
`/exit` `/quit` `:q` `/exit-purge` `/purge` `/clear` `/restart` `/help` `/?`, and usage errors that change nothing —
a bare `/model`, `/effort`, `/smart`, `/fast`, `/lastmodel`); the unsent draft is stashed and
returns with ↓ past the newest.

After each assistant reply the chat shows a `[Copy]` button under it. A click copies that
reply's original text to the clipboard (the same path as `/clipboard`) and confirms with a
toast centred on the screen for two seconds (above dialogs and scrims). A reply that was only reasoning has no button. `/copy` still copies the last or
Nth-last reply.

### The session manager (the `/resume` panel and `tango sessions`)

The panel is served by the `sessions` command on the index (`~/.tango/sessions/.index.json`,
a cache rebuilt on demand) and the overlay marks (`sessions/overlay.json`). Keys are Ctrl
combos so typing still filters: `ctrl+l` idle threshold, `ctrl+f` state, `ctrl+s` sort,
`ctrl+v` detail, `ctrl+d` archive, `ctrl+k` pin, `ctrl+t` edit tags (space/comma separated in the query line; Enter saves, empty clears), `ctrl+y` copy id, `ctrl+x` recycle bin,
`ctrl+e` permanent delete (two presses), `ctrl+u` restore from the bin, `ctrl+g` bulk (dry
run, then confirm), `ctrl+z` undo, `ctrl+a` all projects, `ctrl+b` this branch, `ctrl+r`
rename, `space` preview, `enter` switch. The scope is spelled out on the search line: the
first chip is `dir <path>` (the serve cwd, home shortened to `~`, long paths cut to their
tail) or, once `ctrl+a` lifts it, `all projects`; `ctrl+b` adds a `branch <name>` chip (or
`branch none (not a git repo)`), so the filtered directory and branch are always named
rather than implied by "this project". Idle means the newest `ts` in the log (a rename adds
a meta line with no `ts` and does not count). A bulk trim never touches the current session,
a live one, a pinned one, one with a goal, or the newest session of each project.
The `/resume` panel takes 80% of the terminal height; its preview (`space`) and detail
(`ctrl+v`) panes always use the built-in read-only viewer — they never launch Neovim, whatever
`nvimViewer` is set to (that setting still applies to `/transcript`, `/diff` and file views).
`/storage` opens the storage cleanup manager on the same data (empty sessions, expired
recycle bin, orphan snapshots/locks/goals; the list is the dry run, Enter cleans the picked
row). From the shell: `tango sessions cleanup [--apply] [bucket…|all]`, `tango sessions list`, `tango sessions gc --idle 7d [--dry-run | --trash |
--purge --yes] [--no-keep-latest]`, `tango sessions trash <id…>`, `tango sessions restore
--last | <id>`, `tango sessions purge --trash <id…> | --expired [--days N]`; the trash holds
moved files under `sessions/.trash/` with a manifest (`manifest.json`) that undo replays.
Trashed sessions are kept for `trashRetentionDays` (default 30 days; 0 = forever) and are
removed for good after that by the background cleanup that runs when a session opens; the
expired ids leave their trash ops, so undo never promises a file that is already gone.

### The command list

The full command list the TUI offers (kept in step with `SLASH` in `tui/src/app/commands.rs` and `run_slash` in `tui/src/app/slash.rs`, `/help` and
the handbook's reference by a cargo test):

TUI commands: `/model`, `/smart`, `/fast`, `/lastmodel`, `/language`, `/agents`, `/resume`, `/back`, `/forward`, `/new`, `/restart`, `/rename`, `/alias`, `/someday`, `/login`, `/logout`, `/send`, `/mode`, `/auto`, `/plan`, `/goal`,
`/loop`, `/effort`, `/flow`, `/review`, `/security-review`, `/commit-push`, `/commit-push-test`, `/test`, `/commit-pr`, `/bg`, `/tasks`, `/stop`, `/subagent`,
`/worktree`, `/mcp`, `/plugins`, `/vim`, `/nvim`, `/editor`, `/multiline`, `/btw`, `/solo`, `/solo-sys`, `/cut`, `/diff`, `/todo`, `/cache`, `/budget`, `/sessions`, `/interrupt`, `/discuss`, `/editlast`, `/bubble`, `/bubble-fill`,
`/focus`, `/density`, `/mouse`, `/animations`, `/ascii`, `/clipboard`, `/theme`, `/compact`, `/autocompact`, `/skill`, `/skills`,
`/memory`, `/remember`, `/cost`, `/usage`, `/stats`, `/insights`, `/context`, `/queue`, `/problems`, `/history`,
`/timestamps`, `/statusline`, `/preset`, `/permissions`, `/secret`, `/import`, `/cd`, `/pwd`, `/add_dir`,
`/config`, `/trust`, `/keymap`, `/init`, `/doctor`, `/snapshot`, `/debug-zip`, `/status`, `/version`, `/commit`, `/next`, `/clear`, `/rewind`, `/undo`,
`/redo`, `/fork`, `/share`, `/orch`, `/autorun`, `/hygiene`, `/storage`, `/takeover`, `/branch`, `/tree`, `/find`, `/export`, `/transcript`, `/copy`, `/recap`
(aliases the same handler accepts: `/handoff` for `/share`, `/name` for `/rename`, `/quit` for `/exit`, `/exit-purge` and `/purge` for `/exit --purge`, `/subtask` for `/subagent`, `/feedback` and `/save-as-skill` for `/debug-zip` and `/skill`),
`/help`, `/exit` (with `--discard` the session goes to the recycle bin on the way out, `--purge`
deletes it for good along with its snapshots and goal file; `/exit-purge` and `/purge` are the
same as `/exit --purge`; both are the `shutdown` frame's `discard` field; `:q` is the same command).
Before purging, a local check with no model call blocks when work would be lost — a running turn,
queued prompts, uncommitted files, commits not pushed to the tracking branch, or commits not
merged into the default branch — printing every reason and leaving the session open; add
`--force` (`/purge --force`, `/exit-purge --force`, `/exit --purge --force`) to skip that check.

### Lookup limits

A local Chinese/English classifier recognizes short Git, file and process inventories, not
all questions. Mixed or unrecognized requests keep the ordinary turn policy. Recognized
lookups skip the flow judge and plan. They have a 45-second cooperative interrupt, at most
three model rounds and a requested output cap of 1024 tokens per request (or the model's
lower cap). Provider and tool cancellation is cooperative. The earlier foreground command
deadline still wins. A single admitted lookup exhausts the tool budget; later requests omit
tools and unexpected calls get an error result without execution. The only shell forms are
simple inventory commands (including bounded Git log and status, branch and worktree lists),
up to four joined with `&&` or `;`. No background jobs. Existing permissions and hooks
still apply. This is an effort guard, not an OS sandbox.

Within one model batch, successful equivalent inventory probes and identical read, ls,
find, grep or diff requests refer back to the first result. An error or any executed call
outside that set clears the snapshot. There is no reuse between batches or prompts.
See [release workflow](release-workflow.md) for standard build, install and version checks.

## Config

All user state lives in `~/.tango/` (override with `TANGO_HOME`):

| file                     | purpose                                                                                                                                                  |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config.json`            | default model (`/model <id>` writes it); `feishuWebhook` for notify/tasks; `theme`: `dark` (default), `light`, or `auto` from the terminal's background (OSC 11, then `COLORFGBG`) |
| `env`                    | API keys and other variables as `KEY=VALUE` lines (chmod 600), e.g. `TKNET_API_KEY=…`; read whenever a key is resolved and again whenever the file changed, so an edited key reaches a running tango, its child runs and the task workers without a restart. A `.env` in the current project folder takes precedence over this file, and the file beats a variable you exported yourself. The bash tool, hooks and MCP servers get the layered values too, with `TANGO_ENV_FROM_FILE` listing them so a child tango trusts the files, not that copy |
| `models.json`            | your own model specs; an id here replaces a built-in preset or adds a new id, but a keyed gateway's live `/models` row with the same id replaces your row whole (the file itself is never edited). `efforts` names the reasoning levels `/effort` may take. A running tango rereads this file when you type `/model` |
| `tasks.json`             | scheduled tasks (`tango task add`)                                                                                                                       |
| `templates.json`         | `/preset` prompt templates (`{ name: text }`). An old `presets.json` with that shape is moved here the next time a template is read |
| `gateway-catalog.json`   | the last `/models` id list per gateway. When present, that list is what `/model` shows for the source |
| `task-runs.json`         | when each scheduled task last ran (`{ [name]: { ts, ok, timedOut } }`; older records omit `timedOut`), written by every run; `tango task list` reads it |
| `AGENTS.md`              | global instructions appended to the system prompt. Project ones are read from cwd up to `/`; an `AGENTS.override.md` replaces the `AGENTS.md` of its own directory |
| `skills/<name>/SKILL.md` | global skills (project-level: `<cwd>/.tango/skills/`)                                                                                                    |
| `sessions/*.jsonl`       | append-only sessions, one line per entry                                                                                                                 |
| `trusted.json`           | your trust decision per project (keyed by the main checkout), see below                                                                                  |
| `tasks-bg.json`          | the `bg`/subagent task registry (the Background Center's `Bg`/`Subagent` rows: pid, worktree, log file, status)                                          |
| `bg-results/<key>.jsonl` | what became of each finished shell background process, keyed by its directory; the last 200 per directory, each with the last 40 lines of output            |
| `bg-logs/`               | logs of `bg`/subagent serve children                                                                                                                     |
| `background-state.json`  | Background Center coordination per uid: `unread`, `handledAt`, `policy`; written owner-only, merged per uid/field, a corrupt file backed up to `.corrupt` |

`config.json` is created readable by its owner only (mode `600`), since it can hold
`feishuWebhook`; a file that already exists keeps the mode its owner gave it.

### `config.json` keys

Every key the core reads, what it does and what sets it:

| key | what it does | set by |
| --- | --- | --- |
| `model` | default model id | `/model <id>` |
| `lastOneShotModel` | the model id used by the last one-shot prompt switch (`/model <id> <prompt>`, `/smart`, `/fast`), read by `/lastmodel`; written without touching `model` | automatic (one-shot prompt) |
| `groups` | named ordered model lists for failover (a role, `model`, `/model` or `-m` may name one). `/model ` always offers the suggested names `fast` and `smart`; until `groups` defines one it comes back in the `models` reply under `groupsMissing`, and choosing it keeps the current model: the failed reply carries the explanation as `data.help` (the TUI shows it as a panel on the input box, Esc to close; the desktop window as a line in its chat). A model that rereads one file region five times is skipped for the process and the next member continues. The repeats are left out of later requests even when the model stays (a pinned model continues once; a second run stops the turn) | edit |
| `roles` | models for `driver`, `subagent`, `longContext`, `plan` (an id, a group, or an array) | `/agents` |
| `efforts` | reasoning level remembered per model id, restored on start so `/restart` keeps it in force | `/effort <level>` |
| `feishuWebhook` | Feishu/Lark bot webhook for `notify` and scheduled tasks (global file only) | edit |
| `theme` | `dark`, `light` or `auto` (terminal background via OSC 11, then `COLORFGBG`). Inline list-row buttons (`[并入]` `[改]` `[删]` `[执行]` `[填入]`) draw as bold accent-coloured text in both themes, never a filled white block — only the status bar's badges keep a filled background | `/theme` |
| `language` | the TUI's own text: `zh`, `en`, or `auto` | `/language` |
| `mouse` | mouse capture; `false` keeps native selection (default `true`) | `/mouse` |
| `animations` | busy-rule, thinking and splash motion (default `true`) | `/animations` |
| `clipboard` | copy path: `auto`, `osc52` or `native` | `/clipboard` |
| `ascii` | draw emoji as ASCII for terminals without an emoji font | `/ascii` |
| `bubbleFill` | tint the user bubble's background | `/bubble-fill` |
| `bubble` | user messages as right-aligned bubbles (default `true`) | `/bubble` |
| `hygieneDays` | days without use before a skill/MCP is flagged by `/hygiene` (default 14); ←→ on the manager's 闲置阈值 row steps it (7/14/30/60/90) | `/hygiene` |
| `trashRetentionDays` | days a session moved to the recycle bin (`~/.tango/sessions/.trash/`) is kept before it is deleted for good (default 30; 0 = keep forever). Checked in the background when a session opens, and on demand with `tango sessions purge --expired [--days N]` | edit |
| `hygieneSnooze` | stop the idle context-hygiene reminder; the manager's 自动提醒 row toggles it both ways | `/hygiene` |
| `disabledSkills` | skills kept out of the system prompt by `/hygiene` (reversible) | `/hygiene` |
| `lspDiagnostics` | the problems badge in the status bar fed by language servers | `/config` |
| `redactSecrets` | secret redaction in tool output (default on) | edit |
| `checkpoint` | git checkpoints before writes (time travel) | edit |
| `warming` | idle keep-alives that keep the provider's prompt cache warm. They ride the **session model** on purpose: the cache being kept is that model's, so a cheap-end keep-alive would warm a cache no round hits | edit |
| `escalationNudge` | the once-per-round 上交提醒 after repeated tool failures (default on; `false` keeps the transcript free of it) | edit |
| `predictNext` | show Likely next replies after a turn, derived locally from the assistant's final message by rules only — no model or judge request and no fallback (default on; `false` turns it off). A closing suggestion pins **Go ahead with your suggestion**, offers and clear next steps become rows, explicit multi-branch questions show every branch as a full sendable reply, and explicit `?choice` blocks get no additions | edit |
| `discussModel` | the model a discussion runs on when `/discuss` names none: a model id or a group name. Missing or blank means the session's current model talks. An unresolvable value is refused with a message, never substituted silently; the model the discussion interrupted comes back when it ends | `/discuss` |
| `snapshotAsk` | ask once per launch whether to prune stale snapshots | `/snapshot` |
| `autoRun` | autorun policy for handoffs: `auto`/`ask`/`off` | `/autorun` |
| `autoRunMaxDepth`, `autoRunPerHour` | autorun limits | edit |
| `subAgents` | named sub-agents for the `task` tool | edit |
| `reasonerTimeoutSeconds` | a foreground `reasoner` may not hold the parent turn forever: after this many seconds a wedged model call is cancelled and the parent gets a tool error and continues; only usage received by the deadline is charged — a late finisher is charged nothing and never delivered to the parent. Default 120; only a positive number is honored (zero, negative or non-numeric values fall back to the default) | edit |
| `subagentTimeoutSeconds` | same bound for every other **foreground** `task` sub-agent (`explore`, `general`, …): no report within this many seconds cancels the child and returns a tool error to the parent turn. The parent turn's remaining `waitGuard.turnMinutes` deadline caps this further. Detached `background: true` tasks are not affected. Default 1800 (30 min); only a positive number is honored | edit |
| `mcpServers` | MCP servers (trust-gated in project files) | edit, `/mcp add` |
| `hooks` | lifecycle hooks (trust-gated in project files) | edit |
| `permissions` | `{ "allow": [rules] }` (trust-gated in project files) | `/permissions add global` |
| `extraDirs` | extra writable directories (trust-gated in project files) | `/add_dir` |
| `gatewayHidden`, `gatewayShown` | force gateway model ids out of / back into the picker | edit |
| `budget` | the session's cost gate, in CNY (the currency the bill is paid in). A number is the **pause line** and the warn line becomes half of it; an object sets them individually: `{"warnCny": 50, "pauseCny": 100, "perCallCny": 2, "hard": false}`. A line of 0 turns that line off. Past the warn line the session says what it spent, once; past the pause line the turn stops and asks — compact, switch model, continue anyway, or stop. Headless runs (`tango task`, `--format json`, a pipe) warn and continue unless `hard` is true. `--budget <CNY>` overrides it for one run | `/budget`, edit |
| `cnyRate` | USD→CNY for every amount shown. Default 6.66; a value that is not a positive number falls back to it | edit |
| `costCompactCny` | compact on money, not only on window fill: a session past this many CNY that still carries more than 100K tokens compacts, and the entry records `trigger: "cost"` so the reason survives in the session file. Default 20; 0 turns the money trigger off (the window rule is unaffected) | edit |
| `maxTurns` | Model→tool rounds per prompt (1–500; default 64). CLI and serve apply the same resolved limit independently to the parent and each foreground or background `task` worker. `--max-tool-rounds <n>` overrides it for one run. 主会话与子代理分别计数，重启后生效。 | edit |

`apiKey` is either an environment variable name or the key itself. A value made only of uppercase
letters, digits and underscores (`"DEEPSEEK_API_KEY"`) is read from that variable; anything else is
used as the literal key — unless it is **neither**: too short, or holding characters no key uses, to
fail every request the session makes and leave the model looking broken. `tango` then refuses the
whole `models.json` by name. Nothing is inferred.
The variable is looked up in the project folder's `.env` first, then `~/.tango/env`, then the
process environment, each time a request is made; a changed file is read again, so fixing a key
there takes effect on the next turn.

### Project config and trust

A project can carry `.tango/config.json`. `permissions`, `hooks`, `mcpServers` and `extraDirs`
from it are inert until you trust the project once (`/trust`); the decision is per main checkout
in `~/.tango/trusted.json`. Single values merge nearest-layer-wins; `permissions.allow`,
`extraDirs` and each hook event's list add up across layers; `mcpServers`, `roles`, `keys` and
`groups` merge by name.

## Tools

The built-in tools, by name (their schemas are in `crates/tango-core/src/tool_schemas.json`; the
handbook's workflows are where they show up day to day):

`read`, `write`, `edit`, `bash`, `grep`, `find`, `ls`, `web_search`, `web_fetch`, `office_read`,
`office_write`, `notify`, `diff`, `session_search`, `process_logs`, `process_stop`, `process_list`,
`schedule_list`, `schedule_create`, `schedule_remove`, `lsp`, `ask_secret`.

`ask_secret` asks the person to type a secret (an API key or token) into a masked prompt in the
TUI and saves it to `~/.tango/env` under the given variable name: letters, digits and `_` only,
e.g. `LOCAL_192_168_1_20_11434_API_KEY`. Only the variable name comes back — the value is never
echoed, put in a tool result, the transcript, the session file or the model context. It needs an
interactive TUI client; without one (one-shot CLI, ACP, sub-agents) it fails and the person has to
run `/secret <VAR>` or write the line themselves. The value can then be referenced by its
variable name as `apiKey` in `~/.tango/models.json` or `~/.tango/local-models.json`.

## Environment variables

The ones tango reads (beyond the model keys above):

| variable | what it does |
| --- | --- |
| `TANGO_HOME` | another tango home than `~/.tango` |
| `TANGO_BIN` | the serve binary the TUI spawns, and the command a task worker is started with (default: this binary; the standalone `tango-serve` face uses `tango`) |
| `TANGO_SCHEDULED_TASK_NAME`, `TANGO_SCHEDULED_SESSION_ID` | Foreground and background Bash commands from `tango task run`, including those of its sub-agents, carry the task name and the scheduling agent’s session ID. Both `swarm pause` and `rpc swarm.pause` use them to record `source: scheduled-task` and `requestedBy: task:<name>`. These are labels, not credentials. |
| `TANGO_TASK_LOCK_FD` | set by the scheduler on a task worker it started: the inherited descriptor that holds `~/.tango/locks/task-leader.lock` for the whole run |
| `TANGO_TUI` | another TUI binary for an interactive launch |
| `TANGO_RESUME`, `TANGO_MODE`, `TANGO_MODEL` | what a respawned serve opens (see "Serve protocol") |
| `TANGO_PICK_SESSION` | set by a bare `tango -r`: the TUI opens the session picker |
| `TANGO_NO_UPDATE_CHECK` | any value but `0`: the desktop window never asks GitHub whether a newer release exists |
| `TANGO_LANGUAGE` | this run's interface language, set by `tango --language` |
| `TANGO_PLAN` | `/plan on` carried across `/restart` (`1`/`on`/`true`/`yes` keeps plan mode on; anything else is off) |
| `TANGO_GATEWAYS_JSON` | replace the three built-in gateway sources |
| `TANGO_LAUNCH_NOTICE` | a notice the launcher hands the TUI |
| `TANGO_KITTY_KEYS` | the Kitty keyboard protocol switch the terminal reports |
| `TANGO_ENV_FROM_FILE` | names the variables tango itself took from the project `.env` or `~/.tango/env` (the child runs trust the files, not a copy of it) |
| `TKNET_API_KEY`, `HUB_TKNET_API_KEY`, `HUB_RUAARA_API_KEY` | the three gateway keys (see "Model presets") |
| `KIMI_CODE_API_KEY` | Kimi Code live catalog (`kimi-code/…` from `https://api.kimi.com/coding/v1/models`) |
| `TANGO_VERSION`, `TANGO_INSTALL_DIR`, `TANGO_RELEASES_URL`, `TANGO_NO_SHA`, `GITHUB_TOKEN` | the installers (README, "Install") |
| `COLORFGBG`, `COLORTERM` | terminal background / colour capability detection (`/theme auto`, truecolor) |
| `APPDATA`, `USERPROFILE`, `PATH`, `GOPATH` | Windows paths, the executable search, the Go toolchain (`lsp`) |
| `EDITOR`, `VISUAL` | the external editor `/editor` opens |
| `COLUMNS` | terminal width override for the wrap-aware erase of a discarded partial in a one-shot `tango "<prompt>"` run: a real terminal uses its own size (`TIOCGWINSZ`); `COLUMNS` (a positive integer) applies when stdout is not a terminal; fallback 80 |
| `TMUX`, `TERM` | terminal identification (the TUI's own detection) |

## Observability

The bottom status bar keeps the current model's last completed main request rate visible while
idle or working, for example `42.5 tok/s`. Use `{tps}` in a custom `/statusline`. Custom
statuslines may also use `{swarm}` for the compact active-Swarm summary (running/waiting counts and
the first goal); the default chat status bar shows it only when a local Swarm Runtime root already
has runtime metadata, without auto-starting a daemon. This is reported
output tokens divided by the provider request's elapsed seconds, including time to first token,
not a live estimate. Tool time and earlier failed models are excluded. Quiet calls, planning and
sub-agents do not supply samples. Switching models or sessions clears the rate; a narrow bar may
omit it to preserve higher-priority indicators.

What the status bar shows and what the commands report: `ctx` is the input size of the last model
request (fresh + cache read + cache write tokens; for Anthropic-style endpoints taken from
`message_start` or, when a gateway sends zeros there, `message_delta`; an endpoint that reports no
input count at all gets tango's own estimate of the history). The work text on the rule above the
input says what the turn is doing — `connecting`, `thinking`, `responding`, `calling bash`,
`running bash` (an MCP call reads `running github.create_issue`, a `task` reads
`running sub-agent`), `waiting`, `silent 12s`, `waiting for you`, `retrying 2/3` — and follows
`/language`. `/cost` is this session's spend, `/usage` (`/stats`) aggregates requests and cost by
model and by session across sessions, `/insights` writes an offline HTML report, `/context` breaks
the current context down by part, `/problems` lists language-server diagnostics, `/doctor`
(`tango doctor` in the shell) checks the machine, `/debug-zip` collects a diagnostic bundle.

## Search tools

`grep` (ripgrep-backed: regex, file globs, context lines, case/word flags) and `find` (glob patterns
like `src/**/*.ts`). Both search the working directory, honour `.gitignore`, and cap their output;
for questions about *past* work there is `session_search` (see "Past conversations").

## Web tools

`web_search` (a search engine query, returning titles, URLs and snippets) and `web_fetch` (fetch a
URL and return its readable text; a URL is refused when it resolves to a private address, and a
redirect chain is re-checked at every hop). Pages are converted to markdown-like text; raw fetches
(`raw: true`) skip the conversion. Both are bounded by the parent turn's remaining
`waitGuard.turnMinutes` deadline and an interrupt even when their own network timeout is longer.
The same bound applies to `lsp` and MCP tool calls: the turn stops waiting at its deadline or on
Ctrl+C instead of sitting through a protocol's internal timeout, and reports the abandoned call
as a tool error.

## Sub-agents: the task tool

The `task` tool starts a sub-agent: it gets the prompt, works with a fresh context, and only its
final report comes back — questions and reviews that would flood the main context. Each sub-agent
session records the model it actually ran on (a `{"kind":"model"}` entry in its own log, next to
`meta.parent`), so "did that handoff go up the ladder or stay on `roles.subagent`" is answerable
afterwards and not just inferable from the definition. The built-in
`reviewer` is read-only (no bash, no edits) by contract; `roles` in `config.json` puts sub-agents
(`driver`, `subagent`, `longContext`, `plan`) and `/flow`'s plan call on models of their own, and
`/agents` shows or switches them. A model group name works there too: the sub-agent fails over down
the group like any other call.

In the TUI, clicking a `⚙ task …` row (any wrapped row of it) toggles a framed inline log
window directly beneath that row, keyed by `taskId` so concurrent runs of one agent stay separate.
It opens as a three-content-row strip; the `⤢` button in the frame's top-right corner grows it to
half the terminal's height (capped), `⤡` folds it back, and clicking the row again closes it.
History accumulates from the first `task_progress` frame whether the window is open or closed, and
folding keeps it. The wheel over an open window scrolls only that task's log: scrolling up pauses
tail-following (new lines adjust the offset so the paused view holds still) and scrolling back to
the bottom resumes it; re-opening a window resets it to the tail. The viewport scrolls
through the entire result. Switching sessions clears the logs. ANSI/control sequences are stripped, and every `log` and
`detail` string is scrubbed of known secrets (`[REDACTED <name>]`) on the host before emission.

A configured read-only `reasoner` always runs in the foreground, even with `background:true`.
The next parent model request receives the report as the `task` result, not a launch receipt.
An interrupted, truncated or empty report is not a successful handoff. The normal interrupt and
round cap still apply. Every other agent — read-only (`explore`, a custom read-only role) or
writable (`general`) — can run in the background: the launch returns at once, `task_progress`
frames stream each stage (with `background: true` and the child's `sessionId`, including the
child's public text and retry notifications), the Background Center shows the live stage on the
worker's row and keeps its log, and the final report arrives later as a message. Writable
background agents share the current workspace and the same permission gate as a foreground run,
so avoid overlapping edits unless their work is disjoint; plan and `readonly` modes still allow
only read-only sub-agents. Session totals include completed child input, output, cache reads and cost, without enlarging the parent's context
estimate by the child's tokens. A foreground `reasoner` is also bounded by `reasonerTimeoutSeconds`
(default 120, a positive number): a wedged call is cancelled after that, the parent turn continues
with an error naming the timeout, and only the usage received by the deadline is charged — a late
finisher is charged nothing and never enters the parent's inbox. Every other foreground sub-agent
is bounded the same way by `subagentTimeoutSeconds` (default 1800), and every foreground wait is
also capped by the parent turn's remaining `waitGuard.turnMinutes`; `task_progress` forwards the
child's `retry` events so the live task row names a stalled/retrying provider request. `serve status` reports the same split as the JSON `done` line:
besides the combined `sessionTokens` / `totalCostUsd` it carries `mainUsage`, `subAgentUsage`,
`mainCostUsd` and `subAgentCostUsd`.

**Cost in CNY.** `turn_end`, `hello`, `status`, and the headless `step_finish` and `done` carry the same amounts in
CNY beside the USD ones (`costCny`, `totalCostCny`, `mainCostCny`, `subAgentCostCny`); the
headless `step_finish` also carries `sessionCostCny`/`sessionCostUsd`, so a script sees what the
run has spent so far without adding up the steps. `costPriced` and `cnyRate` ride along. `costUsd` and the `cost` tables stay the accounting unit and are
unchanged; the CNY figures are the conversion at `cnyRate`. `costPriced: false` means the model has
no price table — the UI must show 未定价/unpriced rather than a confident `0.00`, which is
indistinguishable from a plan whose marginal cost really is zero.

### When a round is above its model: the 上交提醒

`escalationNudge` (default on) adds at most one reminder per round. It watches for two failures
of the same call, three consecutive failed calls, or three consecutive matching call/output prefixes
(200 and 240 characters). It also tracks named tests across turns. If `bash` reports `FAIL test_name`
or `FAILED path::test_name` again after a successful `edit` or `write`, intervening reads and changes
to the shell pipeline do not hide the failure. A matching `PASS` or `PASSED` clears it. Only standalone
two-field verdicts count, up to 256 names per round. Commands containing `git checkout`, `git restore`,
`git stash` or `git show HEAD:` are excluded from this test signal as possible negative controls.

The reminder names a configured read-only `reasoner` only if its first non-skipped model differs from
the current one and is in the hard group (`roles.thinking`, else `roles.plan`, else `groups.smart`).
It never sends debugging work to a diff reviewer just because both use the same model. Without a
suitable reasoner, the retest note asks the worker to recheck the cause. A **refused** call
(plan mode, read-only, a declined permission) is not a stumble and does not count — that round needs
authority, not strength. Nothing is switched automatically: the line only says the door is there, so a
run that ignores it behaves exactly as it did before. The measurement behind it: 3 runs of a
cross-file root-cause bug on a cheap model, 0 spontaneous hand-offs, all three truncated at the round
cap, 797,689 tokens spent on the two that never passed (`escalating-a-hard-work` spec, *Measured*).

## The shell behind the `bash` tool

`bash` runs one command per call under `sh` (Unix) or PowerShell (Windows), in the session's cwd,
with a timeout (default 120s, raised up to 600s), the project env loaded (`.env` and friends) and
the `~/.tango/env` values exported. Long-running commands can be backgrounded (`background: true`):
`process_logs`, `process_stop` and `process_list` read and end them; the output a backgrounded run
prints shows up in `process_logs` and in `tango bg`. A backgrounded call may carry `onComplete`
(the bash tool's parameter): `"continue"` (default) offers the result to the model at a safe
boundary; `"notify"` only updates the Background Center (and its ✓/✗ notice), with
`pendingReconcile: false` on its `background` frame. Anything else is refused before any process
starts (`bash: onComplete must be notify or continue`); a foreground call ignores it. A
backgrounded call may also pass `resourceKind` — `"job"` (default), `"service"`, `"watcher"`
or `"persistent"` — and `dependsOn` (process ids such as `p1`); invalid values are refused before
any spawn. On Unix backgrounded commands run under `set -o pipefail`, so `cargo test | tail` keeps
the failing exit status. The serve owns these resources: temporary `service`/`watcher` instances
it started are reclaimed after every dependency/consumer exits plus a 5-minute idle grace, and
only through the process table identity (never PID/command matching); `job` and `persistent` are
never auto-reaped. Services and watchers are shown in the Background Center but excluded from the
`running` work count (reported separately as `resources`). When tango
exits (serve shutdown, a one-shot or a task run ending) it stops every background process it
started: SIGTERM to the whole tree, SIGKILL after 2 s for whatever is still running.

Every command the tool starts — and every hook, background process, `/bg` child, `!cmd`, and
language server or MCP server — runs in its **own session with no controlling terminal**
(`setsid` on Unix, `CREATE_NO_WINDOW` on Windows), with stdin on `/dev/null` and output on pipes. That isolation is what keeps the session
alive: without it a command that does job control (`zsh -ic …`, `ssh`, `less`, `vim`, a pager) can
take the terminal's foreground group for itself, and when it exits the group points at a dead
process group — the TUI's next read of stdin then raises `SIGTTIN`, which stops it, and its shell
reports `suspended (tty input)` with no key pressed. A child that cannot open `/dev/tty` at all
cannot do this. The child still leads its own process group (`pgid == pid`), so the timeout and
interrupt paths keep killing the whole tree (`kill(-pid, …)`), and `tango bg`'s `/stop` still ends
a background child and its descendants. The editor is the deliberate exception: `tcsetpgrp` only
accepts a group in the terminal's own session, so `/nvim` and `/editor` share the session, get
their own process group (a Ctrl+Z there stops the editor alone), and Tango takes the foreground
back when they exit.

## Background processes

Backgrounded `bash` runs and `/bg` work survive a turn ending; `/tasks` opens the Background
Center over all of it (running, unread finished, history) and `/stop <id or uid>` ends a task —
resolved through the same list the Center shows, so command and panel send the same
`background_stop`: an exact uid wins; a display id several rows share stops the uniquely running
row, or nothing at all (the notice points to the panel: select the target row and press `s`) when
that is ambiguous; an id the list has
not cached keeps the `stop_task` registry path. A `task` worker has no stop command — the reply
comes back still running with the note, shown as an informational line (row and badge stay
running), never as a success; a row already finished answers 无需操作. The
Center's keys: `d` toggles all directories (history defaults to the session cwd; running always
shows), `f` cycles all/running/failed, ↑↓ (or a click) pick a row — ↑↓ keeps the selected row in
the window, the wheel scrolls the list window alone, and moving the mouse over rows changes
nothing —, `enter`/`l` open its log
tail, `c` switches to the row's session (`/resume <id>`; `/back` returns; refused with a notice
while a turn runs, so it cannot tear down the running round), `s` stops a running row,
`r` marks an unread row read, `w` opens the row's worktree in the file manager, `esc`/`q` close,
`/` steps aside for the input box. The log/worktree actions are read-only views (会话, the
exception, switches sessions as above); a row
missing its log file, session or worktree says so in a muted notice and sends nothing. A finished
shell background process also shows its `✓`/`✗` chat notice at once (from the live `background`
frame, no prompt needed), in addition to the next-prompt `[background results]` line. The Center itself is driven live by the `background` frame: a started item joins the badge
and the panel at once, a live finish appends one ✓/✗ chat notice (id and
redacted title, never the log) with no prompt and no wait for model reconciliation and becomes
unread only when serve says so (a failure or an unhandled `notify` completion; a done `continue`
result, a subagent/task summary and a stop land in History unread-free) — `/subagent`
and `task` workers instead keep their own richer notice as the single line, so a completion never
prints two; old history
replayed as a finished frame stays quiet (no unread, no notice), and `已读` / `r` clears the row and
the badge at once and sends `background_mark_read` with the uid. A backgrounded `bash` call sets
its own `onComplete`: a dev server started with `{"command": "npm run dev", "background": true,
"onComplete": "notify"}` updates the Center only and never asks the model for a turn; without it
the default is `continue`. The shell command's `onComplete` is recorded on the process row at
start (schema in "The shell behind the `bash` tool"), so its `started` and `finished` frames
carry it. After the fact, `tango bg` in a shell prints what became of background
processes in this directory (`--cwd <dir>` for another, `--all` for every directory,
`--format json` for the stored lines).

## Code navigation: the lsp tool

`lsp` drives the language servers installed on the machine (TypeScript, Python, Rust, Go, C/C++ …)
— definition, references, hover, symbols, implementation, incoming/outgoing calls — instead of
guessing from text. The TUI's problems badge is fed by the same servers (`lspDiagnostics`).
A missing server is named by `/doctor` with its install command.

## Past conversations

`session_search` searches every stored session (newest first) by regex or keywords and returns the
matching session ids, dates, topics and snippets; reading the session file itself gives the full
turn. It is how "did we discuss X last time" works, in Chinese and English both.

## Office files

`office_read` extracts text from PDF, Word (.docx/.doc/.rtf), Excel (.xlsx) and PowerPoint (.pptx)
— headings become `#`, tables become markdown, sheets come as tab-separated rows; `office_write`
creates .docx from markdown-ish text (headings, lists, tables) and .xlsx from tab-separated rows.

## Lean by design (token plans)

A turn's context is assembled to stay lean: AGENTS.md files are read upward from the cwd (one level
per directory, `AGENTS.override.md` replacing), skills are names and descriptions until used, tool
output is capped, and compaction summarises instead of truncating when the window fills. A
context-length rejection compacts and retries the request. `/context`
shows the current breakdown. The point: a token plan lasts, and a long session behaves like a fresh
one.

## Cost control (the budget gate)

Tango can spend real money quickly: on a long session the *same context* goes out with every
request, so the input line of the bill dwarfs everything the model actually "thinks". A real case
on this machine: ¥2,198.47 across two sessions, of which ¥2,131.52 (96.95%) was plain input, and
one request that answered a single `ok` cost ¥1.64 because the history had grown to 182K tokens.
Nothing warned the user; the number showed up on the provider's statement.

Cost control is therefore the harness's job, not the user's discipline:

- **Two lines, in CNY** (the currency the bill is paid in). Past the **warn** line (`warnCny`,
  default ¥50) the session says what it has spent, once, and carries on. Past the **pause** line
  (`pauseCny`, default ¥100) the turn stops and asks, with the numbers in front of the person:
  what the session spent, what this round spent, the model, and the context size and share of the
  window. The four answers are compact-then-continue, switch to a cheaper model, continue anyway
  (never asked again in this session), or stop. `/budget` shows and sets them.
- **Per-call estimate** (`perCallCny`, default ¥2): before a request whose estimated cost is over
  the line, the session says so — the only cheap moment to act is *before* the request goes out.
  The estimate uses the context already in hand, so it costs nothing to make.
- **Free and quota plans bypass the monetary gate while selected.** Their explicit
    `billing: "free"` / `"quota"` marks mean zero marginal cost, so historical metered spend does
    not warn or pause their requests. That history is retained and the normal gate resumes when a
    metered model is selected again. If a free/quota primary fails over to a metered model within
    one request, the fallback's **first** request is gated before it is sent too — the pause names
    that fallback, not the primary that already failed. Headless warning/hard-stop semantics stay
    the same as below.
- **Headless runs warn, they do not block.** `tango task`, `--format json` and piped runs have
  nobody to answer a question, so the pause line only warns there; `"hard": true` (or
  `--budget-hard`) makes it stop instead. An unattended run must not park forever on a dialog.
- **Unpriced is not free.** A metered model with no `cost` table shows 「未定价」/ "unpriced"
  rather than a confident `0.00`, which used to be indistinguishable from a subscription plan whose
  marginal cost really is zero. The gate cannot judge an unpriced model's spend, and says so instead
  of inventing a number. Explicit free/quota plans are different: their zero marginal cost is known,
  not missing price information.
- **Every amount is shown twice**, CNY first: `¥8.22 ($1.23)`. The USD figure stays the accounting
  unit (the `cost` tables are USD per million tokens), so `costUsd` in the frames, the session log
  and the TUI's own numbers keep their meaning; CNY is the conversion at `cnyRate`.

**Cache health (P0-5).** A prompt-cache read is billed at a fraction of fresh input (on the
account behind the incident: ¥0.50/M against ¥10/M). When the hit rate collapses the same tokens
are paid for at full price on every request, and the bill looks like the model working harder.
`/doctor` reports the rate over the recent sessions and, more usefully, **whose fault it is**:

- **Local**: Tango rewrote the front of the request. A cache is a prefix match, so anything that
  changes ahead of the conversation — a timestamp, a dynamic system prompt, tool results injected
  near the top — invalidates everything after it. The tell is that the prefix *changed* between
  requests that then missed.
- **Upstream**: the channel does not serve a cache. The tell is a *stable* prefix with zero reads:
  requests with byte-identical prefixes all reporting `cacheRead: 0`.
- **Partial**: the cache works but covers only a small stretch at the front while the request keeps
  growing — a channel characteristic (a short TTL, partial-prefix caching). A code change here does
  not help; `/compact` or a fresh session does. This is what the incident's sessions actually
  showed: a 37.91% overall read share, with the front cached and the growing tail re-billed.

`/cache` prints the hit-rate curve over the last requests (a sparkline, oldest first, so a cache
that works and then degrades is visible as a shape rather than an average), the totals, and the
same verdict. The diagnosis reads the recorded `usage` of the recent sessions, so it is about the
same numbers the invoice is made of.

**Tool-result trimming (P1-1).** A single tool result larger than 20K tokens (~70K characters) is
trimmed as it enters the conversation: a 4K-character head (the command and its opening) and a
40K-character tail (where build errors and test failures live) are kept, the middle is replaced by
a marker saying how much was dropped and that a narrower command will bring the detail back. Once
a result is in the conversation it is re-sent on every later request, so a 5MB build log is paid
for dozens of times — trimming at the door is the only cheap moment. A result under the cap is
passed through byte for byte.

**Stage handoff (P1-3).** When a stage lands (a commit is among the last tool calls) and the
session is carrying a large, already-expensive context, the session says so once: every later
request re-sends all the earlier stages, which is where the money goes, and `/handoff` writes a
brief so a fresh session can continue from it with a far smaller first request. This is the
measure that would have helped most in the incident: both sessions ran four or more independent
stages in one conversation.

**Model tiering (P1-4).** A round that was entirely read-only lookups, on a model whose price is
at least 5× the configured `groups.fast` head, is told so once, naming the model to switch to. The
cheap end comes from the same resolver the quiet calls use, so the suggestion is a model that
actually exists here; a round that wrote anything, models priced alike, an already-cheap session
and an unpriced session model all stay quiet.

**Merge hint and read-only batching (P1-2).** Three or more read-only calls in one round, at
least two of them `bash`, none of them a build or a test run: said once, because each call is a
full round trip that re-sends the context, so combining lookups of the same kind saves a large
share of the input.

In **read-only mode** that advice is applied automatically: a round whose calls are all small
read-only `bash` lookups (`ls`, `git status`, `wc -l`, …) runs them as ONE call, each output
labeled, and the folded calls answer with a result naming the batch they went into. Exploration is
mostly small lookups, and in a read-only run nobody is watching each one arrive, so batching is
safe and strictly cheaper. It is deliberately narrow — a build, a test run, a write, a compound
command, a pipeline or any non-`bash` tool keeps the round exactly as the model wrote it, and
outside read-only mode nothing is merged at all, because a user may be watching a command's output
as it arrives and that is worth the tokens.

**Where the amounts show up (P0-3).** Four places, all in CNY with USD beside it: the status bar
(the session total while idle, the round's own cost and the total while a round runs), `/cost`
(which also names a sub-agent's share when one has spent something), the end-of-session bill, and
the frames a client reads. A model with no price table reads 「未定价」/"unpriced" in all of them
rather than a confident `0.00` — a zero and an unknown price are different facts.

**The turn and the session (P0-3).** While a round runs, the status bar shows the round's own
cost beside the session total (`本轮 ¥1.50 / 共 ¥19.98`, or `turn ¥1.50 / total ¥19.98`), so the
figure that is growing *now* is visible without subtracting anything. A round that has not spent
yet shows the session total alone — `本轮 ¥0.00` beside it would be noise — and an idle session
keeps the total.

**The bill (P0-3).** A one-shot run prints what it spent to stderr when it finishes (stdout stays
the answer alone, for a pipe): the number of model calls, the four token kinds, the total in CNY,
and the three priciest steps. It is silent when nothing was spent or the model has no price table.
`serve status` and the JSON `done` carry the same amounts, and the TUI's status bar shows the
session total in CNY with USD in parentheses.

**Headless runs warn, they do not block.** `tango task`, `--format json`, a piped run and a
one-shot `tango "…"` have nobody to answer a question, so past the pause line they say what was
spent and carry on. `budget.hard` (or `--budget-hard`) makes them stop instead. An unattended run
that parks on an unanswerable dialog produces nothing at all, which is worse than one that
overspends while nobody is watching.

**Calibrated against this machine's own history.** The defaults were checked against every session
on disk (676 with priced usage), not chosen by feel:

| line | fires in | share of that session's spend already gone (median) | touches |
|---|---:|---:|---:|
| cost-compact ¥20 | 20 sessions | 44.6% | 3.0% of sessions |
| warn ¥50 | 10 sessions | 27.3% | 1.5% |
| pause ¥100 | 7 sessions | 22.6% | 1.0% |
| per-call ¥2 | 4.08% of 48,790 requests | — | — |

The three lines fire *early* — at 22–45% of a session's final spend, not after it — and they touch
1–3% of sessions, so ordinary work never sees them (the median session costs ¥0.03, p90 ¥1.46).
The handoff nudge fires in 70% of sessions that pass ¥20, and in the expensive ones it lands at
2.6–16% of final spend. It stays silent in the two sessions that spent ¥20+ without ever
committing (¥44 in total, 0.8% of the spend) — those were scratch work in a temp directory, where
the spec's own gate ("完成一个可交付阶段") does not apply.

The per-call line is the one worth watching: at ¥2 it flags 4% of requests, and the worst single
request on record estimated ¥8.14. A context of 200K tokens on a ¥10/M model is already over it,
which is the case it exists for.

**Checked against the real bill.** The cost model is verified against the upstream account's own
export (35,761 billed requests, 2026-12-14), not only against its own arithmetic: solving the four
rates from that account's `claude-opus-5-5` data gives the catalogue ¥4 input / ¥20 output /
¥0.20 cache read / ¥5 cache write per million, which the key's 2.5× billing multiplier turns into
the ¥10 / ¥50 / ¥0.50 / ¥12.50 the incident report quotes — and those rates reproduce **1,217 of
1,217** rows on that key with a worst error of 0.000%. Ten of those rows are a permanent test in
`cost.rs`, so if the formula, the cache handling or the unit ever drifts, the test fails with a row
that no longer matches what the provider charged.

One caveat the same data shows: **the same model costs different amounts per channel** (the export
carries multipliers from 0.5× to 5.0× across keys). A price table is therefore only as good as the
channel it describes, which is why a missing table reads 「未定价」 rather than a number the
harness cannot stand behind.

What the gate is *not*: a hard ceiling that kills a turn mid-sentence. It stops at a request
boundary, with the work so far intact, and hands the decision back.

## The chat's protocol markers

A reply is prose plus these markers; the grammar lives in `crates/tango-core/src/markers.rs` so
every face reads them the same way. A block marker is a directive only when it stands alone on its
line — words after it mean the model is talking *about* the marker — and anything inside backticks
is code, never a directive.

| marker | shape | what it does |
|---|---|---|
| `?choice` | marker line, then `\| preview` rows and `1. label` options (a 3-space-indented line annotates the option above it) | the panel the person answers; the picked option or typed answer becomes the next prompt with the question attached (`choiceQuestion`), while the option list itself is never sent back to the model or folded into compaction. Once answered, the TUI keeps a read-only reference card directly above the answer bubble (question, options, muted explanations, answer) in the chat, including after restart/resume; it is display only on the actor side. With a question of its own it also parks a `/todo` row; a bare block parks nothing (its panel title 「Tango 在等你选择」 is UI state, not a task) |
| `?todos` | marker line, then one item per line | every **task-shaped** item is added to `/todo` without per-item confirmation; the chat previews the first five and folds the rest into a clickable line. A line phrased as a question or an offer is skipped, and the skip is announced by count — the list holds things to do |
| `?prune` | marker line, then one **row number** per line | retires those `/todo` rows. Written in reply to `/todo update`, which is the only thing that starts a review; a `?prune` with no review pending is ignored. The TUI applies it (rows are also dropped by `x`, by `/todo rm <n>`, or by `?done` when the note itself was the task) |
| `?suggest` | may sit inline: `?suggest <text>` | a side suggestion parked in `/todo`, acted on per item — unless it is phrased as a question or an offer, which is shown but not recorded. At the end of a turn it takes the choices panel with an 接受/忽略 (Accept/Dismiss) pair; the panel arms itself, so hovering it leaves the pointer where it is (clicks and ↑↓ / numbers still move it) |
| `?done` | closes a line (`?done`, `✓ ?done`, `已补测试 ?done`) | retires the to-do the current turn is working on — judged by the work being finished, not by the Enter that sent it. Accepting a suggestion (Accept on its panel, running its row in `/todo`, or answering it in free text) marks the task as worked too, so the reply's `?done` also closes an identical `/todo` note — the same task parked twice leaves the list once |

`/todo <number> [supplement]` runs a note or suggestion with optional instructions for this run only.
For example, `/todo 2 only test login` leaves the saved note unchanged. A queued note becomes the
`?done` target when dispatched, not when queued. Choice rows still open their panel instead of sending an answer.

The list is fed by **explicit intent only**: the user's own notes, and the markers above — when the
mark names an actual task. A reply ending on a bare question mark records nothing (inferring a task
from trailing punctuation was a guess, and it filled the panel with offers the user never asked to
track), and a `?choice` block with no question of its own records nothing either: its row would read
「Tango 在等你选择」, which describes the interface, not a decision anyone can act on. The panel still
arms from such a block, so the ask stays answerable; the options also remain in the chat.
`is_not_a_task` in `tui/src/app/panels.rs` is the single place that decides the shape, applied to the blocks
too.

A confirmation row ("Go ahead", "Understood — go ahead") is a closing signal, not a reply format: the
ask protocol (`context_ask.txt`) forbids offering one while the turn still has open questions the
user has not answered. In that state the `?choice` may only carry the real candidate answers to the
open question. If the next step is safe and already within the request, the model must do it in the
same turn instead of stopping after a recommendation; if it needs the user's decision, including
accepting a proposal or plan, it ends with a `?choice` block rather than a bare prose question.
`/discuss` follows the same rule — its verbatim confirm row is emitted only when nothing is left
open.

## Permissions rules

`permissions` in `config.json` (global or trusted project) holds `allow` rules that skip the ask
dialog for matching calls; `/permissions add global <rule>` appends one. A rule names a tool and a
shape of its input (e.g. `bash(git status*)`); matching is prefix/glob on the command text. Rules
cannot widen plan mode or readonly mode — those are vetoes, not asks.

## Secrets in tool output

`redactSecrets` (default on) rewrites shapes that look like API keys, tokens and connection strings
in tool output before it enters the session log, so a session file is safe to share or search. The
redaction happens on the way in; the original output goes to the model, the redacted one is what is
stored and replayed.

## Permissions

The permission mode gates every tool call: `ask` (write-effect calls ask), `confirm` (asks with a
one-line preview), `auto` (`-y` / `/mode auto`: tools run without asking), `readonly` (writes and
bash refused). `/mode` switches, Shift+Tab cycles, `/permissions` shows and edits the allow rules.
Handoff autorun (`/autorun`) has its own layer on top: `auto` lets a received handoff run without
asks up to `autoRunMaxDepth` and `autoRunPerHour`.

## Time travel

Every write is checkpointed in git before it happens (`checkpoint` in config). `/rewind` lists the
checkpoints and restores one (code and/or conversation), `/undo` and `/redo` step the conversation
back and forward through abandoned futures, `/fork` continues a point as a new session, `/branch`
cuts a git branch at it. Double-clicking a prompt bubble and picking「回滚到这里」in the「这条消息」
menu rewinds code, conversation and context to before that prompt in one step — a clean rewind
that leaves the input box alone, unlike edit & resend. **「截断此前上下文」** (Cut context before
here) is the lighter move: the model's context starts at that user message, while the chat
history, the JSONL log and the files stay as they are; earlier messages are simply never sent
again. The cut is durable (survives resume) and waits for a running turn to finish if needed.
The session log is append-only: nothing is lost by going back.

## Session warming

`warming` keeps idle sessions' provider prompt caches warm with tiny keep-alive requests, so the
first prompt after a pause is as cheap as one mid-conversation. A warmed session answers fast and
bills the cache-read price.

## Scheduled tasks

`tango task add 新闻摘要 2h 搜集今天的 AI 新闻，写成摘要发飞书 [--mode auto]` stores a task in
`~/.tango/tasks.json`. Any running tango — a TUI window or `tango serve` — runs the tasks whose
interval has passed, electing one process with the leader lock so several windows never double-run
(see "How scheduled tasks run" above). When a task last ran is `~/.tango/task-runs.json`; a run
that has something to show is also its own session (`task-<name>-<time>.jsonl`, visible in
`--sessions`), and goes to the `feishuWebhook` in config as a card. A run whose whole final text
is `…` had nothing to say: no card, no session, only the timestamp. Headless tasks can't answer
prompts, so they default to `readonly` (reads, web, writes files); `--mode auto` also allows
bash. The model manages the same list with `schedule_list`, `schedule_create` and
`schedule_remove`.

A task may set `timeoutMinutes` (a positive number up to 1440) in `tasks.json` or through
`schedule_create`; the CLI writes it with `--timeout 30m` (also hours, days or plain minutes).
Without it the task inherits `waitGuard.turnMinutes` (30 by default; `waitGuard: false` or a zero
turn limit disables that default). The timer starts after agent setup and covers the prompt, not
startup, cleanup or notification delivery. At the deadline the worker requests cancellation of
model calls and foreground tools. It keeps the lock until the call returns, records `ok:false`
and `timedOut:true` in `task-runs.json`, and ends the batch. Remaining tasks stay due for the
next sweep; the timed-out task waits its normal interval. This is cooperative cancellation, not
a forced process kill: an unresponsive tool can still delay the next sweep.

## Skills

A skill is a `SKILL.md` with a description (when to use it) and instructions (how). Global:
`~/.tango/skills/<name>/SKILL.md`; project: `<cwd>/.tango/skills/`. `/skills` lists them, `/skill
<title>` loads one into the current conversation, `/save-as-skill` drafts one from what this
session did, `/init [--force]` writes a project's AGENTS.md, `/hygiene` manages skills and MCP
servers (close/reopen, idle threshold, reminder). In `ask` mode the model asks before installing a skill; `readonly` refuses the install.

## Coding feedback loop

After a `write` or `edit`, the diagnostics checker runs the project's own checker (tsc/pyright/ruff/
go vet/cargo, whichever the project has) and returns the errors in the tool result, so the model
fixes its own mistakes inside the same turn instead of ending a turn broken.

## ACP (editors)

`tango acp` speaks the Agent Client Protocol (ACP v1) on stdin/stdout: Zed and other editors drive
a tango session in their own UI — prompts in, the editor's file system and terminal as the tools'
backdrop, permission requests as the editor's own dialogs. ACP has no retract, so when a
mid-stream `reset` discards a partial (see "Serve protocol"), the adapter starts the retry as a
new message while the discarded partial or an in-progress tool card may remain visible in the client.

## Desktop app (Tauri)

`desktop/` is the same session in a window: Tauri 2, the system WebView, and `tango serve` started
as a child exactly as the TUI starts it — a second client of the serve protocol, not a second
agent. `desktop/package-macos.sh` makes a double-clickable `Tango.app` with the binary as its
sidecar; `desktop/package.sh` is tauri's bundler for the Windows setup exe and MSI and the Linux
`.deb`, `.AppImage` and `.rpm`, each built on its own platform (CI's `desktop-bundle` job). The
frontend is plain ES modules: no bundler, no framework, no npm install.

The rail's 🧩 button embeds the Swarm command center in-window when `swarm.dashboardPort` is
configured and the Runtime `auth.token` exists: `invoke('swarm_dashboard_url')` builds
`http://127.0.0.1:<port>/embed#token=<token>`; the embed page sends the fragment token as Bearer
on API calls. Tauri CSP allows framing only `http://127.0.0.1:*`, and the dashboard's CSP
`frame-ancestors` allows only itself and Tauri origins.

## Swarm Runtime

> Phase 1 progress: M0 foundation is complete; M1 collaboration (schema v2–v3), M2 worktree/integration
> delivery, M3 governance/CLI/TUI controls, the token-authenticated local Web Dashboard and its
> Tauri embedding, worker supervision/sandboxing, secret broker and crash/restore drills are
> implemented in `tango_swarm`.

The Phase 1 foundation is a separate local process, `tango-swarm-runtime` (crate
`crates/tango-swarm`, library `tango_swarm`). It owns a single root directory (`--root`, else
`TANGO_SWARM_HOME`, else `<tango home>/swarm`): an OS file lock (`runtime.lock`/`start.lock`),
`runtime.json` metadata, `auth.token` (0600, 64 hex chars, never rotated on restart),
`db/swarm.db` (SQLite WAL, single writer, versioned migrations), the SHA-256 CAS object store,
`backups/`, `restore/`, `logs/runtime.log`, and `upgrade.json` while an upgrade is pending. IPC
uses a Unix domain socket at `run/r.sock` (or a short `/tmp/tango-swarm-<uid>-<hash12>.sock`
fallback) on macOS/Linux and a named pipe `\\.\pipe\tango-swarm-<hash16>` on Windows.

### CLI

```text
tango-swarm-runtime serve [--root <dir>]
tango-swarm-runtime remote-gateway --root <dir> --node <identity>
tango-swarm-runtime remote-worker --host <alias> --config <path> [--once]
tango-swarm-runtime connect [--root <dir>]
tango-swarm-runtime status [--root <dir>] [--json]
tango-swarm-runtime stop [--root <dir>] [--grace-ms N]
tango-swarm-runtime doctor [--root <dir>] [--json]
tango-swarm-runtime backup create [--root <dir>]
tango-swarm-runtime backup list [--root <dir>] [--json]
tango-swarm-runtime backup verify [--root <dir>] <backupId>
tango-swarm-runtime restore [--root <dir>] --backup <backupId> [--shadow <dir>]
tango-swarm-runtime restore [--root <dir>] --shadow <shadowId> --activate
tango-swarm-runtime upgrade prepare [--root <dir>] --to-version <v>
tango-swarm-runtime upgrade rollback [--root <dir>]
tango-swarm-runtime upgrade status [--root <dir>] [--json]
```

`connect` starts a runtime on demand if needed (connect-or-start) and prints its status. `status`
only connects to an existing runtime. `stop` is idempotent when no runtime is running.
Exit codes: `0` success, `1` general error, `2` usage error, `3` runtime unavailable / failed to
connect or start, `4` verification failed / corrupt data, `75` upgrade prepared and restart
permitted (both `upgrade prepare` and the Runtime's own shutdown exit code).

### Configuration and environment

Configuration lives under the `swarm` object of `~/.tango/config.json` (camelCase keys):

| Key | Default | Constraint |
|---|---|---|
| `idleExitSeconds` | 60 | 0 disables idle exit |
| `backupEveryMinutes` | 60 | 0 disables automatic backups |
| `backupKeep` | 7 | ≥ 1 |
| `maxConnections` | 32 | > 0; excess connections get `BUSY` |
| `maxFrameBytes` | 1048576 | 4096..=16 MiB |
| `upgradeAutoAdopt` | false | When true, an idle Runtime probes `upgradeBinary` (or its replaced executable) for a newer `--version` and prepares adoption on the next idle check |
| `upgradeBinary` | current executable | Optional candidate executable for idle upgrade adoption |
| `upgradeCheckSeconds` | 30 | Interval between idle adoption probes; 0 disables probing |
| `proactiveMessageBudget` | 0 | Maximum proactive proposals per Swarm (0 = unlimited); excess proposals fail with CONFLICT |
| `proactiveReasoningBudgetCny` | 0 | Maximum summed `payload.estimatedCostCny` of proactive proposals per Swarm in CNY (0 = unlimited); over-budget proposals fail with CONFLICT |
| `handshakeTimeoutMs` | 2000 | ≥ 100 |
| `shutdownGraceMs` | 5000 | ≥ 0 |
| `logLevel` | `info` | `error` \| `warn` \| `info` \| `debug` |
| `dashboardPort` | 0 | 0 disables the local command-center dashboard; otherwise bound on `127.0.0.1` |
| `riskPolicy.forbiddenKinds` | `[]` | Action kinds (exact or prefix, e.g. `"email."`) always denied and recorded as `action.denied`, even in autonomous mode |
| `riskPolicy.requireApprovalKinds` | `[]` | Action kinds that always require explicit approval regardless of declared risk/autonomy |
| `globalMaxConcurrency` | 0 | Runtime-wide cap on active task leases across all Swarms (≤ 10000); 0 means unlimited. Global slots are filled by the fair-share maintenance scheduler (least-active Swarm first, then lower spend/older creation); queued tasks emit `task.dispatch_waiting` with the limiting reason |
| `maxRecursionDepth` | 3 | Hard cap on Swarm-of-Swarms delegation depth (0..=16). A child at depth `parent + 1` beyond the cap is rejected regardless of template or Coordinator request |
| `stallTimeoutMs` | 600000 | Lease progress-stall window (10..=86400000 ms). An active lease with renewals/heartbeats but no stage progress emits `task.stalled`, then `task.stalled_escalated` after a second window; real `task.progress` resets the clock and never treats heartbeat as progress |
| `modelProxy` | unset | Default upstream and optional per-Swarm `routes` for native stdio-relay workers: `{url, secretName, model, connectTimeoutMs?, readTimeoutMs?, writeTimeoutMs?, maxResponseBytes?, routes?}`. `url` must be HTTPS or loopback HTTP, `secretName` names a `secret_refs` entry whose `allowedHosts` includes the URL host, and `model` is the provider model id written into requests; defaults 5000/180000/10000 ms and 524288 response bytes (must be below `maxFrameBytes`) |

Environment: `TANGO_SWARM_HOME` sets the root when `--root` is absent; `TANGO_HOME` locates
`config.json` (default `~/.tango`). Invalid configuration refuses startup and names the key.

**Several models in one Runtime.** Create each project without `--launch`, then register a
separate Secret Broker reference per full Swarm ID (`secret.register` with `swarmId` and
`allowedHosts`). Add complete entries under `swarm.modelProxy.routes` (keyed by full Swarm ID)
or `swarm.modelProxy.taskRoutes` (keyed by full task ID, operator-approved carve-out for that task
inside its Swarm) in the Runtime's `config.json`, replacing the illustrative IDs with those returned by `swarm create`. A task route takes precedence over its Swarm route; the worker still only sends its own task ID and cannot choose host, model, secret or price. Both maps use independent complete configs and are bound by the same secret swarm scope/allowedHosts checks. For example:

```json
{"swarm":{"modelProxy":{"routes":{
  "sw-alpha":{"url":"https://a.example/v1/chat/completions","model":"model-a","secretName":"alpha-key","maxConcurrent":1,"inputPriceCnyPerMillionTokens":8.4,"outputPriceCnyPerMillionTokens":42},
  "sw-beta":{"url":"https://b.example/v1/chat/completions","model":"model-b","secretName":"beta-key","maxConcurrent":1,"inputPriceCnyPerMillionTokens":2,"outputPriceCnyPerMillionTokens":10}
}}}}
```

Run `swarm launch <swarmId>` for each. This loads just that explicit route from the daemon's
own file without restarting siblings. Local IPC `model.route {swarmId, taskId?, reload?}` reports the
selected model, host, reference name, `routeScope` (`task`/`swarm`/`default`) and `explicit` flag; with a task ID an operator-approved task route wins over the Swarm route. `reload:true` loads a new explicit entry or verifies the existing one for the selected scope (task or swarm). Changes to an active route (including the legacy default)
require a restart after draining, preserving admission windows and in-flight prices. Revoke
its secret to cut off new access immediately. Only exact IDs
match; no nesting, inheritance, worker-selected upstreams or fallback on authorization failure.
An explicit route requires its own Swarm-scoped reference, not an unscoped one. Without a
legacy default, unmatched projects cannot run model requests. With one, unmatched projects
continue to share it subject to the existing broker checks. Each entry needs its own rates
for metering; omitted rates are **not** inherited.

`swarm.modelProxy.inputPriceCnyPerMillionTokens` and `outputPriceCnyPerMillionTokens`
are nonnegative CNY per million prompt and completion tokens. Both zero (default) leaves the
relay unmetered. With pricing enabled the runtime checks budget before dispatch, reserves for
concurrent requests, and charges reported SSE `usage` (full prompt rate including cached input).
Missing usage fails closed; this is an estimate, not reconciliation with provider invoices.
`swarm.setBudget {swarmId, budgetCny: 0}` removes a root Swarm's cap even after charges have
accrued. `budget.status` reports `remainingCny: -1`; metering and any task/member caps remain.
`swarm.setCostAlert {swarmId, alertCny}` configures a user-owned soft reminder threshold (0 disables). Each time cumulative spend crosses an additional multiple of `alertCny`, `cost.alert` records spend, threshold and used budget fraction with `softReminder: true`, `paused: false`; it never rejects costs or pauses work, including with unlimited budgets. `cost.alert_configured` audits changes. Repetitive blind retries are independently circuit-broken: three consecutive task failures with the same normalized reason record `task.repeated_failure` with occurrence count and evidence preview, pause automatic rework, lower that task's attempt limit to its actual attempt count, and require an explicit `task.retry` (which grants exactly one more attempt without rewriting history).
Structured verification evidence cannot be marked `satisfied` by an agent/reviewer while it carries failed or unverified checks (`verificationChecks[*].passed:false`, `verified/passed/ok:false`, `unverified/blocked/skipped:true`, or status `failed/unverified/not_run/blocked/pending`); the rejection names the offending evidence path. Trusted direct user RPC retains explicit override authority. `swarm-hq-qa.md` documents the reproducible isolated ego-browser harness: no random server-name flag, default bootstrap preflight, one owned TaskSpace, screenshot evidence, and browser failures recorded as unverified instead of replaced by mocks.
`approval.request` records a persistent `decisionBrief` in its subject with `scope`, `why`, `impact`, `grantType` (`one-time` or `standing`) and an `authorityNote`; the same brief and grant type appear on `approval.requested`, `approval.decided` and `approval.list`. The brief is an explanation/audit label, never a permission grant: member grants, secret host/scope isolation and sandbox checks remain authoritative. Invalid grant types are rejected.
Delegated Swarms still require a positive budget within their parent allocation.

`software-delivery` with a project directory waits for a fresh heartbeat from an ephemeral local
worker before leasing work. `swarm launch <swarmId>` starts supervised tester and implementer
agent loops with the configured relay, not a model guessed from goal text. It requires `tango`
on PATH, an OS sandbox, and an available host-authorized secret reference. Review remains an
independent `task.review` or review-worker decision. An exhausted task with no remaining work
that can advance pauses the swarm. Idle assignment loops exit on `worker.assignment` returning
`stopReason: "attempts_exhausted"` so they do not prevent that pause. `task.retry {taskId, reason?}` explicitly grants one more
attempt, preserving history and fencing; it does not increase the monetary budget.
When retries are exhausted and nothing can advance, the TUI pins the blocked task ID and
`task.retry` guidance above every view. `swarm.resume` alone returns `CONFLICT` rather than
reporting a false `running` state. Check Activity for the cause before granting another attempt.

### Protocol (v1)

Every IPC frame is one compact UTF-8 JSON object on a line (`\n` terminated); frames larger than
`maxFrameBytes` get `FRAME_TOO_LARGE` and the connection closes. Field names are camelCase; unknown
fields are ignored, unknown `type`s are `INVALID_REQUEST`. Handshake must finish within
`handshakeTimeoutMs`:

```jsonc
{"type":"hello","protocolVersion":1,"token":"…","client":{"name":"tango-tui","version":"0.3.0","pid":123}}
{"type":"hello_ack","protocolVersion":1,"runtimeId":"…","runtimeVersion":"0.3.0","schemaVersion":1,"lastEventSeq":42,"pid":123,"capabilities":["events","backup","upgrade"]}
{"type":"request","id":"c-1","method":"runtime.status","params":{}}
{"type":"response","id":"c-1","ok":true,"result":{…}}
{"type":"response","id":"c-1","ok":false,"error":{"code":"BUSY","message":"…","details":{}}}
{"type":"cancel","id":"c-1"}
{"type":"ping"} / {"type":"pong"}
{"type":"event","subscriptionId":"s-1","seq":43,"eventId":"…","occurredAtMs":1760000000000,"kind":"object.put","payload":{…}}
{"type":"stream_closed","subscriptionId":"s-1","reason":"lag","lastDeliveredSeq":42}
```

Tokens compare in constant time. Before `hello`, any other frame (including unknown types) gets
`UNAUTHENTICATED` and closes; unsupported protocol versions get `UNSUPPORTED_PROTOCOL` with
`details.supported`. Error codes are fixed: `INVALID_REQUEST`, `UNAUTHENTICATED`,
`UNSUPPORTED_PROTOCOL`, `FRAME_TOO_LARGE`, `NOT_FOUND`, `CONFLICT`, `FORBIDDEN`, `BUSY`, `SHUTTING_DOWN`,
`CANCELLED`, `INTERNAL`. Request ids are unique per connection while in flight; duplicate
concurrent ids get `INVALID_REQUEST`.

v1 methods: `runtime.status` (`{state,runtimeId,pid,runtimeVersion,executable,binarySha256,executableModifiedAtMs,protocolVersion,schemaVersion,startedAtMs,uptimeMs,lastEventSeq,activeSubscriptions,activeProcesses,lastBackup,disk:{objects,bytes}}`; executable identity is captured from the actually started binary, not re-read from a replaced path),
`events.subscribe` (`{afterSeq?:u64,kinds?:[string]}` → `{subscriptionId,replayThroughSeq}`),
`events.unsubscribe` (`{subscriptionId}` → `{}`), `backup.create` (`{kind?:"manual"|"auto"}` →
`{backupId,objectCount,databaseBytes}`), `backup.list`, `backup.verify` (`{backupId}` →
`{ok,errors,checkedObjects,databaseOk}`), `runtime.upgradeStatus` (`{}` → `{state,drain}`), `runtime.prepareUpgrade` (`{targetVersion?,graceMs?}` →
`{accepted:true}`, then exit 75) and `runtime.shutdown` (`{graceMs?}` → `{accepted:true}`).

Subscriptions replay `seq > afterSeq` (omitting `afterSeq` starts at the current head, returned as
`replayThroughSeq`) and switch to live without gaps or duplicates. `kinds` filters by exact kind or
prefix (`task.` matches `task.created`); filtered events do not queue, though the cursor stays
global. Each subscription has a bounded queue (default 2048 frames / 4 MiB); a consumer that falls
behind receives `stream_closed {reason:"lag"}` with `lastDeliveredSeq` and can resume from that
cursor with `afterSeq`. The event log and sequence numbers survive Runtime restarts, so a cursor
taken before a restart resumes at the next event without duplicates or gaps. Shutdown pushes
`stream_closed {reason:"shutdown"}`. While draining only
mutating methods are rejected with `SHUTTING_DOWN`; status/subscriptions/final responses still work.

### General-work handoff and remote nodes

For general work `worker.assignment` returns `assignment.dependencyReports[]` with the producer
`taskId`, `attempt`, `deliverableId`, `digest`, `sizeBytes`, `verified` and refusal `reason`.
A missing or unverifiable prerequisite blocks execution. Workers stage private copies under
`dependencies/report-<taskId>.md` and must produce `report.md`. The Runtime computes the digest
from `reportText` and binds the CAS object to the current fenced attempt.

Local operator methods: `node.admit`, `node.admissionRevoke`, `node.admissionList`, `node.list`,
`node.get`, `node.capacity`, `node.assignments`, `node.drain`, `node.suspend`, `node.resume`,
`node.revoke`, `node.unregister`, `node.disconnect`. Coordinator adapter methods `node.register`,
`node.report`, `node.heartbeat`, `node.claim`, `node.renew`, `node.release` require gateway evidence.
These are not worker methods. Use `remote-gateway` as a restricted OpenSSH forced command,
never as a public RPC listener. `remote-worker` uses the operator's configured alias and local
command, reconnecting unless `--once` is set. Its wire methods are `remote.connect` (protocolVersion 1),
`remote.claim`, `remote.heartbeat`, `remote.finish`, `remote.fail`, `remote.disconnect`.
The gateway pins identity and session. Claims reserve CNY and capacity and carry verified input
bytes. Finishing requires `leaseId`, `fencingToken` and `reportText`, not a path or digest.
See [worker configuration](swarm-remote-worker.md), [transport](swarm-remote-transport.md)
and [organization design](swarm-organization.md). Organization roles are design only.

### Phase 1 M1–M3 domain protocol and CLI

Schema v5 adds collaboration/delivery/governance, delegation and team-linkage tables. Write methods (atomic with events):
`swarm.create|pause|resume|cancel|setBudget|setGoal|setConcurrency|setMaxAttempts|setCostAlert|launchWorkers|plan`, `delegation.decide`,
`resource.setConcurrency`,
`member.add|setStatus|heartbeat|grant|revoke|session.create|session.revoke`, `agent.call`,
`task.create|dispatch|progress|complete|fail|update|infrastructureFailure|review|release|takeover|pause|resume|humanTakeover|handback|setBudget|setMaxAttempts`, `lease.renew|pauseAck`,
`worker.writerBegin|writerCheck|writerEnd`, `worker.repairStaleBindings`,
`deliverable.add`, `acceptance.evaluate`, `message.direct|discuss|send|deliver|ack|expire`, `proposal.create|decide`,
`dispute.open|addEvidence|negotiate|decide`,
`action.begin|update`,
`approval.request|decide`, `cost.record`, `handoff.create|acknowledge`,
`model.request`, `model.route` (IPC configuration lookup/refresh),
`worktree.create`, `integration.enqueue|process|retry`, `archive.prune`,
`team.promote|apply|delete`, `team.profile.pin|unpin|applySuggestion|rollback|auto`.
Read methods: `swarm.get|list|finishPreview|goalHistory|define`,
`resource.status`, `resource.cleanupCheck`, `cost.attribution`, `task.list|get`, `message.list`, `action.list`, `approval.list`,
`budget.status`, `audit.query|export`, `handoff.list`, `coordinator.status`, `integration.list`,
`worktree.list`, `worker.assignment`, `worker.reviewAssignment`, `worker.diagnose`, `template.list|get`,
`archive.list|get|export`, `team.list|get`, `team.profile|profile.diff`,
`proposal.list`, `dispute.list|get`, `member.grants`, `member.session.list`,
`delegation.list|lineage`, `retro.list|get|export`.

**Swarm of Swarms.** `swarm.create` with `parentSwarmId` creates a delegated child with its own
Coordinator, task graph, members, budget view and audit trail. Delegation requires an explicit
positive `budgetCny`, reserves that amount from the parent's remaining hard budget (checked again by
`cost.record`/`setBudget` on the parent), inherits/validates `projectRoot` and `baseRef`, and stores
lineage, deadline and capability ceilings in `delegations`. The effective capability ceiling is the
intersection of the parent's own delegation ceiling (or its members' union) with the requested
`allowedCapabilities`/`allowedDirs`/`allowedTools`; `member.add` with `kind: "attached"` requires an
explicit `sessionId` and starts with empty grants unless the caller explicitly provides limited
capabilities/dirs/tools/budget (existing session permissions never carry over automatically);
`member.attach {swarmId,sessionId,role?,name?,capabilities?,allowedDirs?,allowedTools?,budgetCny?}`
is the dedicated attached-session entry point and emits `member.attached` with
`inheritsSessionPermissions: false` and the explicit delegation bundle;
template roles, `member.add` and `member.grant`
cannot expand past it and are rejected with `CONFLICT`. `maxConcurrency` defaults to and cannot
exceed the parent's limit, and depth is hard-capped by `swarm.maxRecursionDepth` (default 3).
Child costs are written once to `resource_usage` under the child; `budget.status` reports the
child's allocation plus the parent's `reservedBudgetCny`, `unreservedCny` and rolled-up
`descendantSpentCny` without double-charging. Schema 9 backfills `direct_spent_cny` from
`resource_usage` and recomputes descendant-inclusive `spentCny`; only unused active/rework
allocations remain reserved. Every charge is checked against each ancestor's hard budget and is
refused under a terminal/closed delegation; resume is refused for an expired delegated subtree
(cascading resume skips it). Rejecting a delegation cancels its live subtree, revokes leases,
marks nested delegations rejected to release their reservations, and never refunds actual
charges. See also
[Swarm acceptance authority and evidence](swarm-acceptance.md).
Parent pause recursively revokes leases and safely
pauses all running descendants (`cascadedFrom` events); resume cascades back, and new
tasks/delegations under a paused/terminal ancestor are rejected. Passing the child's own acceptance
does not complete the parent: parent completion waits for no active children/open delegations, and
the parent decision is recorded with `delegation.decide {delegationId, decision:
accept|rework|reject|cancel, decidedByMemberId?, reason?, summary?}`. `accept` returns the child
(with `delegation.accepted`) and re-checks parent completion; `rework` reopens the child and adds a
rework task with the reason; `cancel` cancels the child subtree and releases the reservation;
deadlines are swept by maintenance into `delegation.expired` plus safe pause. `delegation.list`
and `delegation.lineage` expose lineage/ceilings/decisions/descendants.

Built-in team templates: `software-delivery` (version 1) supplies an
implementer/tester/reviewer team with `code`/`test`/`review` capabilities, `adaptiveHybrid`
topology, max concurrency 3, max attempts 3, suggested budget ¥50 and the default plan → verify
DAG; `research-analysis` (version 1) covers non-code market/competitor research goals with
`researcher`/`analyst`/`reviewer` roles (`research`/`analysis`/`review` capabilities), a no-Git DAG, isolated per-attempt runtime workspace, and report bytes published to the CAS by the Runtime. `documentation`, `localization`, `product-planning`, and `operations` (version 1) select scenario-specific descriptions with the same non-code DAG and role capability bounds. Their reports require a current, verified runtime-published artifact; review checks the same CAS digest and a distinct reviewer. These non-Git templates require no compiler, code-test suite, or Git checkout. The five-layer [evidence memory](swarm-memory.md) uses local operator `memory.*` RPCs: capture a hypothesis with `memory.capture`, supply CAS evidence via `memory.verify`, then `memory.confirm`, `memory.promote` or `memory.reject`. Runtime maintenance sweeps expired and revalidation-due entries. [Team learning](swarm-team-learning.md) restricts profile optimization to sufficient evidence and comparable task shapes. A delegated child applying a team must stay within its parent’s capability ceiling. Additional templates are loaded from `<runtime root>/templates/*.json` (`source: "user"`) and
`<projectRoot>/.tango/swarm-templates/*.json` (`source: "project"`; only when `projectRoot` is
supplied to `template.*` / creation). Same `id+version` is overridden by project over user over
builtin, `template.get` defaults to the highest version (or an exact `version`), and automatic
selection scores template tags/id/name/description against the goal. Template JSON is strict:
unknown fields or attempted permission/credential fields (e.g. `allowedDirs`, grants) are rejected,
template roles never grant tools/dirs, and a suggested budget above the default ¥100 requires an
explicit `budgetCny`. Templates may also carry advisory metadata: `preferredModel`,
`communicationRules`, `qualityGates`, `toolRequirements`, `skillRequirements`, `rolePrompts`,
`rolePreferredModels` and `decompositionStrategy` (all optional; role maps must name declared
roles and lists must contain non-empty strings). These fields describe intent for users and
coordinators and never expand tool, directory, model or budget grants. `swarm.create` accepts `templateId` (id or `"auto"`) plus `autoTeam`/
`autoPlan` overrides; explicit caller fields win over template defaults, and template id/version
are stored on the Swarm with a `template.applied` audit event listing roles and provisioned member
ids. `template.list` and `template.get` expose the catalog and sources; `template.export` returns a
validated metadata-only template document (`metadataOnly: true`, no selection/credentials), and
`template.import` writes a validated user template into `<runtime root>/templates` after stripping
the export `source` field and rejecting unknown/permission-expansion fields.

`swarm.create` accepts `autoPlan: true` (or an explicit `tasks` array) to insert a planned DAG
atomically; `swarm.plan {swarmId, tasks?}` adds an explicit plan (`ref`, `title`,
`description?`, `risk?`, `priority?`, `maxAttempts?`, `requiredCapabilities?`, `acceptance?`,
`dependsOn` refs or existing task ids) or, with `tasks` omitted/`mode: "software"`, the built-in
software plan (`implement` medium/code task followed by a dependent `verify` low/test task).
Plans validate refs/dependencies atomically, emit `task.created` + `swarm.planned`, and schedule
ready roots immediately. With `globalMaxConcurrency` configured, direct dispatch only marks tasks
ready/queued and the maintenance scheduler fills runtime-wide capacity fairly across Swarms
(least active leases first, then lower spend and older creation), so a large team cannot starve a
smaller one; compliance never exceeds either the Swarm or runtime hard cap.

`swarm.setGoal {swarmId, goal, reason?, changedBy?, acceptance?, cancelTaskIds?,
pauseTaskIds?, revalidateTaskIds?, tasks?, estimatedCostCny?}` increments the Swarm goal version
atomically. It snapshots prior acceptance criteria/states into a `swarm.goal_updated` audit event
before resetting current criteria to pending, cancels queued/active tasks (revoking leases),
pauses tasks, returns completed tasks to rework for revalidation while retaining deliverables,
can add newly planned tasks, and revokes/pauses all work with `swarm.paused` when the supplied cost
estimate exceeds the remaining hard budget. Impact lists are validated up front and rejected
atomically on unknown/duplicate/completed-task conflicts. `swarm.goalHistory {swarmId}` reconstructs
the version chain (goal, acceptance, operator, reason, timestamp, prior acceptance states) from the
append-only event log plus current state. `swarm plan <swarmId> [--file <path|-> | --mode software|research]` submits the
same explicit JSON (`[...]` or `{ "tasks": [...] }`, `--file -` reads stdin) or the built-in
software or non-Git research plan from the shell. In research mode the generated DAG is `research → analyze → review → verify`. A worker must write a nonblank UTF-8 `report.md` of at most 256 KiB. `deliverable.add` accepts the bytes as `reportText` with the active `leaseId` and `fencingToken`, not a filesystem path. The runtime derives `digest` and `refUri` (`cas:sha256:<digest>`). For approval, `task.review` evidence must include that digest as `digest` or `report.digest`. A digest-shaped claim alone does not pass the general-work completion gate.

**Unified creation entry.** `swarm.define {goal, templateId?, templateVersion?, autonomy?,
budgetCny?, acceptance?, tasks?, mode?, projectRoot?, baseRef?, allowedDirs?, allowedTools?}` is a
read-only preview shared by natural language, interactive wizard and declarative file entry
points: it matches/recommends a template, lists its roles, normalizes/suggests acceptance criteria
(warning when inferred), previews planned tasks, reports `suggestedBudgetCny`,
`missingConfirmations` (e.g. `autonomy`, `budgetCny`), `budgetProposal` naming the source (`explicitInput`/`templateSuggestion`/`runtimeDefault`), confirmation state, hard-cap vs unlimited-zero semantics, `permissionBoundary` declaring that preview grants no permissions and echoes requested dirs/tools only as not granted, and warnings (e.g. no template matched),
and returns a `definition` object ready to pass to `swarm.create` after explicit choices. It
never creates or mutates a Swarm. `tango-swarm-runtime swarm define --goal <text> [--template
<id|auto>] [--project <dir>] [--base-ref <ref>] [--autonomy <mode>] [--budget <cny>]
[--file <json|->]` prints that preview; `swarm create --file <json|-> [overrides]` accepts a
declarative definition matching `swarm.create` fields (strict field set) and requires explicit
`autonomy`, `budgetCny` and at least one acceptance criterion in the file or CLI overrides.
Permission claims (`allowedDirs`/`allowedTools`) inside declarative files are stripped with a
warning and must be granted explicitly after creation (`member.grant`); unknown fields fail with
exit 2. `swarm wizard [--goal <text>] [--template <id|auto|none>] [--project <dir>]
[--base-ref <ref>]` runs the interactive flow on stdin/stderr: it shows the recommended
configuration, requires an explicit autonomy choice, asks for the hard budget (Enter accepts the
suggestion), then calls the same `swarm.create` RPC. All three paths record `creationSource`
(`natural`/`wizard`/`file`/`cli`/`api`) in the `swarm.created` audit event and produce equivalent
Swarm definitions/events once autonomy and budget are fixed.

`swarm.finishPreview {swarmId}` is a read-only end-of-project checklist: it lists incomplete and
blocked tasks, acceptance states, pending approval IDs, active leases/writers/processes and queued
integration items, derives concrete `nextActions`, and reports `readyToDeliver` only when all
non-cancelled tasks and required acceptance are satisfied with no active work, approvals or queued
integration. It never auto-completes tasks or evaluates acceptance.

Completed Swarms are archived automatically by maintenance into
`<root>/archives/<swarmId>.json` (`swarm.archived` event); archive documents keep goal/acceptance
history, members' logical role/name/capabilities, tasks, deliverables/evidence, acceptance states,
integration metadata, approvals, handoffs, Action Ledger entries and key decision events while
excluding permission grants, secret references, message payloads and budget limits. `archive.list|get|export` inspect them and include an `integrity` block
(`degraded`, `missingObjectDigests`, `note`) computed against the CAS object store: a missing
referenced object is reported explicitly as degraded rather than presenting old validation as
current; Dashboard Teams shows the Swarm/team hierarchy plus member records with grant/revoke/pause controls;
Tasks renders a dependency graph with critical path and blocked chains plus task records with
takeover/release/budget/attempt actions; Activity adds messages, decision events and handoffs;
Resources exposes budget/concurrency adjustment forms. All dashboard mutations proxy through
Engine RPC and appear in the audit log. `handoff.list` accepts `taskId` or `swarmId`.
`archive.prune {archiveId?,
olderThanDays?}` refuses archives whose Swarm is active/has active leases and emits
`archive.pruned`. `archive.restore {archiveId,budgetCny?}` recreates a completed archive as a new
Swarm with the archived goal/acceptance and role members (fresh empty permissions, caller budget,
or default 100 CNY) and emits `archive.restored`; degraded archives are refused. Archived
deliverable digests and promoted-team experience maintain `object_refs` (`archive`/`team`
owners); before prune/team.delete GC runs, remaining archive/team JSON references are re-synced
into `object_refs` (covering legacy documents), so only truly unreferenced objects are reclaimed;
deliverable/archive/team refs keep shared objects alive. Degraded archives refuse prune until
objects recover. `team.promote {swarmId,name?}` creates a long-term team profile under
`<root>/teams/<teamId>.json` with roles/capabilities and experience evidence only; `team.list|get`
inspect it, `team.apply {swarmId,teamId}` idempotently adds fresh members with empty
`allowedDirs`/`allowedTools` and zero member budget (fresh authorization required, event
`team.applied`), and `team.delete` removes the profile.

**Goal changes.** `swarm.setGoal` records a new goal version with impact lists; existing
Action Ledger entries are never deleted (`action_ledger.reconciled_goal_change`, response includes
`actionLedger.retainedActionIds`); running tasks listed in `pauseTaskIds` with an active registered
writer enter a per-task cooperative pause (`task.cooperative_pause_requested`, task `paused` with
`pauseRequested` on `worker.writerCheck`/`lease.renew`) keeping their lease/fenced workspace until
`lease.pauseAck` or timeout without affecting sibling tasks; unstarted/no-writer tasks revoke
immediately; passing non-empty `requiredPermissions` pauses the Swarm
(`pausedForPermissions: true`, `swarm.paused` reason `goal_permission_approval_required`) until the
new permissions are authorized.

**Retrospectives and evidence-driven team profiles.** Automatic archiving also writes a
structured retrospective to `<root>/retrospectives/<swarmId>.json` and emits
`retrospective.generated`. It records outcome facts (state, duration, acceptance counts,
completed/failed/rework tasks, attempts, first-pass rate, deliverables), CNY spend/cost by kind,
per-member raw contribution counts (explicitly `contributionRanking: null`, not a ranking),
model observations from `task_attempts` (`modelStats` per role/model), evidence references and
data-derived recommendations. Missing/ambiguous evidence is marked `evidenceSufficiency:
insufficient|limited`, `confidence: low|medium`, `uncertain`, and every retrospective has
`canInferCausality: false` / `metrics.causalClaim: "none"`; raw messages, credentials, grants and
raw project paths are excluded (project isolation uses only `projectScopeHash`).
`retro.list|get|export` inspect or export metadata. Team documents created by `team.promote`
carry a versioned immutable profile (`currentVersion`, `pinnedVersion`, `autoOptimize`,
`pendingSuggestion`, `versions[]` with basis, impact prediction, evaluation window, rollback
point, config and metrics) and `projectScopeHash`; `team.apply` refuses another project scope,
stores `team_id`/`team_profile_version` on the Swarm, applies the pinned or current profile's role
model hints, and enforces that new profile versions only affect future runs. `team.profile`
returns effective version/config; `team.profile.diff {teamId,fromVersion,toVersion}` lists changes;
`team.profile.pin {teamId,version?,reason?}` fixes a stable version, `team.profile.unpin
{teamId,applyPending?}` clears the pin, `team.profile.applySuggestion {teamId}` applies a pending
suggestion only when unpinned, `team.profile.rollback {teamId,toVersion,reason?}` appends a new
version restoring an old config (clearing pin/pending), and `team.profile.auto {teamId,enabled}`
pauses/resumes automatic optimization. Automatic optimization needs >= 2 same-project completed
runs and >= 2 observations per candidate model; it may only change model hints within existing
roles, retry preference, or tighten independent-review requirements—never add capabilities,
permission grants, budget/concurrency limits or weaken review. Optimizations create a new version
(`profile.version_created`) with metrics/diff/rollback, or only a pending suggestion
(`profile.suggestion_pending`) while pinned.

**Agent tool surface and scoped member sessions.** `member.session.create {swarmId,memberId,ttlMs?}`
(default 1h, range 1s..=24h) returns a one-time `mst_...` token bound to that member/swarm and
emits `member.session_created` (only the SHA-256 hash is stored); `member.session.revoke
{sessionId}` invalidates it immediately (`member.session_revoked`), and `member.session.list`
shows effective status (`active`/`expired`/`revoked`) without hashes or tokens. All Agent tool
calls go through `agent.call {memberSessionToken,swarmId,memberId,action,params}`: Runtime verifies
the scoped token, expiry, membership and lease ownership, then forces caller identity from the
session (caller-supplied sender/proposer/evaluator ids are ignored). Allowed actions are
`share_context`, `report_blocker`, `report_risk`, `propose_task`, `propose_split`, `request_help`,
`request_takeover`, `request_release`, `missing_acceptance`, `send_message`, `task_progress`,
`deliverable_add`, `task_complete`, `task_fail`, `pause_ack` and `acceptance_evaluate`; privileged operations
(grants, pause, budget, lifecycle, approvals, secrets, admin RPCs) are rejected with `FORBIDDEN`.
Allowed calls run the same validation/gates as direct RPCs and emit `agent.called`; every rejected
`agent.call` (missing/invalid/revoked/expired token, impersonation, wrong lease, disallowed
action or validation failure) is rolled back and durably recorded as `agent.denied` with
swarm/member/action/code/message (never the token). Managed worker invocations mint a short-lived
session for the process (`TANGO_MEMBER_TOKEN`/`TANGO_MEMBER_SESSION_ID`) and revoke it afterwards.

**Resource admission.** `resource.setQuota {cpuCores?,memoryMb?,gpuCount?,changedBy?,reason?}` sets persistent local reservation ceilings (0 disables a dimension). `resource.quotas` shows reserved and available units. `task.create` accepts `cpu` (default 1), `memoryMb` and `gpu` (default 0). These are scheduler reservations, not OS usage limits. Remote reservations use the node ledger instead.

`modelProxy` also accepts `maxConcurrent` (4), `rateWindowMs` (0 disables), `rateBurst` (1), `maxRetries` (2), `retryBaseDelayMs` (1000), and `retryMaxDelayMs` (30000). Each explicit route has its own admission and retry guard; Swarms using the default share a guard. Each attempt including retries consumes admission. HTTP 429/502/503/504 responses retry on the same configured target and credential with bounded backoff (default 1 s then 2 s); other errors fail closed without changing model or host.

**Live concurrency adjustments.** `resource.setConcurrency {globalMaxConcurrency,changedBy?,reason?}`
updates the runtime-wide active-lease cap at runtime (0 = unlimited, max 10000) and immediately
re-evaluates queued work under the new cap; `swarm.setConcurrency {swarmId,maxConcurrency,
changedBy?,reason?}` adjusts one Swarm's per-Swarm slot limit (`1..=1000`). Both emit
`resource.concurrency_changed` / `swarm.concurrency_changed` with before/after values, active
leases and queue depth. Lowering a cap below active leases never kills running leases: it emits
`resource.pressure` (`active_leases_exceed_new_limit`) with the wait policy, allows current leases
to finish and blocks new dispatches until capacity frees; raising the cap (or setting 0) dispatches
waiting work immediately, preserving all prior events as audit evidence. Runtime overrides reset
to `config.json` on restart; the adjustment events remain in the log.

**Task hard budgets, infeasibility and stalls.** `task.create` accepts optional `interactive: true` marking a user-interactive task; dispatch
orders interactive tasks ahead of background work (`interactive DESC, priority DESC`) without
bypassing concurrency/budget/grant limits. It also accepts optional `requiredDirs`/`requiredTools`
alongside `requiredCapabilities`; dispatch only chooses idle members whose grants cover every required
directory (exact/prefix match, `*` allowed) and tool (`*` allowed), leaving tasks `ready` without
implicitly widening grants. It also accepts `budgetCny` (0 means no task-specific cap); `cost.record {swarmId,taskId,memberId?,amountCny}` enforces Swarm, member and
task hard caps together in one CNY transaction, writing one `resource_usage` row. Crossing the task
cap is rejected with `CONFLICT` even when the team budget remains; reaching it pauses the task,
revokes its active lease (fencing out the old worker), frees the member and emits
`task.budget_exhausted`. `task.setBudget {taskId,budgetCny,reason?,changedBy?}` cannot lower below
spent; raising above spent resumes a budget-paused task into normal dispatch with a new attempt/
fencing token and emits `task.budget_changed`; `swarm.setBudget {swarmId,budgetCny,changedBy?,reason?}` records the operator
in `swarm.budget_changed` and, when raised while the Swarm is running/created, re-runs dispatch so
queued or budget-paused work can proceed; `budget.status` lists per-task budget/spent/remaining.
Proactive proposals (`proposal.create` for `share_context`, etc.) are also routed as `context_ref`
messages to assignees/active lease holders of the related task(s), excluding the proposer, without
broadcasting to unrelated members; the response includes `routedMembers`. Proposals remain limited
by `proactiveMessageBudget`; summed `payload.estimatedCostCny` is bounded by
`proactiveReasoningBudgetCny`. `report_risk` is the safety exception: it is accepted even when
those proactive budgets are exhausted, carries `priority >= 10` and `highPriority: true`, and is
queued ahead of ordinary messages; identical repeat alerts dedupe into the same record and can be
muted or escalated through `proposal.decide`. `propose_split` accepts only plans valid under Swarm maxAttempts,
and `request_help` tasks go through normal `create_task`/dispatch validation (dependency,
capability, grant, concurrency and hard-budget checks).
`action.begin` accepts optional `compensationFor` linking a new compensating action to an existing
action in the same Swarm (recorded in `action.list`); `action.update` enforces the Action Ledger
state transitions (`intended→dispatched`, `dispatched/unknown→succeeded|failed|unknown|compensated`,
`succeeded→compensated`; `denied` is terminal). Broker/model transport failures after dispatch
record `unknown` rather than `failed`, and on Runtime startup any persisted `dispatched` action is
reconciled to `unknown` with an `action.reconciled_unknown` event so it is verified instead of
blindly retried. `swarm.create` accepts optional `allowedActionKinds` (e.g. `["email.send"]`)
stored on the Swarm and echoed by `swarm.get`: when present, `action.begin` permits only matching
kinds and records other attempts as denied (`rule: "swarm-scope"`, `action.denied`) — `[]` denies
all external actions, and omitting the field keeps legacy unrestricted behavior. Local risk-policy
rules always apply as an additional intersection, and a delegated child must stay within its
parent's list (omitting the field on the child means no external actions).
When dispatch finds no member holding required capabilities, the task stays `ready` and emits
`task.dispatch_waiting` (`reason: "missing_required_capabilities"`, `infeasible: true`,
`missingCapabilities`, hint) plus `task.infeasible`; Runtime never widens grants implicitly.
`lease.renew` re-validates task/member state, swarm pause, required capabilities and the Swarm
hard budget; exhausted budget or revoked capabilities refuse renewal (`CONFLICT`) so workers stop
instead of extending write authority.
Leases also track `lastProgressAtMs`; maintenance checks active leases against
`swarm.stallTimeoutMs` and emits `task.stalled` (plus `member.heartbeat_lost` when the member
heartbeat is missing/stale beyond the timeout) then `task.stalled_escalated` (with suggested
`request_status`/`reassign`/`task.takeover`/`pause`) when only heartbeats/renewals occur. Real
`task.progress` events reset the clock and clear stall markers; heartbeat alone never counts as
progress.

**Pause audit.** `swarm.pause` accepts optional single-line `requestedBy`, `source`, `sessionId`
and `reason` labels (160/64/128/512 characters; use non-sensitive descriptions). Runtime generates
`pauseId` and `requestedAtMs`, records `transport` (`ipc` or `dashboard`), and carries the attribution
through `swarm.pause_requested`, `swarm.pause_timeout` and `swarm.paused`, including descendants.
`swarm.get` exposes `swarm.pauseDetail` while pending and paused. `audit.query` keeps history after
resume. CLI `--by`/`--reason` are optional; missing reasons are `unspecified`, anonymous clients
are `unknown`. Caller labels are not authenticated identities and never confer permission. Dashboard
sets its own source; automatic retry exhaustion, upgrade and policy pauses identify the Runtime.

**Cooperative pause and grace periods.** Without active writers, `swarm.pause {swarmId,graceMs?}`
with zero or omitted grace revokes leases immediately. With a supervised worker or a registered
writer anywhere in the subtree (even with zero grace), or `graceMs > 0` (≤ 86400000), the Swarm
and affected descendants enter `pause_requested` with a persisted deadline: new dispatches/tasks/
members/takeovers are blocked, but existing leases stay valid so workers can persist progress/
deliverables and reach a safe point. A worker calls `lease.pauseAck {leaseId,fencingToken,note?}`
(or `agent.call` action `pause_ack`): Runtime records `lease.pause_acknowledged`, releases that
lease, pauses its task, and retains workspace/identity. Acknowledgement alone cannot finalize
`swarm.paused` while a supervised worker is starting/running or a registered writer has not
confirmed process exit. Worker drivers (`worker run`, `worker agent`, `worker agent-loop`,
`worker review`) call `worker.writerBegin` before spawning their command and only write after
registration succeeds; `worker.writerCheck` reports whether the grant is still active, and
`worker.writerEnd` confirms the process tree has stopped (also after a revoked or expired lease).
Takeover and re-dispatch are refused while the task has an unconfirmed writer. At the deadline
maintenance signals managed supervisor trees (Windows: Job Object), waits for terminal journal
entries on a subsequent sweep, then revokes remaining leases and emits `swarm.pause_timeout` and
`swarm.paused`. A standalone driver polls `worker.writerCheck` and terminates its whole child
process group (Unix `setsid` / TERM→KILL, Windows tree kill) once pause or lease loss is reported;
`lease.renew` during `pause_requested` returns `pauseRequested` without extending expiry. The
Runtime never publishes `paused`, resumes, takes over, or assigns that workspace again until
`worker.writerEnd` arrives; a crashed driver therefore leaves the workspace blocked (fail closed)
rather than double-written. `worker.spawn` is blocked during pause and `swarm.resume` is refused
while supervised or registered writers remain. Otherwise resume cancels a pending request
(`swarm.pause_cancelled`) or re-dispatches with new fencing after a finalized pause. Explicitly
relaunch stopped workers after resume. This guard covers Runtime worker drivers and supervised
workers, not arbitrary commands launched independently of them.

**Structured versioned handoffs.** `handoff.create {taskId,fromMemberId?,toMemberId,package}`
requires an object payload and a recipient in the Swarm (sender too when supplied), then stores an
immutable numbered snapshot adding Runtime-generated sections: `task` (title/description/status/
risk/attempts/acceptance/branch/worktree), `acceptance` (linked Swarm criteria + current states),
`deliverables` (ids/digests/refs/summaries/evidence), `attempts` (including failed reasons and
evidence), `validation` (review + latest integration status) and
`authorizationScopeReference` (recipient role/capabilities/profile version — a reference only,
never a grant). Caller keys are preserved for concise decisions/remaining steps but cannot replace
those canonical sections; raw private conversations/credentials are not copied.
`handoff.acknowledge` accepts only the designated recipient and only the latest version (older
versions remain queryable but cannot be acknowledged once superseded). If any handoff exists for a
task, `task.takeover` requires the latest package to be addressed to the takeover target and
acknowledged first; unacknowledged/misdirected handoffs keep the old lease in place so no two
writers exist.

**Swarm completion and integration gates.** A Swarm can become `completed` only when every
required acceptance criterion is satisfied, no non-terminal tasks remain, no active/terminal-blocking
child Swarms or open delegations remain, and every completed task with a Git branch has its latest
`integration_queue` entry `merged`. Unmerged/conflicted integrations keep the Swarm running until
repaired and integrated; `integration.process` re-checks completion after each merge. For linked
acceptance criteria (`taskId`), an independent evaluator may be a user/reviewer but not the current
assignee nor any member recorded in `task_attempts` for that task.

**Versioned acceptance evidence.** Acceptance criteria may reference `taskId` (via
`swarm.create` or `swarm.setGoal`). When a task receives a new deliverable, fails/releases,
has review rejected, or an integration conflict sends it to rework, Runtime invalidates any
linked non-pending criterion back to `pending`, clears its current evidence and emits
`acceptance.invalidated {swarmId,taskId,criterionId,previousStatus,previousEvidence,reason}` so
prior tests cannot certify the new artifact version; the old evidence remains in the audit event.
A criterion must be evaluated again against the current deliverable before the Swarm can complete.

**Audit queries and export.** `audit.query` and `audit.export` read the append-only event log
with stable `seq`/`eventId`, timestamp, kind, actor and payload (`count`/`nextCursor` included).
Filters: `swarmId`, `taskId`, `memberId`, `actor`, exact `kind` or `kind` ending in `*` for a
prefix, `kinds[]`, `sinceMs`/`untilMs`, `afterSeq`/`beforeSeq`, and `limit` (query caps at 5000,
default 500; export caps at 100000, default 50000). Optional `strictScope: true` requires `swarmId`
and matches exact payload project ID and structured member/actor and task references rather than
text mentions. `deniedOnly: true` selects `.denied`, `.rejected` and negative `approval.decided`
events. `newestFirst: true` returns descending sequence order; use the last `seq` as exclusive
`beforeSeq` for older pages. Defaults remain ascending with the original filters.
Export returns `format: "json"`,
`filtered: true`, `exportedAtMs` and a redaction note; stored events are already redacted (no
credentials or private message bodies expanded), and filters are applied by the Runtime before
export so callers only receive events within their requested scope.

Task creation dispatches automatically to idle, capable members within dependency,
concurrency, attempt and hard-budget limits; each assignment issues a unique lease with a
monotonic fencing token. Stale or revoked leases are rejected as `CONFLICT`. Completion requires a
deliverable and `task.quality_gates` records mandatory layers (low `L1`; medium `L1/L2`;
high `L1/L2/L3/L4`) and L1 deliverable evidence; `task.complete` rejects a deliverable set with
no objective L1 evidence (requires a digest, refUri, or non-empty structured evidence object —
bare prose summaries do not pass); medium/high risk tasks require independent review
(implementer cannot self-review; reviewer must have a reviewer/evaluator role or the `review`
capability, and high-risk tasks reject `implementer`-role reviewers even with review capability),
and high-risk reviews require L3/L4 completion through integration plus independent acceptance
evaluation; repeated delivery calls are idempotent: `deliverable.add` accepts an optional
`idempotencyKey` per task, identical retries (with or without a key) return the existing
`deliverableId` with `duplicate: true` and no new event, and repeating a successful
`task.complete` for the same released lease/token returns `duplicate: true` without emitting
another `task.completed` event or repeating integration/scheduling side effects;
and acceptance criteria must be satisfied by a non-implementer (or user) before the Swarm becomes
`completed`. Review can be automated by a reviewer worker: `worker review` fetches a
`worker.reviewAssignment` (tasks in `review` implemented by another member), runs its command in
the task worktree with `TANGO_REVIEW=1`, and calls `task.review` with exit status/evidence;
`worker review-loop` repeats under Runtime supervision. `pause` revokes active leases immediately; `resume` re-dispatches with new tokens.
`task.takeover {taskId,toMemberId,authorizedBy?}` atomically revokes the current lease (so the
stale writer is fenced out of progress/completion), validates the target member belongs to the
Swarm, satisfies required capabilities and holds no other active lease, issues a fresh lease with
strictly higher fencing token on the same workspace, updates assignee/member states, and emits
`task.takeover` + `lease.transferred` audit events.
Workers record progress/blocked/failed events; failures retry until `maxAttempts` then pause with
`task.attempts_exhausted`. Attempt caps can only be raised/lowered by explicit user RPCs:
`task.setMaxAttempts {taskId,maxAttempts,changedBy?,reason?}` (must stay within swarm max; raising
above the current attempt resumes a paused task with a new attempt/fencing token) and
`swarm.setMaxAttempts {swarmId,maxAttempts,...}` (cannot drop below existing task overrides;
raising resumes paused tasks that inherit the Swarm cap). Both emit
`task.attempts_changed`/`swarm.attempts_changed`; historical `task_attempts` rows are never
cleared, and Agent tool calls cannot invoke either method (`FORBIDDEN`, audited). Messages are durable and idempotent per Swarm key; send validates both
sender/recipient membership, delivery is recipient-only and idempotent, acceptance distinguishes
`processed` vs `rejected` terminal decisions (with reason), and queued/delivered messages past
`expiresAtMs` are swept to `expired` by maintenance or revoked via `message.expire` so offline
mailboxes cannot execute stale work; `message.list` filters by sender/recipient/intent/status/
correlation/task.

**Owner mail.** `swarm.get` exposes `owner` (`owner:<swarmId>`, human) separately from workers:
no assignment, session, lease or concurrency slot. The local operator alone can call
`message.direct {swarmId,recipientMemberId,kind,text,idempotencyKey,taskId?}`. Text and key limits
are 4096 and 128 UTF-8 bytes. Identical retries return the same `messageId` with `duplicate:true`;
conflicting reuse fails. `chat` is informational; `supplement` requires `taskId`. Any specified
work must be assigned to that member in this Swarm (assigned, in progress or paused).

**HQ feedback.** `message.direct {swarmId,recipientMemberId,taskId,kind,idempotencyKey}` with
`kind: "reward" | "warning"` uses fixed Owner text instead of client text. It requires an
active assignment, valid lease and heartbeat within 30 seconds. These are priority-zero
notifications, not Steer. Distinct impacts for the same project/member/task/kind within
three seconds of the first share a queued message and `payload.count`; retries with the
same key never increment it. Once delivered, another impact starts new mail. `message.sent`
and `message.merged` carry the message ID for Activity. Counts are history metadata, not
part of the approved model prompt. Consumption and replies follow normal Owner receipts.

**Owner discussions.** Local owner `message.discuss {swarmId,goalVersion,kind,text,idempotencyKey,...}`
returns `{threadId,version,recipientCount,duplicate}`. Use the current `swarm.get` goalVersion.
`broadcast` snapshots all non-stopped members (1–32); `meeting` requires `memberIds` (2–8 distinct
non-stopped members). Both accept an optional same-project `taskId` as topic, not assignment.
`decision` requires `threadId,expectedVersion` instead and appends to that original audience,
goal and task; it additionally accepts an optional active-swarm `ownerMemberId` and up to 16 non-empty `conditions` (each ≤512 bytes), validates them, returns them in the response, and stores both in the durable message payload/event for follow-through. No approval, task change or acceptance is implied. The first post is v1; max v16.
Each post stores one owner message per recipient, atomically with `message.discussion` and send
events. Group `message.list` owner rows by `payload.threadId` and `payload.version`; use their
individual receipts and correlated replies below. A goal change expires pending discussion mail.
Each recipient's next eligible proxy request (even on another task in this project) can carry
the post once through a recognized finish. No wakeup, peer forwarding or extra model round.
Limits: 2048 UTF-8 bytes text, 128 bytes key, eight posts per project per rolling minute;
identical requests with a different key in that window are rejected. Retry with the original
key and fields; conflicting reuse fails.

**Owner task control.** `message.direct` with `kind:"steer"` requires `taskId` and requests
cooperative interruption with automatic continuation. `task.pause {swarmId,taskId}` instead
holds just that task until `task.resume {swarmId,taskId}`. These two local owner RPCs accept
only those fields and return `{taskId,status}`. Resume requires an outstanding owner hold;
it can be requested before exit. Both pause and steer require a running Swarm, a local
assigned or in-progress task with a valid active lease and no pending interruption.

`paused` signals the request, not proof of exit. `worker.writerCheck` reports `pauseRequested`
at worker checkpoints. Neither `lease.pauseAck` nor expiry alone clears a registered writer.
Only after writer exit and old lease invalidation can the scheduler continue the same attempt
on the retained worktree with a new lease and higher fencing token. Normal scheduling, budget,
permission and approval checks still apply. Sibling tasks are not paused.

The Runtime adds up to eight messages per eligible model proxy request before pricing and approval.
Pending mail comes first (steer, supplement, chat); remaining slots carry processed corrections and
supplements for this same Swarm, member and task across tool rounds. Approval retries use the
original selection. This does not edit local worker history or grant permissions.
`message.list` reports `receipt`: `queued` on storage, `delivered` on HTTP 200 under a valid lease,
`read` on a recognized assistant SSE finish (`processed`), `replied` only for an explicit standalone
`TANGO_REPLY <messageId> <answer>` line (answer ≤4096 bytes) on `stop` or `tool_calls`. `length`
can mark read but cannot create a reply. The first accepted reply links via `correlationId`;
repeated context does not repeat receipts. Manual delivery and acknowledgement are unavailable.

Proactive collaboration uses the same durable ledger via
`proposal.create {swarmId,proposerMemberId,kind,taskId?,relatedTaskIds?,payload,priority?,
idempotencyKey?}` (`share_context`, `report_blocker`, `report_risk` auto-priority 10,
`propose_task`, `propose_split`, `request_help`, `request_takeover`, `request_release`,
`missing_acceptance`) and `proposal.decide {proposalId,decision,decidedBy,reason?,
mergeIntoProposalId?}`. Identical content+kind+task proposals deduplicate (including muted/merged
targets), while `proposal.accept` commits only through validated runtime operations (`create_task`
/ plan / takeover / release) so budgets, capabilities, quality gates and approvals cannot be
bypassed; proposals themselves never mutate the task graph. Decisions support
accept/reject/merge/mute/escalate/defer, preserve evidence/reasons, and `proposal.list` filters by
status/proposer/task. [Multi-team disputes](swarm-arbitration.md) use tiered arbitration.
Anchor the dispute at a common ancestor and name delegated parties with `partyRefs` entries
of the form `swarmId/memberId`. Use `dispute.get` with `view: "reviewer"` for a redacted view.
Contradictory reproducible claims require escalation beyond L1. L4 excludes task implementers.
`dispute.open {swarmId,title,category,claims,parties?,partyRefs?,taskIds?,maxNegotiationRounds?,
blockTasks?}` records claims/evidence and blocks only the associated task ids (revoking their leases
and marking them `blocked`; unrelated/dependent-ineligible work keeps running);
`dispute.negotiate` runs bounded L2 rounds; `dispute.addEvidence` appends evidence and reopens a
resolved dispute without rewriting prior decisions; `dispute.decide {disputeId,tier,decision,
chosenClaimId?,decidedBy,reason,evidenceVersion?,independentReviewerMemberId?}` enforces L1
reproducible objective evidence, L2 negotiation presence, L3 coordinator decisions only after
negotiation and never overriding reproducible evidence, L4 independent reviewer membership outside
the disputing parties/authorship, and L5 user-only decisions for scope/permission/budget/security/
risk disputes. Resolution restores blocked tasks to ready/rework with fresh dispatch while keeping
decision/evidence history queryable via `dispute.get|list`. Member authorization changes use
`member.grant` / `member.revoke {memberId, capabilities?, allowedDirs?, allowedTools?,
grantedBy?, reason?}`: grants are additive and auditable (`member.grants_changed` with
before/after sets, added/removed entries, approver and reason), revocations require the member to
hold each entry, and revoking a capability required by an active task immediately revokes its
lease, fences the old worker, returns the task to rework/ready for dispatch, and emits
`task.capability_revoked`. `member.grants {memberId}` returns effective capabilities/dirs/tools
plus change history. High-risk/irreversible
Action Ledger entries create pending approvals and cannot leave `intended` until approved; denial
transition is terminal. Local `riskPolicy` rules apply before autonomy: forbidden kinds are
recorded as `denied` with `action.denied` audit events, and listed kinds require approval even when
declared read-only. Costs are recorded in CNY against hard Swarm/member budgets, and audit
history is queryable from the append-only event log.

`worktree.create {taskId}` provisions `worktrees/<swarmId>/<taskId>` on branch
`swarm/<swarmId>/<taskId>`; completed code tasks enter `integration_queue` and
`integration.process {swarmId}` serially merges them into `swarm/<swarmId>/integration` in an
isolated integration worktree. The maintenance thread drains queued integrations automatically
(serial per Swarm); dependent tasks wait until predecessor branches are merged and their own
worktrees are based on the integration branch so they see the integrated code. Conflicts abort the merge, mark the queue entry `conflict`, emit
`integration.conflict` / `task.rework_required` and return the task to rework without touching the
user's branch.

CLI additions:

```text
tango-swarm-runtime swarm create --goal <text> [--autonomy <mode>] [--budget <cny>] [--launch]
                                 [--project <dir>] [--base-ref <ref>] [--template <id|auto>]
                                 [--file <json|->] [--root <dir>]
tango-swarm-runtime swarm define --goal <text> [--template <id|auto>] [--project <dir>]
                                 [--base-ref <ref>] [--autonomy <mode>] [--budget <cny>]
                                 [--file <json|->] [--root <dir>]
tango-swarm-runtime swarm wizard [--goal <text>] [--template <id|auto|none>] [--project <dir>]
                                 [--base-ref <ref>] [--root <dir>]
tango-swarm-runtime template list [--project <dir>] [--json] [--root <dir>]
tango-swarm-runtime template show <templateId> [--project <dir>] [--json] [--root <dir>]
tango-swarm-runtime rpc <method> [--file <json|->] [--root <dir>]
tango-swarm-runtime swarm list [--json] [--root <dir>]
tango-swarm-runtime swarm status <swarmId> [--json] [--root <dir>]
tango-swarm-runtime swarm pause <swarmId> [--by <name>] [--reason <text>] [--root <dir>]
tango-swarm-runtime swarm resume <swarmId> [--root <dir>]
tango-swarm-runtime swarm launch <swarmId> [--root <dir>]
tango-swarm-runtime swarm tasks <swarmId> [--json] [--root <dir>]
tango-swarm-runtime swarm approvals <swarmId> [--json] [--root <dir>]
tango-swarm-runtime swarm approve <approvalId> [--by <name>] [--reason <text>] [--root <dir>]
tango-swarm-runtime swarm deny <approvalId> [--by <name>] [--reason <text>] [--root <dir>]
tango-swarm-runtime swarm events <swarmId> [--after <seq>] [--limit <n>] [--json] [--root <dir>]
tango-swarm-runtime swarm messages <swarmId> [--json] [--root <dir>]
tango-swarm-runtime swarm plan <swarmId> [--file <path|-> | --mode software|research] [--root <dir>]
tango-swarm-runtime swarm takeover <taskId> --to <memberId> [--by <name>] [--root <dir>]
tango-swarm-runtime swarm set-goal <swarmId> --goal <text> [--reason <text>] [--by <name>] [--root <dir>]
tango-swarm-runtime swarm goal-history <swarmId> [--json] [--root <dir>]
tango-swarm-runtime tui [--once] [--root <dir>]
tango-swarm-runtime worker run --swarm <id> --member <id> --command <cmd> [--root <dir>]
tango-swarm-runtime worker loop --swarm <id> --member <id> --command <cmd> [--root <dir>]
tango-swarm-runtime worker review --swarm <id> --member <id> --command <cmd> [--root <dir>]
tango-swarm-runtime worker review-loop --swarm <id> --member <id> --command <cmd> [--root <dir>]
tango-swarm-runtime worker agent --swarm <id> --member <id> [--program <tango>] [--model <m>] [--root <dir>]
tango-swarm-runtime worker agent-loop --swarm <id> --member <id> [--program <tango>] [--model <m>] [--root <dir>]
```

`worker agent` is the native model-worker driver: it builds a structured task prompt from the
Swarm goal and assignment, invokes the agent program directly (no shell quoting, so newlines in
the prompt are preserved) inside the same OS sandbox with
`<program> --format json --yes --cwd <worktree> [--model <m>] <prompt>`, exports
`TANGO_WORKER_PROMPT`, then auto-commits worktree changes and records the normal deliverable.
Defaults to `--program tango --model swarm/runtime`. This selects the sandbox-only stdio relay
(`TANGO_SWARM_MODEL_STDIO=1`); the wrapper retains the session token and forwards only model
frames to `model.request`. When `swarm.modelProxy` is configured the Runtime authorizes the
request and returns the SSE body; if unset or refused the call fails closed with a generic child
error and there is no network fallback. Task audit keeps only a bounded safe reason code such as
`model_proxy_not_configured`, `model_secret_unavailable`, or `model_request_rejected`; raw RPC
messages, credential-shaped text and provider response bodies never enter the child reply or
failure evidence. An explicit other model selects direct program invocation. Unix sandbox profiles
also mask detected Runtime state and host Tango configuration files.
`worker agent-loop` repeats under lease renewal and Runtime
supervision via `worker.spawn`. Each invocation gets a new empty temporary `TANGO_HOME`
(mode 0700 on Unix). If creation fails the agent is not started. Runtime does not link or copy
`env`, `config.json`, gateway settings or model catalogs from the user's home. In particular,
providers that depend on those files are not automatically available. The HTTP Secret Broker
is a separate interface, not an automatic model adapter. A temporary home alone is not an OS
filesystem sandbox. Every task-worker invocation renews its assigned lease synchronously before
spawning the child, then continues the normal five-second renewal/watch cycle. Starting a driver
late in the lease lifetime therefore extends a still-valid lease instead of letting the first
model request cross its old expiry; an already-expired, revoked, or paused lease still fails closed
before the child starts. The startup response must name the same `leaseId` and a future
`expiresAtMs`; an empty response, missing/mismatched identity, or non-extending expiry is rejected
instead of being mistaken for a successful renewal. Native supervision also watches trusted local `swarm launch` implementer/tester `agent-loop` processes: if one exits unexpectedly while its project remains running, the Runtime records `member.worker_auto_restart` and respawns it under the same supervisor with a fresh process/fenced identity, without replaying arbitrary commands or historical exits from before this Runtime started. It allows at most 3 automatic restarts per member in a rolling 10-minute window; beyond that it stops restarting and emits `member.worker_restart_exhausted` asking for human review and relaunch. Intentional stops and paused projects are never restarted.

In the interactive Swarm TUI press `h` for the selected project's owner console. Use bare
one-based numbers from the displayed member (M), task (T) and owner post (P) lists:
`chat M text`, `supplement T text`, `steer T text`, `meeting M,M text`, `broadcast text`,
`decision P text`, `pause T`, `resume T`, `retry T reason`, `take T`, `show T`, `finish`,
`issue TITLE :: description :: caps :: [T-deps]`, `plan software|research`, `start`, `edit T title|description|risk|priority value`, `deps T T1,T2|none`, `accept CRITERION note`, `reject CRITERION note`, or
`review|partial|plan|abandon T CLOSED note`. `issue` creates a real task through `task.create`
(default capability `code`; optional fourth part accepts existing task numbers like `T1,T2` or full task IDs as dependencies); `edit` calls `task.update` for title/description/risk/priority; `deps` replaces task dependencies (validating same-swarm IDs and rejecting cycles) with `task.updated` audit; both are refused while a lease or writer is active or the task is assigned/in progress/review/completed/cancelled; the task list draws dependency arrows as `depends on T#`; `show T` displays task detail (description/capabilities/branch/worktree), attempt/rework history with failure reasons, deliverables with summary/refUri/evidence, plus handoff package; `start` calls `swarm.launchWorkers`; `finish` runs read-only
`swarm.finishPreview`; `plan software|research` submits the built-in plan through `swarm.plan`
(F2 confirmation required); `accept`/`reject` record explicit user acceptance decisions with a note
(never impersonating an independent reviewer). The desk lists acceptance criteria as `A id status`
with update actor and deliverables as `D n kind · summary · refUri · deliverableId` for result
inspection. For example, `meeting 1,3 What is blocked?`.
Enter previews writes; F2 submits, Backspace edits, Esc exits; ↑/↓ scroll. `refresh` reloads
receipts and indices, `show T` reloads the package. Read commands need no confirmation.
`take` calls `task.humanTakeover`; `CLOSED` confirms all writers are stopped for a versioned
`task.handback`. Neither a discussion decision nor a handback approves a pending action.
Owner requests run on the background RPC worker. While input is locked, Esc hides the desk
without cancelling the request. An explicit `refresh` retains the last uncertain message's
retry key for identical arguments. If the connection drops, reload the package with `show T` before retrying. A rejected
`review` (for example, uncommitted changes on the Git task branch) leaves the human hold
in place. `abandon` releases the hold but keeps the task paused until an explicit `resume T`.

The interactive Swarm TUI opens on **Needs your attention** (`0`). `Tab` / Shift-Tab cycle
Attention → Swarms → Tasks → Approvals → Activity and back, or in reverse. Attention spans
local nonterminal projects. It prioritizes pending approvals, intervention pauses, unresolved
active-lease escalations and settled delivery requiring human review, oldest known first
within each class. Acceptance alerts are deferred while a project is paused. They resume
when the project is running, execution and integration have settled, and a criterion has
failed or explicitly requires user confirmation. `Enter` inspects the exact target without writing. Selection follows full
IDs across refreshes; a removed selection requires a new choice. `h` opens the focused Owner
console. Approval confirmation and Owner F2 remain separate from inspection. Stale decisions
must be reviewed again; reconnect does not replay writes.

The live summary covers running and paused projects. Task counts reflect current states, not
attempts. Cumulative CNY spend excludes amounts already included by an active ancestor.
Loading, incomplete coverage and disconnected data must not be read as an empty queue.
The TUI uses the same IPC protocol and event stream as the CLI. It
pins Swarms, Tasks, Approvals and Activity (`1`–`4`) above the scrolling list, abbreviates
the labels on narrow terminals, keeps the selected row visible (`↑↓`/`j k`), and supports
Swarm pause/resume (`p`), approval decisions with an explicit `y` confirmation (`a` approve, `d`
deny), a new-project wizard (`n`: goal → acceptance criteria separated by `;` → optional project
root → optional template → autonomy → non-negative budget where 0 means unlimited → explicit
confirmation; it calls `swarm.define`, creates with `creationSource:"tui"` and attempts
`swarm.launchWorkers`, reporting worker failures instead of hiding them), refresh (`r`) and quit
(`q`). In Activity only, `v` switches between the selected Swarm's
progress summary (UTC, member roles, task milestones, latest successful model call per task,
failures and costs) and the raw Runtime event stream across Swarms. The summary hides routine
renewals, not lease expirations. Both views share the latest 500 events; `--once` stays raw.
Interactive input runs separately from the subscription reader and RPC worker. Event bursts
share redraws; only changed terminal rows are written. State changes coalesce over 150 ms
with an 800 ms fallback refresh. Lease renewals and member heartbeats do not force reloads.
The Tasks view shows the current assignee from the Swarm snapshot.
Connected clients replay events from their cursor through
`events.subscribe` so disconnects do not lose Activity. On a non-TTY or with `--once` it prints a
stable text snapshot for scripting/tests. `swarm approvals|approve|deny|events` provide the same
governance observations and decisions for CLI automation. `tango-swarm-runtime rpc <method>
[--file <json|->]` is an authenticated generic protocol escape hatch (JSON object from file or
stdin) covering proposals, disputes, member grants, archives/teams, templates, scheduling and any
other Runtime method.

`worker.spawn {swarmId,memberId,command?|program?,args?}` starts a Runtime-supervised worker
process through the cross-platform process-tree supervisor (default: current runtime binary in
`worker loop` mode), records its process row/ownership, rejects duplicate active workers for a
member with `CONFLICT`, and broadcasts `process.starting`/`started` + `member.worker_started`;
`worker stop {memberId,graceMs?}` stops the tree (`member.worker_stopped`), clears the member's
process id, and `worker.list {swarmId}` shows members' supervised process ids. The process
journal clears the matching member binding and heartbeat on exit, including forced pause stops;
startup also repairs stale bindings from older versions. After a cooperative pause, `swarm.resume`
queues replacement local implementer/tester `agent-loop` processes previously started by
`swarm launch` in a software-delivery team. It does not replay arbitrary shell commands, stopped
members or unknown orphan processes. `workersStarting` lists queued members, not confirmed
heartbeats; `workersFailed` lists immediate scheduling failures. Check `worker.list` for a new
process ID and heartbeat; asynchronous failures emit `member.worker_resume_failed`.
`swarm.launchWorkers {swarmId}` is the authenticated Runtime-native equivalent of `swarm launch` for TUI/HQ clients: for a running software-delivery Swarm it checks the configured model route, swarm-scoped/available secret reference and OS sandbox and `tango` on PATH, then starts supervised `worker agent-loop` processes for local implementer/tester members that are not already running, returning `started`, `alreadyRunning` and per-member `failed`. It never accepts arbitrary program paths or shell commands from the caller. `worker.diagnose {swarmId}` compares each member's binding against the live supervisor, checked OS pid, heartbeat age, and active lease expiry; it reports structured `issues` (`stale_process_binding`, `terminal_process_binding`, `process_not_alive`, `busy_without_process`, `worker_not_running`, `heartbeat_stale`/`missing`, `lease_expired_active`, `active_lease_without_process`) with concrete next actions and never changes state. `worker.repairStaleBindings {swarmId}` clears only bindings whose supervised process is absent or terminal, emits `member.stale_binding_repaired`, leaves active leases/writers intact, and returns whether each member still needs lease expiry/task takeover or writer verification.
Managed worker
processes receive only a minimal sanitized environment (PATH/HOME/TMP/locale/OS system keys);
host credential variables such as API keys are never inherited. Worker commands run inside an
OS-enforced sandbox when available: macOS `sandbox-exec` (writes confined to worktree, common Git
dir and temp; network denied), Linux bubblewrap (`bwrap`, network namespace unshared), and Windows
AppContainer (`__sandbox_exec` helper creates a per-invocation AppContainer profile with no network
capabilities, grants the AppContainer SID Modify only on the worktree, common Git dir and scratch
temp directory (including existing descendants), grants read-execute beside non-system program
binaries, and revokes the ACLs/deletes the profile after exit). On Windows, classic PowerShell
(.NET Framework) and MSYS2-based Git for Windows do not initialize inside an AppContainer
(`STATUS_DLL_INIT_FAILED`); sandboxed Windows worker commands should use native Win32 tools.
All three deny reading sibling member worktrees
(macOS profile deny + own-cwd allow; Linux hides sibling worktree dirs with tmpfs mounts; Windows
AppContainer ACLs never grant them). Environments where the native mechanism is
unavailable (for example containers without unprivileged namespaces) report degraded status via
`sandbox.status` and high-risk tasks and high-risk reviews are refused instead of run
unsandboxed (`sandbox::confinement_refusal`); low/medium tasks remain explicitly degraded in
deliverable evidence. Outbound network denial is exercised on macOS (`sandbox-exec` deny network),
Linux (`bwrap --unshare-net`) and Windows AppContainer through loopback connection probes. Deliverable evidence records `sandbox {confined, backend,
available, degradedReasons}`. Expired worker leases are swept automatically into a new attempt/fencing token or `task.attempts_exhausted`.
`worker run` is a headless worker driver: it fetches the member's active assignment, reports
started progress/heartbeat, runs the command in the task worktree with `TANGO_SWARM_ID`,
`TANGO_MEMBER_ID`, `TANGO_TASK_ID`, `TANGO_TASK_ATTEMPT` (implementation worker, 1-based), `TANGO_TASK_TITLE`, `TANGO_TASK_DESCRIPTION`,
`TANGO_TASK_RISK`, `TANGO_PROJECT_ROOT`, `TANGO_LEASE_ID`, `TANGO_FENCING_TOKEN` and
`TANGO_WORKTREE` set, automatically snapshots/commits any dirty worktree changes (`git add -A`
plus a worker commit when needed), records a command deliverable with `refUri: git:<sha>` and
evidence, and completes or fails the task with its lease fencing token. This lets an agent CLI be
used directly as the worker command, for example
`--command 'tango --format json "Implement this task: $TANGO_TASK_TITLE\n$TANGO_TASK_DESCRIPTION"'`.
Failed commands feed the normal retry/attempt-limit path.

### Command-center dashboard

Setting `swarm.dashboardPort` (non-zero) starts a local-only HTTP dashboard on
`http://127.0.0.1:<port>/`. It requires the Runtime `auth.token`: open
`http://127.0.0.1:<port>/?token=<auth.token>` once to receive an HttpOnly, SameSite=Strict cookie
(scripts may instead send `Authorization: Bearer <token>`). Cross-origin requests are rejected;
state-changing calls go through `POST /api/rpc` with `X-Tango-Dashboard: 1` and a strict method
allowlist (no shutdown/backup/upgrade methods). The static shell is also served at `/embed`,
where dashboard JS accepts the token from the URL fragment (`#token=...`) and sends it as Bearer,
so the desktop app's rail 🧩 button can embed the command center in-window while CSP
`frame-ancestors` allows only same-origin and Tauri origins. The page renders Overview, Teams,
Tasks, Activity, Deliverables, Resources and Approvals views from live Runtime state and proxies
user actions such as pause/resume, create Swarm and approve/deny through the Engine thread, so the
UI never becomes a second state authority. The create dialog populates its team-template picker from
`template.list` (plus `auto` goal-based selection) and forwards `templateId` to `swarm.create`. Teams shows effective capability grants plus allowed
directories/tools; Resources shows global concurrency capacity/queue state and per-Swarm load;
Approvals also lists proactive proposals (kind/status/priority/decision) and dispute arbitration
records (category/tier/user-required/blocked tasks/decisions).

**Tango HQ** uses the same loopback port and authenticated RPCs. The data-free WebGL shell and
bundled Babylon.js modules load locally without CDN requests. Visit `/hq` (lobby), `/hq/ceo`,
`/hq/demo` (isolated sample data, no worker creation or model calls; only this office offers
an in-page selector for 1, 3 [default], 6, 8, 12, 16 or 32 members; removed desk and screen
links return to the entrance),
`/hq/swarm/<id>` or append `/board`, `/agent/<memberId>`, `/screen/<memberId>` or `/task/<taskId>`.
IDs are URL-encoded; `?map` opens the directory. Authenticate through the Dashboard first; never
share its token in a deep link. HQ polls every three seconds while visible and keeps up to 500
recent scoped events. Computers show up to eight attributed summaries, not raw terminal output.
Heartbeats expire after 30 seconds; recent task execution evidence can indicate activity for up
to 120 seconds in reports. The office uses a stricter signal: a fresh heartbeat, running project,
`busy` member, `in_progress` task and attributed execution event for that task within eight seconds.
Idle and demo seats never type. Offline workers are not animated. In rooms with 16 or more desks,
the HUD skips backdrop blur and distant idle workers use one frozen, vertex-colored mesh each
(beyond 7 scene units, returning to full detail within 6). Close views and live typing use the
original articulated models. The extra idle meshes increase total mesh count but replace many
enabled parts at distance. Large rooms bake diffuse light on fixed matte surfaces and cull
whole off-camera seats. With WebGL 2 depth textures, a stationary view can reuse the opaque
room's color and depth until the view, size, roster or pose changes. Screens, moving figures,
signals and translucent surfaces still render live; off-camera monitor changes coalesce until
the next visible draw. Render resolution adapts from the first frame of each room in 750 ms
windows (hardware scale 1–1.75): below 28 fps increase scale by 0.25, below 20 by 0.5; recover
by 0.25 after four consecutive windows above 52 fps. Gaps of at least one second reset sampling.
Only the current room is rendered. Favorites,
recent destinations and transition preferences are local to the browser. See the handbook for controls.
### HQ 功能矩阵（`swarm_tui.rs` / `swarm_tui/owner.rs` 与 Runtime RPC）

| TUI / 其他入口 | HQ 场景入口 | RPC 与范围 |
|---|---|---|
| `1` Swarms，`j/k`，`r`，`p` | 总裁室大屏、`C` / 管理、选择项目、刷新、暂停含原因或恢复 | `swarm.list/get/pause/resume` |
| `2` Tasks | 项目白板 → 查看任务：依赖、近期进度、历次执行与失败原因、交付物摘要；暂停且次数耗尽时可填理由并二次确认增加一次机会（可能自动恢复调度） | `swarm.get`、`task.get`、`audit.query`、`task.retry`；提交前复核任务 ID、状态、尝试次数和上限 |
| 成员活动 | 点击电脑查看执行、模型、累计费用、允许工具与最近 20 条动作；只展示本项目该成员的动作摘要，不展开参数、结果、凭据或私聊正文 | `swarm.get`、`audit.query`、`action.list`；授权工具不表示已调用，未上报的调用不推断 |
| `3` Approvals，`a/d`、`y` | 白板旁审批桌、小地图或待审批提醒 → 核对申请详情，填理由并二次确认批准或拒绝 | `approval.list/decide`，仅本项目待审批项；刷新不替换确认目标，提交前重读并比对原申请 |
| `4` Activity，`v` | 白板旁活动大屏、小地图或项目诊断 → 摘要 / 脱敏原始事件、仅拒绝、成员和任务筛选、历史翻页 | `swarm.get`、`audit.query`，按项目每秒增量轮询，按序号去重，每页 50 条，断线每 3 秒重试 |
| `h` 人工工位，F2 | 人工工位、会议桌、成员私聊 | `message.list/direct/discuss`，`task.get/pause/resume/humanTakeover/handback` |
| CLI 创建向导 | 新建项目 → 只读预览 → 显式权限和硬预算 → 二次确认 | `swarm.define` → `swarm.create`，启动项目调度，不等同于 CLI 工作进程启动 |
| RPC 项目管理 | 全局资源、管理与诊断、调预算、取消 | `resource.status`、`budget.status`、`coordinator.status`、`swarm.setBudget`、`swarm.cancel` |

HQ 使用已有 `/api/rpc` 鉴权、来源和 CSRF 检查。控制台确认时固定目标，提交前重读状态、目标版本和预算；不是服务端原子版本锁，最终以 Runtime 校验为准。不会调用 `worker.spawn`、密钥或运行时管理接口。

The engine license is served at `/hq-license.txt`; maintainers can rebuild the pinned, compressed
engine with `sh crates/tango-swarm/vendor/build-hq-engine.sh`. Cargo builds use the checked-in bundle.
The clickable floor plan tracks the camera and uses the same safe landing points as the directory.
Focus moves directly to a clear position, easing only the camera angle. Compact layouts and offices
with 16+ members use 512-pixel computer textures and lower-detail curved character geometry.
`node --test crates/tango-swarm/tests/hq-art.test.mjs` checks seven layouts, 390×844 center-ray picks,
scene disposal and a 500-event burst without a GPU. Its animation timings are not rendered FPS.
For the optional browser smoke test, run `node /path/to/crates/tango-swarm/tests/hq-browser.mjs <port> [screenshot-directory]`
from a directory with Playwright installed (`CHROME_CHANNEL=chrome` for installed Chrome). It uses
an isolated browser context and mock RPCs, including a simulated disconnect and recovery.

For fixed-camera visual comparisons run `node crates/tango-swarm/tests/hq-art-shots.mjs 6f8e58e3`
(Node 22, local Chrome; set `CHROME` to the executable outside macOS). The revision must be present
locally. A disposable Chrome profile loads only Git/worktree assets via a DevTools pipe, without
starting a Runtime. Compare `before` and `after` aisle and desk PNGs in `crates/tango-swarm/hq-shots/`
(1440×900, default three-person demo).

### Secret broker references and HTTP proxy

`secret.register {name, source?, variable?, swarmId?, allowedHosts?, injectHeader?,
injectFormat?}` stores a reference to an environment variable (`source: "env_file"` reads the
private `~/.tango/env` file with 0600 ownership/permission checks, or `source: "environment"`
reads the Runtime process environment). Values are never stored in SQLite, event payloads, audit
rows, backups or Worker environments, and there is no protocol method returning plaintext values;
`secret.list` reports reference metadata plus `available`, while `secret.revoke` removes the
reference. With `source: "environment"`, the value must be present in the **Runtime process**
environment, not merely in the shell that creates the Swarm or registers the reference. A dummy
non-secret value is sufficient for an open loopback provider. If it is absent, `secret.list` reports
`available: false` and `model.request` fails before creating an Action Ledger intent or contacting
the provider.

`broker.request {secretName, swarmId, memberId, taskId?, url, method?, body?, idempotencyKey?}`
performs an outbound HTTP or HTTPS request inside the Runtime process: it validates the member
belongs to the Swarm and has the `network` capability, enforces the secret's `allowedHosts`
allowlist and optional Swarm scope, records an Action Ledger intent (`actionKind: "broker.http"`,
default `risk: "idempotent_write"`) before dispatch. Policy and approval gates apply; retry an
approved intent with the same `idempotencyKey`, actor, scope, credential reference, request and
fencing parameters. Changed requests conflict, and completed replays return metadata only.
Task-scoped requests require an active owned lease. The broker injects `injectHeader` using `injectFormat`
(default `Authorization: Bearer {value}`), updates the ledger to succeeded/failed, emits
redacted `broker.completed`/`broker.failed` events, and returns `{ok, actionId, status,
contentType, body, attempts}` without ever echoing the secret or request headers. Both `http://` and
`https://` URLs are supported; HTTPS uses rustls with certificate verification and a fixed timeout,
redirects are never followed (preventing allowlist bypass/credential leakage), responses are
bounded to 1 MiB, and host allowlist matching accounts for each scheme's default port.
Provider rate limits (`429`/`503`) are retried within a bounded `maxAttempts` (default 3, 1..=5),
honoring capped `Retry-After` seconds with exponential small backoff; each retry cycle emits a
redacted `broker.rate_limited` event and the final status/attempt count is recorded on the Action
Ledger result, while the request never fails over to hosts outside the secret allowlist.

`model.request {swarmId, memberId, taskId, leaseId, fencingToken, memberSessionToken, body, idempotencyKey?}`
is the Runtime-arbitrated model path for native stdio-relay workers. Before any upstream contact it
validates the active member session token, task capability coverage, explicit active lease/fencing
token, Swarm/ancestor state, and the configured `modelProxy` URL plus `secret_refs` Swarm scope and
`allowedHosts`. It records an Action Ledger `model.request` intent (`risk: "idempotent_write"`,
policy/approval gates apply), injects the secret header only inside the Runtime process, rewrites
the upstream model to `modelProxy.model`, buffers the upstream SSE response up to
`modelProxy.maxResponseBytes`, and returns `{actionId, status, contentType, body}`. If the proxy exhausts its bounded retries on a transient gateway status, the native stdio relay keeps the same child turn waiting and retries the model request up to 3 more rounds with 2 s, 5 s and 10 s cooldown; every round uses a fresh idempotency key on the same authorized route and does not start another agent turn or consume a task attempt. After all rounds, the worker reports `task.infrastructureFailure` with that safe reason code instead of an ordinary task failure: the lease ends, the provisional attempt row is removed and `tasks.attempt` is restored, so no normal attempt is consumed. `task.infrastructure_blocked` records the count and next time; the task is paused while the Swarm stays running. Automatic cooldown retries occur after 5 s, 15 s, 45 s, 120 s and 300 s (same preserved attempt number, new fencing token). On the sixth consecutive block the task remains uncharged and, once no active lease or writer exists, the Swarm pauses with `pauseReason: "upstream_unavailable"` and an explicit reason/hint; `swarm.resume` requeues it after the provider is fixed. Successful completion, ordinary failure, manual `task.retry` or review approval clears the infrastructure state. Prompt text,
raw response bodies, session tokens and secret values are never persisted in ledgers, events, logs
or errors; `model.request_completed`/`model.request_failed` carry metadata and byte counts only.
Model proxy 429/502/503/504 responses are retried up to 3 total attempts by default with bounded Retry-After
backoff (tested with two 429s followed by 200 SSE success); a single configured upstream only — no
unapproved host/model failover — and exhausted/non-2xx responses are passed to the caller as
failure.
Non-2xx upstream statuses are passed to the caller, which treats them as failure.
When policy requires approval (`requireApprovalKinds` includes `model.request`, or a custom
`action.begin` risk gate), the call returns an `intended` conflict with `approvalId`; the worker
relay holds the same request and `idempotencyKey`, polls `approval.list` (up to 600 s while its
lease guard renews separately), and after user approval re-sends the identical scope/digest to
dispatch the already-approved intent exactly once. Denied or timed-out approvals fail closed;
completed/failed model actions are not replayable because response bodies are never persisted.

### Acceptance drills

`tests/support/drill.rs` exercises a crash/restore drill end to end: start a real runtime
process, deliver a task through a Runtime-supervised worker into an isolated worktree, integrate
it on the Swarm branch, satisfy acceptance, create and verify a backup, SIGKILL the runtime while
another supervised worker is running, restart on the same root (stale lock metadata recovered,
orphan marked `unknown` + `process.recovered_orphaned` event), and verify delivery history,
backups and shadow-restore preparation survive. The drill then activates the verified shadow and
boots a fresh Runtime on it, querying `runtime.status`, `swarm.get`, `task.list` and the restored
backup list to prove the recovered state is live again; `restore.rs` separately proves backups
contain no raw secret values and that a restored broker secret reference still resolves against
the environment. `tests/support/concurrency_faults.rs` injects a
lease loss into one of two parallel tasks while its sibling delivers: the sweeper retries it with
a new attempt/fencing token, the stale lease is fenced out of progress/completion, independent
review approves both, and both branches auto-integrate without touching the user checkout.
`tests/support/acceptance_e2e.rs` runs the full parallel plan → review → auto-integration →
dependent verification → acceptance completion flow. The CI workflow runs the full `tango-swarm`
suite on Ubuntu, macOS and Windows.

### Backups, restore, upgrades, supervision

`backup.create` takes an online SQLite snapshot (Backup API, `integrity_check`) and copies
referenced objects into the shared backup CAS after SHA-256 verification; `manifest.json` and a
`verified.json` sidecar are written atomically. Manifest format v1, kinds `auto`, `manual`,
`beforeMigration`, `beforeUpgrade`. `manifest.json` also records `gitRefs` (project repo, ref or
deliverable name, commit) captured from Swarms/deliverables; backup verify and shadow restore fail
when a recorded Git commit object is missing. Shadow validation also checks task graph/member,
lease, approval, delegation, secret-reference and acceptance-state references. Retention keeps
`backupKeep` newest (pre-upgrade/migration
outrank regular backups at equal timestamps), never removes the last verified backup, and GCs
unreferenced backup objects. `restore --backup` builds and verifies a shadow under `restore/`
without touching live state; `restore --shadow … --activate` refuses to run while a Runtime holds
`runtime.lock`, re-validates the shadow, preserves the replaced live directory as
`restore/replaced-*`, migrates if needed and emits `restore.activated`. `runtime.prepareUpgrade {targetVersion?,graceMs?}` with active work and `graceMs > 0` enters an
upgrade drain: all running/created Swarms move to `pause_requested` with the grace deadline, new
dispatch is blocked while active leases/writers converge to safe points; if the grace deadline
expires while work or an active writer remains, the upgrade is abandoned and paused Swarms are
cancelled/resumed without switching binaries or interrupting the writer. Only after zero active
leases, writers, supervised processes and backups does a checkpoint event get recorded and a verified
`beforeUpgrade` backup + `upgrade.json` phase `prepared` are written before exit 75. With no
grace, `upgrade prepare` requires an idle runtime. The next boot checks protocol compatibility
before touching the database, runs migrations transactionally with a snapshot rollback on failure
(`rolledBack` and `upgrade.completed` events) or rejects incompatibly; state stays `Migrating`
with the pre-upgrade snapshot until the new Runtime finishes opening its store and starting the
Engine (`complete_boot`), so a startup failure after migration restores the snapshot and emits
`upgrade.startup_failed_rolled_back`. Lease rows carry the Runtime `lease_epoch`: startup bumps the
epoch, revokes prior active leases (`lease.invalidated_on_restart`, `runtime.epoch_changed`) and
re-dispatches affected tasks with new fencing tokens; stale leases are rejected with a conflict.
Idle auto-adopt probes `upgradeBinary`/current executable when enabled, records
`upgrade.adopted_idle`, prepares the upgrade and exits 75 for the replacement binary to boot.
`upgrade status --json` includes live `runningRuntime` (when reachable) and `verifiedRunningTarget`, which requires the actual running Runtime version to equal the upgrade state's target and exposes the started binary's SHA-256 for identity verification. `upgrade rollback` restores the pre-upgrade backup offline. The Runtime supervises child process trees cross-platform (Unix `setsid` process
groups, Windows Job Objects with `KILL_ON_JOB_CLOSE`), journals process lifecycle events through
the Engine, kills remaining trees during drain, and marks crashed `starting`/`running` rows
`unknown` with `process.recovered_orphaned` on next start.

## Layout

```
crates/tango-core/src/        the core: a Rust library (tango-core), no UI
  agent.rs        the loop: model → tools → model, persist + emit each step
  host.rs         assembly of a live agent: transport, tool set, event bus, hooks, checkpoints
  session.rs      append-only JSONL store (byte-compatible with the sessions the TS version wrote)
  context.rs      system prompt = base + AGENTS.md (upward + global) + skills + env
  skills.rs       /save-as-skill drafts → SKILL.md
  diagnostics.rs  after write/edit → project checker (tsc/pyright/ruff/go vet/cargo) → tool result
  scheduler.rs    tango task: due-check, leader lock, per-run sessions, Feishu webhook
  remote_presets.rs  the signed living preset file: fetch, verify, cache, merge
  gateways.rs     the three gateway sources, Kimi Code, and their live /models catalogs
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
tui/src/                     the TUI (a Rust binary that embeds the core): launch.rs the entry,
                            keys.rs the key actions, lang.rs the two languages
tui/src/app/                 mod.rs owns App state; events.rs routes terminal input, keyboard.rs
                            handles keys, dispatch.rs handles serve frames, draw.rs paints the UI;
                            tests/ groups regression tests by feature
crates/tango-guard/          the repo's own guards (docs coverage, hook tests): the tango-guard
                            binary, run as tango hooks and by CI
crates/tango-acp/            `tango acp`: the Agent Client Protocol face
crates/tango-swarm/          the local Swarm Runtime foundation (`tango-swarm-runtime`, Phase 1 M0)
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
cargo build --release -p tango-swarm        # the Swarm Runtime: target/release/tango-swarm-runtime
```

Release packages ship `tui/target/release/tango-tui` plus `target/release/tango-swarm-runtime`;
`install.sh`/`install.ps1` link or shim both, while desktop bundles remain Tango-only.

On macOS, `tui/build.rs` unlinks the previous `tango-tui` before each link so a
rebuild while tango is running does not overwrite the live Mach-O in place.
Overwriting it in place SIGKILLs the process and poisons the path (`killed`,
crash report "Code Signature Invalid") until the file is replaced or
`codesign --force -s - tui/target/release/tango-tui`. `scripts/macos-cc-fresh-output.sh`
does the same unlink as a linker wrapper if you point `CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER`
at it.

Build the guards once with `cargo build -p tango-guard` (the commands below assume it). There is
no Node and no npm in the repo: the guards are the `crates/tango-guard` crate. Among the TUI
tests is the slash-command sync check: TUI handlers, `/help`, `docs/handbook.md` and the command
list above must agree.

### Docs coverage

Docs are part of every feature: other agents may compare tango by reading these docs alone.
`target/debug/tango-guard docs-check` reads the Rust source and lists every tool, CLI flag and subcommand,
config key, serve command and frame, env var, hook event and TUI key action that the docs
don't name (in backticks or a code block, in the section it belongs to), plus a config key this
file's "Config" section names that the source never reads. The inventories are read off the source by
pattern (`match name { … }` arms, `"type": "…"` frames, `cfg["key"]`), so they are only as
exact as those patterns.

Slash commands are checked twice, against different things. A cargo test (`tui`) keeps `SLASH`,
`run_slash` and the handbook's command rows in step. `docs-check` additionally compares the
`TUI commands:` list above against the `"/…" =>` arms of `run_slash`, in **both** directions: a
command the TUI dispatches that the list omits (`tui command`), and one the list still carries that
the TUI no longer handles (`stale tui command`). That second check exists because the generic scan
cannot do it — the list is prose, so a command mentioned only in some nearby sentence reads as
documented while being missing from the list a reader actually scans. When this check was added the
list had silently dropped twelve commands (`/todo`, `/sessions`, `/discuss`, `/handoff`, `/quit`,
`/name` …); the sentence claiming a test covered it had been in this file longer than any test that
checked it. If `run_slash` is renamed, or the `TUI commands:` marker changes, the parser finds
nothing and stays silent rather than reporting every command missing.

### Adding a hook event

1. Add the event name to `HOOK_EVENTS` in `crates/tango-core/src/hooks.rs`.
2. Add a `#[test]` in `crates/tango-core/src` that names the event: a blocking (exit-2) case and a
   payload case, through the real bus — `crates/tango-core/src/host_hook_tests.rs` has one per
   event.
3. Update this file's "Hooks" section.
4. Run `cargo build -p tango-guard` then `target/debug/tango-guard hook-guard --check`. The
   hook-guard hook blocks a commit on an event without a test and on failing hook tests; don't
   work around it.
