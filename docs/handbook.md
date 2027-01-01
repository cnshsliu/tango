# tango handbook

How to use tango day to day. For installation, model presets, status and architecture, see
the [README](../README.md) and the [reference](reference.md).

- [Get started](#get-started)
- [Everyday workflows](#everyday-workflows)
  - [Sessions](#sessions)
  - [Sub-agents the model starts itself](#sub-agents-the-model-starts-itself)
  - [Background work: /bg vs /subagent](#background-work-bg-vs-subagent)
  - [Worktrees](#worktrees)
  - [Time travel](#time-travel)
  - [Permissions](#permissions)
- [Swarm Runtime (Phase 1 foundation and Phase 2 general work)](#swarm-runtime-phase-1-foundation-and-phase-2-general-work)
- [Slash-command reference](#slash-command-reference)

## Get started

0. Install: `curl -fsSL https://raw.githubusercontent.com/cnshsliu/tango/main/install.sh | sh`
   (macOS or Linux, no Node needed; it links `tango` into `~/.local/bin` and, when packaged,
   `tango-swarm-runtime` next to it), or on Windows in
   PowerShell `irm https://raw.githubusercontent.com/cnshsliu/tango/main/install.ps1 | iex` (it puts
   `tango` and `tango-swarm-runtime` into `%LOCALAPPDATA%\tango\bin` and the user PATH). Building from source and other
   options are in the reference's CLI section.
1. Set one API key. tango ships with three sources — **Tknet** (`TKNET_API_KEY`, create the key at
     <https://tknet.ai>), **TokenHub** (`HUB_TKNET_API_KEY`, <https://hub.tknet.ai>) and **Ruaara**
     (`HUB_RUAARA_API_KEY`, <https://hub.ruaara.com>). **Kimi Code** is a fourth live catalog:
     set `KIMI_CODE_API_KEY` (create the key at <https://www.kimi.com/code>) and tango lists
     `kimi-code/…` from `https://api.kimi.com/coding/v1/models`. Set the variable either in your system
     environment (`export TKNET_API_KEY=...`, e.g. a line in `~/.zshrc`) or in tango's own env file
     (a `TKNET_API_KEY=...` line in `~/.tango/env`, or in a `.env` in the project folder, which
     takes precedence; `KEY=VALUE` lines, chmod 600). Those files are read
     whenever a key is used and again whenever they changed, so an edited key needs no restart.
     Priority is project `.env` first, then `~/.tango/env`, then the system environment. With no
     key at all, tango prints this table (sites, variables, both places to set them). Any other
     provider is your own entry in `~/.tango/models.json` (docs/reference.md, "Model presets").
   `tango --models` shows every preset and which variable it reads.
   The shipped table is `shared/builtin-models.json`, compiled into the binary. Tango does not
   fetch a remote model file. Your own `models.json` wins over a built-in preset — but when a
   keyed gateway source (Tknet / TokenHub / Ruaara) or Kimi Code answers `/models`, a fetched row with the
   same id replaces your `models.json` row whole (your file is not edited), except an explicit
   `billing` policy, which stays on the fetched row.
   If the saved model is gone, tango still opens and names it: pick another with `/model`, or add
   one in `~/.tango/models.json`. With nothing to fall back to, that same line is what it prints
   as it exits. Typing `/model` rereads `models.json`, so a model added while tango is open can
   be selected without restarting. Local inference services (Ollama, vLLM, llama.cpp, LM Studio …)
   are discovered by the `local-models` skill and listed as `local/…` ids from
   `~/.tango/local-models.json`, which tango reads directly (see the reference's "Model presets").
   A model whose `apiKey` is neither an environment-variable name nor a key (a model id pasted
   into the field, a note left in it) makes every request fail as "invalid key", which reads like
   a broken model. Tango refuses such a `models.json` at once and names the model and the field,
   so the fix is obvious: put the variable that holds the key there. An optional `billing` field
   accepts `free`, `quota`, or `metered` (the default); other values are rejected by name. Free
   and quota models have zero marginal cost and bypass the monetary budget gate while selected.
   When a quota model explicitly runs out of allowance, it uses a fallback for the rest of this
   prompt and is preferred again on the next prompt.
2. Open a project directory and run `tango`. The fullscreen TUI starts a new session there.
3. Type a request and press Enter. Answers stream in, and tool calls appear as status lines
   with their durations. While an answer streams, you can type a draft or drag to select text.
   Queued output and mouse motion share redraws so they don't hold up the next keystroke or release.
   A markdown table in an answer is drawn as columns: each cell wraps
   inside its own column, and the columns stay put when the terminal is narrower than the row.
   A markdown link `[text](target)` or image `![alt](target)` draws as a filled accent chip in
   an answer **and in your own prompt** (only the label; the chip catches the eye on every
   line tone), and double-clicking it opens the target — an http(s) URL in the browser, an
   image path in the system viewer, any other path in the read-only viewer.
4. When tango wants to do something risky (delete files, `git push`, write outside the
   project — the temp directories `$TMPDIR` and `/tmp` excepted: a draft written there is
   never asked for), a dialog asks first. Press `y` to allow, `n` to refuse, or `a` to allow
   everything for the rest of the session.
5. Leave with `/exit`. Nothing else closes the session. Ctrl+C clears a non-empty
   input first; only when the input is empty does it interrupt the current reply.

Run a single prompt without the TUI:

```sh
tango "summarize the open TODOs in this repo"
git diff | tango "review this patch"
```

### Input basics

| You want to | Do this |
| --- | --- |
| Send | Enter (Alt+S always sends, also in Vim mode; while a turn runs Alt+S queues it) |
| Add a newline | Alt+Enter while idle; Shift+Enter in terminals with the Kitty keyboard protocol (kitty, WezTerm, Ghostty, iTerm2 with CSI u); or switch Enter's meaning with `/multiline` |
| Include a file | `@src/app.ts`, or a line range: `@src/app.ts#20-45`. A bare `@` lists the working directory at once (no letter of a name needed first), and narrows as you type; typing a bare name (`@handler`) also lists matching files from anywhere in the git repo, fuzzily (`@srvts` finds `src/serve.ts`); git-ignored files are left out |
| Make the model keep going | When no decision is needed, Tango carries out its own recommendation in the same turn instead of stopping after saying what it would do. A proposal or next step that needs your acceptance is presented as a `?choice` panel with the recommended option first, never as a bare question in prose |
| Ask about a file by its path | Paste or drag the full path (`/Users/me/notes.md`, `~/x.md`, quoted or with `\ ` escapes), alone or followed by your question. It goes to the model as `文件：<path>` plus your text; a bare path asks the model to read and understand the file. It is never taken for a slash command; a path that doesn't exist says so |
| Attach an image | Paste it; terminals paste a temp file path, which becomes a `[图片 #N]` chip; double-click the chip (input box or chat) to view it. If the model answers that it only accepts text — the Chinese “只能有 text” or an English “only accepts text” / “does not support images” — tango drops the picture from later requests, says so, and waits. It does not keep going without the picture, and the turn stays open for you to describe what was in it (or `/model` to a vision model and paste it again) |
| Expand a long paste | Multi-line / long pasted text collapses to a `[粘贴文本 #N +M lines]` chip. Rest the cursor on the chip (or hover it with the mouse) and a preview box opens above the input showing the first and last lines plus `… (N more lines)`; Enter or double-click expands it into the full text in place (editable), double-click again collapses it back; the full text is always what gets sent |
| Run a command | Type `/` and Tab-complete (works while a turn runs too), or open the palette with Ctrl+P. Enter runs the highlighted match without completing it first: `/mo` ⏎ runs `/model`; ↑↓ picks another row first, Tab only completes the word |
| Run a shell command | Start the line with `!`: `!git status` runs it in your local shell right away (no model turn, no permission prompt — you typed it yourself) and shows the output and exit code; multi-line output folds to its first line, double-click for the rest |
| Fill in an argument | After `/mode `, `/effort `, `/model `, `/send ` or `/resume `, press Tab: the first match goes in, each further Tab swaps in the next, Shift+Tab goes back (zsh menu-complete). Typed letters filter first; `/model sonnet` finds `tknet/claude-sonnet-5-5`. Enter runs the highlighted level/mode after `/effort ` or `/mode ` once the argument is started or a row was moved to (`/effort h` ⏎ sets high; `/effort ` ⏎ right after completing the command is the bare command). After `/model `, Enter with the menu open switches to the highlighted row — the row's whole id, not what you typed (`/model son`, ↓ to a row, ⏎ selects that model; without moving, the first match). A `groups` name is in that menu and wins a prefix match, so `/model fast` ⏎ submits `fast` (the menu stays closed when that name is the whole argument) instead of a model id that only contains those letters. After `/send ` and `/resume ` it runs what is in the input. Completing the command itself with Tab (`/effort` Tab) leaves the menu open, so each further Tab is the next level; after Esc, Tab opens it again |
| Answer a `?choice` panel | Hover lights an option and moves the ❯ pointer; ↑↓/click + Enter, or type the option number + Enter (a digit alone is never an instant pick here — the panel has a free-text answer line). One exception: the suggestion panel a `?suggest` row arms at the end of a turn — hovering it never moves the pointer (it armed itself; the mouse merely crossing it must not steer Enter), while click, ↑↓ and number+Enter work as usual. Accepting a suggestion works that task, so when the reply ends on `?done` an identical `/todo` note closes too — the same task parked as both a note and a suggestion leaves the list once, not twice. The panel is the top of the input box itself: its title sits where `idle` does, on the box's top-left corner, the keys sit at the right end of that rule, and the question and the options are rows inside the box, above where the draft goes — long questions and option labels wrap there, never cut (every wrapped row is clickable) — the question is kept whole, and the panel grows to show every line it owns: the question text, every option, the explanatory row and the answer line, as long as the screen can fit them; a box too narrow for every key shows the first ones. The last row takes your own answer: type it there and Enter sends it (the box keeps no draft row while the panel is open); the words go out framed by the ask as a lead-in (`关于…，Tango 在等你选择: `) in the conversation's language — only what you write is sent, and the ask is settled: it leaves `/todo` and never takes the panel again (a `?suggest` answered in free text likewise). An option number followed by a separator (space, `,` `，` `:` `：` `;` `；` `+` `、` `—` `|`) and more words picks that option **and** carries your supplement in the same prompt — the option's label, then your words on the next line (`1 /Users/lucas/Inn/承诺书-盖章.pdf` → option 1's full label + `\n/Users/lucas/Inn/承诺书-盖章.pdf`), with the same ask lead-in in front; a number glued to other characters (`1个文件`), out of range, or on a 下一步 preset / suggestion row stays your own answer as typed. Tab still preloads that lead-in in the input box for a longer edit. Esc clears the typed words first, then collapses the panel; the panel's title uses the same language. After the answer is sent, a read-only reference card stays directly above your answer bubble: the question, every option with its muted explanation, the picked option marked ✓, and your answer. It survives `/restart` and reopening the session, but never enters the model context — the model gets only the question paired with your answer. The options are display-only and old `?choice` blocks are left out of requests and compaction |
| Interrupt the running turn | Esc or Ctrl+C. If a dialog is open (picker, completion list, the `/todo` / `/queue` / `/problems` managers, a `?choice` panel, the「这条消息」menu), the first Esc only closes it and the turn keeps running; press Esc again to interrupt. Ctrl+C interrupts right away |
| Use a dialog with the mouse | Click a key in its hint (`y 允许`, `n 拒绝`, `esc 关闭`, `enter 确认` …): it does what pressing that key does. In a dialog with its own frame the hint is the block under it; in the two prompts that live inside the input box (a `?choice` and a permission request) the keys sit on the box's top rule at its right end, and the less common ones are rows inside. Every dialog works this way: permission, pickers, viewers, `/queue`, `/todo`, `/problems`, `?choice` |
| Reply without typing | When a turn ends, the line above the input (`─ idle ─`) always grows a `下一步` label on its right end; with uncommitted or unpushed work it also grows a `动作 ▾` (actions) button beside it, whose list holds commit / push / commit+push / commit+push+acceptance / run tests / review / commit+PR (picking one runs it). Click it and the quick replies open in the choices panel — the same panel, same place and look as a `?choice` or a predicted reply: inside the input box under its title, only ever one such panel at a time — holding the short answers that end most turns; hovering a row lights it and moves the ▸ pointer there (↑↓ do the same), so a click lands on
exactly the row that is lit; each row shows its number — press it (1-9, no Enter) to pick at once (the theme/language/… lists show their numbers too); picking one sends it as its own turn (the chat shows the short label —
`❯ 去做` — while the model receives the full preset); a click outside the box closes it. The rows: 下一步 (what should happen next?), 下个待办 (take the first open /todo note and go do it — its text becomes the prompt and it stays on the list until the model answers ?done; the row previews the task), 去做 (go ahead — do what you just proposed), 做完为止 (keep going to the end without checkpoint questions), 重试 (try again, a different way if it fails again), 先讲计划 (the plan first, act after approval) |
| Commit / push without typing | When a turn ends, the same line also grows `commit` / `push` labels when the repo has uncommitted changes or unpushed commits. Click `commit` and the model summarizes the work, writes the message and commits — one turn, nothing to type, the draft in the input box stays; click `push` and it pushes at once. If a `/commit` turn ends with the working tree unchanged, there was nothing of this work to commit (the remaining changes belong to other sessions) — the `commit` label then hides until the tree changes again, instead of offering a commit that would only say "nothing to commit" |
| Search earlier prompts | Ctrl+R |
| Recall an earlier prompt in the input box | ↑ in the input box walks the sent history — prompts **and sent slash commands** (`/model gpt-5`), minus the noise: exits and resets (`/exit` `/quit` `:q` `/exit-purge` `/purge` `/clear` `/restart` `/help` `/?`) and usage errors that change nothing (a bare `/model`, `/effort`, `/smart`, `/fast`, `/lastmodel`). The unsent draft is stashed aside and returns with ↓ past the newest; inside a multi-line entry ↑/↓ move the cursor by line first. Ctrl+R instead searches the same history in a picker |
| Jump to an earlier prompt in the chat | `/history`, or click the 🕘 at the left end of the status bar (`H` in ASCII mode). This conversation's prompts are listed where slash completion appears, oldest at the top and the newest selected; ↑↓ picks one, Enter (or a click on the row) scrolls the chat to that prompt, Esc closes without moving. Ctrl+R instead puts an old prompt back into the input |
| Park half-written drafts | Ctrl+S pushes a non-empty draft onto a session-local stack and clears the box; on an empty box it pops the newest draft. Stash A, then B, then restore B before A. Each entry restores its own cursor, collapsed pastes and image chips; the stack is not written to disk |
| Cut context before a message | Double-click a prompt bubble →「这条消息」→ **5 截断此前上下文** (Cut context before here). The model's context starts at that user message; earlier messages stay in the chat and JSONL but are never sent again. The menu's 6 回滚到这里 also rewinds code and conversation. The cut takes effect between turns and survives restart/resume; busy turns queue it safely |
| Edit a draft in Neovim | Ctrl+E, or `/nvim` |
| See a full tool output | Ctrl+O, or double-click the tool line: a built-in dialog, `y` copies, Esc closes |
| Expand a background completion command | Single-click its one-line notice, or use Ctrl+O for the latest expandable entry. Esc or Ctrl+O closes the viewer. |
| See what a still-running tool is doing | Its `⚙` line shows the command as soon as the model has finished writing it (a long `bash` no longer reads as `bash …` for minutes); double-click the line to open the whole command while it runs. The elapsed time is on the idle rule |
| See what a turn produced at a glance | Each finished turn ends with a muted `✓ 本轮：…` line: the answer's whole first line, wrapped when long, never cut; a turn that produced no answer text at all says `（本轮没有正文）` instead of repeating the previous reply's line. `/recap` instead summarizes the whole conversation |
| A turn ends with no answer | The model wrote only reasoning (a 🤖 block, no answer text, no tool call). Tango nudges it once for the real answer automatically; if the retry is empty too the turn ends with a visible `model replied with reasoning only …` error — press continue to retry, or switch with `/model` |
| Fold a whole turn to one line, or open it | Alt+F, or double-click its `Worked for 35s ⌄` line: folded, only `Worked for 35s ›` stays under your prompt |
| Open or fold a run of tool calls | Alt+G (the newest run), or double-click its `🔧 Used 1 tool, searched 1 time, and ran 3 commands ✓` line |
| Read the model's full reasoning | Double-click a thinking block to expand / collapse it |
| Act on one of your prompts | Double-click your prompt bubble: the「这条消息」menu opens **right under that bubble** — the one surface that still floats, because it names a place in the chat rather than the prompt (copy the original, edit & resend, resend as it was, quote into the input, rewind to here — code + conversation back to before that prompt, without touching the input). It covers nothing else and no longer dims the screen: no scrim, and it flips above the bubble or stays clear of the input box when there is no room below. Hover or ↑↓ lights a row and moves the ▸ pointer; Enter, a number key 1-5, or a click runs it; a click outside or Esc closes it, and scrolling the chat closes it too (its anchor moved) |
| One interaction for every pop-up list | Every `/…` picker (model, mode, session, worktree, theme, language, trust, timeline, `/permissions`, `/skills`, …) opens inside the input box like a `?choice`: its title on the box's rule, the keys at the rule's right end, the rows between the box's spines — no scrim, the conversation stays readable above it. The prompt menu, quick replies, all `/…` pickers and `/problems` share it: hover or ↑↓ lights a row and moves the pointer, Enter or a click runs it, a click outside or Esc closes it. Number keys pick at once only when the list has no text-input line; with one (the `?choice` answer line, a picker's filter query) a number needs Enter too. The `?choice` panel is inline, so clicking the chat does not close it. The mode, model and effort pickers open as a dropdown anchored to their button on the footer (growing upward), not centered; the other pickers stay centered |
| Where a prompt shows up | There are only two kinds. **Above the input**: information only, it takes layout rows and never covers the conversation (the standing to-do list, the note explaining an unconfigured model group). **Inside the input box**: it needs something from you — a choice, a hotkey, a click — so it shares the input's rounded frame, with its title where `idle` normally sits and its keys at the right end of that rule (the `?choice` panel works this way; the rest are being moved to it, see `docs/notes/2026-12-11-two-kinds-of-prompt.md`) |
| Quote chat text into a question | Drag to select it: release copies it to the clipboard and leaves a small `[ 发送到输入框 ]` label where the drag ended. Click the label and the text is quoted into the input box — a single clean line as `` `text` ``, longer text (or text with a backtick) as a Markdown `> ` quote block — so the model knows it is quoted, not yours. Any key or other click dismisses the label |
| Copy a finished reply | After each assistant reply a `[Copy]` button appears under it. Click it to put that reply's original text on the clipboard; a toast in the middle of the screen confirms. A turn that wrote only reasoning has no button. `/copy` still copies the last (or Nth-last) reply |
| Copy over SSH or inside tmux | Works by default: over SSH tango copies through the terminal (OSC 52). In tmux set `set -g set-clipboard on`; if it still fails, try `/clipboard osc52` |
| Emoji show as boxes or misalign | `/ascii on` draws them (and the thinking robot) as plain ASCII |
| Screen tears or flickers while streaming | Use a terminal with synchronized output (iTerm2, Kitty, WezTerm, Ghostty, Alacritty, Windows Terminal, recent tmux); tango sends each frame as one update |
| Check whether it's still working | The input's top rule: `idle`, — and while a `?choice` or a permission request is up, that same rule carries its title (`❓ Tango 在等你选择`, `⚠ bash · 需要确认`) and its keys instead | or a `●` with what the turn is doing, the elapsed time and the received characters — `connecting` (waiting for the first token), `thinking`, `responding`, `calling bash`, `running bash` / `running github.create_issue` / `running sub-agent` (a tool in flight, several as `running bash +1`), `waiting`, `silent 12s`, `waiting for you` (a permission dialog), `retrying 2/3`; the words follow `/language` (`空闲`, `连接中`, `思考中`, `回复中`, `调用 bash`, `运行 bash`, `等待中`, `12秒无输出`, `等你确认`, `重试 2/3` — a tool's name is not translated); a cyan band of light runs along the rule while the model's output arrives, drifts slowly while it waits between tokens, and turns a subdued violet while a command, an MCP call or a sub-agent is doing the work — for as long as it runs. Only when nothing arrives and nothing runs for 10s does the band stop and the rule dim |
| Find the logo | An empty session shows the centered TANGO wordmark (block letters, cyan gradient + twinkle) with the dancer and a hint. Your first message ends the dancer and hint but keeps the wordmark at the top of the chat, with your first message at the bottom: screenshot-friendly. It scrolls away as the chat grows, is not saved with the session, and is skipped on terminals under 20 rows or 30 columns |
| Get back to the prompt you're reading about | Scrolled up, the dim top row shows that prompt; click it to jump there. Following the bottom, it appears the moment the answer has grown past the prompt that started it (the prompt is out of sight) and names the newest prompt it can reach back to; bare continuations (继续 / continue / go on / y / yes / ok …) are skipped — the header names the last prompt with real content. A collapsed paste names nothing, so no header |
| Hop between your prompts | `alt+↑` / `alt+↓` walk to the previous / next prompt, landing it at the top of the view; the last `alt+↓` returns to the bottom |
| Search the whole transcript | Ctrl+T, then `/`. The reader is the **one** surface that still covers the screen and dims what is behind it: every prompt — permission, pickers, the `/todo` / `/queue` / `/problems` managers, a `?choice` panel — works inside the input box, and a test keeps it that way |
| Ask a side question | `/btw <question>`. The answer doesn't enter the session |
| Answer the model's ❓ panel | ↑↓ + Enter, click, or type the option number + Enter; to pick an option and add something in one go, write the number + separator + your words on the answer line (`1 路径/文件.pdf`, `2，再补一句`) — the option's label and your words go out together. Esc hides it; `/todo` brings it back |

A tool call in flight shows as `⚙ bash …` with the gear color cycling; when it finishes
the same line becomes `⚙ bash <command> · <ms>` (double-click it or press ctrl+o for the output).
A tool line always takes one row: long or multi-line commands (heredocs, loops) show their first
line, cut to the terminal width, with `…（共 N 行）`; the viewer shows the full command above the output. Interrupting a running command
(Esc / Ctrl+C) kills it at once — even a long `sleep` — marks its output `[interrupted]` and its line `· 已中断`
in the warning color instead of a red error. Pressing the interrupt key repeatedly resends it but adds only one
The interrupt reaches everything the turn is doing, not only the command: a checkpoint's git, a
hook that is running (a later hook of the same turn does not start), and the tool calls queued
behind the interrupted one. Pressing the interrupt key repeatedly resends it but adds only one
`[interrupt requested]` line. A call that never received a result does not break the next request:
on Claude and on Chat Completions gateways (Kimi included) it is answered as interrupted before the
tool ran, and a result left sitting after a later user line is moved back next to its call. A command
that fails stays one line too, in the warning color, ending `· 出错 · 双击查看`: double-click it
(or Ctrl+O) to read the error output.

A turn's reply sits under a muted `Worked for 35s ⌄` line with a rule under it (`Working 12s` while
the turn runs; a turn restored from an old session has no length to show and no such line). The turn
you are watching keeps its rows open — a fold under your eyes would shorten the block above the input and
everything above it would jump down — until your next prompt starts a new turn. The tool
calls of the turn fold into one summary line, `🔧 Used 1 tool, searched 1 time, and ran 3 commands ✓`
(or `⌄` once it is open): it counts the other tools, the web searches and the bash commands, and shows
`✗` when a call in the run failed. The thinking between those calls folds with them; the call still
running and the thinking after the last call keep their rows, and a lone call stays a row. That is the
middle of three levels: double-click the `Worked for` line (or Alt+F) and the whole reply folds to that
one line, `Worked for 35s ›`; double-click the summary (or Alt+G) and the run's rows open under it, each
thinking block still expandable by double-click. The answer text itself is never folded at the middle
level, and Ctrl+T's transcript always has every row.

Reasoning the model streamed shows as a block headed by an upright `🤖` (the text after it is dim
italic), with a `┃` bar on its left. The whole
text is kept: short reasoning shows in full, a long block collapses to its first 3 lines, the last one ending in
`… 双击展开思考（还有 N 字 · 共 M 行）` (no line of its own). Only the first collapsed block names
the double-click; the rest just end in `…（还有 N 字 · 共 M 行）`. Double-click any block to expand or collapse it; Ctrl+T's transcript always shows thinking in full. While the
turn runs, that bar's color scrolls down the newest thinking block (in 256 colors on
terminals without 24-bit color; once idle, or with `/animations off`, it is a flat dim bar).
A model that wraps its reasoning inside the reply in XML `<think>` tags is handled the
same way: the reasoning is split out into a `🤖` block and the tags never show. A session
saved before that fix still carries them in its text, and resuming it splits them too — the
reasoning shows as a collapsed `🤖` block, the answer clean.

While a turn runs, Enter queues your next prompt instead of interrupting. Queued prompts
are sent in order when the turn ends. A prompt that arrives while a turn runs **opens the
manager right away** — the expanded list you see the moment something is queued — unless a
permission request, the full-access card, a picker or a pending question owns the box's rule.
Otherwise the queue is **always expanded** above the input — a header, one row per queued
prompt with `[改] [并入] [删]`, a `[全部并入] [清空]` row, and a separate rule line between the
queue and the input box. It never collapses to one count line while items wait, and typing in
the input does not hide it. `/queue` still focuses the keyboard actions (`↑↓`, Enter, e, d, a, c,
esc) on the same rows. The buttons are bold accent-coloured text — no filled white chips (the
status bar's badges are the only filled blocks left).

`[并入]` (or Enter on a row) steers: the running model call stops at once, what it already
wrote stays in the chat and in the conversation including file edits, and that sentence is
handled next as the next user message (with no turn running it goes out as a prompt of its
own). `/undo` still rewinds by hand. `[改]` takes the prompt out of the queue and back into the
input box — text and image chips — to change and send it; what you were typing is pushed onto the
Ctrl+S stash stack, so repeated edits never overwrite an older parked draft. `[删]` drops
it and sends nothing. It works without a mouse too: ↑↓ (or `j`/`k`, `1`–`9`) picks a row, Enter
steers it, `e` edits it, `d` deletes it, `a` steers all (one next message, so the call stops
once), `c` clears, Esc closes, and `/` steps it aside so a command still reaches the input box.
The manager is the lowest claimant of the box's rule: a permission request, the full-access
card, a picker or a pending question takes it and the queue collapses back to its line rather
than drawing a second frame — and `/todo` and `/queue` never hold it at the same time. Once the
queue is empty the manager closes on its own. Typing while it is open steps it aside — the
draft wins, and the keys go to the box instead of acting on rows. Alt+Enter does the same for what you're typing: the running model call
stops and your text is handled next. If no prompt of yours is running (it just ended, or an
automatic goal or loop turn runs), the words wait at the front of the queue instead. Ctrl+C (or Esc) stops the current
reply and keeps the queue. A steer sent after that interrupt, while the turn is still stopping, still continues with the steered text. Interrupting again before that continuation begins cancels a steer already accepted.

If you'd rather have every Enter during a turn join it, run `/queue auto append`. From then on
Enter while busy works like Alt+Enter, and nothing queues. `/queue auto off` brings queueing
back, and `/queue auto` shows which mode is on. The setting lasts until you quit Tango; it is
not saved to config.

## Everyday workflows

### Sessions

Every conversation is a session, stored as an append-only JSONL file in
`~/.tango/sessions/`. Sessions are tied to the directory you started them in. A session nothing
was said in is not kept: it is not listed (`/sessions`, `tango --sessions`, `-c`), its file goes away
when the tango that opened it exits without a prompt in it, and the ones a killed start left behind
are swept on the next start.

| Task | Command |
| --- | --- |
| Continue the latest session | `tango -c` |
| Check the environment from the shell | `tango doctor`: the `/doctor` checks — git, tango home writable, the model's key (never the key itself), proxy, node, secret redaction, language servers and how to install a missing one — printed, then back to the shell; no session is opened. `-m <id>` checks another model, `--cwd <dir>` another directory |
| Pick a session from a list, then resume it | `tango -r` with no id: the TUI opens with the session picker; pick one and it resumes that session, Esc leaves you in a new session. `tango --sessions` lists them in the shell instead (id, date, messages, directory, name or first prompt) |
| Open a specific session | `tango -r <id or prefix>` (the id's last `-` part also works, e.g. `tango -r 0ad2040a8182`; a unique prefix of that last part, or extra characters after it, still resolve), or `/resume` inside the TUI for a picker. If the session's directory no longer exists, it runs in the directory you start tango from, for that run, and says so |
| Start fresh, same model and mode | `/clear` (also `/new`) |
| Go back to the previous session (e.g. from a subagent's session to its parent) | `/back`; `/forward` undoes it |
| Name the session | `/rename <name>` |
| Alias the session | `/alias <alias>` |
| Keep an idea for later | `/someday <text>` |
| Log in to Grok: the session switches to the login's flagship model (`xai/…`, the dearest reasoning model of `api.x.ai/v1/models`) unless it is on an `xai/…` model already; the config default stays — `/model <id> save` makes one the default, `/model` lists the rest under **Grok login** | `/login grok` |
| Search all past conversations | `/find <text>` |
| Trim old sessions from the shell | `tango --sessions --idle 7d` lists what has been unused for 7+ days; `tango sessions gc --idle 7d` shows what it would trim (dry run), `--trash` moves those to the recycle bin (`~/.tango/sessions/.trash/`, undo with `tango sessions restore --last`), `--purge --yes` deletes them permanently. The recycle bin keeps its files for 30 days (`trashRetentionDays` in `config.json`; 0 = forever) and a background cleanup on the next session open removes what has expired — or do it now with `tango sessions purge --expired [--days N]`. Bulk trims never touch the current session, a live one, a pinned one, one with a goal, or the newest session of each project (unless `--no-keep-latest`). "Idle" is the newest timestamp in the log — renaming a session does not reset it |
| Reclaim disk from stale files | `/storage` in the TUI, or `tango sessions cleanup` from the shell: a dry-run list of empty sessions, expired recycle-bin files, orphan snapshots / locks / goal files (count + MB each); Enter on a bucket cleans just that one, `--apply` does the same from the shell |
| Filter and page the session list | `tango --sessions --state live\|closed\|archived\|pinned\|trash --since 7d --search <text> --cwd <dir> --sort activity\|messages\|size --limit N --offset N --json`; `archived`/`pinned` are marks the session manager sets |
| Ask the model about an earlier chat | Just ask ("what did we decide last time about X?"). It searches past sessions itself |
| Export a transcript | `/export md` or `/export html` (written to `~/.tango/exports/`) |

Long sessions fill the context window. The status bar shows usage and turns yellow at 60%
and red at 80%. Tango compacts older history automatically at 75% of the model's context
window (change it with `/autocompact`), or you can run `/compact` yourself. When the
provider reported input tokens on the last reply, that count plus whatever was added after
it (tool results, the next prompt) is the 75%. With no report, tango estimates the same
parts: messages, the system prompt and the tool schemas. A provider rejection that says the
prompt exceeds the context length compacts and sends that request again, and the turn
continues. `/context` shows what takes up the space.
Compaction keeps your most recent turns word for word (about 20 000 tokens' worth) and turns only
the older part into a structured summary: goal, constraints, progress, key decisions, next steps
and critical details such as paths and error messages. Compacting again updates that summary, so
early decisions are not lost after several compactions.

To move work between sessions, use `/share <session>` to send a brief of this session to
another one, or `/takeover <session>` to pull another session's work into this one. Neither
command rewrites the other session's history, and neither ends the session you send from:
after `/share` you stay in the current session and keep working, so it doubles as "copy what I
have so far into that session". The brief is a summary, not the full transcript. To send the
conversation itself, use `/share --full <session>`: it copies every user and assistant message
(tool calls as one line each, tool output left out) without asking the model, so it is instant and
works while a turn runs. Over ~40k tokens the oldest turns are dropped first. `/share` was called
`/handoff` before; the old name still works but is no longer offered. `/orch` is a single entry point
for the whole family: bare `/orch` (or `/orch` + Tab) lists the modes and prefills the one you pick,
and `/orch share …` / `/orch send …` / `/orch takeover …` / `/orch fork …` behave exactly like the
standalone commands.

Add `--run` to `/send` or `/share` (including `--full`) to ask the target to **auto-start** a turn on it
and **auto-feedback** the result. The target's `/autorun` policy decides: default `auto` runs it while
idle, `ask` confirms first, `off` ignores the flag. Auto-runs are bounded: a wake carries a depth and
stops at `autoRunMaxDepth` (default 2), the feedback carries depth+1 and is non-wake at the cap, and
`autoRunPerHour` (default 6) caps auto-starts per hour — two sessions cannot reply-loop. A handed-off brief is picked up by the target
on its own: if that session is open and idle it merges within ~2s (no message needs to be sent
there); a running turn finishes first, and a closed session merges it when reopened. Like mail,
receiving never starts a turn by itself.

For a quick word instead of a full brief, `/send <session> <消息>` messages the other session's
user: it appears in that session's chat while it is idle (within ~2s; a running turn finishes
first) and is part of the model's context from its next prompt; several messages arrive in the
order they were sent. Mail is delivery-only — receiving
never starts a turn, so two sessions cannot reply-loop on their own — and messages expire after
7 days. Remember that a received message does reach the other session's model, i.e. it can
influence its behavior; permission checks still apply to whatever it then does.

### Sub-agents the model starts itself

For investigation the model can delegate on its own with the `task` tool. You don't type a
command; you see a tool line such as `⚙ task explore · find where tokens are refreshed`. While
the sub-agent works, that line shows its latest step and the model it runs on
(`⚙ task explore · anthropic/claude-x · 第3步 grep 英智`). The model named is the resolved
provider/model the child actually got — from `model` in its definition, else `roles.subagent`,
else the parent's model, taking the first usable entry of that group — and it changes on the line
when the child fails over to another model mid-run. The finished report's header carries it too:
`[explore · session 1a2b3c4d · anthropic/claude-x]`. A background run says it in the `⑂ 后台 …`
notice. When
it ends, the sub-agent's report goes back to the model, which carries on from there. Ctrl+C
stops the sub-agent too, including a model call already in flight. The model still gets what
the sub-agent had found so far.

Click a running (or finished) `⚙ task …` line — any wrapped row of it — to expand an
inline window showing the starting model, commands, tool output and public replies.
The window opens as a three-line strip right under the line; the `⤢` button in its
top-right corner grows it to what the terminal can spare (half the screen, capped), and
`⤡` folds it back to the strip. Clicking the line itself closes the window.
Tango records activity from the first progress event, even when
the window is closed. Scroll back through long results without leaving the conversation. Rolling the mouse wheel over an open window scrolls that task's log on its
own, without moving the chat: scrolling up pauses tail-following (`N lines up · paused`) while
new events keep arriving, and scrolling back to the bottom resumes following (`following`).
Re-opening a folded window always starts at the tail. Concurrent sub-agents — including two
runs of the same agent — each keep their own log under their own line. Private reasoning
(`thinking` blocks) is never sent to the screen, and known secrets are replaced with
`[REDACTED <name>]` before any log or step summary leaves the host.

- `explore` is read-only. The model sends it to search the codebase, explain how something
  works, review a change or research the web, so that dozens of file reads never fill your
  session's context. It can run in the background: the model keeps working, its launch row
  and `/tasks` row show the live stage, and the report arrives later. A `⑂ 后台 explore … 完成`
  notice tells you when.
- A configured read-only `reasoner` returns its report before the main model continues, even if
  the model asks for background execution. This keeps a one-shot run from exiting before the
  second opinion arrives. A missing or interrupted report is a failure, not a completed handoff.
  A foreground `reasoner` is also time-bounded by `reasonerTimeoutSeconds` in `config.json`
  (default 120 seconds; only positive numbers count): if the model call is wedged, the wait ends
  at the timeout, the reasoner's task is cancelled and the main model receives an error naming
  the timeout and carries on — your turn never hangs on a stuck handoff. Only the usage
  received up to the deadline is charged to the session (counted once); a late finisher is
  charged nothing and its report, arriving after the timeout, is not delivered to the model.
  Every other foreground sub-agent (`explore`, `general`, …) has the same protection with
  `subagentTimeoutSeconds` (default 1800 = 30 minutes), and both limits are additionally capped
  by the parent turn's remaining `waitGuard.turnMinutes` deadline — a stuck child can never
  hold the parent turn open for hours. When the child's own request is stalled and retrying,
  its `⚙ task …` line is updated with a `retry …` reason so the window shows it is waiting on
  the provider instead of looking busy. Web fetch/search, LSP and MCP calls are also bounded by
  the parent turn's remaining deadline and by Ctrl+C, even when their own network/protocol
  timeouts are longer. Ctrl+C still stops everything at once.
- `general` can edit files and run commands in your current directory. It goes through the
  same permission prompts as the main session. It can also run in the background
  (`background: true`): the launch returns immediately, its progress steps update the launch
  row and the Background Center (latest stage and full log tail), and its report arrives later
  as a message. Background writable agents share this checkout
  with you and each other, so keep their edits disjoint. In plan mode and `readonly` mode the
  model can only use read-only sub-agents.

To get a sub-agent, just ask ("use explore to find every caller of X", "review this diff with a
sub-agent"). Each run is saved as its own session. They are hidden from the `/resume` list; the
tool result shows the session id, so `/resume <id>` opens the full run. `/agents subagent
<model>` puts sub-agents on a cheaper model.

Define your own in `config.json` with `subAgents`, for example a read-only reviewer with
fixed rules. `/agents` lists them all. See docs/reference.md "Sub-agents: the task tool" for the fields.

Pick `task` sub-agents for questions and reviews in the current checkout. Pick `/bg` or
`/subagent` when the work should happen in a separate worktree while you keep going. `/tasks`
shows all background work — shell processes, `/bg`, `/subagent` and `task` workers — in one
panel.

### Background work: /bg vs /subagent

Both commands start a separate tango process in its own new git worktree (`bg-<id>`), so the
work never touches your main checkout and your current session stays free. The background
process runs in `auto` permission mode: nobody is there to answer prompts, and the worktree
can be thrown away.

| | `/bg <prompt>` | `/subagent <task>` |
| --- | --- | --- |
| Use it for | A larger job you will check on later | A small, self-contained job whose result you want here |
| Model | `subagent` role (`/bg --long` uses `longContext`) | `subagent` role |
| Result | Its own session. Open it with `/resume`, come back with `/back` | A `⑂ subagent … 完成：…` summary added to **this** session, in violet so it stands apart from the main agent's replies |
| Main session | Not touched | Shows the summary within about 2 seconds of the task ending, also while a turn runs (marked `本回合结束后写入会话`). The summary enters the conversation, so the model sees it, when the turn ends. A session that was restarted or resumed meanwhile still gets it, exactly once |

`/subagent` was called `/subtask` before; the old name still works but is no longer offered.

Both kinds show up in `/tasks` — the Background Center — with their status (`running`, `done`,
`failed`, `stopped`) and session id. Running `task` workers also show their latest live stage
(for example `第3步 bash cargo test` or a short public text update) from `task_progress`, while
their full run stays in the session log. The TUI also pins a compact `▶ 后台运行中 (N)` strip
directly above the prompt input box listing the newest Running items from `/tasks` with an
animated spinner, their elapsed time and latest live stage (the TUI redraws on its ~120ms beat
while any background work runs, even when idle); clicking the strip opens the full Background
Center, and it steps aside while the Center itself or another manager/question owns the box. The panel groups the work into Running, unread finished and
History (running items always show; history defaults to this directory, `d` widens it to every
directory, `f` filters by status). The wheel scrolls the list window three lines at a time and
a click picks a row (↑↓ keeps the selected row in view); moving the mouse over rows changes
nothing, so rows sliding under a resting pointer while wheeling cannot steal the selection.
Unread finished is only for completions that ask for you — a
failure, or a `notify` result you have not marked read yet; most work ends quietly in History.
History is replayed on restart through the quiet startup refresh, so last session's finished and failed work is still there — never as running, and
without a badge. Each row carries buttons: 日志 (the item's log tail), 会话 (switches to the
session itself, like `/resume <id>` — `/back` returns here), 停止, 已读 and 工作树 (opens the
worktree in your file manager). 日志 and 工作树 are read-only: they open a view, they change
nothing. 会话 is the exception — it switches this window into that session (recoverable with
`/back`), so while a turn is running it is refused with a quiet notice (`回合进行中，结束后再切换会话`)
instead of tearing down the running round; the same check runs again when serve's answer arrives,
so a turn started while the resolve was in flight cancels the switch too (`回合进行中，已取消切换会话`)
instead of killing the round that just began. A row missing the thing an action needs (no log file,
no session, no worktree) says so in a quiet notice and sends nothing. The same list drives the
`BG ▶2 · ✗1` label on the input rule: how many tasks are running everywhere (running ignores
the directory filter, like the panel), then what finished and asks for your attention in this
directory — `✗` failures, `✓` unhandled `notify` results, exactly what the panel's unread
section shows by default; whichever counts are non-zero show, separated by `·`, and a finish that
simply folds into the model's next turn is not in the label (the `⏳` status line speaks for
those). `d` widens the panel, not the badge. Click the label to
open the Center. `/stop <id or uid>` resolves through the same list, so it and the panel's 停止
send the same request: an exact uid wins, a display id several rows share stops the running row
when exactly one is running, and when that is ambiguous nothing is stopped — the notice points to
the panel (select the target row, press `s`); an id the list has not cached yet keeps the registry
stop (its reply refreshes the badge at once). A `task` worker has no stop command, so stopping it comes back still running with a
note (the row and badge stay running) instead of a success claim; a row that was already
finished answers 无需操作 the same quiet way.

A background item that finishes while tango is open shows up in the panel at once, without
typing a prompt: the running count drops, the row lands in History — or in unread finished
(`BG ✓1` on the input rule) when the finish asks for you, see the unread rules below — and one
chat line says what happened — `✓ 后台 <id> 完成：<title>` for a done
item, `✗ 后台 <id> 失败：<title>` for a failed one (已停止 / 状态未知 for the other endings, the
title redacted like every other notice, never the log). That line is the shell process's / `/bg`
task's; a `/subagent` or `task` worker keeps its own `⑂` notice (the summary / the report line)
as the one completion line, so nothing prints twice. That is the UI channel only: whether the
model is told or asked to continue (`onComplete`: `notify` / `continue`) is a separate channel
and never delays the badge, the panel or the notice. With `continue` (the default), the TUI,
the ACP adapter and the desktop window each schedule serve's `background_reconcile` by
themselves using the same handshake — no extra "continue" from you — and it runs ONE normal
model turn with the finished work enumerated: command, status, timestamps, a bounded redacted
result tail. For work you're waiting on, Tango is asked to summarize the outcome, evidence,
remaining work and next step, and to continue authorized work. The TUI shows counts of
successful, failed and still-running jobs even if the model has no new information (`…`).
Failures show a warning with job IDs; open `/tasks` for logs. Predicted replies step aside
automatically; real choices, secret entry and drafts still take priority. `notify` (e.g. a dev server's
`onComplete: "notify"`) only updates the Center and never starts a turn. Each client sends the
batch only at its own safe boundary: after your first prompt in this serve, with no turn
running and no queued prompt; the TUI additionally waits for an empty draft/image box and no
picker/popup/permission request/unanswered `?choice`/open manager, ACP waits for a loaded
session, idle between prompts and no pending permission ask, and the desktop waits for
connected, idle, empty draft/images, no permission dialog, picker, choice panel or queue.
Completing work while you are busy or typing waits until those clear; the check also runs on
each client's heartbeat, so it does not wait for another keypress. A new completion arriving
during a turn is kept for the next batch.

A batch is offered once: receipts live in `background-state.json` and are marked handled only
when that turn succeeds. If the server is busy, it declines and the client retries with
backoff; a model failure also retries with backoff (a few attempts), then keeps the receipt
pending for your next prompt or a new completion instead of spinning. Interrupting the automatic turn stops
it and keeps the results for your next prompt. A restart never starts an automatic turn: before
your first prompt in a new serve, old history stays quiet; if you send a prompt first, it claims
and rides the pending results as harness context, and a server-side reconcile request racing
your prompt either declines (`busy`) so the batch rides yours, or — if it claimed the turn first
— runs once and your prompt queues behind it, never as a duplicate injection. `notify` items are
never included.
Unread rules: a live finish is unread only when it asks for you — a failure (`✗`), or an
unhandled `notify` completion (a shell process started with `onComplete: "notify"`, a `/bg`
task). Everything else is quiet and goes straight to History: a done `continue` result is folded
into the model's next turn, a `/subagent` or `task` worker writes its summary back into the
session, and a stop is your own doing — no `• `, no 已读 button, no badge count. Serve decides
this when it emits the `finished` frame, stamps the frame's item with the answer and persists
the marker (`background-state.json`), so a cache refresh (`d`, `/tasks`, a new `/bg`) or a
serve/TUI restart keeps the row's unread state and its count in the `BG` label (`✗n` for
failures, `✓n` for unhandled `notify` results, alongside `▶n` while work runs). Only a live finish can
become unread: a finished frame for old history at startup updates the cache quietly, with no
unread mark, no badge count and no notice; and a repeated finished frame for the same uid adds no
second notice and never re-marks a row you already read. Mark a row read with its 已读 button (or
`r` in `/tasks`): the cache and the badge clear at once and `background_mark_read` goes out with
the uid.

The task's file changes stay in its worktree. To bring them into your checkout, run
`/worktree merge bg-<id>` (see below). Merging only picks up committed changes, so if the
task left uncommitted edits, commit them in the worktree first. Set role models with
`/agents subagent <model>` and `/agents longContext <model>`. Without them, the current
model is used.

### Code navigation

Ask "who calls `searchOutcome`?" or "what type does `run` return?" and the model uses the `lsp`
tool: definitions, references, hover, file outlines, project-wide symbol search, callers and
callees, answered by the project's language server rather than by text search. TypeScript and
JavaScript work in any project with `typescript-language-server` in `node_modules` or on `PATH`;
Python needs `pyright-langserver`, Rust `rust-analyzer`, Go `gopls`, C/C++ `clangd`. tango
doesn't install them on its own. When one is missing, the model tells you and offers the install
command for your machine (`rustup component add rust-analyzer`, `npm install -g pyright` …); say
yes and it runs it through a permission dialog that shows the exact command, then carries on with
the server. Say no and it falls back to grep. `/doctor` shows which servers you have and how to
get the rest. The first question in a project takes a second or two while the server loads it.

The same servers report to you, not only to the model. After tango edits a file, the server's
diagnostics for it appear as ` ✗2 ⚠1 /problems ` in the status bar (errors, warnings; click it) and
in `/problems`, which opens **inside the input box** — `诊断 (N)` on its rule where `空闲` sits, the keys (`↑↓ 选 · enter 填入 · y 复制 · x 清空 · esc 退出`) at the rule's right end, one row per diagnostic between the box's spines with a `[填入]` button each — and Enter (or `[填入]`) turns that row into a ready-to-send fix request. Problems in other files
that the edit caused still come from the project checker, in the tool output the model reads.

### Long-running commands (dev servers, watchers)

The `bash` tool runs PowerShell on Windows and a login bash everywhere else; its description tells
the model which one it is writing for. Either way, stopping a command stops everything it started.

A normal `bash` call waits for the command and is killed after 120 seconds — or after the
`timeout` the model asks for, up to 10 minutes whatever that is. A longer wait than that is
not a foreground call: it belongs in the background, in a scheduled task, or in a turn that
ends and says what it is waiting on. For `npm run dev`,
`cargo watch` or anything else that keeps running, ask the model to start it in the background
("start the dev server in the background"). It calls `bash` with `background: true` and gets an
id like `p1` straight away, so the turn goes on. Later it reads the output with `process_logs`,
stops it with `process_stop` and lists everything with `process_list`. Up to 8 can run at once,
and all of them are killed when tango exits (`/exit`, `/restart`, or a one-shot / task run
ending): SIGTERM first, then SIGKILL after 2 s — nothing keeps running after you quit. A
backgrounded call can also pass `onComplete: "notify"` — for a dev server you want running but
never talked about, its finish only updates the Background Center and the ✓/✗ notice, with no
model turn offered; the default is `"continue"` (see the automatic reconciliation below).
A backgrounded call can pass `resourceKind`: `job` (default), `service` (a dev server/API),
`watcher` (file watcher/poll loop) or `persistent` (a database/queue that must survive), and
`dependsOn: ["p1", …]` to declare which processes it consumes. Only temporary `service`/`watcher`
resources that this serve itself started are reclaimed automatically — once every dependency and
consumer has exited and a 5-minute idle grace has passed; `job` and `persistent` are never
auto-reaped. The Background Center keeps services/watchers visible with their `resourceKind`, but
does not count them as running work (they are reported as resources instead). On Unix background
bash uses `pipefail`, so a failing stage in a pipeline is not concealed by a successful last
command. Limitation: ownership is per serve instance and identity comes from the process table,
never PID/command matching alone; processes from another tango/shell are never reclaimed.

When a background process ends, what became of it is written down (`~/.tango/bg-results/`,
keyed by the directory it ran in: the command, how it ended, its last 40 lines). You see a `✓`/`✗`
notice in the chat at once **without typing anything** (the Background Center's badge, panel
and its own ✓/✗ line update at once, from the live `started`/`finished` frames — see
`/tasks` below), and **the next
prompt in that directory is told**, as a `[background results]` line before your message — so
a CI watch started in the background needs no polling and no `process_logs` to be useful:
push, start the watch, end the turn, and the answer is in the conversation next time. Results
from before tango was started are not announced (they are not news); the file keeps the last
200 per directory.

### Turns that wait

A turn should not sit still. Tango watches every turn for the shapes of waiting and says so
in the conversation, as a `[wait guard]` line the model reads at its next step:

- **waiting for CI** — a command that polls something outside the turn (a loop around `gh api
  …/actions/runs…` or `gh pr checks` and a `sleep`, or `gh run watch`) is told on its *first*
  call that the result is not a precondition of the next step: push, then move on or end the
  turn, and look the result up once later. A bare `gh run view` after the fact is a lookup, not
  a wait. This is deliberate: on a push-to-main workflow the checks ran locally before the push
  and CI is an asynchronous signal, so waiting for it holds a turn for information the next step
  does not need. (The working rules carry the same line, so the model avoids it by design.)
- **`sleep` in the foreground** — after 30s of `sleep` asked for in `bash` calls, the turn is told
  to report where things stand, or to put the wait in the background (`background: true`) or in a
  scheduled task instead.
- **the same call in a row** — three identical tool calls in a row ("check the CI run again") earn
  the same note: a repeated probe is waiting in disguise.
- **the same file, over and over** — five read-only looks in a row at one region of one file
  (`sed` / `grep` / `cat` of `tinode-db/main.go` around the same lines, or the `read` / `grep`
  tools; a line or two either way still counts) are not a search anymore. Tango takes the
  repeats out of what the next request sends — the first look stays, the log keeps every
  line (`/transcript` still shows them). That includes a run already sitting in the middle
  or at the end of the transcript, so a later `continue` does not resend it. On a **group**,
  the turn continues on the next model. The stuck model is skipped for the rest of the
  process, the same way a dead key is, so the next prompt does not start on it again;
  `/model` clears the skip. The last model in the group stops the turn instead of looping.
  A **pinned** model stays: the repeats are still left out, it continues once on that
  shorter context, and a second run in the same turn stops. Reads of different files, or of
  the next chunk of a long file, do not count. A write in between ends the run.
- **the same test failing in a row** — a test or build family (`cargo test`, `go test`,
  `npm test`, `node test/…`, `pytest`, `vitest`/`jest`, `make test`, and the builds; matched on
  the runner, so a changed flag or path is still the same family) that fails four times in a
  row is told, **on the fourth failing result itself**, to stop and change method: shrink to
  the smallest reproduction, write the hypotheses down and rule them out one at a time, and
  check that the probe being read would show a success too. A success clears the count; reads
  and other calls in between do not; a failing `ls` is not a loop. The reminder repeats every
  two further failures.
- **the clock** — after 15 minutes the turn is reminded; at 30 minutes it is stopped and told so.
  Everything done is saved, and "continue" carries on from there. The stop reaches into a
  running command: a `bash` call that is still going at the budget is killed there, and its
  output says so — a single long call (a CI wait with `timeout: 2400`) cannot hold the turn
  past its budget. A turn that only waits is time
  you cannot see or use, and the model cannot see the clock — tango can.

For short inventory requests such as “what worktrees/branches do we have for this project?”
or “查看当前分支”, tango skips planning and allows one read-only lookup. A single shell call
may combine `git worktree list && git branch -a`. Builds, edits and pushes are blocked in
that turn. Ask for changes explicitly in a separate prompt if needed. This fast path is
separate from the wait guard; see [the reference](reference.md#lookup-limits).

The waiting rules above use `waitGuard` in `~/.tango/config.json`: `false` turns it off, and
`{ "sleepSeconds": 30, "minutes": 15, "repeats": 3, "turnMinutes": 30 }` is the default (a `0`
switches one limit off). Background commands are never counted — a `sleep` there is not holding
the turn.

### Behind a proxy

Set `http_proxy`, `https_proxy` and `no_proxy` as you would for curl, and tango's model requests go
through the proxy. `no_proxy` is honoured, so a local model address goes direct.
to start itself once more to turn them on, which costs about a tenth of a second and changes
nothing else.) Models listed in `no_proxy`, such as a local Ollama, are reached directly. `/doctor`
shows how the proxy is being handled in the line `proxy`.

### When the model endpoint fails

A request that fails before the model sends anything (connection reset, DNS failure, timeout, rate
limit 429, gateway 502/503/504) is retried automatically. The chat shows
`⟳ 请求失败（connection reset [ECONNRESET]），1 秒后第 1/3 次重试…` while it waits 1s,
2s, 4s — one line, which the next attempt replaces, so only the newest attempt
stays on screen. Press Esc to stop waiting. After the last retry the error is shown as
before, with "gave up after 3 retries". The count is configurable: `"retries": 5` in `~/.tango/config.json` (0-10,
default 3; `0` turns it off), or per model with `retries` in `models.json`. A wrong key (401/403)
fails at once, since retrying cannot fix it — fix the key in `~/.tango/env` (or the project's `.env`) and send again: the files are
re-read whenever they changed, so a running tango picks it up without a restart. A reply that breaks off midway is not retried,
because tango would have to throw away the text it already showed — with one exception:
`hub.tknet.ai` and `hub.ruaara.com` answer a busy upstream with `service_unavailable` *after* the
first token, and that half an answer is worth nothing, so there tango clears what it showed
(a `reset` stream event), says so on the retry line, and asks again. Any other model can opt in
with `"retryMidStream": true` in its `models.json` row, or opt out with `false`.

A model marked `"billing": "quota"` is different only when the provider explicitly says its
allowance is exhausted (`insufficient_quota`, HTTP 402, or equivalent text): that response is not
retried internally, including when it arrives as HTTP 429 or a stream error. The next chain model
serves the rest of the current prompt, and the quota model is tried first again on the next prompt.
An ordinary 429 without exhaustion evidence keeps the retry behavior above. Free and quota models
have zero marginal cost and do not trigger the monetary budget gate while selected; a metered
fallback is gated before its first request is sent.

Work you did not ask for is quiet about all of this: session warming and a goal's done-check
retry on their own without a retry line in the conversation — they are not your turn, and their
failures are not news.

One connection serves one endpoint for the life of the process: the connection (and its TLS
handshake) is kept and reused, so a provider is not being reconnected on every request — that
alone is what a busy gateway or a proxy tends to punish. A pooled connection the server has
closed meanwhile is not a failure you see: the request goes out again at once, on a new
connection, without a retry line and without spending a retry. Only an answer that never comes
on a fresh connection counts, and then the retry line names it (a connection that died
mid-handshake reads `unexpected end of file` or `peer closed connection without sending TLS
close_notify`).

The same covers a gateway that answers HTTP 200 and then fails before its first event: an
`error` event (apikey.fan sends `upstream_error`, Anthropic `overloaded_error`, OpenRouter a
`code: 429`), a body that ends before its first event (`the connection closed mid-answer` — the
request is sent again, since nothing was shown), or no response / no model event for 3 minutes
(the wall-clock watchdog applies even if the connection only sends SSE keepalive comments).
The retries are **one budget for the whole request**: the headers and the body draw on the same
count, so the line counts `1/3`, `2/3`, … rather than starting over. The retry line names the reason, e.g.
`⟳ 请求失败（upstream_error: Upstream request failed），1 秒后第 1/3 次重试…`. An `error`
event tango cannot classify gets at most 3 retries; one that says the request, key, model or
balance is wrong (an `invalid_request_error`, a 4xx code, "insufficient balance") is not retried.

**内容审查（国内模型的敏感内容拦截）**。智谱（`1301` 不安全或敏感内容）、通义
（`data_inspection_failed`）、DeepSeek（`Content Exists Risk`）、Kimi（high risk 拒答）这类拒绝
不是网络问题，重试没有意义。tango 认出它们后：这条提问（连同它引发的工具输出）被自动移出
后续上下文——原文仍留在会话文件里（`/find` 能找到），否则之后每一句话都会带着被拒文本再次
被拦；原句会放回输入框，改写后重发即可，或者 `/model` 换一个模型后重发。流式返回
`finish_reason: sensitive/content_filter`（答了个寂寞）同样处理：回合一封说明结束，
`stopReason` 为 `content_filter`。

A model that only accepts text and rejects a picture (Chinese “只开放文本 / 只能有 text”, or
English “only accepts text”, “does not support images”, “image_url is not supported”) is not a
dead turn. tango takes the picture out of later requests, tells you, and stops so you can
describe the picture and continue. It does not call the model again with the picture missing.
The bytes stay in the session file; a picture you paste after that notice is sent.

Some gateways change what you send. Measured on 2026-11-25: `slb.apikey.fan` (the
`apikeyfan/claude-opus-5-5` model) turns every `<` and `>` in the request into `[` and `]`
before the model sees it, whether sent raw or JSON-escaped; other endpoints keep them. On such a gateway the model can't read HTML, generics or shell redirects
correctly in files and tool output. Switch models (`/model`) for that kind of work. To test a
gateway, ask it for the code points of `A<B>C`: the answer should be `65 60 66 62 67`.

### Scripts and CI (one-shot runs)

`tango "<prompt>"` runs one prompt without the TUI and prints the answer. For a script that needs
to read the result, add `--format json`: every stdout line is then a JSON event (start, each model
step, each tool call with its output and duration, token usage and cost, errors) and the last line
is always a `done` summary. `--max-tool-rounds N` caps how many model→tool rounds the run may take,
overriding `maxTurns` in config (1–500; default 64). Each foreground or background `task` worker
gets the same limit and counts its own rounds. Restart Tango after changing the setting.
One-shot runs cannot answer permission
asks, so risky calls are refused unless you add `-y`. The reference's "Headless JSON" section lists
every event field.

### Recurring tasks

Ask in plain words: "每两小时检查一下 CI，有失败就发飞书". The model creates the task with
`schedule_create` (you approve it in `ask` mode); `schedule_list` and `schedule_remove` show and
delete them. These are the same tasks as `tango task list/add/rm`, kept in `~/.tango/tasks.json`.
They run while any tango window (or `tango serve`) is open — one process elects itself with a
lock so several windows never run the same task twice — and a task that came due while tango was
closed runs as soon as one is open again. They run without a TUI: `readonly` by default, `auto` only if you asked for it. Each run posts its
final text to Feishu — unless the text is exactly `…`, which means nothing to report: no card, no
session file, just the time it ran. Add `timeoutMinutes` when creating a task to cap one run;
the CLI equivalent is `--timeout 30m`. A timeout cancels cooperative model/tool work, records a
failed timed-out run, and leaves the remaining due tasks for the next sweep. Say so when you ask for a task that polls ("没事就只回复 …"),
or a 15-minute check becomes a message every 15 minutes.

### Worktrees

A managed worktree is a separate checkout of your repo at `~/.tango/worktrees/<name>` on
branch `tango/<name>`. Use one whenever two things might write files at the same time. Tango
assumes a single writer in the main workspace and warns if a second tango session opens in
the same directory. A lock left behind by a session that crashed doesn't count: tango checks
that the pid in it is still the same process. Writing into a managed worktree never asks for permission, even from a
session whose cwd is the main checkout. A checkout anywhere else outside the cwd still asks,
unless you `/add_dir` it.

| Command | Effect |
| --- | --- |
| `/worktree` | The worktree dialog: one row per worktree — name, branch, `clean` / `N uncommitted` / `unknown`, age, and its path beneath (`✓` and `you are here` on the one the session is in). `enter` moves the session into the highlighted one, `m` merges it, `d` removes it, `n` prefills `/worktree new ` for the name; type to filter by name or branch. Every key in the hint row is clickable |
| `/worktree new <name>` | Create one (names: letters, digits, `.`, `_`, `-`, up to 40 chars) and move the session into it |
| `/worktree merge <name>` | `git merge` its branch into your current branch |
| `/worktree rm <name>` | Remove it. Refused while it has uncommitted changes, or while a live session is working in it — the error names that session; `/cd` it to another directory (or close it) first |

Never delete the directory a session is working in, by hand either. A session that is open
there is stuck until it `/cd`s to a directory that exists. A session you resume afterwards runs
in the directory you started tango from, with a chat line saying so (`/cd` to pick another). A
terminal still sitting in the deleted directory starts tango without a working directory — it
then runs in the home directory for that launch and says so.

A subcommand without a name (`/worktree new`) prints its usage line instead of falling back to
the list. Tab completes the family: `/worktree` + Tab lists the subcommands (↑↓ to pick, Tab
inserts); `/worktree rm ` or `/worktree merge ` + Tab then lists the managed worktrees with their
branch and state, Tab cycles the names, typing narrows them, and Enter on a row completes the
name and runs the command. `/worktree new` takes a fresh name, so Tab offers nothing there. Registrations can go stale if a worktree is deleted outside tango — `rm` cleans the
entry (and `/worktree` then shows none).

Merging requires a clean main workspace, so commit or stash first. If the merge conflicts,
tango runs `git merge --abort` and your workspace is left as it was.

`/worktree new <name>` moves the session into the worktree it just created (the footer shows its
path and `tango/<name>`), so the very next command runs there; `/cd` takes you back.

### Time travel

Tango snapshots your files before the first write of each turn and again at its end. The
snapshots use git objects outside your branch and index, so `git status` and your history
are never affected. In a directory without git, tar snapshots under `~/.tango/snapshots/`
are used instead.

| Command | Effect |
| --- | --- |
| `/undo` | Go back one turn: code, conversation and model context together |
| `/redo` | Go forward again |
| `/rewind` | Pick any turn from a timeline and roll back to just before it |
| `/fork [name]` | Copy the session up to here into a new session. The original stays as it is |
| `/branch` | Keep history up to a turn and drop the rest, in place |
| `/tree` | Show how sessions were forked from each other |
| `/transcript` | Raw transcript, including abandoned futures (marked `⟲`) |

Nothing is lost when you go back. Abandoned turns stay in the session log, `/redo` brings
them back, and `/find` searches them too.

Rolling back deletes files that tango's turns created after the target point. Files that no
snapshot knows about (ones you made by hand) are reported and kept, and `.gitignore`d files
are never touched. Time travel is refused while a turn is running. Turn it off with
`"checkpoint": "off"` in `~/.tango/config.json`.

### Permissions

Every tool call passes a permission gate. There are four modes; the TUI shows each with its
Chinese name (`plan`, below, is 只出计划):

| Mode | Start with | Behaviour |
| --- | --- | --- |
| `confirm` 每步确认 | `/mode confirm` | Ask before every change: file writes and every shell command ask first |
| `ask` 风险确认 | default | Reads and writes inside the project run. Deletes, `git push`, `git reset --hard`, `sudo`, `curl … \| sh`, writes outside the project and unknown tools ask first |
| `auto` 完全放行 | `tango -y` | Everything runs |
| `readonly` 只读 | `tango --readonly` | Reads only. Writes and shell are refused |

Switch at any time with `/mode <mode>` — bare `/mode` opens a picker listing all modes with a one-line description each (plan included). Switching to `auto` (完全放行) first shows an acknowledgement: what it allows (any file path, any shell command, network), a warning that mistakes may be irreversible, and a `☐ 我已了解风险，并对自己的数据安全负责` checkbox — press Space to check it, then Enter to enable; Esc cancels.
With the mouse, click the checkbox row and then `启用`; `启用` does nothing while the box is unchecked. Answering `a` (始终允许) in a permission
dialog saves persistent allow rules for that call and allows it — `bash:git branch` for
`git branch -D x`, the written file's directory for an outside write, `tool:<name>` otherwise —
so the same thing never asks again, in this session or the next. A command line with several
parts (`osascript … && rm -f x`) saves one rule per command, so the line is covered as a whole.
Only real commands count: text inside quotes, loop and `if` keywords, and the body of a
`cat > f <<'EOF'` heredoc are skipped;
the hint under the dialog says what will be remembered (`a 始终允许（记住 osascript · rm）`).
That also allows each of those commands anywhere, so for a one-off answer `y`.
 A rule matches
the program, so `bash:rm` covers `rm` after `echo &&`, after `timeout 5` and inside `for …; do`.
`nohup` and `timeout` are wrappers: allowing them does not allow `nohup rm`. Ask mode does not
ask for `kill -0` (is this pid alive?), `kill -l`, `git push -n` / `--dry-run`, `git clean -n`
or `rsync -n` (a preview, even with `--delete`). A real kill, push or `git clean -fd` still asks.
`curl url | sh` still asks when only `curl` is allowed. The same check looks inside
`$(…)`, backticks and `bash -c`: `echo $(rm …)` asks, and `bash:bash` does not allow
`bash -c 'rm …'`. `/permissions`
lists and removes the rules it created. The dialog lists its answers one per row (`y 允许`,
`n 拒绝`, `a …`, `g …`, `c 复制命令`); the reason and the command preview wrap to the frame, so a
long path reads whole instead of being cut off at the border, and a preview longer than eight rows
scrolls with ↑↓ or the wheel.

`/plan` is a stricter, temporary mode for research: all writes are refused and the model
writes a plan instead. Run `/plan` again to leave it and carry the plan out. In the TUI,
Shift+Tab switches modes on the spot, one step per press: ask → plan → confirm → readonly →
ask. From ask, one press turns plan on; the next one leaves plan for confirm. Clicking the
footer's mode button opens the mode picker instead, so you can pick any mode. The input block's left bar
turns orange while plan is on (ask is blue, auto red, readonly gray). Shift+Tab never switches
to `auto` (from auto the next press is plan); use `/mode auto` for that.

To stop being asked about something specific without going fully `auto`, add an allow rule:

```
/permissions add tool:web_fetch       always allow one tool
/permissions add path:src             allow writes under src/ (not src-old/)
/permissions add bash:git status      allow commands starting with "git status"
/permissions add global bash:git push allow it in every project (~/.tango/config.json)
/permissions                          list rules · /permissions rm <rule> removes one
```

Rules are saved in the project's personal `.tango/config.local.json` (outside a project: in
`~/.tango/config.json`). A **global grant** is a rule in that global file: it holds in every
project and directory and adds up with each project's rules. `/permissions add global <rule>`
writes one and `/permissions rm global <rule>` removes it; in a permission dialog, `g`
(全局始终允许) saves the call's rules there, where `a` keeps them to the project; `/permissions` labels each rule with its file. They apply at once, everywhere they are
in force: an `a` pressed in one window counts in every open session from its next decision on,
and after `/cd` the rules of the directory you are in now apply (the ones you left stop). They
only turn "ask" into "allow" and never
loosen `readonly` or `/plan`. A bash rule covers only the part of a command line it
matches, so `git status; rm -rf build` still asks. `/import claude-code|grok|codex` copies
another agent's allow list into these rules and lists any entries it couldn't convert.
It reads `.claude/settings.json` in the project, `~/.grok/settings.json`, or
`~/.codex/config.toml` (pass a different path after `codex`).

`/add_dir <dir>` makes a directory outside the project writable without asking.

### Secrets in tool output

If a command prints one of your API keys or the Feishu webhook (say, `cat ~/.tango/models.json`),
tango replaces it with `[REDACTED <name>]` before the output reaches the screen, the session file
or the model. It knows the values from `~/.tango/env`, the project's `.env`, the config and `models.json`, and from
environment variables with names like `*_API_KEY` or `*_TOKEN`. To use a credential, the model has
the shell read it instead of seeing it. `/doctor` shows whether it is on and how many values it
watches; `"redactSecrets": false` turns it off. It matches only whole values of 16 characters or
more, and does not rewrite session files that already exist.

### Hooks

Hooks run your own scripts at fixed points and can say no, for checks that a permission rule
can't express. Add them under `hooks` in `~/.tango/config.json`:

```json
{ "hooks": {
  "PreToolUse": [{ "matcher": "bash", "command": "./guard.sh" }],
  "Stop":       [{ "command": "npm test --silent >/dev/null 2>&1 || { echo 'tests fail' >&2; exit 2; }" }]
} }
```

The script reads the event as JSON on stdin. Exiting with 2 refuses a tool call
(`PreToolUse`), tells the model something after a tool ran (`PostToolUse`), rejects your
prompt (`UserPromptSubmit`), or sends the model back to work instead of finishing (`Stop`).
Whatever the script prints to stderr is the reason the model sees. A `Stop` hook gets
`"stop_hook_active": true` once it has already sent the model back, so it can let it finish. tango stops honoring it after 3 sends per prompt.

More events cover the rest of a session: `SessionStart` / `SessionEnd`, `PreCompact` (exit 2
skips the compaction; `trigger` is `auto`, `overflow` or `manual`) / `PostCompact`, `PostToolUseFailure` (only failed calls), `StopFailure`
(the turn died on an error), `InstructionsLoaded` (AGENTS.md read), `CwdChanged` (`/cd`),
`Notification` (a permission prompt is waiting: good for a desktop ping), and `SubagentStart` /
`SubagentStop` / `TaskCreated` / `TaskCompleted` around `/subagent` and `/bg` (exit 2 on the start
events refuses the launch). docs/reference.md "Hooks" has the full table. Instead of an exit code, a
script can print JSON on stdout: `{"additionalContext": "…"}` hands the model extra text,
`{"decision": "block", "reason": "…"}` works like exit 2, and `{"continue": false, "stopReason": "…"}`
ends the turn. For example, a `SessionStart` hook that prints
`{"additionalContext": "this repo uses pnpm"}` saves you saying it every session.
Details and payload fields: docs/reference.md, "Hooks".

### Project config

A repo can carry its own `.tango/config.json` (committed), and you can keep a personal
`.tango/config.local.json` next to it that git ignores. Both sit on top of
`~/.tango/config.json`: single values come from the nearest file, rule and hook lists add up. The
global file is created readable by you only (mode 600), because it can hold the Feishu webhook.
`/config` shows every file and the merged result.

Instructions work the same way. tango reads `AGENTS.md` from the current directory up to the
filesystem root, plus `~/.tango/AGENTS.md`, and gives the model all of them (global first, nearest
last). To change a shared `AGENTS.md` just for yourself, put an `AGENTS.override.md` next to it:
in that directory tango reads the override instead, and the other directories are unaffected.

Ahead of those files the model gets tango's built-in working rules: match effort to the request
(a plain lookup gets one read-only command, no builds, test suites, scratch worktrees or pushes),
no redundant ceremony or repeated checks, and no housekeeping bundled into a turn that did not ask
for it.

Project hooks, permission rules, MCP servers and extra dirs can run commands or loosen access.
The first time you open such a repo, tango lists them and asks whether to trust the project.
The same start-up screen asks, once per launch, whether to prune other sessions' snapshots that
have been idle for a week (see `/snapshot`); esc keeps them for now, and the question's 不再询问
row (or `"snapshotAsk": false` in `~/.tango/config.json`) stops it for good.
Until you say yes they stay off; everything else in the file applies right away. The answer is
remembered per repo (worktrees included). `/trust` shows the state and asks again; `/trust yes`
or `/trust no` changes it and restarts the session's backend.

## Swarm Runtime (Phase 1 foundation and Phase 2 general work)

To run multiple projects with different models in **one** Runtime, create them without `--launch`. Register a separate host-restricted secret reference scoped to each returned Swarm ID, then add a complete `swarm.modelProxy.routes` entry per ID (see [configuration example](reference.md#configuration-and-environment) in the reference under `modelProxy`). Run `swarm launch <id>` for each. Adding a route does not require stopping other workers. Use `rpc model.route --file -` with `{"swarmId":"sw-..."}` to inspect the active selection. No credential values are returned.

For a Git project, `tango-swarm-runtime swarm create --template software-delivery --project <dir> --goal <text> --budget 50 --launch` opts into supervised agent execution. Set up `swarm.modelProxy`, pricing and its authorized secret first. For a new swarm-scoped reference, create without `--launch`, register the reference for that ID, then use `tango-swarm-runtime swarm launch <id>`. Creation alone only plans work: generated project members wait for a heartbeat before spending attempts. Check `swarm status <id>` for `pauseReason`, `blockedReason` and `pauseDetail`. After correcting the cause of retry exhaustion, use `rpc task.retry --file -` with `{"taskId":"...","reason":"..."}` and launch missing workers. This grants one attempt, not extra money or review approval. Arrange independent review before integration.

The local Runtime now supports the Phase 1 single-machine orchestration and a Phase 2
non-coding delivery slice: `research-analysis`, `documentation`, `localization`,
`product-planning`, and `operations` templates use a non-Git task workspace and objective,
CAS-backed report artifact. Medium/high-risk delivery remains subject to independent review.
Use [evidence memory](swarm-memory.md) to record hypotheses, verify them against artifacts and
promote confirmed findings. [Team learning](swarm-team-learning.md) uses comparable runs to
suggest changes for future work. For disagreements between delegated teams, open a
[dispute](swarm-arbitration.md) at their common parent and review the redacted evidence.
For a non-code DAG the Runtime verifies each predecessor report's current-attempt CAS digest before
staging a private copy at `dependencies/report-<taskId>.md`; the worker treats it as untrusted data
and must create `report.md` rather than relying on stdout. A remote worker uses
`tango-swarm-runtime remote-worker --host <alias> --config <file> [--once]` over the pinned OpenSSH
forced command `tango-swarm-runtime remote-gateway --root <dir> --node <identity>`.
See [remote worker](swarm-remote-worker.md), [transport](swarm-remote-transport.md) and the
[organization design](swarm-organization.md). The Runtime remains the only SQLite writer.
The foundation is the independent `tango-swarm-runtime` binary with the same root layout, SQLite
event log, object store, IPC and protocol described in `docs/reference.md` ("Swarm Runtime").

- **Message a worker:** As the human `owner` (not a scheduled worker), use `swarm.get` to find
  the recipient, then send the local Runtime RPC `message.direct`, for example
  `{"swarmId":"s","recipientMemberId":"m","kind":"supplement","taskId":"t","text":"Check the empty case","idempotencyKey":"note-1"}`.
  Use `chat` without a task for a non-interrupting note. A supplement targets the recipient's
  assigned task and can carry into later tool rounds (eight mail slots per request, pending mail
  first). Neither wakes the worker nor changes approvals. Without another eligible model proxy
  request, mail may stay queued. Don't send secrets: mail is stored and sent to the model.
  Check `message.list` → `receipt`: queued → delivered → read → replied. Read means the model
  returned a finish signal, not that it followed the instruction. Only an explicit, non-truncated
  answer counts as a reply; look for its `correlationId` matching the original `messageId`.
- **Ask the team and record a decision:** In Dashboard → Activity, choose **Broadcast to project**
  or **Ask members** (select 2–8). Optionally choose a topic task. Send only information suitable
  for every selected worker and its model. Replies are asynchronous, visible to the owner, not
  forwarded to peers. An idle member can stay queued; read is not agreement. Choose **Record & sync
  decision** to send your own conclusion to the original audience and keep previous versions and
  per-member receipts. This neither approves work nor changes the goal. After a goal change start
  a new discussion.
- **Correct one running task:** As the local owner, call `message.direct` with
  `{"swarmId":"s","recipientMemberId":"m","taskId":"t","kind":"steer","text":"Keep the draft but handle empty input first","idempotencyKey":"fix-1"}`.
  Use the current assignee and reuse the key only for identical retries. The worker stops at
  a safe boundary, not mid-tool. The Runtime schedules continuation automatically with the
  existing workspace and queues the correction for the next eligible model request.
- **Hold one task instead:** Call `task.pause` with `{"swarmId":"s","taskId":"t"}`, then
  `task.resume` with the same fields to release the hold. Other tasks keep running. Pause and
  steer require a running Swarm and an assigned or in-progress local task with a live lease;
  don't stack interruptions. `task.get` may show `paused` while the writer is still exiting.
  Even an early resume or lease timeout cannot bypass writer exit. Look for a new lease and
  higher fencing token before expecting progress. Neither action grants approval or extra budget.
- **Start on demand:** `tango-swarm-runtime connect --root <dir>` probes the endpoint, starts a
  detached runtime if needed, completes the authenticated handshake and prints `runtime.status`.
  Clients and UIs never own runtime state; closing them does not stop an active runtime.
- **Inspect and stop:** `status [--json]` connects only to a running runtime. `doctor [--json]`
  inspects config, token permissions, metadata, DB integrity/schema, objects, backups and pending
  upgrade state without modifying live data (exit 4 when unhealthy). `stop` asks for graceful
  shutdown (idempotent when stopped). The runtime also exits after `idleExitSeconds` with no
  subscriptions, mutations, backups or supervised processes, and on SIGTERM/SIGINT/Windows
  console close events.
- **Backups:** automatic backups run every `backupEveryMinutes` (`backupKeep` retention);
  `backup create` takes a verified online snapshot, `backup list` shows manifests, and
  `backup verify <id>` re-checks database and object hashes (exit 4 on corruption).
- **Restore:** `restore --backup <id>` prepares and verifies a shadow directory without touching
  live state; `restore --shadow <id> --activate` is an explicit offline switch that refuses a
  running runtime, re-validates the shadow, and keeps the replaced data under `restore/replaced-*`.
- **Upgrades:** `upgrade prepare --to-version <v>` requires an idle runtime, takes a verified
  pre-upgrade backup, writes `upgrade.json`, stops the runtime and exits **75**. Replace the
  binary, then the next start either migrates (with snapshot rollback on failure and a
  `rolledBack` diagnostic state) or refuses an incompatible protocol before touching the DB.
  `upgrade rollback` restores the pre-upgrade backup offline; `upgrade status --json` reports
  the current state.
- **Operations:** supervisable process trees are recorded in `supervised_processes` with
  `process.starting`/`started`/`exited`/`stopped`/`failed` events; crash leftovers become
  `unknown` with `process.recovered_orphaned` and unrelated PIDs are never killed.

### Phase 1 collaboration, delivery and governance (M1–M3 backend)

M1–M3 backend primitives are available over the same Runtime protocol and CLI:
`swarm create/list/status/pause/resume/tasks/approvals/approve/deny/events/messages`,
`swarm plan <id> --file <json|-> | --mode software|research` (the selected template chooses the default strategy),
`swarm takeover <taskId> --to <memberId>`, `swarm set-goal <id> --goal <text>` and
`swarm goal-history <id>`, built-in/custom `template list/show`,
`swarm create --template software-delivery|auto`, generic authenticated
`rpc <method> [--file <json|->]` for any protocol surface, plus the interactive
`tui` observer (Swarms, Tasks, Approvals, Activity; `p` pause/resume, `a`/`d` approve/deny with
`y` confirmation, event replay on reconnect, or `--once` for a text snapshot). Automatic
dependency-aware dispatch with
capability/budget/concurrency checks and optional runtime-wide `globalMaxConcurrency` fair-share
capacity (live-adjustable via `resource.setConcurrency`/`swarm.setConcurrency` with pressure and
queue evidence), `autoPlan`/`swarm.plan` DAG creation for goal decomposition,
leases with fencing tokens and attempt caps, structured
progress/deliverable/review and acceptance gates (`worker review`/`review-loop` automate
independent review; `worker agent`/`agent-loop` run a Tango one-shot model session as the
worker inside the sandboxed worktree), structured messages with delivery/processed/rejected/
expired lifecycle and idempotent correlation chains, proactive proposals/requests with
deduplication, mute/merge/escalation and Coordinator actions committed only through Runtime
validation, tiered dispute arbitration with evidence priority, bounded negotiation, independent
review, user-only escalation and task-scoped blocking, auditable additive member capability
grants/revocations with active-lease fencing, automatic completed-Swarm archives (with explicit
degraded-integrity reporting when referenced objects are missing) and
reusable long-term team profiles that never carry permission grants/credentials/budgets,
automatic structured retrospectives with raw evidence/cost/model statistics (no causal claims or
member rankings; uncertain when evidence is thin) and immutable versioned team profiles:
repeated same-project runs can optimize model hints/retry preference without changing
capabilities, permissions, budgets or independent review, with diff/pin/pending-suggestion/
rollback/pause-auto controls and project-scope isolation,
recursive Swarm-of-Swarms delegation with hard `swarm.maxRecursionDepth`, parent reserved budgets
charged once in the global ledger, inherited/narrowed capability ceilings that template/member
grants cannot expand, parent-pause cascade and deadline sweeps, and parent acceptance/rework
decisions (`delegation.decide/list/lineage`); unified creation entry through `swarm define`
(read-only preview of matched template, roles, suggested acceptance/budget/plan and missing
confirmations), `swarm create --file <json|->` (strict declarative definition; explicit
autonomy/budget/acceptance required, permission fields stripped unless granted afterwards) and
`swarm wizard` (interactive configuration confirmation), all calling the same `swarm.create`
validation and audit path,
versioned goal updates with impact actions/history, versioned acceptance evidence invalidation on
new deliverables/rework so stale test results cannot certify a newer artifact, completion gated on
all branchful tasks' latest integration being merged and independent (non-attempting) evaluators,
fenced takeover, durable approval-gated
high-risk Action Ledger transitions, local `swarm.riskPolicy` forbidden/approval-required action
kinds, CNY hard budgets at Swarm/member/task level (task caps pause/fence exhausted work and resume after adjustment), capability-infeasible and heartbeat-live stall detection/escalation, cooperative pause requests
with persisted grace deadlines/safe-point acknowledgement/cancel/timeout revocation and no
double-writer lease transfer, user-only attempt-cap
adjustments that preserve history (`task.setMaxAttempts`/`swarm.setMaxAttempts`), structured
immutable versioned handoff snapshots with recipient/latest-version acknowledgement gating
takeover lease transfer, isolated Git
worktrees per task and serial integration into the Swarm branch with conflict rework; completed
branches are auto-integrated by the maintenance thread and dependent tasks branch from the
integration branch. Set
`swarm.dashboardPort` in `config.json` and open `http://127.0.0.1:<port>/?token=<auth.token>` for
the local command-center views (Overview, Teams, Tasks, Activity, Deliverables, Resources,
Approvals). Choose **Tango HQ** for the lobby or **Teleport to office** for the selected Swarm.
The Teams, Tasks and Activity tables can jump straight to a project, member, monitor or task.

In **Teams**, choose **私聊** next to a member. In a live HQ office, click the person or
monitor for the same menu. Chat goes to that member; select an assigned task for **Supplement**
or **Steer** (interrupt and continue). The Dashboard toolbar, office entrance and expandable
floor map also offer **人工工位** and **会议桌**. These controls are absent in the demo.

- At the meeting table select 2–8 participants or explicitly broadcast to everyone. Record a
  decision against the latest post to sync the original audience. Check each Runtime receipt:
  accepted is not read, and only a matching explicit reply appears as an answer. On a stale
  goal or version, reopen the panel and check the latest thread before sending again.
- At the human desk choose the task, pause, then reload. Wait for writer exit and successful
  takeover before opening the package workspace. Commit on the assigned branch or save
  `report.md` for review. Close all writers and explicitly confirm before handing back.
  Partial work or a plan requests continuation; abandon leaves the task paused. Closing the
  panel alone does not release ownership. Use **Approvals** separately for approval decisions.
- In the Swarm TUI start on **Needs your attention** (`0`). Review the first item with Enter,
  or use `↑↓` / `j k` to pick another project’s decision. Pending approvals come before
  exhausted attempts and other Runtime pauses, escalated stalls, then acceptance decisions.
  Routine review, dependency waits and automatic retries are not requests for you to act.
- Enter only inspects. For an approval, check who asked, the scope, reason, impact and duration.
  Press `a` or `d`, then `y` to confirm; Esc cancels. For a task, inspect the attempt history
  and deliverables before granting another attempt. For acceptance, check the criterion and
  evidence; readiness alone does not mean a release was published.
- `h` opens Owner for the focused project. Try `chat 1 What is blocked?` or `show 1`.
  Enter previews writes; verify the target before F2. Type `refresh` for updated receipts and
  task numbers. Esc closes the console; press `0` outside text input to return to Attention.
- The live summary counts work once per task in running and paused projects, not per attempt.
  CNY spend includes nested projects only once. Partial or stale coverage is not an all-clear:
  refresh with `r` and recheck the target. If a request lost its connection, check the current
  decision before trying again. Use `1`–`4` for Swarms, Tasks, Approvals and Activity.

In HQ, click **进入漫游** to capture the mouse, or drag to look around. Walk with `WASD`, hold
`Shift` to move faster, and press `E`/`F` or click a monitor, board or door. `Esc` dismisses a
panel or releases the mouse. `V` toggles a raised viewpoint. Touch devices have directional
buttons. `M` or `Cmd/Ctrl+K` opens search; type a project or member, use arrows and Enter,
or star a destination. The office floor plan shows your heading and each desk's signal: mint for
working, amber for waiting, grey for offline. Click a desk, board or entrance to teleport. On small
screens tap **工位地图** to expand it. `Tab` lists this office's members. `Home` returns to the lobby;
`Alt+Left`/`Alt+Right` revisit locations. The CEO room shows aggregate project status and spend.
Open `/hq/demo` to meet Mika, Kai and Nora. Use the demo-only headcount menu in the header to
choose 1, 3 (default), 6, 8, 12, 16 or 32 people. The people, desks, monitors, floor plan, member
list and teleport search update together. On phones, expand and scroll the map for later rows.
If your desk disappears, you return to the entrance. These are sample records only: no agents
are created, no models are called and no charges accrue. In real offices,
a worker without a current signal has an empty seat; its monitor can still show history. A
monitor summarizes real events, not a desktop recording.

**聚焦与返回。** 悬停看名称，点人物、电脑、白板、活动大屏或桌上方的吊牌打开详情。触屏可拖动环顾、轻点目标，或对准后点「轻触」提示；拖动再松开不会触发操作。小屏展开 **工位地图**，上下滚动找后排成员。聚焦后先用 `Esc` 关闭面板，再按 `Esc` 或点 **返回原视角** 回到最初位置；俯视时先退出俯视。画布获得焦点时，`Tab` 打开成员列表，`Shift+Tab` 回到顶部传送按钮。快速传送中可选瞬移、柔和或慢速淡入；开启系统「减少动态效果」后不再转场或自动转动镜头。

**办公室导视。** 沿青绿色地毯上的黄铜箭头走到项目白板，右侧是活动大屏。入口两侧的吊牌分别标出 **01 人工工位** 和 **02 会议桌**；白板左侧是 **03 审批桌**。显示器上方的薄荷绿长灯随真实执行动作轻微起伏，琥珀色短灯表示在线等待。仅有心跳或分配任务不触发打字。执行信号超过 8 秒未更新就停止打字；断线或心跳过期时角色离座、屏幕变暗，仍可查看历史记录。

**HQ 活动大屏。** 点击办公室白板右侧屏幕，或在手机上展开工位地图点 **活动大屏**。按成员、任务和 **仅拒绝** 组合过滤，点 **查看原始事件** 对照脱敏 JSON。暂停事件可核对来源、发起人、原因及暂停 ID（以实际记录为准）。实时页每秒增量更新最近 50 条，断线后每 3 秒自动重试；点 **更早记录** 逐页回溯，历史页不随新消息移动。点 **回到实时** 或改筛选条件返回最新一页。

**HQ 奖惩回执。** 第一人称对准在线且有当前任务的成员，按 `R` 递饮料表扬并建议保持方法，按 `P` 敲击警告并要求检查目标、反思偏差、给出纠正措施。交瓶或命中时才发 Owner 私聊，项目、成员、任务必须仍匹配。相同目标同动作在首条入队后 3 秒内且仍排队时合并计次。不触发 Steer、暂停、扣款或权限变更。演示仅本地。动作完成不等于已入队；网络中断时先核对记录，避免重发。打开成员 **私聊** 查看时间、次数、消息 ID 和回执；在活动大屏按成员和任务对照。已投递不等于已消费，只有模型实际完成相应轮次才记消费，只有明确关联的真实回复才显示答复。若没有后续模型请求，消息可能一直排队。

**HQ 项目控制台。** 点击总裁室大屏、轻触顶部 **管理 C** 或按 `C`。大厅和总裁室先显示全局资源与全部项目；办公室直接进入本项目。点击 **管理与诊断** 查看预算、排队、租约、暂停原因和失败任务，点击 **活动大屏 · 审计** 核对事件。诊断面板是快照，点 **刷新** 获取最新状态。待审批提示也直接打开场景内控制台；核对申请人、任务和内容，填写理由后批准或拒绝。

1. 选 **新建项目**，输入目标，可逐行填写验收标准，并指定目录、基准引用和模板 ID。**只读预览** 不创建项目。核对推荐团队、推断的验收项、计划与警告。
2. 明确选择权限模式、填写正数硬预算（元），点 **创建并启动**，核对最终参数再确认。启动指项目进入 `running`，不代表工作进程已启动。HQ 不开放 CLI 的 `--launch` 或进程控制。
3. 暂停或调整预算须填写原因。恢复可能继续消耗预算；取消项目会撤销租约且不可恢复。写入前核对项目 ID 和操作，**返回修改** 或 `Esc` 可放弃尚未提交的操作。超时后先刷新核对结果，勿直接重试。断线或演示时不可提交。

The New Swarm dialog can apply a built-in, user or project team template (`template.list`
populates it at open time) or let the Runtime auto-select one from the goal text. Runtime-managed workers can be launched with `worker.spawn` / stopped with
`worker.stop` as supervised process trees; their long-lived `worker loop` mode runs assigned task
commands in worktrees with fenced leases: each invocation renews its lease before spawning the
child, then keeps renewing while the command executes. The desktop
window embeds the dashboard via its rail 🧩 button (`/embed#token=...`, fragment token sent as
Bearer, CSP restricted to Tauri origins). Member-scoped Agent tool sessions (`member.session.create`/`revoke`) let workers and
authorized members propose work, message, report progress/deliverables and complete/fail tasks via
`agent.call` with forced caller identity; privileged methods are rejected and every allowed or
denied call is audited (`agent.called`/`agent.denied`). Managed worker environments are sanitized, broker
references never persist/expose values, authorized HTTP/HTTPS broker requests inject credentials
only inside the Runtime with redirects disabled and bounded responses, and macOS/Linux/Windows
workers run under OS-enforced write/network confinement (with explicit degraded status where the
native mechanism is unavailable).

`broker.request` goes through the same Action Ledger begin path as every other governed action:
the `broker.http` intent is created by the shared policy gate, so `swarm.riskPolicy`
`forbiddenKinds` denies it (`action.denied`, no outbound request) and `requireApprovalKinds`
(or a high-risk declaration) creates a pending approval that must be approved before the HTTP
call is dispatched. Task-scoped requests (`taskId`) require an active lease owned by the calling
member — pass `leaseId` + `fencingToken` for an explicit fence — and requests carrying an
`idempotencyKey` reuse the original action instead of sending a second request: pending approvals
stay gated until decided, in-flight duplicates conflict, and completed duplicates return the
recorded outcome with `duplicate: true` without touching the network. An approval-gated request
is retried with the same `idempotencyKey` after `approval.decide` approves it.

## Using Tango inside an editor (ACP)

Zed and other editors that speak the [Agent Client Protocol](https://agentclientprotocol.com/)
can drive Tango as their agent: the editor keeps its own UI, Tango keeps its own tools,
permissions and model. Nothing of the terminal UI is involved.

Point the editor at `tango acp` — in Zed:

```json
// ~/.config/zed/settings.json
{ "agent_servers": { "tango": { "command": "tango", "args": ["acp"] } } }
```

Then pick Tango in the editor's agent panel. A session opened there is a normal Tango session:
`/sessions`, `-c` and `/resume` in the terminal see it, and `session/load` in the editor reopens a
session you started anywhere.

What carries over, and where:

- **Prompts** — plain text, `@file` links the editor inserts, images. `/compact` works as a
  command; other slash commands are Tango's terminal UI and are not offered in the editor.
- **Tools** — every call shows as a running tool, with the command or path as its title, a link
  to the file it touches, and its output when it ends. `bash` shows as a command, writes as edits.
- **Permission asks** — Tango's dialog becomes the editor's own: allow once, or reject. The
  reason and the one-line summary are attached (in `_meta.tango`), and "always allow" rules are
  listed there too, but the editor's answer is allow/reject only — add a lasting rule in the
  terminal or in `permissions` in `config.json`.
- **Modes** — the editor's mode picker offers Default (ask before each tool), Auto, Read-only and
  Plan; picking one changes the running session's mode.
- **Thinking** — shown as the editor's thought stream; **usage and cost** update when each round
  ends.
- **Cancelling** — the editor's stop interrupts the turn; it comes back as cancelled, not as an
  error.

Not carried over yet: the `?choice` question panel (`?choice` / `?todos` markers appear in the
answer as text), steering a prompt that is already running (the new prompt waits), and anything
without an ACP equivalent — it is sent as a `_tango/event` notification, which editors that do
not know it simply ignore. ACP has no retract either: if a hub retries mid-stream (a `reset`),
the discarded partial or an in-progress tool card may stay visible in the editor, and the
retried answer arrives as a new message.

## The desktop window

`desktop/` builds a macOS/Windows/Linux window over the same session the terminal shows. Run it
from a checkout:

```sh
cd desktop/src-tauri && cargo run
```

It starts `tango serve` itself — in `Tango.app` the `tango` bundled beside it, whatever the
environment says; with `cargo run`, `TANGO_BIN` picks the binary, else `tango` on `PATH` — so the
first launch needs a working `tango` install. The window is a client, not a separate agent: the
session it opens is a normal session — it appears in `/sessions` and `tango --sessions`, and it
can be reopened in either face.

What the window does:

- **Sessions** — the left rail lists them; `＋` starts a new one in the same directory, `📁`
  opens the system's folder dialog and starts one there (remembered for the next window: from
  Finder, Explorer or the app grid there is no working directory to inherit, and a session at
  `$HOME` is rarely the one you meant), a row reopens one (the transcript redraws first).
- **The conversation** — streamed answers rendered as markdown, thinking collapsible, a gear line
  per tool call that opens to its command and output. A failed call says so.
- **Permission asks** — a dialog with allow, reject, and "always" (which saves the same rules the
  TUI's `a` saves, then allows this one).
- **Interrupt** — the ■ button stops the running turn at once, like Ctrl+C in the terminal.
- **Composing** — Enter sends, Shift+Enter makes a new line; while a turn runs, Enter queues the
  text (the queue badge sends one early — that is a steer, the window's Alt+Enter); Alt+Enter
  steers at once: the model call stops and the new sentence continues the turn, and what it
  already wrote stays. Images can be pasted or picked with `@`.
- **Model, effort and mode** — the model chip opens the picker (type to filter; effort travels
  with the choice), the mode chip offers Default / Ask / Auto / Read-only.
- **Questions** — a `?choice` block becomes buttons, `?todos` items land in the rail's to-do list,
  `?suggest` too; `?done` ticks the one being worked off.

Not there yet: rewind and the timeline, forking a session, project-trust prompts, `/goal` and
`/loop` controls, and system notifications.

To get something you can double-click, run `desktop/package-macos.sh` on a macOS checkout. It
builds the release binaries, puts the window in `Tango.app` with `tango` beside it as its sidecar
(so the app runs the session on the binary it ships, not on one in `PATH`), adds the icon and
signs the bundle — with a Developer ID from the keychain if there is one, ad-hoc otherwise — and
leaves `Tango.app` and a zip in `desktop/dist/`. An ad-hoc build opens on the machine that built
it; on another Mac Gatekeeper asks first (right-click → Open). Notarization needs an Apple ID and
is left to whoever distributes the build.

### Installers for Windows and Linux

Each release carries the desktop installers next to the command-line packages (all named
`Tango_<version>_…`):

| Platform | Package | Installs |
|---|---|---|
| Windows x64 | `…_x64-setup.exe` (per user, no administrator) and `…_x64_en-US.msi` | `tango-desktop.exe` and `tango.exe` |
| Linux x64, arm64 | `…_amd64.deb` / `…_arm64.deb`, `…_amd64.AppImage` / `…_aarch64.AppImage`, `…_x86_64.rpm` / `…_aarch64.rpm` | `/usr/bin/tango-desktop` and `/usr/bin/tango` |

Both install the command-line `tango` with the window: after installing, `tango` is on the
`PATH` (Windows: from a new terminal). On Windows a missing WebView2 runtime is downloaded and
installed by the setup program. The window is not code-signed on Windows or Linux: SmartScreen
and some desktops ask before the first launch.

Build them from a checkout on the platform itself with `desktop/package.sh` (it uses tauri's
bundler; on macOS `desktop/package-macos.sh` is still the one that signs). They cannot be
cross-built: CI's `desktop-bundle` job makes the ones in a release.

What differs from the Mac window: `📁` uses PowerShell's folder dialog on Windows and `zenity`
or `kdialog` on Linux (with neither installed it does nothing), and the shell's log file is
`tango-desktop.log` under `%LOCALAPPDATA%\Tango\logs` on Windows and `~/.local/state/tango` on
Linux.

### Checking for updates

A few seconds after it opens, the window asks GitHub (`cnshsliu/tango`, releases) whether a
newer release than the one it was built from exists — at most once a day, whatever the number
of windows. When there is one, a card sits in the corner: `Update Available · 有新版本`, the
version, a `Release notes` link, and `Update`, which has the browser download the package for
this platform from that release (when it has none, `Get it` opens the release page). The card
is not a dialog: the session goes on under it, and installing stays your move — nothing is
replaced while tango runs. `×` puts that version away until the next one.

The check is one anonymous request to the GitHub API from the window; the answer is kept for a
day in `update-check.json` beside the shell's log. Offline, rate-limited or refused, nothing is
shown. To never ask, set `TANGO_NO_UPDATE_CHECK=1` in the environment the window starts from.

## Terminal fonts and fallback

Tango is a terminal UI: it writes characters and colours, and **the terminal's font draws every
glyph**. Tango cannot select a font of its own — no escape sequence lets an app override the
terminal's font family. What it can do is choose codepoints that common fonts cover, and degrade
when they are missing.

What Tango draws, and where each family usually comes from:

| Family | Examples | Usually provided by |
|---|---|---|
| Box drawing & rules | `─ │ ╭ ╮  ┐ └ ┘` (the input rule, panels, tables) | any decent monospace font |
| Pointers & arrows | `▸ ❯ ↑ ↓  ⇢ →` (pickers, handoff/mail notices) | monospace font or its symbol fallback |
| Status emoji | `📋 ⚡ ⚙ ✉ ⏳ ✓ ✕ ● ⚠ 🤖` (to-dos, auto-run, tools, turns) | an emoji font / Nerd Font fallback |
| Shaded blocks | the wordmark gradient and the progress band | monospace font (block elements) |
| Misc | `… · ×` | everywhere |
| CJK text | 中文 notes, replies, labels | a CJK monospace with correct **wide-cell** widths |

Recommended setup: a monospace font you like (JetBrains Mono, Fira Code, MesloLGS NF, …) **plus**
an emoji/symbol fallback, and for Chinese a CJK monospace whose wide cells are exactly two columns
(Sarasa Mono SC, Noto Sans Mono CJK SC) so bubbles and tables stay aligned. A Nerd Font patch covers
the icon families in one font if you prefer a single family.

Per-terminal fallback knobs (set once in the terminal, not in Tango):

- **kitty**: `font_family` plus `symbol_map` ranges pointing at an emoji/Nerd font.
- **WezTerm**: `font_with_fallback` listing the monospace then an emoji/CJK font.
- **Ghostty**: `font-family` plus `font-codepoint-map` for the icon ranges.
- **iTerm2 / macOS Terminal**: pick a Nerd Font, or rely on the system emoji fallback.

When glyphs are missing or misaligned:

- `/ascii on` (saved) redraws the emoji/pictographs — including the 🤖 thinking icon — as plain
  ASCII (`?` `+` `#` `*` `v` `x` `!`). Box drawing and arrows are **not** emoji, so they stay; if
  those show as tofu, fix the terminal's font/fallback rather than Tango.
- Colour degrades separately: without 24-bit colour Tango falls back to the 16-colour/mono theme.
- The troubleshooting table's "Emoji show as boxes or misalign" row is the same `/ascii on` switch.

## Slash-command reference

Arguments in `<angle brackets>` are required, `[square brackets]` optional. Commands work
while a turn is running unless noted: the ones marked *waits for the turn* need the running turn
over — typed during one, they answer `⏳ … 等当前回合结束后执行` at once and run, in the order typed,
when it ends. `/help` prints a short list inside the TUI.

### Sessions and navigation

| Command | What it does |
| --- | --- |
| `/new` | Start a new session with the same model and permission mode |
| `/resume` (`/sessions`) | Open the **session manager** (the session picker) and switch to the one you pick; `/resume <id or prefix>` switches directly (Tab completes the id; the id's last `-` part, e.g. `0ad2040a8182`, a unique prefix of that last part, or extra characters after it, works too). An id that matches no session, or a prefix that matches several, prints an error and keeps the current session. Each row is two lines: the title is the session's name, else its first prompt (a scheduled task's `[scheduled task "…"]` prefix is lifted out of the title), with `● ` live, `★ ` pinned, `▣ ` archived and `◎ ` goal marks in front; the meta line is `short-id · kind · directory · N msgs · relative time`, followed by `闲置 Nd` (days since the last activity), the USD cost when priced, and `#tags`. Kind is `定时 <task>` for scheduled runs and `会话`/`chat` otherwise — the id and kind tell repeated topics apart. The panel takes 80% of the terminal height (the other pickers stay compact), loads 200 rows and fetches the next page as you reach the end; it is project-scoped by default (`ctrl+a` every project, `ctrl+b` this branch), and the search line always says which: a `目录 ~/proj` (`dir ~/proj`) chip names the filtered directory — replaced by `所有项目` (`all projects`) when `ctrl+a` lifts it — and `ctrl+b` adds a `分支 main` (`branch main`) chip, or `分支 无（不是 git 仓库）` outside a repo, so what the list covers is never left to guess. Keys, all Ctrl so plain letters still filter: `ctrl+l` idle threshold (off → 1 → 3 → 7 → 14 → 30 → 90 days), `ctrl+f` state (open → live → archived → recycle bin → open), `ctrl+s` sort (activity → created → messages → cost), `ctrl+v` detail pane (marks, tokens by model, cost, snapshots, goal, lock pid, fork origin, path; the preview and the detail pane always open in tango's built-in read-only viewer, never in Neovim, whatever `nvimViewer` says), `ctrl+d` archive/unarchive, `ctrl+k` pin/unpin, `ctrl+t` tags (the query starts with the current tags, space- or comma-separated; Enter saves, an emptied box clears them, `esc` cancels), `ctrl+y` copy the full id, `space` preview, `enter` switch, `ctrl+r` rename, `esc` close. Deletion: `ctrl+x` moves the highlighted session to the recycle bin (`~/.tango/sessions/.trash/`); `ctrl+e` deletes it permanently — the first press arms, the second confirms (in the recycle-bin view `ctrl+u` puts one back, and `ctrl+x` deletes it for good). `ctrl+z` undoes the last trash/archive. **Bulk:** with a filter set, `ctrl+g` runs `sessions_bulk` as a dry run and prints `批量…：N 个（MB），排除 …` (what is never included: the current session, live ones, pinned ones, ones with a goal, and the newest session of each project); a second `ctrl+g` confirms. `tango sessions gc --idle 7d …` from the shell does the same |
| `/back` | Return to the session you were in before the last switch (`/resume`, a picker pick, `/new`, `/fork`, or a step of `/forward`), like a browser's back button. After `/resume`-ing into a subagent's session, `/back` takes you to the parent. The welcome line names the way back (`← /back 返回会话 …`) |
| `/forward` | Undo a `/back`. A new switch clears the forward history, as in a browser. The history lasts until the TUI quits or `/restart`s |
| `/rename [name]` (`/name`) | Show or set the session name. In the picker, Ctrl+R renames any session |
| `/login [grok]`, `/logout [grok]` | Log in to Grok in the browser (a PKCE session with `auth.x.ai`). The session is written to `~/.grok/auth.json` — the file the Grok CLI reads — so both share one login and refresh it under the same lock. While you are logged in, the `xai/…` models use **only** this session (an `XAI_API_KEY` is ignored until `/logout`), and only the models your Grok login offers are usable. A login that finds the session on another provider's model switches it to the login's flagship (`xai/…`, for this session only — the default in `config.json` is not rewritten; an effort the model does not take is dropped for the session). A bare `/login` shows who is logged in |
| `/secret <VAR>` | Set a variable in `~/.tango/env` — an API key or token — through a **masked prompt**: the typed value shows as `•`, is never echoed in the transcript, never written to the session file and never sent to the model; only the variable name is printed. Accepts letters, digits and `_` (not starting with a digit), e.g. `LOCAL_192_168_1_20_11434_API_KEY`. Replacing an existing variable keeps other lines and comments; the file stays mode 600 and a running tango rereads it at once. A bare `/secret` lists the variable names in `~/.tango/env` without their values. The `ask_secret` tool uses the same masked prompt when a local service turns out to need a key |
| `/someday [text \| rm <n>]` | Keep an idea for reference in `~/.tango/someday.json`. It is never added to the context and the model is never shown it. A bare `/someday` lists the entries (newest first) with the folder they were noted in; `/someday rm <n>` removes one |
| `/alias <alias> [session]` | Give a session a short alias: the status bar shows it instead of the id, and every command that takes a session id (`/send`, `/share`, `/takeover`, `/resume`, `tango restart`, `tango sessions trash`…) accepts it, whole or as a prefix, case-insensitively — the session pickers and Tab completion for `/send`/`/resume` show and insert the alias when a session has one. `/alias - [session]` clears it; a bare `/alias` shows the current one. At most 32 characters, no whitespace, one alias per session |
| `/editlast` (Alt+E) | Interrupt the running turn, roll the conversation **and code** back to before your last prompt, and load that prompt verbatim into the input box for editing. Two presses: the first arms (rollback touches code), the second executes; Esc cancels |
| `/find [text]` | Search all sessions, including abandoned turns, and jump to a hit |
| `/send [session] [消息]` | Send a short message to another session's user (bare picks among live windows): it shows in that session's chat (within ~2s when idle, or on its next open) and joins the model's context from its next prompt. Bare: pick the session, then type the message. Reply with `/send <from>` (the sender id is in the notice). No auto-reply — a message never starts a turn by itself | 
| `/share [session] [note]` | Send a brief of this session's work to another session. You stay here and keep working; nothing is ended or switched. Bare (or `/share` + Tab): pick among the **live** tango windows (the meta line shows the same short id each window's status bar shows) — the pick prefills `/share <id> `; Tab then offers the argument list (`--full`, `--run`, `--full --run`), Enter sends. Flags may sit before or after the id. *Waits for the turn* |
| `/share --full [session] [note]` | Copy this session's conversation (tool output left out, oldest turns cut past ~40k tokens) into another session instead of a brief. No model call: goes out at once, even mid-turn. You stay here |
| `/share list` | Show queued briefs with their queue ids. Briefs not merged within 7 days expire |
| `/share cancel <queue id>` | Withdraw a queued brief or transcript |
| `/handoff` | Old name of `/share`; still works, no longer offered |
| `/autorun [auto\|ask\|off]` | Consent for cross-session wake requests (`/send --run`, `/share --run`). Default auto: auto-recv, auto-start, auto-feedback, bounded by depth and hourly caps so sessions cannot loop. ask confirms first; off ignores |
| `/orch [share\|send\|takeover\|fork] …` | One entry point for the collaboration family. Bare `/orch` (or `/orch` + Tab) opens a picker of the modes and prefills the chosen command; `/orch <sub> …` is exactly `/<sub> …` with the same arguments. The standalone commands all stay |
| `/takeover [session] [note]` | Pull a brief of another session's work into this one. *Waits for the turn* |
| `/export [md\|html]` | Write the full transcript to `~/.tango/exports/` |
| `/transcript` | View the raw transcript, including abandoned futures |
| `/history` | List the prompts you typed in this conversation, one per line, oldest at the top and the newest selected, in the popup where slash completion appears. ↑↓ (wheel, click) picks one, Enter scrolls the chat to that prompt and closes the list, Esc closes without moving (at the oldest row ↑ stays put — the input box's own ↑/↓ history, prompts and sent slash commands alike, never starts under the open list). The 🕘 at the left end of the status bar opens it too (`H` in ASCII mode) |
| `/copy [N]` | Copy the last (or Nth-last) assistant reply to the clipboard. A copy is confirmed by a toast in the middle of the screen that goes away after 2 seconds; it never adds a chat line. The `[Copy]` button under a finished reply does the same for that reply |
| `/recap` | One-line summary of the conversation. Not saved to the session. *Waits for the turn* |
| `/restart` \| `/restart now` | Restart the TUI and serve (picks up a new build) and reopen this session. Not during a turn — unless you say **`/restart now`**, which is the one-keystroke form of "esc, then /restart": it sends the same interrupt Esc would, cancels the round in flight, and restarts immediately. Anything queued will not run after it; the session keeps what had already finished writing. A session you have not said anything in yet is not reopened — it no longer exists once serve closes — a new one opens instead, with the same model. The current permission mode and `/plan on` carry across the restart (like the interface language and the model in use), and the fresh process starts serve from the binary it was re-exec'd into. The same thing from outside: `tango restart` asks every running session to do it, each when its turn ends (docs/reference.md, "Restarting every running session") |
| `/exit` (`/quit`) · `/exit-purge` (`/purge`) | Leave tango. `--discard` also moves this session's file to the recycle bin on the way out (undo: `tango sessions restore --last`); `--purge` deletes it for good, along with its `snapshots/<id>/` checkpoints and its goal file. Both close the session first, so SessionEnd hooks still run. `:q` is the same command; `/exit-purge` (and its alias `/purge`) is the same as `/exit --purge`. Before a purge deletes anything, a **local check** (no model call) refuses when work would be lost — a running turn, queued prompts, uncommitted files in the working tree, commits not pushed to the tracking branch, or commits on the current branch not merged into the default branch (`origin/HEAD`'s branch, else `main`/`master`): each reason is printed and the session stays open; `/purge --force` (also `/exit-purge --force`, `/exit --purge --force`) skips the check. A clean state purges and quits at once |

### Time travel

| Command | What it does |
| --- | --- |
| `/undo` / `/redo` | Step one turn back or forward (code + conversation). Not during a turn |
| `/rewind` | Timeline picker, newest turn on top. Roll back to just before the chosen turn |
| `/fork [name]` | Copy the session up to now (or the turn picked in `/rewind`) into a new session |
| `/branch` | Keep history up to a turn and drop the rest in place. `/redo` can recover the rest |
| `/tree` | Show the fork tree of sessions |

### Models and modes

| Command | What it does |
| --- | --- |
| `/model [id] [effort] [--session]` | Switch model and save it as the default — during a turn too, at once. A `groups` name (no `/`) selects that list, in order, and saves the name; `fast` and `smart` are always in the list: until `config.json` defines them they are marked not set up, and choosing one opens the explanation under the input box — what a group is for and the exact lines to add, with your own model ids (Esc closes it, PgUp/PgDn scrolls it, the next prompt sent closes it too); `provider/name` pins that one model. After retries, balance, a bad key, or a missing model is skipped for this process; a content filter or a dead network tries the next model for this request, then the next prompt starts at the front again. A model that rereads one file region five times in a row leaves the first read in place and the repeats out of later requests, including repeats already in the transcript. A pinned model continues once on that shorter context, and a second run in the same turn stops. In a group the stuck model is skipped and the next member takes the rest of the turn. Only one file counts — searching a directory (`grep` of a folder, of `.`, different symbols one after another) is work, never a loop; a model pinned outside the group hands the turn to the group's first model. An invalid request, a context that does not fit, or text already on screen does not switch. The footer names the model that will take the next request, and the group name after it when the setting is a group. A fallback is warning-colored. ↯ marks a switch for a few seconds. The picker merges the built-in/user presets with the three gateway sources' live `/models` catalogs (Tknet = tknet.ai, TokenHub = hub.tknet.ai, Ruaara = hub.ruaara.com; each with its own key; model ids use the source ids tknet / tkhub / ruaara), grouped by source; a keyless source shows a set-the-key row. Image, speech, embedding and video models (recognised by name, e.g. `gpt-image-*`, `seedream-*`, `*embed*`) stay out of the list; `"gatewayShown"` in `config.json` lists one again and `"gatewayHidden"` hides more. Usage walkthrough for the three sources: `docs/gateways.md`. A trailing effort level (`/model sonnet high`) is applied with the switch; without one the model's default is used. `--session`/`-s` switches this session only, without writing a new default: the running turn's next request goes to the new model. Bare: open the model picker (its filter is fuzzy too). Each row shows its reasoning level on the right (`200k · effort max`): `←`/`→` step it on the highlighted row, Enter switches to the model and that level together (grok's way). The level is remembered per model until Tango exits; the footer shows it as its own button (the level alone, e.g. `max`, no `effort` word) beside the model button; clicking the model button opens the model picker, the current model selected (click it again to close; click a row to pick), and clicking the level button opens the effort picker. The id matches fuzzily, case-insensitive: `sonnet` → `tknet/claude-sonnet-5-5`; with several words each must match (`zp glm5.4`); several matches list the candidates instead of guessing. `-m` on the command line uses the same matching. An inline `/model <id> <prompt>` (or the `/smart`, `/fast` and `/lastmodel` shortcuts) runs **only that one prompt** on the named model and restores the session model when the turn ends — the saved default is never changed; a notice names the borrowed model, and the last one-shot model is remembered for `/lastmodel` across `/restart` |
| `/smart <prompt>` | Shortcut for a one-round switch to the model in the config `groups.smart` list (the first model; the rest of the list is its fallback). The session model returns after this prompt |
| `/fast <prompt>` | Shortcut for a one-round switch to the model in the config `groups.fast` list. The session model returns after this prompt |
| `/lastmodel <prompt>` | One-round switch to the model used by the last one-shot switch (`/model <id> <prompt>`, `/smart` or `/fast`), remembered across `/restart`. Before any one-shot has run it prints a warning and sends the prompt on the session model |
| `/agents [role model]` | Show or set role models: `driver`, `subagent` (`/bg`, `/subagent`, `task` sub-agents), `longContext` (`/bg --long`), `plan` (plan mode thinks with it, then switches back). A value is one model id, a `groups` name, or a list of ids. The screen also lists those groups and the `task` sub-agents |
| `/mode [confirm\|ask\|auto\|readonly]` | Show or set the permission mode. Bare: a picker with all modes (clicking the mode button on the footer opens it too, the current mode selected; click it again to close, or click the model button to swap to the model picker); switching to auto asks for the risk acknowledgement first — that acknowledgement opens inside the input box too: its title on the box's rule, the risks and the ☐ 我已了解风险 checkbox and [ 启用 ] between the spines, `空格 勾选` / `enter 确认` / `esc 取消` clickable at the rule's right end |
| `/auto` | Short for `/mode auto` (完全放行): opens the same risk acknowledgement. Its checkbox row and `启用` button are clickable |
| `/plan` | Toggle plan mode: writes refused, the model produces a plan |
| `/discuss [主题]` | Talk it through before anything runs. Bare (or picked from the `下一步` menu): a line says what will happen and the input box is filled with `/discuss ` for you to type the topic. With a topic: the session goes **read-only** (the mode it interrupted is remembered), every turn is a discussion turn. The topic may open with a model — `/discuss smart 讨论权限模型`, or `/discuss anthropic/claude-… 讨论…` — and those few turns talk with that model while the session's own model waits; a bare `/discuss <topic>` uses config `discussModel` when it is set, and otherwise the model already in force. With something left to discuss, the first word is a selector if it is a configured model or group, `fast` or `smart`, or has the `provider/model` shape. Unknown model IDs are rejected; an unconfigured suggested group shows the same setup help as `/model`. Other words remain part of the topic, so `/discuss fastify 的路由问题` keeps its first word. A lone token remains a topic. What cannot be resolved is refused with a message that names it, and your line goes back to the input box to be corrected — nothing is sent as a normal prompt. The name is not written to your global model preference, and once you confirm, the model that was interrupted is restored **before** the first implementation turn runs — the model restates what it understood. While anything is still unresolved — open questions or contradictions — it asks those questions instead and offers no confirm row: a `?choice` there may only hold the real candidate answers to an open question, never a go-ahead option. Only once nothing is left open does it ask `我的理解是否正确？` and offer `理解正确，请执行` as the one option; you may keep adding or correcting instead, and it restates again. Picking that row ends the discussion, restores the permission mode and executes on what was agreed. `/discuss off` quits without executing. The state survives `/restart` and a resume, and the status bar shows `✎discuss` while it is on (also available in custom statuslines as `{discuss}`; when borrowing a model it shows `✎discuss <current> → <return>` ) |
| `/flow [on\|off\|auto\|auto effort\|auto model\|review]` | This session only. `/flow auto model` lets the same fast judge also select `fast`, `smart` or `keep` for execution. A `◆按难度+模型` / `◆flow auto model` badge identifies the mode. A borrowed model uses its own effort baseline and returns after this prompt. Missing groups keep your session model. `/flow auto` (alias `/flow auto effort`) adds automatic reasoning depth to the planning check. Routine requests can step down and hard ones step up for this prompt only. The badge reads `◆按难度` or `◆flow auto`; a notice shows any change. The execution model and your saved `/effort` stay unchanged. Check `judge.plan` and `judge.effort` in the session log for the decision even when the level did not change; `keep` means deliberate, `invalid` means no usable direction. For `invalid`, check `stopReason` (`length` means truncated) and `textChars` in the same record. The classifier sees a short transcript rather than the executor's instructions and requests thinking off where supported. This does not disable reasoning during planning or execution. Check `thinkingChars` and `outputTokens` in the judge record to verify provider behavior. Use `/flow on` for planning only or `/flow off` for neither. `/flow on` asks the cheap end whether a prompt needs a plan — `groups.fast`, or your session model when it already sits in that group, so a session pinned to a strong model is not billed at the strong end for a yes/no; when it does, the `plan` role writes one and the session model implements it. That does not review the diff. `/flow review` runs the `reviewer` sub-agent on the current diff (flow may be off). The screen says `正在复查中` (`Reviewing` in English) when that review starts, and a real problem gets one fix pass. Ctrl+C during the review stops it and does not start the fix pass. A clean report, an empty diff, or no `reviewer` sub-agent ends in one line and no fix. Bare `/flow` shows on or off. While it is on the status bar carries `◆flow`, so the mode is visible without asking. Default off, kept for this session across resume |
| `/effort [档位\|off]` | Show or set how hard the model thinks. The level is remembered per model (config `efforts`) and restored on start, so `/restart` keeps it showing in the footer and in force. The levels are the model's own: `low high max` on GLM-5.4, `low medium high xhigh max` on Claude Opus 5.5, `none low medium high xhigh max` on GPT-6.1 Terra, none on a switch-only model. Tab lists what the current one takes; bare: the level in use and the choices. `off` sends nothing |
| `/goal <text>` | Keep working toward a goal (autopilot). Setting it starts the work at once — one prompt goes out, shown as `Go: <text>` (`开始：<text>`), and waits behind a running turn; `/goal` alone, `off`, `pause`, `resume` and `max N` start nothing. After each turn tango asks tool-free whether it's done; a four-way verdict decides: an explicit non-negated YES clears it, **BLOCKED** (the rest waits on external conditions, nothing executable left) or **STALLED** (rounds only repeat the same lookups or rephrase one conclusion) pauses and keeps the goal — announced once, never an endless spin — while NO auto-continues with a "don't stop to ask" directive. While the goal is active, `continue` background jobs are supervised by stable uid: the done-check is held while jobs run or fail, but a failed done-check can itself be retried; replacement jobs do not consume more attempts while running. YES cannot clear a job failure (only a later successful job with the exact same command+cwd fingerprint can), failures get at most 3 automatic recovery tries 10s apart persisted in the goal file, and exhaustion pauses the goal with a visible blocked reason; `?choice`, budget pause, interrupt and pending gates also hold recovery. Services/watchers are tracked as resources, not work, and released on goal done/off/new; restored active work is marked unknown/failed and never re-run blindly. Bare `/goal` reports `state` and `blockedReason` |
| `/goal off\|pause\|resume` · `/goal max N` | Clear, pause or resume the goal · set the round cap (0–50, default 20, **0 = unlimited**). Hitting the cap **pauses** (the goal is kept); an interrupt (Ctrl+C / Esc) stops the running round and does not auto-continue, but the goal and its ●goal badge stay; `resume` or a new `max` carries on with a fresh budget. A continuation already in the queue is retired by `off`/`pause`/a new goal instead of running one more round. Bare `/goal` shows status. The goal persists in `~/.tango/goal/<session>.json` (text, cap, rounds, paused and supervisor state; survives `/restart`, `tango -c` and quit-then-`/resume`, paused state included, and the ●goal badge is back as soon as the session opens; an external writer — e.g. the agent itself — can set it while the session idles and it is adopted within ~2s). Limits: recovery is bounded to this serve's tracked background `job`s; foreground reruns or another process do not verify a failure, and services/watchers never block goal completion |
| `/loop <interval> <prompt>` | Repeat a prompt on an interval, e.g. `/loop 10m check the build` (minimum 10s) |
| `/loop off` | Stop the loop (Ctrl+C also stops it) |

### Background work and isolation

| Command | What it does |
| --- | --- |
| `/bg <prompt>` | Run a prompt in a new worktree as a detached background session |
| `/bg --long <prompt>` | Same, on the `longContext` role model |
| `/subagent <task>` (`/subtask`) | Run a small task in a new worktree. Its summary is written back into this session |
| `/tasks` | The Background Center: running, unread finished and history in one panel (log · session · stop · mark-read · worktree per row); `/bg <描述>` starts one. A live finish shows in the panel at once and as a one-line ✓/✗ notice, without a prompt — model continuation (`onComplete`) is a separate channel. Only a finish that asks for you is unread: a failure, or an unhandled `notify` completion; a done `continue` result, a subagent/task summary and a stop go straight to history (old history is never unread), and 已读 (`r`) clears it |
| `/stop <id or uid>` | Stop a background task — resolved through the Background Center's list (the same request the panel's stop sends; an exact uid wins, a display id shared by several rows stops the uniquely running one, and an ambiguous id stops nothing and points to the panel: select the target row and press `s`); an uncached id keeps the registry stop. A `task` worker has no stop command: its row comes back still running with the note, shown as an informational line — never a success claim — and an already-finished row answers 无需操作 |
| `/worktree` | The worktree dialog: enter goes there, `m` merge, `d` remove, `n` new, type to filter |
| `/worktree new <name>` · `rm <name>` · `merge <name>` | Create, remove (refused if dirty) or merge one into the current branch |
| `/cd <dir>` | Move the session's working directory. Tools and snapshots follow. Bare `/cd` (or `/cd` + Tab) lists directories you have used and lets you type a `/path` or `~/path`. Typing `/cd <partial path>` + Tab completes the path shell-style and shows a selection list of matching directories (remembered ones first, then filesystem dirs); Tab cycles, Enter switches to the highlighted one. A turn does not start when that directory is gone; the same picker opens |
| `/pwd` | Show the working directory |
| `/add_dir <dir>` | Add a writable directory outside the project (saved) |

### Review and side questions

| Command | What it does |
| --- | --- |
| `/review [paths]` | Code review of the working-tree diff. *Waits for the turn* |
| `/security-review` | Security review of the working-tree diff. *Waits for the turn* |
| `/next` | Ask the model what's next: one concrete suggested action from where the work stands, the rest in one line, or "nothing left" with what is worth tidying up. The idle rule's 下一步 label opens these quick replies in the choices panel, this being its first row |
| Predicted next reply | After each turn, Likely next replies are derived locally from the assistant's final message by rules only — no model or judge request, no fallback model, no extra cost. If the reply closes with a suggestion such as “我建议先跑测试”, **Go ahead with your suggestion** is always the first predicted reply; it is sent only when you pick it. Offers become direct acceptances (for example “要不要我顺手补个回归测试？” → “好，顺手补个回归测试”, “Shall I run the tests?” → “Yes, run the tests”) and explicit next-step cues or a `Next steps:` list become action rows; an explicit multi-branch question (“要我现在接着做 P1，还是先起栈把 E2E 跑一遍验收 P0?” / “Should I run the tests or update the docs?” / numbered alternatives under a choice question) shows **every branch** as a complete sendable reply, in order, without the ordinary four-row cap, and the panel scrolls to keep the selected branch reachable; an explicit `?choice` block adds no predicted rows, and quoted or code examples are ignored. Bare imperatives (`Run the tests`), general advice (`You can run…`, `请检查…`) and recaps of finished work never become rows: with no genuine predicted reply the panel stays hidden rather than being filled with generic actions. The guesses show as rows of the choices panel — the same panel, same place, same look as a `?choice`: rows inside the input box, under a title on the box's top-left corner, wrapped never cut; hover or ↑↓ lights one, Enter or a number + Enter sends it, Esc hides it. With no question open the panel is the guesses (one guess included), titled **Likely next replies**; with a `?choice` panel open the guesses join it as extra rows and a guess that repeats an option is dropped, so there is never a second panel. The guess never enters the context; `"predictNext": false` in config turns it off |
| 上交提醒 | Once per round, tango can suggest a second opinion after repeated tool failures, repeated command/output prefixes, or the same named test failing again after an edit. It can suggest a configured read-only `reasoner` on a stronger model. It never switches models or delegates automatically. Set `escalationNudge: false` to silence it. |
| `/commit [message]` | Bare: the model looks at the diff, writes the commit message itself and commits (the idle rule's actions button → commit does this; the input box's draft is untouched). When that turn finds nothing of this work to commit, the actions button hides until the working tree changes or there is something to push. With a message: instant git plumbing — `git add -A` then `git commit`, no model turn, the message is yours |
| `/commit-push` | Ask the model to commit this piece of work and push the current branch. During a turn it queues like a prompt. The commit message follows the repository's existing commits (language and style). `git push` still goes through the permission dialog in ask mode |
| `/commit-push-test` | Acceptance-test the changes just made (run the covering tests/checks, re-read the diff, exercise the behaviour), fix anything that fails, then commit and push |
| `/test` | Run the project's tests and checks and report pass/fail; no commit, no push |
| `/commit-pr` | The same commit, then a pull request opened with `gh pr create`; the URL comes back in the reply. On the default branch it creates a feature branch first |
| `/diff [--staged] [paths]` | Read-only view of the working-tree (or staged) patch |
| `/btw <question>` | Ask about the current context without tools. The answer isn't saved. *Waits for the turn* |
| `/solo <prompt>` | Send just this prompt with no context at all — no history, no system prompt, no tools. The answer opens in a read-only viewer and isn't saved. *Waits for the turn* |
| `/solo-sys <prompt>` | The same bare request but with the system prompt (working rules, environment) — no conversation history, no tools. *Waits for the turn* |
| `/todo [内容\|编号[补充]\|rm 编号\|update\|show\|hide]` | **The list holds explicit to-do items only** — things to DO. It is fed by what you write (`/todo 买菜`, and the notes kept per directory in `~/.tango/todos.json`) and by what the model marks itself (`?choice` → ❓, `?suggest`, `?todos`) — **provided the mark names something**. A `?choice` block that opens with no question of its own is not parked either: the panel titles itself 「Tango 在等你选择」, and that sentence describes the interface rather than any decision, so it can title a panel that is on screen right now but must not sit in the list as an item to do. The panel still arms from the bare block (the ask stays answerable, and the options remain in the chat); only the row is skipped. Nothing is inferred from punctuation any more: a reply that merely ends on a question mark records nothing, and an offer to do something extra (「要不要我顺手把权重预先下载好？」, `Shall I also pre-download it?`) records nothing either — the answer to an offer is usually 不用了, and a row reads as work you owe. The sentence stays fully visible in the chat; only the list skips it. The shape rule applies to the model's own blocks too, so a `?todos` line phrased as a question or an offer is skipped **out loud** (`（N 条是提问或提议，不是待办，未记入）`) rather than dropped silently, and a question-shaped `?suggest` says the same thing. It is deliberately narrow to the model's own first person, so a line about what the *work* needs (`预下载 DINOv3 权重`, `这个字段要必填吗，先按必填处理`) is never mistaken for an offer. `/todo` (bare) opens the **manager inside the input box**; `/todo 2` **goes and does row 2**, and `/todo 2 只跑登录测试` adds a one-run supplement after the original task (the saved row and `?done` identity remain the original note) (Enter on a note sends its text as the next prompt, plus a `?done` instruction only the model sees — the note stays marked ⚙ until the reply actually carries `?done`, so completion is judged by the work, not by the Enter); **`/todo rm 2` drops row 2** by number; **`/todo clear` empties the whole list** — and because that includes your own saved notes, it is a two-send action: the first says how many rows of each kind would go and warns the notes leave `todos.json` too, the second does it. The arm holds the *count*, so if the list changed in between the second send re-arms instead of clearing on the strength of a confirmation about a different list; Esc cancels it, as with `/editlast`. **`/todo update` has the model review the whole list** against what the session actually did and answer with `?prune` (rows already solved along the way, or moot — one number per line) and optionally `?todos` (new steps the work turned up). The panel stands above the input by default whenever anything is on the list (`/todo hide` closes it and is remembered). In the manager the kept `/someday` ideas sit under a `── 备查 ──` rule with `[转待办]`/`[删除]`, removed **by id** rather than by number so a list that changed underneath cannot delete the wrong row; `x` ([完成]) completes a note by hand and removes it from the list and the file, `d` drops a row without completing it, and the manager closes on its own if that was the last one. Esc/`q` closes it; typing `/` steps the list aside so a command can be written without closing it first. For `/todo update` the review prompt numbers rows exactly as the panel shows them, and the numbers are resolved against the list **as sent**, so a list that shifted underneath cannot move a deletion onto an innocent row; the review is consumed once, so a replayed `?prune` (a `/resume` redraw) deletes nothing, and a `?prune` with no review pending is ignored rather than obeyed. An empty list sends no prompt. |

### Context, memory and skills

| Command | What it does |
| --- | --- |
| `/context` | Token breakdown of the next request: system prompt, skills, tool schemas, history |
| `/compact` | Summarize older history to free up context. *Waits for the turn* |
| `/autocompact [N%\|0.N\|off]` | Show or set the auto-compaction threshold (default 75%, saved) |
| `/remember <text>` | Add a line to the global memory `~/.tango/AGENTS.md`, used by every session |
| `/memory` | View the global memory. Ctrl+E edits it |
| `/init [--force]` | Create a project `AGENTS.md` scaffold (`--force` appends to an existing one) |
| `/skills` | List global and project skills (`~/.tango/skills`, `.tango/skills`, `.agents/skills`, and `~/.agents/skills` where global installers put theirs; first root wins a name clash). Idle ones can be closed reversibly via `/hygiene` |
| `/skill [title]` (`/save-as-skill`) | Turn this session into a skill draft in `~/.tango/skill-drafts/`. *Waits for the turn* (`/skill finish` too) |
| `/skill finish <file>` | Install an edited draft as a project skill |
| `/preset save <name>` | Save the current input as a reusable prompt template (`~/.tango/templates.json`) |
| `/preset [name]` | Fill the input with a saved template (bare: open the picker). Doesn't send |

### Usage and diagnostics

| Command | What it does |
| --- | --- |
| `/status` | Session info: id, model, mode, cache hit rate |
| `/version` | Version details: tango core and TUI versions (warns when they differ), git commit of a source checkout, Node, platform, serve protocol, model, install paths |
| `/cost` | This session's cost and message count. The amount reads in CNY with USD beside it (`¥8.22 ($1.2345)`), or 「未定价」/"unpriced" when the model has no price table — never a confident zero. When a sub-agent has spent something, its share is named too |
| `/cache` | Prompt-cache health: the hit-rate curve over recent requests, the totals, and whether a collapse is local (the prefix was rewritten) or upstream (the channel serves no cache). The same diagnosis is a line in `tango doctor` |
| `/budget [CNY\|hard on\|off]` | This session's cost gate. Bare: show the lines and what has been spent. A number sets the pause line (warn line = half); `0` turns the gate off; `hard on` makes a headless run stop at the pause line too instead of only warning. Models marked `billing: "free"` or `"quota"` bypass the monetary gate while selected, with historical metered spend retained and restored when a metered model returns. A metered fallback's first request is gated before it is sent, and the pause names that fallback |
| `/usage` (`/stats`) | Requests and cost across all sessions, by model and by session |
| `/insights` | Write the same data as an offline HTML report to `~/.tango/exports/` |
| `/queue` | Open the manager **inside the input box** (`[并入] [改] [删]` per row, keys on its rule; the line above the input only counts); `rm <n>`, `all` (steer all into the running turn as the next message; the work so far stays), `clear`; in the dialog `e` puts a prompt back in the input box to edit. `auto append` makes Enter during a turn stop the model call and continue with that sentence, like Alt+Enter; `auto off` goes back to queueing; bare `auto` shows which is on. Lasts until you quit |
| `/interrupt` | Stop the current turn (same as Ctrl+C) |
| `/mcp [add <名字>]` | MCP servers and the tools they provide, each with its address or the reason it is down. `/mcp add context7` adds a well-known remote server (Context7, DeepWiki, GitHub, Sentry) to `~/.tango/config.json`; GitHub and Sentry also need a token in `GITHUB_PAT` / `SENTRY_ACCESS_TOKEN`. `/restart` connects it |
| `/plugins` | Installed local plugins |
| `/permissions [add\|rm [global] <rule>]` | List, add or remove allow rules (`global`: `~/.tango/config.json`, every project) |
| `/import claude-code\|grok\|codex [path]` | Copy another agent's allow list into tango's rules |
| `/config` | View the merged config and the files it came from |
| `/trust [yes\|no]` | Whether this project's hooks, rules and MCP servers apply. Bare: show state and ask |
| `/doctor` | Check the environment: git, API keys, directories, versions. `tango doctor` prints the same checks in the shell |
| `/snapshot [size\|prune [7d\|<N>d\|all\|<id>]]` | The tar-snapshot dir (`~/.tango/snapshots/`, what sessions in non-git directories leave for rewind), one line per session: size, files, how long idle, its cwd and topic. Bare `/snapshot` is `size`. `prune` removes the session dirs idle for 7 days (the automatic policy's line; `<N>d` changes the count), `prune all` everything, `prune <id>` one session — the current session is never touched unless you name it; the report lists what went and what stayed. Git repos keep their checkpoints as commits under `refs/tango/checkpoints/`, not here. At launch, when other sessions' snapshots have been idle for 7+ days, tango asks once whether to prune them — 清理 = `/snapshot prune`, 保留 = not now, 不再询问 = writes `"snapshotAsk": false` to `~/.tango/config.json` so it is never asked again; esc = later |
| `/problems` | What the language servers report for the files tango edited in this session: `file:line:col  ✗ message`, files by name, errors first. ↑↓/wheel scroll, Enter puts a fix request for the row in the input (`请修复 @file#12：message`, nothing is sent), `y` copies the list, `x` clears it, and `/` steps it aside so a command still reaches the input. It shares the box's rule with `/todo` and `/queue` and never holds it at the same time as either. While there are errors or warnings the status bar shows ` ✗2 ⚠1 /problems ` — click it to open the list. An empty report drops its file. Needs the file's language server (see "Code navigation"); `"lspDiagnostics": false` turns it off |
| `/debug-zip` (`/feedback`) | Write a diagnostics zip (webhook redacted) to the working directory |

### Input and display

| Command | What it does |
| --- | --- |
| `/multiline` | Toggle whether Enter sends or adds a newline (Alt+S always sends) |
| `/vim [on\|off]` | Vim-style editing in the input box |
| `/nvim` | Write a draft in external Neovim. Ctrl+E opens the current draft |
| `/editor` | Edit the draft in `$VISUAL` / `$EDITOR` |
| `/keymap` | Show key bindings (change them under `keys` in `config.json`) |
| `/focus` | Hide successful tool calls and thinking. Errors stay visible |
| `/density [0\|1\|2]` | Tool detail level: compact, default (one line per call, failures too), full (every call's output previewed inline) |
| `/timestamps` | Toggle `[HH:MM]` timestamps |
| `/storage` | The **storage cleanup manager**: a dry-run list of what can be reclaimed — 空会话 empty sessions (nothing was ever said in them: no content line, 10+ minutes old, not the open session, no live lock), 回收站过期 expired recycle bin (past `trashRetentionDays`), 孤儿快照 orphan snapshots (session file gone from both the sessions directory and the recycle bin), 孤儿锁 orphan locks (dead or recycled pids), 孤儿 goal orphan goal files — each row the bucket's count and MB with what it is. Enter on a bucket cleans just that one, Enter on 清理以上全部 cleans every bucket, Enter on 重新扫描 recounts; the list is the dry run, nothing is removed before Enter, and a deletion here is permanent (a trashed file can be recovered with `ctrl+z` from `/resume`, but a purged one cannot). The same plan and executor from the shell: `tango sessions cleanup [--apply] [empty\|trash\|snapshots\|locks\|goals\|all]` |
| `/hygiene` | The skills/MCP manager: lists **every** skill and MCP server in three groups — 闲置 idle (unused ≥ `hygieneDays`, default 14), 已关闭 closed, 活跃 active — each header with its count and estimated token cost per request, biggest savings first. Type to filter; Enter on a row closes it (or reopens a closed one, ✓ marks closed). Action rows: 关闭全部闲置 closes all idle items reversibly, 重开全部已关闭 brings everything back, 闲置阈值 steps the idle threshold with ←→ (7/14/30/60/90, saved to `hygieneDays`), 自动提醒 toggles the idle reminder (`hygieneSnooze`). Closing a skill drops it from the system prompt at once; an MCP server's close/reopen applies after `/restart` |
| `/bubble-fill [on\|off]` | Tint the user bubble's background (config `bubbleFill`). Default off: the bubble is a rounded border only, no fill; bare toggles |
| `/bubble [on\|off]` | User messages as right-aligned bubbles (on) or full-width (off) |
| `/statusline [tpl\|off]` | Custom status bar, e.g. `/statusline {model} {tps} {pct} {cost} {swarm}`. The default chat status bar also shows a compact Swarm summary (`swarm N▶ …`) when a local Swarm Runtime is already configured/running; `{swarm}` exposes the same text in custom statuslines. Like the default bottom bar, `{tps}` shows the current model's latest main response speed (e.g. `42.5 tok/s`), even while idle. It stays blank until a timed response reports output tokens. |
| `/language [zh\|en\|auto]` | The language of Tango's own text — menus, pickers, hints, notices, the words of the work text above the input — in Chinese or English; the model's answers, tool output and command names are never translated. Bare: a picker (自动 · 中文 · English). With an argument it switches at once and saves it to config.json, so the next start keeps it; what is already on screen stays as it was. `auto` (the default) reads `LC_ALL`, `LC_MESSAGES`, `LANG` in that order: a `zh` locale is Chinese, anything else English — a shell with `LANG=en_US.UTF-8` gets English until you say `/language zh`. `tango --language zh` covers one run without saving |
| `/theme [dark\|light\|auto]` | Switch theme (saved). Bare: picker. `auto` follows the terminal background (OSC 11 at startup, then `COLORFGBG`) |
| `/mouse [on\|off]` | Mouse capture. Off gives native terminal selection |
| `/clipboard [auto\|osc52\|native]` | How copies reach a clipboard (saved). `auto`: OSC 52 over SSH so text lands on your local machine, the system command locally; `osc52` forces the terminal escape (SSH, tmux), `native` the system command. Bare `/clipboard` shows the current mode |
| `/ascii [on\|off]` | ASCII mode (saved): emoji (including the 🤖 thinking icon) drawn as `?` `+` `#` `*`, for terminals without an emoji font |
| `/animations [on\|off]` | Motion on the busy rule, thinking bar and splash (saved). Off keeps the text, static colors |
| `/clear` | Start a new session with cleared context and clear the screen (same model and permission mode). Previous sessions remain available through `/resume` and `/back` |
| `/cut <prompt>` | Run `/clear` first (a new session, same model and permission mode), then send `<prompt>` as that session's first prompt once its serve is up |
| `/help` | Short command list |
