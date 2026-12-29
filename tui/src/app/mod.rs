use crate::child::{Event, Serve};
use crate::dialog::{HINT_ROWS, HintButton, render_dialog_buttons};
use crate::keys::{Action, Keymap};
use crate::lang::t;
use crate::nvim::{EditResolution, Neovim, NvimRequest, NvimTarget, edit_submission};
use crate::theme::{Theme, Tone};
use crate::viewer::{PromptState, Viewer};
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Row, Table, Widget, Wrap};
use serde_json::{Value, json};
// the serve protocol's frames; `ratatui::Frame` is the drawn one
use tango_client::frame::Frame as ServeFrame;
// the chat's marker grammar (?choice / ?todos / ?suggest / ?done), shared with the other faces
use std::cmp::min;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use tango_core::background::{BgKind, BgStatus, BgWorkItem};
use tango_core::markers;

#[derive(Clone, Copy, Debug, PartialEq)]
enum EditMode {
    Insert,
    Normal,
}

/// What /restart (and /trust's reload) asks main for: quit, then a fresh TUI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartRequest {
    /// the session to resume; `None` when nothing was said in it yet — its file is deleted as
    /// the old serve closes — so the fresh TUI opens a new one, keeping the model in use
    pub resume: Option<String>,
    /// the permission mode
    pub mode: String,
    /// `/plan on` was in force: kept across the restart like the permission mode
    pub plan: bool,
}

pub struct App {
    theme: Theme,
    /// transient confirmation ("已复制 …") drawn over the chat's top-right corner, never a chat line
    toast: Option<(String, std::time::Instant)>,
    /// a finished chat selection and the rect of its "发送到输入框" affordance: one click
    /// quotes the text into the input box; any key or other click dismisses it
    sel_send: Option<(String, Rect)>,
    /// argument completion candidates, fetched quietly on hello (models) and after each
    /// turn (sessions: new ones appear while this one runs)
    arg_models: Vec<String>,
    /// `groups` names from the same `models` reply, so `/model fast` completes the
    /// group and not a model id whose letters happen to contain f-a-s-t
    arg_groups: Vec<String>,
    /// the offered groups `config.json` does not define yet (the suggested `fast`, `smart`):
    /// listed with a note, and choosing one explains how to set it up
    arg_groups_missing: Vec<String>,
    /// (id, label, current)
    arg_sessions: Vec<(String, String, bool)>,
    /// managed worktrees (name, branch, dirty count) for `/worktree` completion
    arg_worktrees: Vec<(String, String, i64)>,
    /// the list was read this session (an empty list is a real answer, not "not yet")
    arg_worktrees_fetched: bool,
    mouse: bool,
    pub mouse_capture: Option<bool>,
    keys: Keymap,
    vim: bool,
    edit_mode: EditMode,
    vim_command: Option<String>,
    nvim: Option<Option<Neovim>>,
    nvim_preference: String,
    pending_viewer: Option<Viewer>,
    edited: Option<(Viewer, String)>,
    pub nvim_request: Option<NvimRequest>,
    lines: Vec<ChatLine>,
    /// assistant text arriving right now; committed as chat lines by the `message` frame
    stream: String,
    thinking: String,
    pub input: Vec<char>,
    pub cursor: usize,
    pastes: Vec<PastedSpan>,
    next_paste: usize,
    /// every image attached this session (chat chips reopen them by id); never cleared on submit
    images: Vec<ImageAttachment>,
    next_image: usize,
    prompt_history: Vec<String>,
    /// Session-local draft stack: Ctrl+S pushes a non-empty box and pops the newest draft
    /// into an empty box. Each entry owns its cursor, paste chips and image markers.
    stashed_drafts: Vec<InputDraft>,
    /// up/down history navigation: index into prompt_history of the shown
    /// entry, with the unsent draft stashed aside until sent or left
    history_nav: Option<usize>,
    history_draft: Option<InputDraft>,
    popup: Option<Popup>,
    picker: Option<Picker>,
    viewer: Option<Viewer>,
    chat_area: Rect,
    /// input box rect, captured each draw so chip clicks map back to image ids
    input_area: Rect,
    /// mouse hovering a collapsed paste chip in the input box (preview trigger)
    paste_hover: Option<usize>,
    /// the paste preview box drawn above the input this frame (empty when none)
    paste_preview_area: Rect,
    /// the ?todos fold line (… N more in /todo): a click on it opens /todo
    todos_fold_area: Rect,
    /// mouse resting on the fold line: it lights up like the other clickable rows
    todos_fold_hover: bool,
    /// the footer's reasoning-level button (the level alone, no `effort` word)
    effort_area: Rect,
    picker_area: Rect,
    /// visible picker window rows → item index (None = group header row)
    picker_rows: Vec<Option<usize>>,
    /// /hygiene: the row id to reselect after the list refreshes (a toggle keeps your place)
    hygiene_keep: Option<String>,
    /// /storage: the row id to reselect after the plan refreshes
    storage_keep: Option<String>,
    popup_area: Rect,
    jump_area: Rect,
    /// scrolled up: dim top row naming the latest prompt above the view; click → (area, scroll_back to set)
    prompt_header: Option<(Rect, usize)>,
    /// 0 = pinned to the newest line (follow mode); increases when scrolling back
    scroll_back: usize,
    last_visual_total: usize,
    unread_rows: usize,
    focus: bool,
    pub busy: bool,
    /// ids of tool calls that started but have not produced a result yet —
    /// their ⚙ lines keep the gear color cycling
    running_tools: std::collections::HashSet<String>,
    /// the arguments a running call has streamed so far, by call id — what its ⚙ line shows
    /// (as a brief) and what double-click opens (whole), while the tool is still running
    tool_args: std::collections::HashMap<String, String>,
    /// thinking-bar animation frame (~120ms steps); only advances while busy
    think_frame: u128,
    prompt_id: u64,
    /// uncommitted changes / unpushed commits — the idle rule's commit·push labels
    git_dirty: bool,
    git_ahead: bool,
    /// fingerprint of the working tree from the last git_state (serve's `sig`)
    git_sig: Option<String>,
    /// the tree a commit-family turn started from; its ending refresh compares against this
    commit_turn_sig: Option<String>,
    /// the tree at which the last commit turn found nothing of this work: the commit label
    /// stays retired while the tree still matches it
    commit_judged_sig: Option<String>,
    /// the idle rule's commit/push label rects from the last draw, clickable
    rule_label_areas: Vec<(RuleLabel, Rect)>,
    btw_id: Option<u64>,
    btw_title: Option<String>,
    vim_override: Option<bool>,
    /// full texts of recent assistant replies, newest last (for /copy)
    assistant_replies: Vec<String>,
    /// how many assistant text replies have been committed (monotonic); the turn recap uses it
    /// to tell whether THIS turn produced any answer text at all
    reply_seq: u64,
    /// `reply_seq` when the current turn began: equal means the turn has committed no text yet
    turn_reply_mark: u64,
    /// show [HH:MM] prefixes on chat lines (/timestamps)
    timestamps: bool,
    /// custom status bar template with {model} {mode} {cost} {ctx} {pct} {session} {tokens}
    statusline: Option<String>,
    /// Enter inserts a newline instead of sending (/multiline)
    multiline_enter: bool,
    /// the terminal is tall enough (>= 20 rows) to keep the wordmark in the chat
    chat_roomy: bool,
    /// the full-access (auto) acknowledgement dialog: the "我已了解风险" checkbox state
    full_access: Option<bool>,
    /// where that dialog's checkbox row and 启用 button were drawn (click targets)
    full_access_buttons: Vec<(Rect, FullAccessAction)>,
    /// serve-side working directory (/cd moves it); @file resolves against it
    serve_cwd: Option<std::path::PathBuf>,
    /// `git ls-files` of serve_cwd for fuzzy @file search: (dir, built at, paths); rebuilt after 30 s
    file_index: Option<(std::path::PathBuf, std::time::Instant, Vec<String>)>,
    /// rendered chat rows (self-managed wrap), captured each draw for mouse mapping
    chat_rows: Vec<ChatRow>,
    chat_scroll_offset: usize,
    chat_inner_w: u16,
    /// per-task inline logs of `task` sub-agents, keyed by the task id on their ⚙ line;
    /// accumulated from the first task_progress frame, so a log survives the panel closing
    task_logs: std::collections::HashMap<String, TaskLog>,
    /// latest stage of each running background task worker, keyed by its child session id
    background_progress: std::collections::HashMap<String, BgProgress>,
    /// task keys whose inline log window is open under their ⚙ row
    task_log_open: Vec<String>,
    /// of those, the ones grown past the default strip by their expand button
    task_log_expanded_keys: Vec<String>,
    /// screen rects of the log panels drawn this frame: the wheel over one scrolls its log
    task_log_areas: Vec<(String, Rect)>,
    /// selection anchor/end as (terminal row, column) pairs — char-exact
    sel_anchor_pos: Option<(u16, u16)>,
    sel_end_pos: Option<(u16, u16)>,
    /// input-box mouse selection as (anchor, end) display char indices; kept
    /// highlighted after release until the next key or click
    input_sel: Option<(usize, usize)>,
    input_dragging: bool,
    /// previous left press in the input box (time, row, column) — double-click detection
    input_last_click: Option<(std::time::Instant, u16, u16)>,
    /// previous plain click in the chat area (time, row): a second click on the
    /// same row within 400 ms is a double-click — the only click that opens
    /// viewers/menus/toggles, so a stray single click never launches anything
    chat_last_click: Option<(std::time::Instant, u16)>,
    /// the user prompt currently being worked on — pinned in the status bar so
    /// switching between many agents never loses track of "which ask is this"
    current_prompt: Option<String>,
    /// prompts entered while a turn runs: sent locally in order when it finishes
    local_queue: Vec<QueuedPrompt>,
    /// queued prompts handed to the running turn by Steer, until serve answers (request id →
    /// the prompt: put back in the queue if there was no turn left to steer)
    steering: std::collections::HashMap<u64, Vec<QueuedPrompt>>,
    /// slash commands serve runs only once the running turn is over (WAITS_FOR_TURN), typed
    /// while it ran: sent in the order typed when it ends
    deferred: Vec<String>,
    /// `/cut <prompt>`: the prompt to send once the fresh session's `hello` arrives (the first
    /// prompt of the session `/clear` just opened)
    cut_prompt: Option<String>,
    /// /queue manager open, inside the input box (clickable per-item actions)
    queue_manage: bool,
    /// keyboard-selected row in the /queue manager
    queue_sel: usize,
    /// the /todo dialog's selected row (keyboard)
    todo_sel: usize,
    /// The to-do list as numbered by the last `/todo update` review prompt, so a `?prune` block's
    /// numbers can be resolved against the rows the model was actually shown. Cleared once applied,
    /// which is also what makes a replayed `?prune` harmless (see `prune_todos`).
    todo_review: Vec<TodoItem>,
    /// the IME we switched away from for a single-key dialog (macOS macism)
    ime_restore: Option<String>,
    /// clickable button rects, rebuilt every draw
    queue_buttons: Vec<(Rect, QueueAction)>,
    /// where the standing queue line was drawn last frame: one row, a count, no buttons
    /// (above the input is for information; acting on a prompt is done in the manager)
    queue_area: Rect,
    /// the note under the input (see [`InputNote`]); `Rect::default()` when there is none
    note_area: Rect,
    /// the note under the input (see [`InputNote`])
    input_note: Option<InputNote>,
    /// the model's pending ?choice — an option panel above the input box
    choices: Option<Choices>,
    /// Esc collapses the panel; the todo entry (and badge) keep it findable
    choices_collapsed: bool,
    /// clickable option rows of the choices panel (rect → option index), rebuilt every draw
    choice_rows: Vec<(Rect, usize)>,
    /// unanswered choices + side suggestions, handled per-item via /todo
    todos: Vec<TodoItem>,
    /// the note sent to be worked: it stays in the list until the model's reply carries
    /// ?done — completion is judged by the actual work, not by the Enter that sent it
    working_todo: Option<String>,
    /// saved notes were read for this session (see load_notes)
    notes_loaded: bool,
    /// overrides the tango home for todos.json (tests; set before load_notes)
    notes_home: Option<std::path::PathBuf>,
    /// /todo dialog open
    /// /todo (bare): the management view, inside the input box
    todo_manage: bool,
    /// /todo show: the list (and the /someday notes) stay in a panel above the input until
    /// /todo hide. The dialog (`/todo` bare) is a separate, momentary thing.
    /// On by default: the list shows itself when there is something on it, and the first time
    /// it appears the chat says how to stop it (`/todo hide`, remembered in todos.json).
    todo_persist: bool,
    /// the `/todo hide` hint has been said once per session
    todo_panel_hinted: bool,
    /// the /someday list, as serve last answered it: (number, id, when, text)
    someday_items: Vec<(u64, String, String, String)>,
    /// where the standing panel was drawn last frame
    todo_panel_area: Rect,
    /// where the box's manager (the /todo or the /queue one) was drawn last frame: the
    /// rule row it speaks from, which is the top of the input box
    manage_area: Rect,
    /// clickable button rects of the /todo dialog, rebuilt every draw
    todo_buttons: Vec<(Rect, TodoAction)>,
    /// what language servers last reported per file tango edited, by file name (/problems)
    problems: Vec<FileProblems>,
    /// /problems dialog open
    problems_manage: bool,
    /// the /problems dialog's selected row over the whole list (keyboard, wheel)
    problems_sel: usize,
    /// clickable rows of the /problems dialog (rect → row), rebuilt every draw
    problems_rows: Vec<(Rect, usize)>,
    /// the same rows' [填入] button: put that diagnostic's fix request in the input box
    problems_fill_buttons: Vec<(Rect, usize)>,
    /// the status bar's problems badge, rebuilt every draw (a click opens /problems)
    problems_area: Rect,
    /// the Background Center's cached items, keyed by uid
    background_items: BTreeMap<String, BgWorkItem>,
    /// the Background Center panel is open (inside the input box)
    background_manage: bool,
    /// keyboard-selected row in the Background Center
    background_sel: usize,
    /// first panel line the Background Center draws (the wheel scrolls this window alone;
    /// keyboard navigation keeps the selected row in it)
    background_scroll: usize,
    /// panel lines the Background Center drew last time (the wheel's page bound)
    background_page: usize,
    /// clickable row buttons of the Background Center, rebuilt every draw
    background_buttons: Vec<(Rect, BgAction)>,
    /// clickable item rows of the Background Center (rect → visible item index)
    background_rows: Vec<(Rect, usize)>,
    /// the standing running-backgrounds strip above the input box, rebuilt every draw:
    /// a click opens the Background Center (/tasks)
    background_running_area: Rect,
    /// which statuses the Background Center lists (`f`: all / running / failed)
    background_filter: BgFilter,
    /// the Background Center asks for every directory's history (toggle with `d`)
    background_all_dirs: bool,
    /// uids whose live `started` frame this session saw: only a finish of live work
    /// marks an item unread (a `finished` frame for old history stays quiet)
    background_live: BTreeSet<String>,
    /// uids whose `finished` frame was already handled: a repeated frame never appends
    /// a second notice and never re-marks an item the user already read
    background_finished: BTreeSet<String>,
    /// finished `continue` items not yet accepted by serve; sent as one safe-boundary batch
    background_reconcile_pending: BTreeSet<String>,
    background_reconcile_inflight: BTreeSet<String>,
    background_ride_uids: BTreeSet<String>,
    background_retry: Option<std::time::Instant>,
    background_retry_attempts: u8,
    background_wait_prompt: bool,
    background_reconcile_line: Option<usize>,
    background_user_prompted: bool,
    background_reconcile_id: Option<u64>,
    /// the history emoji at the left end of the status bar, rebuilt every draw (a click
    /// opens /history)
    history_area: Rect,
    /// `tango -r` with no id (TANGO_PICK_SESSION): open the session picker once serve says hello
    start_picker: bool,
    /// the launch-time question about week-idle tar snapshots was asked (once per run)
    snapshot_asked: bool,
    /// when the running turn started — drives the elapsed readout and tip rotation
    turn_started: Option<std::time::Instant>,
    /// how long each finished turn took, keyed by the source index of its user line
    turn_secs: std::collections::HashMap<usize, u64>,
    /// turns folded to their `Worked for` row (fold level 1), keyed by their user line
    folded_turns: std::collections::HashSet<usize>,
    /// tool runs opened back to their rows (level 3), keyed by the run's first line
    open_runs: std::collections::HashSet<usize>,
    /// the turn the user is watching (its user line): its runs stay open until the next
    /// prompt — a fold while it works would shorten the block above the input, and
    /// everything above it would jump down
    open_turn: Option<usize>,
    /// runs of `open_turn` the user folded by hand, which fold like any other run
    closed_runs: std::collections::HashSet<usize>,
    /// chars received this turn (text + thinking deltas) — the ↓ readout
    turn_chars: u64,
    /// tokens per second of the last main-turn model request: output tokens over its
    /// elapsed seconds, shown in the status bar and as `{tps}`. Reset on model/session changes.
    last_tps: Option<f64>,
    /// when the running turn last produced anything (a delta or a tool
    /// result) — sets the rule sweep's speed and the stall dim
    last_output: Option<std::time::Instant>,
    /// what the model sent last and when — "text", "thinking" or "tool_call": the phase
    last_kind: Option<(&'static str, std::time::Instant)>,
    /// a retry waiting out its backoff: when its frame came, with attempt and max
    last_retry: Option<(std::time::Instant, u64, u64)>,
    /// the rule sweep's head position in cells, advanced per animation frame
    sweep_pos: u64,
    /// the animation frame the sweep was last advanced on
    sweep_frame: u128,
    /// full serve session id (the status bar shows the 8-char prefix; the exit
    /// note needs the whole thing for `tango --resume`)
    session_full: String,
    /// the serve cwd's current git branch (hello frame) — Ctrl+B filters by it
    serve_branch: String,
    /// the current session's display name (/name) — status bar shows it over the id
    session_name: String,
    /// /alias: a short name every session-id argument accepts (status bar shows it)
    session_alias: String,
    /// session id → alias from the latest sessions list answers, so pickers and argument
    /// completion offer/insert the alias `/send`, `/share`, `/takeover` and `/resume` accept
    session_aliases: std::collections::HashMap<String, String>,
    /// browser-style session history: ids left by a switch (/back pops) and ids /back left
    /// (/forward pops); a fresh switch clears the forward list. Lives for the TUI process
    nav_back: Vec<String>,
    nav_forward: Vec<String>,
    /// the status-bar sess span's rect — clicking copies the full id
    session_id_area: Rect,
    /// the model name (+ provider) in the input block's info row: a click opens
    /// the model picker
    model_area: Rect,
    /// the mode label (`auto`, `plan` …) at the start of that row: a click opens
    /// the mode picker
    mode_area: Rect,
    /// every open dialog's bottom-hint keys as buttons, drawn this frame: a click on
    /// one is handled as that key press, so every dialog key is also clickable
    hint_buttons: Vec<HintButton>,
    /// the topmost modal dialog drawn this frame (permission, picker, viewer, /queue, /todo,
    /// the message menu): everything outside it is dimmed behind it
    modal_rect: Option<Rect>,
    /// user-message style: true = right-positioned bubble (default),
    /// false = Claude Code style (same theme, left, full-width bg) — /bubble
    user_bubble: bool,
    /// tint the user bubble's background (config bubbleFill); default false = rounded border only
    bubble_fill: bool,
    /// motion on (default): rule sweep, thinking wave, gear, splash
    /// twinkle. Off keeps the same text with static colors — /animations
    pub animations: bool,
    /// ASCII mode: emoji and the robot icon become plain ASCII (`*`, `?`, …) for
    /// terminals without an emoji font — /ascii, config `ascii`
    pub ascii: bool,
    /// scroll offset of the permission dialog's command preview (↑↓/wheel)
    perm_scroll: usize,
    /// the preview's wrap width, captured each draw so key/wheel scrolling
    /// computes the same row count the dialog rendered
    perm_wrap_w: usize,
    /// where the permission request was drawn last frame (inside the input box)
    perm_area: Rect,
    /// where the full-access ack was drawn last frame
    ack_area: Rect,
    /// alt+e armed: the destructive confirm (interrupt + code rollback) waits
    /// for a second press
    editlast_armed: bool,
    /// `/todo clear` is a two-press action: this holds the row count the confirmation spoke of,
    /// and 0 means not armed. Keeping the count (rather than a bool) means a list that changed in
    /// between cannot be cleared on the strength of a notice about a different list.
    todo_clear_armed: usize,
    /// first Ctrl+C on an empty, idle input: a second one within EXIT_WINDOW quits
    exit_armed: Option<std::time::Instant>,
    /// the prompt menu (click a user bubble): anchored line index
    prompt_menu: Option<usize>,
    /// the click that opened it (column, row in the chat): the menu is anchored there, the
    /// way a context menu is, rather than floating in the middle of the screen
    prompt_menu_at: (u16, u16),
    /// the menu's own rect last frame, so a click outside it closes it
    prompt_menu_area: Rect,
    /// clickable rows of the prompt menu, rebuilt every draw
    prompt_menu_buttons: Vec<(Rect, u8)>,
    /// the lit row of the prompt menu: hover and ↑↓ move it, Enter/number/click act on it
    prompt_menu_sel: usize,
    /// the first line of the turn targeted by 编辑重发 / 回滚到这里 (timeline matching)
    edit_target_head: Option<String>,
    /// 回滚到这里 was the pending action: the timeline reply rewinds instead of editlast
    prompt_timeline_action: PromptTimelineAction,
    /// /queue auto append: busy-Enter supplements the running turn instead of
    /// queueing a new prompt
    queue_auto_append: bool,
    /// plan mode badge (/plan)
    plan_mode: bool,
    /// /flow and /discuss in force (serve's `hello`, then its replies): the status bar says so
    flow_on: bool,
    flow_auto: bool,
    flow_model: bool,
    discuss_on: bool,
    /// model the current discussion will return to, restored from hello on resume
    discuss_model_before: Option<String>,
    discuss_effort_before: Option<String>,
    /// the words typed after `/discuss `, held until serve says the discussion is open (and on
    /// which model): only then is the topic — with any model selector taken out — submitted.
    /// If serve refuses, the words go back to the input box and nothing is sent.
    discuss_draft: Option<String>,
    /// active /goal text (badge)
    goal_text: Option<String>,
    /// tool detail level: 0 compact / 1 default / 2 full (/density)
    density: u8,
    pending: Vec<(u64, Pending)>,
    permission: Option<Permission>,
    /// masked secret prompt in front of everything else (never echoed or logged)
    secret: Option<SecretPrompt>,
    model: String,
    /// first id of the session's list; empty until hello. The footer warns while `model` is not this.
    model_home: String,
    /// group name when the setting is a list, shown after the working model
    model_group: Option<String>,
    /// the model the last one-shot switch used (`/lastmodel`), from serve's hello/notice
    last_one_shot_model: String,
    /// `↯` stays on the working model until this instant
    model_flash_until: Option<std::time::Instant>,
    /// reasoning effort level in use ("off" = the endpoint's default), and the levels /effort may
    /// take for the current model (they differ per model; serve sends both with hello and /model)
    effort: String,
    efforts: Vec<String>,
    /// the level chosen for a model, kept when the model is switched away from and back within
    /// this run (model id → level): the model picker shows it beside the model and re-applies it
    effort_memory: std::collections::HashMap<String, String>,
    /// the `language` setting as serve last reported it (`auto` until `hello`), and whether
    /// `--language` pinned this run to one: the setting is saved all the same, but not shown
    pub language: crate::lang::Language,
    pub language_pinned: bool,
    /// whether the session holds anything worth resuming: serve said so with `hello`, or a prompt
    /// was sent since (the store writes it at once); see `RestartRequest`
    session_holds_content: bool,
    prompt_sent: bool,
    mode: String,
    session: String,
    cost: f64,
    /// the same session total in CNY, and whether the model's price is known — an unpriced model
    /// must read 未定价/unpriced rather than a confident ¥0.00 (cost.rs `priced`)
    cost_cny: Option<f64>,
    cost_priced: bool,
    cny_rate: f64,
    /// this round's own cost (P0-3 asks for the turn beside the session total), reset when a
    /// prompt is sent
    turn_cost_usd: f64,
    turn_cost_cny: Option<f64>,
    context_tokens: u64,
    context_window: u64,
    pub quit: bool,
    /// /restart, and /trust's reload: after quitting, main re-execs the TUI (see `RestartRequest`)
    pub restart: Option<RestartRequest>,
    /// serve respawn request for the main loop: Some(Some(id)) resumes, Some(None) starts fresh
    pub respawn: Option<Option<String>>,
    /// `/exit --discard` / `/exit --purge`: what serve does with this session's file on the
    /// way out — `"trash"` (the recycle bin, restorable) or `"purge"` (deleted for good)
    pub discard_on_exit: Option<&'static str>,
    /// set while a /handoff or /takeover session list is in flight: picker purpose
    session_pick: Option<PickerKind>,
    /// `/handoff --full` without a session: the picked target gets the full transcript
    transfer_full: bool,
    /// `/share --run` / `/send --run` without a session: the picked target gets a wake request
    transfer_run: bool,
    /// remembered working directories (from /cd bare), offered by /cd path completion
    cwds_cache: Vec<String>,
    pub err: Option<String>,
    /// `error` with `fatal: true`: serve is about to exit. Kept so the exit line is this
    /// message, not the generic "tango serve exited" (the chat line dies with the alt screen).
    fatal_exit: Option<String>,
}


mod actions;
mod background;
mod chat;
mod choices;
mod commands;
mod completion;
mod dispatch;
mod draw;
mod events;
mod helpers;
mod history;
mod input;
mod keyboard;
mod layout;
mod lifecycle;
mod links;
mod maintenance;
mod panels;
mod permissions;
mod picker;
mod problems;
mod queue;
mod selection;
mod sessions;
mod slash;
mod status;
mod stream;
mod submission;
mod todos;
mod transcript;
mod types;
mod viewer;

use chat::*;
use commands::*;
use helpers::*;
use links::*;
use panels::*;
use types::*;

#[cfg(test)]
mod tests;
