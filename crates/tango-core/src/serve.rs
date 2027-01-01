//! `tango serve` in Rust (src/serve.ts): JSON lines on stdin → frames on stdout. The main thread
//! reads commands and runs the immediate lane; one worker thread owns the agent and runs the
//! serial queue (prompts, compact, handoff). Shared state lives behind Arc<Mutex>.
use crate::agent::{Agent, Inbox, Live, LiveContext, Shared};
use crate::host::{HostBus, HttpModel, PermState, Toolset};
use crate::session::{short_id, SessionStore};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

pub const PROTOCOL: u64 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

type A = Agent<HttpModel, Toolset, crate::host::SharedBus, ServeLiveContext>;

/// The serve's live context: [`LiveContext`] plus the Background Center's reconciliation lane.
/// `[background results]` skips shell processes already reconciled (a handled receipt), and the
/// agent can reach the serve's completion policy (only `continue` processes are announced).
pub struct ServeLiveContext {
    inner: LiveContext,
    serve: Arc<Serve>,
}

impl crate::agent::ContextSource for ServeLiveContext {
    fn system_prompt(&self, cwd: &str) -> String {
        crate::agent::ContextSource::system_prompt(&self.inner, cwd)
    }
    fn agents_files(&self, cwd: &str) -> Vec<String> {
        crate::agent::ContextSource::agents_files(&self.inner, cwd)
    }
    fn redact(&self, content: Value) -> Value {
        crate::agent::ContextSource::redact(&self.inner, content)
    }
    fn background_results(&self, cwd: &str, since_ms: u64) -> Option<String> {
        crate::agent::ContextSource::background_results(&self.inner, cwd, since_ms)
    }
    fn serve_background_results(&self, cwd: &str, since_ms: u64) -> Option<Option<String>> {
        Some(self.serve.background_results_note(cwd, since_ms))
    }
    fn background_serve(&self) -> Option<Arc<crate::serve::Serve>> {
        Some(self.serve.clone())
    }
}

/// A number the way JSON.stringify writes it (integral floats without ".0").
pub fn jsnum(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

#[derive(Clone)]
pub struct Out(Arc<Mutex<()>>);
impl Out {
    pub fn send(&self, frame: Value) {
        let _g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{frame}");
        let _ = o.flush();
    }
}

/// The prompt queue's bookkeeping (dispatch time), shared by both lanes.
#[derive(Default)]
struct Flow {
    in_flight: bool,
    running_text: Option<String>,
    queued: Vec<(String, u64)>,
    gen: u64,
    /// a user prompt is running and can still take a steer (closed under this lock at its end)
    steer_open: bool,
    /// steered messages (text, image paths, flow.gen at post time) waiting to continue the turn.
    /// An interrupt bumps `gen`, so a steer posted before it is dropped; one posted after it,
    /// while this turn is still stopping, is kept. The new sentence is its own user message.
    /// The work already in the conversation stays.
    steer: Vec<(String, Vec<String>, u64)>,
}

#[derive(Default)]
struct Stats {
    cost: f64,
    input: u64,
    output: u64,
    cache_read: u64,
    main_usage: [u64; 4],
    main_cost: f64,
    sub_usage: [u64; 4],
    sub_cost: f64,
}

#[path = "serve_supervisor.rs"]
mod supervisor;

#[derive(Default)]
struct Goal {
    text: Option<String>,
    paused: bool,
    rounds: u32,
    max_rounds: u32,
    /// bumped by every change (set, off, pause, resume, max, an external adopt): a queued
    /// auto-continuation carries the gen it was enqueued with, and one whose gen is stale is
    /// retired at the head of the queue instead of spending a model call on a goal that moved on
    gen: u32,
    /// Recovery state for the Background Center’s continue policy.  It lets a
    /// failure produce a bounded retry without treating a failed background job as
    /// completion.  Persisted with the goal file so a restart can recover safely.
    supervisor: supervisor::Supervisor,
}

/// Everything both lanes read or change.
pub struct Serve {
    out: Out,
    store: Shared<SessionStore>,
    live: Shared<Live>,
    perm: Shared<PermState>,
    inbox: Shared<Inbox>,
    abort: Arc<AtomicBool>,
    flow: Shared<Flow>,
    stats: Shared<Stats>,
    pending: Shared<HashMap<u64, mpsc::Sender<bool>>>,
    /// secret prompts waiting for a `secret_answer` command, keyed like `pending`
    secret_pending: Shared<HashMap<u64, mpsc::Sender<Option<String>>>>,
    secret_seq: AtomicU64,
    /// one `editlast` at a time: two rewinds racing would each compute from a session the other rewrites
    edit_last: Mutex<()>,
    req_seq: AtomicU64,
    config: Shared<Value>,
    lang_setting: Shared<String>,
    sources: Vec<Value>,
    project: Option<Value>,
    hygiene_skills: Vec<crate::context::SkillInfo>,
    hygiene_disabled: Shared<Vec<String>>,
    /// the idle threshold; /hygiene adjusts it at runtime (←→ on its threshold row)
    hygiene_days: Shared<f64>,
    mcp_chars: HashMap<String, usize>,
    goal: Shared<Goal>,
    priced: Vec<Value>,
    bus: Shared<Option<crate::host::SharedBus>>,
    model_before_plan: Shared<Option<PlanHold>>,
    /// the configured (enabled) MCP servers, in config order: /mcp reads their live state
    mcp_names: Vec<String>,
    autorun: Shared<more::AutoRun>,
    /// the serial queue's sender: synthetic prompts (goal, loop, autorun) go through it
    jobs: Shared<Option<mpsc::Sender<Job>>>,
    looper: Shared<tools2::Looper>,
    /// a weak self-reference: lanes without an Arc (goal/autorun) dispatch through it
    me: Mutex<std::sync::Weak<Serve>>,
    bg_watch: Shared<Vec<(String, String)>>,
    subagent_prompts: Shared<HashMap<String, String>>,
    /// The Background Center: durable coordination plus the live `task` worker book by uid,
    /// shared with the `SubCtx` the task runner holds (the Center overlays it on the worker
    /// session history, see `background::merge_workers`).
    background: background::BackgroundCenter,
    seen_subtasks: Shared<HashMap<String, (String, Option<String>, bool)>>,
    checking_subtasks: AtomicBool,
    warming: Shared<tools2::Warming>,
    /// how the last finished turn stopped (a prediction follows only a clean one)
    last_stop: Mutex<String>,
    /// serializes the 2s goal supervisor tick
    supervisor_tick_lock: Mutex<()>,
    /// the model switch one prompt borrowed (`/model <id> <prompt>`, `/smart`, `/fast`,
    /// `/lastmodel`): restored when that turn ends, so the session's own model is untouched
    one_shot: Mutex<Option<OneShotRun>>,
}

/// What one prompt's model switch saved from the session, and the model the session would
/// have used for it (what the next prompt starts on once the turn is over).
struct OneShotRun {
    saved_model: Value,
    saved_chain: Vec<Value>,
    saved_group: Option<String>,
    saved_effort: Option<String>,
    saved_skipped: Vec<String>,
    home: String,
}

pub fn parse_language(value: &str) -> Option<&'static str> {
    let v = crate::jsstr::trim(value).to_lowercase();
    if v == "auto" {
        return Some("auto");
    }
    let base = v.split(['.', '@']).next().unwrap_or("").replace('_', "-");
    if base == "zh" || base.starts_with("zh-") {
        Some("zh")
    } else if base == "en" || base.starts_with("en-") {
        Some("en")
    } else {
        None
    }
}

pub fn interface_language(setting: &str) -> &'static str {
    if setting == "zh" || setting == "en" {
        return if setting == "zh" { "zh" } else { "en" };
    }
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let v = std::env::var(name).unwrap_or_default();
        let v = crate::jsstr::trim(&v);
        if v.is_empty() || v.eq_ignore_ascii_case("C") || v.eq_ignore_ascii_case("POSIX") {
            continue;
        }
        let base = v
            .split('.')
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase()
            .replace('_', "-");
        return if base == "zh" || base.starts_with("zh-") {
            "zh"
        } else {
            "en"
        };
    }
    "en"
}

pub fn sessions_dir() -> std::path::PathBuf {
    crate::paths::tango_dir().join("sessions")
}

/// An id prefix, the last '-' part (exact, a prefix of it, or extra characters after a
/// unique last part), or an alias (case-insensitive, whole or prefix); empty sessions
/// count (a /send target just opened).
pub fn resolve_session_id(prefix: &str) -> Result<String, String> {
    let all = SessionStore::list(&sessions_dir(), true);
    let p = prefix.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    let mut by_alias: Vec<String> = Vec::new();
    for s in &all {
        let Some(id) = s["id"].as_str() else { continue };
        if crate::session::session_id_answers(id, prefix) {
            hits.push(id.to_string());
        } else if let Some(a) = s["alias"].as_str().filter(|a| !a.is_empty()) {
            let a = a.to_lowercase();
            if a == p {
                by_alias.push(id.to_string());
            } else if !p.is_empty() && a.starts_with(&p) {
                by_alias.push(id.to_string());
            }
        }
    }
    // an exact alias wins over everything; otherwise alias hits are candidates too
    let exact: Vec<String> = all
        .iter()
        .filter(|s| {
            s["alias"]
                .as_str()
                .map(|a| a.eq_ignore_ascii_case(prefix))
                .unwrap_or(false)
        })
        .filter_map(|s| s["id"].as_str().map(String::from))
        .collect();
    let mut hits = if exact.len() == 1 {
        exact
    } else {
        hits.into_iter().chain(by_alias).collect()
    };
    hits.sort();
    hits.dedup();
    match hits.len() {
        1 => Ok(hits[0].clone()),
        0 => Err(format!(
            "no session matches \"{prefix}\" (tango --sessions)"
        )),
        _ => Err(format!(
            "ambiguous \"{prefix}\": {}",
            hits.iter()
                .map(|h| short_id(h))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn result_text(content: &Value) -> String {
    content
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| {
                    if c["type"] == "text" {
                        c["text"].as_str().unwrap_or("").to_string()
                    } else {
                        format!("[image {}]", c["mimeType"].as_str().unwrap_or(""))
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// SHA-1 hex (the cwd lock key TS derives with node:crypto).
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        DISCUSS_CONFIRM_EN, DISCUSS_CONFIRM_ZH, Serve, discuss_back, discuss_back_effort,
        discuss_confirm, discuss_confirmed_prompt, discuss_directive, discuss_exec,
        discuss_pick_sel, discuss_route, discuss_split,
    };
    use serde_json::{Value, json};

    fn models(ids: &[&str]) -> Vec<Value> {
        ids.iter().map(|id| json!({"id": id, "provider": "p"})).collect()
    }

    /// A selector is a whole word that names something real, and a topic never loses a word to
    /// a guess: `/discuss fastify 的路由问题` is a topic about fastify, not a group named fast.
    #[test]
    fn a_discussion_selector_is_exact_and_never_eats_a_topic_word() {
        let known = |t: &str| t == "smart" || t == "p/opus";
        assert_eq!(
            discuss_split("smart 讨论一下权限模型", known),
            (Some("smart".into()), "讨论一下权限模型".into())
        );
        assert_eq!(
            discuss_split("p/opus 讨论一下", known),
            (Some("p/opus".into()), "讨论一下".into())
        );
        // no remainder: the lone token is what they want to talk about, not a model
        assert_eq!(discuss_split("smart", known), (None, "smart".into()));
        // a near miss keeps every word
        assert_eq!(
            discuss_split("fastify 的路由问题", known),
            (None, "fastify 的路由问题".into())
        );
        assert_eq!(
            discuss_split("smartness 有多重要", known),
            (None, "smartness 有多重要".into())
        );
        assert_eq!(discuss_split("", known), (None, "".into()));
        assert_eq!(
            discuss_split("missing/model discuss this", known),
            (Some("missing/model".into()), "discuss this".into())
        );
        assert_eq!(
            discuss_split("fast discuss this", known),
            (Some("fast".into()), "discuss this".into())
        );
        assert_eq!(discuss_split("missing/model", known), (None, "missing/model".into()));
    }

    /// Named in the words > named by the client > config `discussModel` > the model in force.
    #[test]
    fn a_discussion_model_follows_named_then_configured_then_current() {
        assert_eq!(
            discuss_pick_sel(
                Some("in-words".into()),
                Some("by-client".into()),
                Some("from-config".into())
            )
            .as_deref(),
            Some("in-words"),
            "what the person typed wins"
        );
        assert_eq!(
            discuss_pick_sel(None, Some("by-client".into()), Some("from-config".into())).as_deref(),
            Some("by-client")
        );
        assert_eq!(
            discuss_pick_sel(None, None, Some("from-config".into())).as_deref(),
            Some("from-config"),
            "the configured default applies to a plain /discuss <topic>"
        );
        assert_eq!(
            discuss_pick_sel(None, None, None),
            None,
            "and with no default the current model talks"
        );
    }

    /// The saved route is ids, order and names — enough to go back, never a credential.
    #[test]
    fn the_route_a_discussion_saves_is_ids_only_and_comes_back_in_order() {
        let route = discuss_route(
            "p/gpt",
            &["p/gpt".to_string(), "p/mini".to_string()],
            Some("fast"),
            Some("high"),
            "ask",
        );
        assert_eq!(route["model"], json!("p/gpt"));
        assert_eq!(route["chain"], json!(["p/gpt", "p/mini"]));
        assert_eq!(route["group"], json!("fast"));
        assert_eq!(route["mode"], json!("ask"));
        assert!(
            !route.to_string().contains("key"),
            "nothing that looks like a key is stored: {route}"
        );
        let live = models(&["p/mini", "p/gpt"]); // catalog order is not walking order
        let back = discuss_back(&route, &live, &json!({"fast": ["p/opus"]})).unwrap();
        assert_eq!(
            back.iter().map(|m| m["id"].as_str().unwrap().to_string()).collect::<Vec<_>>(),
            vec!["p/gpt", "p/mini"],
            "the chain comes back in the order it was walked, not the catalog's"
        );
        // a pinned model with no chain of its own still goes back to itself
        let pinned = discuss_route("p/opus", &[], None, None, "auto");
        let back = discuss_back(&pinned, &models(&["p/opus"]), &json!({})).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0]["id"], json!("p/opus"));
        let effort_route = discuss_route("p/opus", &["p/opus".into()], None, Some("high"), "ask");
        let opus = json!({"id": "p/opus", "efforts": ["low", "high"]});
        let text_only = json!({"id": "p/text", "efforts": []});
        assert_eq!(discuss_back_effort(&effort_route, &opus).as_deref(), Some("high"));
        assert_eq!(discuss_back_effort(&effort_route, &text_only), None, "never show an unsupported effort as active");
        let missing_primary = discuss_route("p/gone", &["p/gone".into(), "p/fallback".into()], None, Some("high"), "ask");
        assert!(discuss_back(&missing_primary, &models(&["p/fallback"]), &json!({})).is_err(), "never upgrade a fallback into the selected executor");
    }

    /// Everything gone means an error, not a silent substitution: the session stays read-only
    /// rather than executing on the model that was only borrowed for talking.
    #[test]
    fn a_gone_discussion_model_falls_back_to_its_group_then_refuses() {
        let route = discuss_route(
            "p/gpt",
            &["p/gpt".to_string()],
            Some("fast"),
            None,
            "ask",
        );
        // every saved chain member is gone, but the group itself still resolves to live models
        let back = discuss_back(
            &route,
            &models(&["p/new", "p/older"]),
            &json!({"fast": ["p/new", "p/older"]}),
        )
        .unwrap();
        assert_eq!(back[0]["id"], json!("p/new"), "the group's chain is walked again");
        // the models are gone and the group no longer resolves to any: an error naming the
        // model that cannot be restored, not a silent substitution
        let e = discuss_back(&route, &models(&["p/unrelated"]), &json!({})).unwrap_err();
        assert!(e.contains("p/gpt"), "{e}");
        // if the primary model disappeared, never silently promote a surviving fallback to
        // the model that runs the agreed implementation
        let chain_route = discuss_route(
            "p/primary",
            &["p/primary".into(), "p/fallback".into()],
            None,
            None,
            "ask",
        );
        let e = discuss_back(&chain_route, &models(&["p/fallback"]), &json!({})).unwrap_err();
        assert!(e.contains("p/primary"), "{e}");
        assert!(e.contains("missing"), "it explains why execution must remain blocked: {e}");
        let returns = discuss_route("p/primary", &["p/primary".into(), "p/fallback".into()], None, Some("high"), "ask");
        assert_eq!(returns["effort"], "high", "the effort rides on the same return route");
        let (run, brief) = discuss_confirmed_prompt(true, Ok(()));
        assert!(run && brief.contains("执行"), "successful restoration allows the execution brief: {brief}");
        let (run, blocked) = discuss_confirmed_prompt(true, Err("primary p/primary is missing".into()));
        assert!(!run, "missing primary must not start implementation");
        assert!(blocked.contains("只读") && blocked.contains("p/primary"), "{blocked}");
        assert!(!blocked.contains("用户已确认你的理解正确"), "no execution brief on restore failure: {blocked}");
        // and a route that never borrowed anything is not an error: there is nothing to restore
        let none = discuss_route("p/x", &[], None, None, "ask");
        assert_eq!(discuss_back(&none, &models(&["p/x"]), &json!({})).unwrap().len(), 1);
    }

    #[test]
    fn choice_answers_carry_their_question_without_the_option_list() {
        let zh = Serve::choice_prompt(true, "要允许哪种访问？", "只读");
        assert!(zh.contains("要允许哪种访问？") && zh.contains("只读"), "{zh}");
        assert!(!zh.contains("读写"), "options never enter the prompt: {zh}");
        let en = Serve::choice_prompt(false, "Which access?", "read-only");
        assert!(en.contains("Which access?") && en.contains("read-only"), "{en}");
        assert!(!en.contains("read-write"), "options never enter the prompt: {en}");
    }

    #[test]
    fn the_discussion_brief_gates_the_confirm_row_on_a_settled_understanding() {
        for zh in [true, false] {
            let d = discuss_directive(zh);
            let confirm = if zh { DISCUSS_CONFIRM_ZH } else { DISCUSS_CONFIRM_EN };
            assert!(d.contains("?choice"), "{d}");
            assert!(d.contains(confirm), "the row the model must reproduce: {d}");
            assert!(d.contains(if zh { "只读" } else { "read-only" }), "{d}");
            // the confirm block is tied to having no open questions; while questions remain the
            // brief forbids it (and forbids a go-ahead option)
            assert!(
                d.contains(if zh { "没有任何悬而未决的问题" } else { "nothing is left open" }),
                "the confirm block needs its condition: {d}"
            );
            assert!(
                d.contains(if zh { "不要输出下面的确认块" } else { "Do not output the confirm block" }),
                "open questions must suppress the confirm block: {d}"
            );
            assert!(
                d.contains(if zh { "确认动作列为选项" } else { "confirmation as an option" }),
                "open questions must not get a go-ahead option: {d}"
            );
            assert!(discuss_confirm(confirm));
            assert!(discuss_confirm(&format!("  {confirm}  ")), "picked text may be padded");
            assert!(!discuss_exec(zh).is_empty());
        }
        // a paraphrase, a longer sentence, or a quote of it is not the confirm row
        assert!(!discuss_confirm("理解正确"));
        assert!(!discuss_confirm("理解正确，请执行吧"));
        assert!(!discuss_confirm("选项是 理解正确，请执行"));
        assert!(!discuss_confirm(""));
    }

    #[test]
    fn editlast_target_follows_entry_index_or_the_last_visible_turn() {
        let list = [super::Turn { entry_index: 1, end: 2, hash: None }, super::Turn { entry_index: 5, end: 9, hash: None }];
        let turn = |i: i64| serde_json::json!(i);
        assert_eq!(super::editlast_target(&list, &serde_json::Value::Null, 1), 1, "no entryIndex: the last visible turn");
        assert_eq!(super::editlast_target(&list, &serde_json::Value::Null, -1), -1, "nothing visible");
        assert_eq!(super::editlast_target(&list, &turn(1), 1), 0, "entryIndex names the first turn");
        assert_eq!(super::editlast_target(&list, &turn(5), -1), 1, "an older message when the last visible turn is gone");
        assert_eq!(super::editlast_target(&list, &turn(3), 1), -1, "a timeline entry that is not a turn");
        assert_eq!(super::editlast_target(&list, &serde_json::json!("5"), 1), -1, "entryIndex must be a number");
    }

    #[test]
    fn editlast_prompt_is_the_turn_s_text_blocks_joined() {
        let e = |blocks: serde_json::Value| serde_json::json!({"kind": "message", "message": {"role": "user", "content": blocks}});
        assert_eq!(super::editlast_prompt(&e(serde_json::json!([{"type": "text", "text": "line one"}, {"type": "text", "text": "line two"}]))), "line one\nline two");
        assert_eq!(super::editlast_prompt(&e(serde_json::json!([{"type": "text", "text": "look"}, {"type": "image", "mimeType": "image/png"}]))), "look", "only the text blocks");
        assert_eq!(super::editlast_prompt(&serde_json::json!({"kind": "rewind", "to": 2})), "", "not a message");
    }

    #[test]
    fn sha1_known() {
        assert_eq!(
            super::sha1_hex(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            super::sha1_hex(b""),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
    }

    #[test]
    fn missing_model_names_model_command_and_models_json() {
        let en =
            super::missing_model_text("zhipu-plan/glm-5.4", Some("tknet/claude-sonnet-5-5"), false);
        assert!(en.contains("zhipu-plan/glm-5.4"));
        assert!(en.contains("/model"));
        assert!(en.contains("models.json"));
        assert!(en.contains("tknet/claude-sonnet-5-5"));
        let zh = super::missing_model_text("zhipu-plan/glm-5.4", None, true);
        assert!(zh.contains("/model"));
        assert!(zh.contains("models.json"));
        assert!(!zh.contains("本次改用"));
    }
}

/// What `/plan` puts back when it turns off, unless `/model` left the plan chain.
pub(crate) struct PlanHold {
    prev_id: String,
    prev_chain: Vec<Value>,
    prev_group: Option<String>,
    plan_ids: Vec<String>,
}

pub struct Args {
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub resume: Option<String>,
    pub cont: bool,
    pub readonly: bool,
    pub max_tool_rounds: Option<u32>,
    /// `--budget <CNY>`: this run's session cap, over `config.json`'s `budget`
    pub budget: Option<f64>,
    /// `--budget-hard`: a headless run stops at the pause line instead of only warning
    pub budget_hard: bool,
}

pub(crate) struct Opened {
    pub(crate) store: SessionStore,
    pub(crate) cwd: String,
    pub(crate) moved_from: Option<String>,
    pub(crate) config: Value,
    pub(crate) sources: Vec<Value>,
    pub(crate) project: Option<Value>,
    pub(crate) model: Value,
    /// Ordered specs for this session. One entry is a pin (`/model` or `-m id`).
    pub(crate) chain: Vec<Value>,
    /// Set when `chain` is a named group.
    pub(crate) group: Option<String>,
    pub(crate) effort: Option<String>,
    /// A configured or resumed model is not in the catalog. The sentence to show; serve still starts.
    pub(crate) model_note: Option<String>,
}

pub(crate) fn open_session(args: &Args) -> Result<Opened, String> {
    let dir = sessions_dir();
    let start_cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let store = if let Some(r) = &args.resume {
        SessionStore::open(&dir, &resolve_session_id(r)?).map_err(|e| e.to_string())?
    } else if args.cont {
        // the newest session of this directory, not of the whole machine
        let latest = SessionStore::latest_in(&dir, std::path::Path::new(&start_cwd))
            .ok_or_else(|| format!("no session of this directory to continue yet ({start_cwd})"))?;
        SessionStore::open(&dir, &latest).map_err(|e| e.to_string())?
    } else {
        let at = args.cwd.clone().unwrap_or_else(|| start_cwd.clone());
        let branch = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&at)
            .stderr(std::process::Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        SessionStore::create(
            &dir,
            &at,
            None,
            None,
            (!branch.is_empty()).then_some(branch.as_str()),
            None,
        )
        .map_err(|e| e.to_string())?
    };
    SessionStore::sweep_empty(&dir, Some(&store.id), 10 * 60_000);
    // the recycle bin's retention: whatever has been in there 30 days (trashRetentionDays)
    // goes, off the startup path so it never delays opening a session
    {
        let dir = dir.clone();
        std::thread::spawn(move || {
            let days = crate::session_index::trash_retention_days();
            crate::session_index::purge_expired(&dir, days);
        });
    }
    let mut moved_from = None;
    let mut cwd = args
        .cwd
        .clone()
        .or_else(|| {
            store
                .meta()
                .and_then(|m| m["cwd"].as_str().map(String::from))
        })
        .unwrap_or_else(|| start_cwd.clone());
    if args.cwd.is_none() && !std::path::Path::new(&cwd).exists() {
        moved_from = Some(cwd.clone());
        cwd = if std::path::Path::new(&start_cwd).exists() {
            start_cwd.clone()
        } else {
            crate::paths::home_dir().to_string_lossy().into_owned()
        };
    }
    let (config, sources, project) = crate::project_config::resolve_config(&cwd);
    let zh = ui_zh(&config);
    let stdio_mode = crate::swarm_model_stdio::enabled();
    let (model, chain, model_note) = if stdio_mode {
        if let Some(m) = args.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if m != crate::swarm_model_stdio::MODEL_ID {
                return Err(crate::swarm_model_stdio::refusal_message(m));
            }
        }
        let model = crate::swarm_model_stdio::spec();
        (model.clone(), vec![model], None)
    } else {
        match crate::config::pick_model_with_catalogs(&config, args.model.as_deref()) {
            Ok((models, picked)) => {
                let stored = if args.model.is_none() && config["model"].is_null() {
                    store.last_model()
                } else {
                    None
                };
                let (model, note) = match stored {
                    Some(id) if models.iter().any(|m| m["id"].as_str() == Some(id.as_str())) => {
                        let model = models
                            .iter()
                            .find(|m| m["id"].as_str() == Some(id.as_str()))
                            .cloned()
                            .unwrap_or(picked);
                        (model, None)
                    }
                    Some(id) => (
                        picked.clone(),
                        Some(missing_model_text(&id, picked["id"].as_str(), zh)),
                    ),
                    None => (picked, None),
                };
                let chain = crate::config::session_chain(&config, &models, args.model.as_deref(), &model);
                (model, chain, note)
            }
            Err(e) if model_not_found(&e) => {
                let models = crate::config::try_load_models().unwrap_or_default();
                let missing = args
                    .model
                    .clone()
                    .or_else(|| config["model"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "unknown".into());
                match fallback_model(&models) {
                    Some(model) => (
                        model.clone(),
                        vec![model.clone()],
                        Some(missing_model_text(&missing, model["id"].as_str(), zh)),
                    ),
                    None => return Err(missing_model_text(&missing, None, zh)),
                }
            }
            Err(e) => return Err(e),
        }
    };
    let group = if stdio_mode {
        None
    } else {
        crate::config::session_group(&config, args.model.as_deref())
    };
    let id = model["id"].as_str().unwrap_or("").to_string();
    let effort = if stdio_mode {
        None
    } else {
        config["efforts"][&id]
            .as_str()
            .filter(|e| *e != "off" && crate::reasoning::efforts_for(&model).iter().any(|x| x == e))
            .map(String::from)
    };
    Ok(Opened {
        store,
        cwd,
        moved_from,
        config,
        sources,
        project,
        model,
        chain,
        group,
        effort,
        model_note,
    })
}

/// The one row a discussion ends on, in either interface language. `?choice` strips the
/// number, so what the person picks is exactly one of these.
    /// The words after `/discuss ` may open with the model to talk with: the first token, and only
/// when it is a known selector, a suggested group, or resembles a provider/model ID, with
/// something left over to discuss. Unknown model IDs and missing suggested groups are validated
/// rather than sent as prose. A lone token remains a topic, not a selector.
pub(super) fn discuss_split(text: &str, known: impl Fn(&str) -> bool) -> (Option<String>, String) {
    let text = crate::jsstr::trim(text).to_string();
    let Some(first) = text.split_whitespace().next() else {
        return (None, text);
    };
    let rest = crate::jsstr::trim(&text[first.len()..]).to_string();
    if rest.is_empty() {
        return (None, text);
    }
    if known(first) || first.contains('/') || crate::config::SUGGESTED_GROUPS.contains(&first) {
        (Some(first.to_string()), rest)
    } else {
        (None, text)
    }
}

/// What the discussion talks with: the model the person named in the words, then the one the
/// client named outright, then config `discussModel`, then nothing — which means the model the
/// session is already on. Naming one beats the default; the default beats the current.
pub(super) fn discuss_pick_sel(
    parsed: Option<String>,
    explicit: Option<String>,
    configured: Option<String>,
) -> Option<String> {
    parsed.or(explicit).or(configured)
}

/// What a discussion interrupts, kept so it can be handed back: the model id, the chain it was
/// walking in that order, the group name when one was walking, the effort level and the
/// permission mode. Ids and names only — a provider key is never part of it.
pub(super) fn discuss_route(
    model_id: &str,
    chain_ids: &[String],
    group: Option<&str>,
    effort: Option<&str>,
    mode: &str,
) -> Value {
    json!({"model": model_id, "chain": chain_ids, "group": group, "effort": effort, "mode": mode})
}

/// The way back at the end of a discussion: the interrupted models that still exist, in the
/// order they were being walked. When every one of them has gone, a group that still resolves
/// is retried by name; when neither survives, this is an error — the caller keeps the session
/// read-only rather than running the plan on the model that was only meant for talking.
pub(super) fn discuss_back(
    route: &Value,
    models: &[Value],
    groups: &Value,
) -> Result<Vec<Value>, String> {
    let by_id = |id: &str| models.iter().find(|m| m["id"].as_str() == Some(id)).cloned();
    let saved: Vec<String> = route["chain"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    // `model` is the route's actual first model, not just a display label. Returning a
    // shortened chain after that id vanished would silently change the user's chosen executor
    // to a fallback. Refuse the hand-back instead; end_discuss keeps the session read-only.
    if let Some(primary) = route["model"].as_str().filter(|s| !s.is_empty()) {
        if let Some(model) = by_id(primary) {
            let tail: Vec<Value> = saved
                .iter()
                .filter(|id| id.as_str() != primary)
                .filter_map(|id| by_id(id))
                .collect();
            return Ok(std::iter::once(model).chain(tail).collect());
        }
    }
    let found: Vec<Value> = saved.iter().filter_map(|id| by_id(id)).collect();
    if !found.is_empty() {
        let primary = route["model"].as_str().unwrap_or("?");
        return Err(format!("primary model {primary} from the interrupted route is missing"));
    }
    if let Some(pinned) = route["model"].as_str().filter(|s| !s.is_empty()) {
        if let Some(m) = by_id(pinned) {
            return Ok(vec![m]);
        }
    }
    if let Some(g) = route["group"].as_str().filter(|s| !s.is_empty()) {
        // the group is tried by name, and if it no longer resolves the error says both: the
        // model that cannot come back, and why walking the group is not an option either
        match crate::config::model_chain(&json!(g), models, groups) {
            Ok(chain) => return Ok(chain),
            Err(e) => {
                return Err(format!(
                    "the model this discussion interrupted is gone from the config ({}); its group \"{g}\" does not resolve either ({e})",
                    route["model"].as_str().unwrap_or("?")
                ))
            }
        }
    }
    Err(format!(
        "the model this discussion interrupted is gone from the config ({})",
        route["model"].as_str().unwrap_or("?")
    ))
}

/// Return the interrupted effort only when the restored primary model accepts it. The same
/// helper is used for the live route and its protocol reply, keeping the footer and next request
/// in sync.
pub(super) fn discuss_back_effort(route: &Value, model: &Value) -> Option<String> {
    let effort = route["effort"].as_str()?;
    crate::reasoning::efforts_for(model)
        .iter()
        .any(|supported| supported == effort)
        .then(|| effort.to_string())
}

pub(crate) const DISCUSS_CONFIRM_ZH: &str = "理解正确，请执行";
pub(crate) const DISCUSS_CONFIRM_EN: &str = "Understood — go ahead";

/// Only a successful hand-back may release the agreed plan to the implementation model.
/// A failed restore leaves the discussion directive in force, so a borrowed model cannot
/// receive an execution brief.
pub(super) fn discuss_confirmed_prompt(zh: bool, restore: Result<(), String>) -> (bool, String) {
    match restore {
        Ok(()) => (true, discuss_exec(zh).to_string()),
        Err(e) => (false, format!("{}\n\n[系统] {e}", discuss_directive(zh))),
    }
}

pub(crate) fn discuss_confirm(text: &str) -> bool {
    let t = crate::jsstr::trim(text);
    t == DISCUSS_CONFIRM_ZH || t == DISCUSS_CONFIRM_EN
}

/// The brief every discussion turn carries. The model must not act (read-only backs that
/// up), must say what it understood, and — only once nothing is left open — ask whether it got
/// it right and end with the confirm row verbatim (the harness recognises that row, not a
/// paraphrase). While open questions or contradictions remain it asks those instead: the
/// confirm row is a closing signal, never a fixed ending.
pub(crate) fn discuss_directive(zh: bool) -> String {
    if zh {
        format!(
            "[讨论模式 /discuss] 现在不是执行阶段：不要修改任何文件，也不要运行有副作用的命令（只读权限已开启）。\n\
             1. 用你自己的话复述你对用户需求的理解：目标、范围、约束，以及你不确定或觉得矛盾的地方。\n\
             2. 如果还有悬而未决的问题或矛盾：提出最关键的 1-3 个疑问，并以这些提问结尾——不要输出下面的确认块，也不要把“理解正确，请执行”或“开始执行”之类的确认动作列为选项。某个疑问有明确的候选答案时，可以把候选答案做成带真实选项的 ?choice（2-4 个）；开放问题直接以文字提问即可。\n\
             3. 只有当你的理解已经完整、没有任何悬而未决的问题时：结尾才问“我的理解是否正确？”，并原样输出下面这个 ?choice 块（不要增加或改写选项）：\n\n\
             ?choice\n\
             1. {DISCUSS_CONFIRM_ZH}\n\
             \x20  讨论结束，按刚才达成的理解开始执行\n\n\
             用户接下来可能选这一项，也可能继续补充或纠正；若他补充或纠正，就更新理解后再次复述并询问。\n\n用户这次说："
        )
    } else {
        format!(
            "[Discussion mode /discuss] This is not the execution stage: change no files and run nothing with side effects (read-only is on).\n\
             1. In your own words, say what you understand of the request: the goal, the scope, the constraints, and anything unclear or contradictory.\n\
             2. If anything is still unresolved — open questions or contradictions: ask the one to three questions that matter most and end on those questions. Do not output the confirm block below, and do not offer \"go ahead\"/\"understood\"-style confirmation as an option. When a question has concrete candidate answers, put those answers in a ?choice (2-4 options); an open question can simply be asked in prose.\n\
             3. Only when your understanding is complete and nothing is left open: end by asking \"Did I get that right?\", and reproduce this ?choice block verbatim (no extra or reworded options):\n\n\
             ?choice\n\
             1. {DISCUSS_CONFIRM_EN}\n\
             \x20  End the discussion and act on what we agreed\n\n\
             The person may pick that row, or add and correct; if they do, revise your understanding and ask again.\n\nWhat they said this time:"
        )
    }
}

/// The prompt the confirm row becomes.
pub(crate) fn discuss_exec(zh: bool) -> &'static str {
    if zh {
        "用户已确认你的理解正确，讨论结束。现在按刚才讨论并确认的理解执行；讨论中若有补充或修正，以最新达成的理解为准。"
    } else {
        "The person confirmed your understanding; the discussion is over. Act on what we discussed and agreed — where anything was added or corrected along the way, the latest understanding wins."
    }
}

fn model_not_found(err: &str) -> bool {
    err.starts_with("unknown model") || err.starts_with("ambiguous model")
}

fn fallback_model(models: &[Value]) -> Option<Value> {
    models
        .iter()
        .find(|m| crate::config::has_key(m))
        .or_else(|| models.first())
        .cloned()
}

fn ui_zh(cfg: &Value) -> bool {
    let over = parse_language(&std::env::var("TANGO_LANGUAGE").unwrap_or_default());
    let setting = match over {
        Some(o) if o != "auto" => o,
        _ => cfg["language"].as_str().unwrap_or("auto"),
    };
    interface_language(setting) == "zh"
}

/// Shown in the session when the saved model is gone, and as the exit line when nothing can be selected.
pub(crate) fn missing_model_text(id: &str, using: Option<&str>, zh: bool) -> String {
    let mut s = if zh {
        format!("找不到模型 \"{id}\"。用 /model 选择一个模型，也可以在 ~/.tango/models.json 里添加自定义模型。")
    } else {
        format!("Model \"{id}\" was not found. Choose one with /model, or add a custom model in ~/.tango/models.json.")
    };
    if let Some(u) = using {
        if zh {
            s.push_str(&format!("本次改用 {u}。"));
        } else {
            s.push_str(&format!(" Using {u} this run."));
        }
    }
    s
}

/// `editlast`: the turn to edit — `entryIndex` names one by its timeline entry (the prompt menu's
/// 编辑重发 for older messages), else the last visible turn; -1 when there is none.
fn editlast_target(list: &[Turn], entry_index: &Value, last_visible: i64) -> i64 {
    if entry_index.is_null() {
        last_visible
    } else {
        list.iter().position(|t| Some(t.entry_index as f64) == entry_index.as_f64()).map(|k| k as i64).unwrap_or(-1)
    }
}

/// `editlast`: the text a turn was started with — the text blocks of its user message, joined
/// with newlines; an entry that is not a text message gives an empty string.
fn editlast_prompt(entry: &Value) -> String {
    entry["message"]["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

struct Turn {
    entry_index: usize,
    end: usize,
    hash: Option<String>,
}

impl Serve {
    fn ui(&self, zh: &str, en: &str) -> String {
        let over = parse_language(&std::env::var("TANGO_LANGUAGE").unwrap_or_default());
        let setting = match over {
            Some(o) if o != "auto" => o.to_string(),
            _ => self.lang_setting.lock().unwrap().clone(),
        };
        if interface_language(&setting) == "zh" {
            zh.to_string()
        } else {
            en.to_string()
        }
    }
    fn notice(&self, text: String) {
        self.out.send(json!({"type": "notice", "text": text}));
    }

    /// A goal-completion notice also tells every client to drop its cached goal badge.
    fn goal_cleared_notice(&self, text: String) {
        self.out.send(json!({"type": "notice", "text": text, "goalCleared": true}));
    }

    /// A notice that also names the model the session now runs on, so every client's status
    /// bar tells the truth about the turns it is about to show.
    fn model_notice(&self, text: String, model: &str) {
        self.out.send(json!({"type": "notice", "text": text, "model": model}));
    }

    /// The id the next prompt starts on: the first model this process has not given up on.
    fn settle_model(&self) -> String {
        let live = self.live.lock().unwrap();
        let skipped = live.skipped.lock().unwrap().clone();
        let pick = live.chain.iter().find_map(|m| {
            let id = m["id"].as_str()?;
            (!skipped.iter().any(|s| s == id)).then(|| id.to_string())
        });
        pick.or_else(|| {
            live.chain
                .first()
                .and_then(|m| m["id"].as_str().map(str::to_string))
        })
        .unwrap_or_else(|| live.model["id"].as_str().unwrap_or("").to_string())
    }
    fn reply(&self, cmd: &Value, ok: bool, data: Option<Value>, error: Option<String>) {
        let Some(id) = cmd.get("id").filter(|v| !v.is_null()) else {
            return;
        };
        let mut f = json!({"type": "result", "id": id, "ok": ok});
        if ok {
            if let Some(d) = data {
                f["data"] = d;
            }
        } else {
            if let Some(e) = error {
                f["error"] = json!(e);
            }
            if let Some(d) = data {
                f["data"] = d;
            }
        }
        self.out.send(f);
    }
    fn ok(&self, cmd: &Value, data: Value) {
        self.reply(cmd, true, Some(data), None);
    }
    fn fail(&self, cmd: &Value, error: impl Into<String>) {
        self.reply(cmd, false, None, Some(error.into()));
    }
    fn st(&self) -> std::sync::MutexGuard<'_, SessionStore> {
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn model(&self) -> Value {
        self.live.lock().unwrap().model.clone()
    }
    fn cwd(&self) -> String {
        self.live.lock().unwrap().cwd.clone()
    }
    fn window(&self) -> Value {
        self.model()
            .get("contextWindow")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!(128000))
    }
    fn token_estimate(&self) -> u64 {
        self.st()
            .messages()
            .iter()
            .map(crate::agent::message_tokens)
            .sum()
    }
}

impl Serve {
    fn merge_inbox(&self) {
        let got = {
            let mut st = self.st();
            crate::collab::drain_handoffs(&mut st, now_ms())
        };
        for h in &got.merged {
            let from = short_id(h["from"].as_str().unwrap_or(""));
            self.notice(if h["via"] == "copy" {
                self.ui(&format!("⇠ 收到来自会话 {from} 的完整对话记录，已并入上下文"), &format!("⇠ Full transcript from session {from} received and merged into the context"))
            } else {
                self.ui(&format!("⇠ 收到来自会话 {from} 的进展摘要，已并入上下文"), &format!("⇠ Brief from session {from} received and merged into the context"))
            });
        }
        for h in &got.expired {
            let from = short_id(h["from"].as_str().unwrap_or(""));
            let q: String = h["queuedAt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(10)
                .collect();
            self.notice(self.ui(
                &format!("⌛ 丢弃来自会话 {from} 的过期摘要（排队于 {q}，超过 7 天）"),
                &format!(
                    "⌛ Dropped an expired brief from session {from} (queued {q}, over 7 days)"
                ),
            ));
        }
        self.maybe_auto_run(
            got.merged
                .iter()
                .map(|h| {
                    (
                        h["from"].as_str().unwrap_or("").to_string(),
                        h["summary"].as_str().unwrap_or("").to_string(),
                        h["wake"] == json!(true),
                        h["depth"].as_u64().unwrap_or(0),
                    )
                })
                .collect(),
        );
    }

    fn receive_mail(&self) {
        let got = {
            let mut st = self.st();
            crate::collab::drain_mail(&mut st, now_ms())
        };
        for m in &got.merged {
            let text = m["text"].as_str().unwrap_or("");
            let first = text.split('\n').next().unwrap_or("");
            let head = crate::jsstr::take16(first, 160);
            let more = if crate::jsstr::len16(text) > crate::jsstr::len16(&head) {
                "…"
            } else {
                ""
            };
            let from = short_id(m["from"].as_str().unwrap_or(""));
            self.notice(self.ui(
                &format!("✉ 来自会话 {from} 的消息：{head}{more}（下次提问时并入上下文 · /send {from} 可回复）"),
                &format!("✉ Message from session {from}: {head}{more} (merged into the context with your next prompt · reply with /send {from})"),
            ));
        }
        for m in &got.expired {
            let full = m["from"].as_str().unwrap_or("");
            let from = short_id(full);
            let q: String = m["queuedAt"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(10)
                .collect();
            self.notice(self.ui(
                &format!("⌛ 丢弃来自会话 {from} 的过期消息（排队于 {q}，超过 7 天）"),
                &format!(
                    "⌛ Dropped an expired message from session {full} (queued {q}, over 7 days)"
                ),
            ));
        }
        self.maybe_auto_run(
            got.merged
                .iter()
                .map(|m| {
                    (
                        m["from"].as_str().unwrap_or("").to_string(),
                        m["text"].as_str().unwrap_or("").to_string(),
                        m["wake"] == json!(true),
                        m["depth"].as_u64().unwrap_or(0),
                    )
                })
                .collect(),
        );
    }

    fn hygiene_items(&self) -> Vec<Value> {
        let u = crate::hygiene::load_usage();
        let now = now_ms();
        let disabled = self.hygiene_disabled.lock().unwrap().clone();
        let cfg = self.config.lock().unwrap().clone();
        let days = *self.hygiene_days.lock().unwrap();
        let td = crate::paths::tango_dir().to_string_lossy().into_owned();
        let mut items: Vec<Value> = Vec::new();
        for k in &self.hygiene_skills {
            let scope = if k.path.starts_with(&td) { "global" } else { "project" };
            items.push(json!({"kind": "skill", "name": k.name, "enabled": !disabled.contains(&k.name), "days": crate::hygiene::item_age_days(&u, "skills", &k.name, now), "tokens": crate::hygiene::est_tokens(crate::jsstr::len16(&k.name) + crate::jsstr::len16(&k.description) + 8), "stale": false, "description": k.description, "scope": scope, "path": k.path}));
        }
        if let Some(m) = cfg["mcpServers"].as_object() {
            for (name, spec) in m {
                items.push(json!({"kind": "mcp", "name": name, "enabled": spec["enabled"] != json!(false), "days": crate::hygiene::item_age_days(&u, "mcp", name, now), "tokens": crate::hygiene::est_tokens(*self.mcp_chars.get(name).unwrap_or(&0)), "stale": false}));
            }
        }
        for it in items.iter_mut() {
            let stale = it["enabled"] == json!(true)
                && it["days"].as_f64().unwrap_or(0.0) >= days;
            it["stale"] = json!(stale);
        }
        items
    }
}

impl Serve {
    /// Prompt turns: each user text message, its last entry, and the pre-turn checkpoint.
    fn turns(&self) -> Vec<Turn> {
        let st = self.st();
        let entries = st.entries();
        let mut list: Vec<Turn> = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if e["kind"] != "message" || e["message"]["role"] != "user" {
                continue;
            }
            if e["message"]["content"][0]["type"] != "text" {
                continue;
            }
            list.push(Turn {
                entry_index: i,
                end: i,
                hash: None,
            });
        }
        for (i, e) in entries.iter().enumerate() {
            if e["kind"] != "checkpoint" {
                continue;
            }
            if let Some(t) = list.iter_mut().rev().find(|t| t.entry_index < i) {
                if t.hash.is_none() {
                    t.hash = e["hash"].as_str().map(String::from);
                }
            }
        }
        let n = list.len();
        for k in 0..n {
            list[k].end = (if k + 1 < n {
                list[k + 1].entry_index
            } else {
                entries.len()
            }) - 1;
        }
        list
    }

    fn visible_fn(&self) -> impl Fn(usize) -> bool {
        let st = self.st();
        let (mut r, mut to) = (-1i64, -1i64);
        for (i, e) in st.entries().iter().enumerate() {
            if e["kind"] == "rewind" {
                r = i as i64;
                to = e["to"].as_i64().unwrap_or(0);
            }
        }
        move |i: usize| r < 0 || (i as i64) <= to || (i as i64) > r
    }

    fn last_visible_turn(&self, list: &[Turn]) -> i64 {
        let vis = self.visible_fn();
        let mut last = -1i64;
        for (k, t) in list.iter().enumerate() {
            if vis(t.entry_index) {
                last = k as i64;
            }
        }
        last
    }

    fn last_visible_entry(&self) -> usize {
        let st = self.st();
        let entries = st.entries();
        for e in entries.iter().rev() {
            if e["kind"] == "rewind" {
                return (e["to"].as_u64().unwrap_or(0) as usize).max(entries.len() - 1);
            }
        }
        entries.len().saturating_sub(1)
    }
}

impl Serve {
    /// Drop turns[k..]: restore code to the boundary before turns[k], then truncate the projection.
    fn rewind_to_turn(&self, k: usize) -> Result<Value, String> {
        let list = self.turns();
        if k > list.len() || list.is_empty() {
            return Err("nothing to rewind/redo".into());
        }
        let drop_all = k == list.len();
        let target = &list[if drop_all { list.len() - 1 } else { k }];
        let cut = if drop_all {
            target.end
        } else {
            target.entry_index - 1
        };
        let cps: Vec<(String, Option<String>, usize)> = self
            .st()
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| e["kind"] == "checkpoint")
            .map(|(i, e)| {
                (
                    e["hash"].as_str().unwrap_or("").to_string(),
                    e["note"].as_str().map(String::from),
                    i,
                )
            })
            .collect();
        let mut boundary: i64 = cps
            .iter()
            .position(|c| c.2 > target.entry_index)
            .map(|i| i as i64)
            .unwrap_or(-1);
        if !drop_all && boundary < 0 {
            for (i, c) in cps.iter().enumerate() {
                if c.2 < target.entry_index {
                    boundary = i as i64;
                }
            }
        }
        if drop_all {
            boundary = cps.len() as i64 - 1;
        }
        let cwd = self.cwd();
        let mut data = json!({"codeRestored": boundary >= 0, "turnDropped": k});
        if boundary >= 0 {
            let chain = &cps[boundary as usize..];
            let later: Vec<String> = chain[1..].iter().map(|c| c.0.clone()).collect();
            let mut protect: Vec<String> = Vec::new();
            for i in 1..chain.len() {
                let (prev, cur) = (&chain[i - 1], &chain[i]);
                if prev.1.as_deref() != Some("post") || cur.1.as_deref() == Some("post") {
                    continue;
                }
                let prev_files = crate::git_snapshot::snapshot_file_list(&cwd, &prev.0);
                for f in crate::git_snapshot::snapshot_file_list(&cwd, &cur.0) {
                    if !prev_files.contains(&f) && !protect.contains(&f) {
                        protect.push(f);
                    }
                }
            }
            let code = crate::git_snapshot::restore_snapshot(&cwd, &chain[0].0, &later, &protect)?;
            if let (Some(d), Some(c)) = (data.as_object_mut(), code.as_object()) {
                for (key, v) in c {
                    d.insert(key.clone(), v.clone());
                }
            }
        }
        self.st().rewind_to(cut).map_err(|e| e.to_string())?;
        Ok(data)
    }

    /// Start model context at one visible user message without deleting chat or code.
    fn cut_context(&self, cmd: &Value) {
        if self.flow.lock().unwrap().in_flight {
            return self.fail(&cmd, self.ui("回合正在运行 — 先中断它再截断上下文", "a turn is running — interrupt it before cutting context"));
        }
        let at = cmd["entryIndex"].as_u64().map(|n| n as usize);
        let Some(target) = at else {
            return self.fail(cmd, "cut_context: entryIndex is required");
        };
        let list = self.turns();
        let Some(turn) = list.iter().find(|t| t.entry_index == target) else {
            return self.fail(cmd, format!("cut_context: no user message at entry {target}"));
        };
        let vis = self.visible_fn();
        if !vis(turn.entry_index) {
            return self.fail(cmd, "cut_context: that message is not in the current conversation");
        }
        let mut st = self.st();
        let ids = st.visible_indices();
        let entries = st.entries();
        let last_compaction = ids
            .iter()
            .rev()
            .find(|&&i| entries[i]["kind"] == "compaction")
            .copied();
        if last_compaction.is_some_and(|c| target < c) {
            return self.fail(cmd, "cut_context: that message is already before the latest summary");
        }
        if let Some(prev) = st.context_cut_target() {
            if target < prev {
                return self.fail(cmd, "cut_context: context already starts at a later message");
            }
        }
        let before = st.message_count();
        if let Err(e) = st.context_cut(target) {
            return self.fail(cmd, e.to_string());
        }
        let after = st.message_count();
        drop(st);
        self.ok(
            cmd,
            json!({
                "entryIndex": target,
                "droppedCount": before.saturating_sub(after),
                "contextMessages": after,
                "contextTokens": self.token_estimate(),
                "contextWindow": self.window(),
            }),
        );
    }

    fn time_travel(&self, cmd: &Value) {
        if self.flow.lock().unwrap().in_flight {
            return self.fail(cmd, "a turn is running — interrupt it first");
        }
        let list = self.turns();
        let c = cmd["cmd"].as_str().unwrap_or("");
        if c == "timeline" {
            let vis = self.visible_fn();
            let st = self.st();
            let nodes: Vec<Value> = list.iter().map(|t| {
                let e = &st.entries()[t.entry_index];
                let first: String = e["message"]["content"][0]["text"].as_str().unwrap_or("").split('\n').next().unwrap_or("").to_string();
                json!({"entryIndex": t.entry_index, "ts": e["ts"], "firstLine": crate::jsstr::take16(&first, 80), "hasSnapshot": t.hash.is_some(), "orphaned": !vis(t.entry_index)})
            }).collect();
            drop(st);
            return self.ok(cmd, json!({"nodes": nodes}));
        }
        let last = self.last_visible_turn(&list);
        let finish = |r: Result<Value, String>| match r {
            Ok(d) => self.ok(cmd, d),
            Err(e) => self.fail(cmd, e),
        };
        match c {
            "rewind" => {
                let at = cmd["entryIndex"].as_f64().unwrap_or(f64::NAN);
                let Some(k) = list.iter().position(|t| t.entry_index as f64 == at) else {
                    return self.fail(
                        cmd,
                        format!(
                            "rewind: no turn at entry {}",
                            crate::serve::js_num_str(&cmd["entryIndex"])
                        ),
                    );
                };
                finish(self.rewind_to_turn(if cmd["include"] == json!(true) {
                    k + 1
                } else {
                    k
                }))
            }
            "undo" if last < 0 => self.fail(cmd, "nothing to undo"),
            "undo" => finish(self.rewind_to_turn(last as usize)),
            "redo" if last + 2 > list.len() as i64 => self.fail(cmd, "nothing to redo"),
            "redo" => finish(self.rewind_to_turn((last + 2) as usize)),
            _ => {}
        }
    }
}

/// String(x) for a JSON value the way JS prints it.
pub fn js_num_str(v: &Value) -> String {
    match v {
        Value::Null => "NaN".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .map(|f| jsnum(f).to_string())
            .unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

impl Serve {
    fn status(&self, cmd: &Value) {
        let (mode, plan) = {
            let p = self.perm.lock().unwrap();
            (p.mode.clone(), p.plan)
        };
        let (model, effort, compact_at, cwd) = {
            let l = self.live.lock().unwrap();
            (
                l.model.clone(),
                l.effort.clone(),
                l.compact_at,
                l.cwd.clone(),
            )
        };
        let s = self.stats.lock().unwrap();
        let tokens = json!({"input": s.input, "output": s.output, "cacheRead": s.cache_read});
        let cost = s.cost;
        let main_usage = json!({"input": s.main_usage[0], "output": s.main_usage[1], "cacheRead": s.main_usage[2], "cacheWrite": s.main_usage[3]});
        let sub_usage = json!({"input": s.sub_usage[0], "output": s.sub_usage[1], "cacheRead": s.sub_usage[2], "cacheWrite": s.sub_usage[3]});
        let main_cost = s.main_cost;
        let sub_cost = s.sub_cost;
        drop(s);
        let rate = crate::cost::cny_rate();
        let goal = self.goal.lock().unwrap().text.clone();
        self.ok(cmd, json!({
            "sessionId": self.st().id,
            "model": model["id"],
            "mode": mode,
            "cwd": cwd,
            "contextMessages": self.st().message_count(),
            "totalCostUsd": jsnum(cost),
            "mainCostUsd": jsnum(main_cost),
            "subAgentCostUsd": jsnum(sub_cost),
            "totalCostCny": jsnum(crate::cost::usd_to_cny(cost, rate)),
            "mainCostCny": jsnum(crate::cost::usd_to_cny(main_cost, rate)),
            "subAgentCostCny": jsnum(crate::cost::usd_to_cny(sub_cost, rate)),
            "costPriced": crate::cost::priced(&model),
            "cnyRate": jsnum(rate),
            "contextTokens": self.token_estimate(),
            "contextWindow": self.window(),
            "autocompact": jsnum(compact_at),
            "effort": effort.unwrap_or_else(|| "off".into()),
            "efforts": crate::reasoning::efforts_for(&model),
            "sessionTokens": tokens,
            "mainUsage": main_usage,
            "subAgentUsage": sub_usage,
            "goal": goal,
            "loop": self.looper.lock().unwrap().prompt.clone().filter(|p| !p.is_empty()),
            "plan": plan,
            "configSources": crate::project_config::describe_sources(&self.sources, self.project.as_ref()),
        }));
    }

    fn models(&self, cmd: &Value) {
        // the cache only: a stale catalog is refetched in the background, so a picker that
        // opens while a source is slow or offline is never held up by it
        let gateways = crate::gateways::catalogs_now(now_ms());
        let all: Vec<Value> = crate::config::load_models()
            .into_iter()
            .filter(|m| !crate::remote_presets::is_gateway_absent(m))
            .collect();
        let models: Vec<Value> = crate::registry::group_models(&all).into_iter().flat_map(|(_, l)| l).map(|m| {
            let mut o = json!({"id": m["id"], "keyed": crate::config::has_key(&m), "contextWindow": m.get("contextWindow").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0))});
            if let Some(p) = crate::registry::display_platform(&m) {
                o["platform"] = json!(p);
            }
            o["region"] = m.get("region").cloned().unwrap_or(Value::Null);
            o["efforts"] = json!(crate::reasoning::efforts_for(&m));
            o
        }).collect();
        // group names belong in the same list the TUI completes against: "/model fast"
        // is the group, and must not lose to a model id that merely contains those letters.
        // The suggested names are offered before they exist: choosing one that is not set
        // up yet explains how, instead of switching (or matching a model by those letters).
        let cfg = crate::project_config::resolve_config(&self.cwd()).0;
        let (groups, groups_missing) =
            crate::config::offered_groups(&cfg["groups"], &crate::config::load_models());
        self.ok(cmd, json!({
            "current": self.model()["id"], "gateways": gateways, "models": models,
            "groups": groups, "groupsMissing": groups_missing,
        }));
    }

}

impl Serve {
    fn history(&self, cmd: &Value) {
        if !self.flow.lock().unwrap().in_flight {
            self.merge_inbox();
        }
        let st = self.st();
        let mut results: HashMap<String, (bool, String)> = HashMap::new();
        for m in st.all_visible_messages() {
            for b in m["content"].as_array().unwrap_or(&vec![]) {
                if b["type"] == "tool_result" {
                    results.insert(
                        b["toolCallId"].as_str().unwrap_or("").to_string(),
                        (
                            b["isError"] == json!(true),
                            crate::jsstr::take16(&result_text(&b["content"]), 4000),
                        ),
                    );
                }
            }
        }
        let mut items: Vec<Value> = Vec::new();
        for e in st.visible_entries() {
            match e["kind"].as_str().unwrap_or("") {
                "handoff" => items.push(json!({"kind": "handoff", "from": e["from"], "via": e["via"], "text": e["summary"]})),
                "mail" => items.push(json!({"kind": "mail", "from": e["from"], "text": e["text"]})),
                "message" => {
                    let m = &e["message"];
                    let role = m["role"].clone();
                    for b in m["content"].as_array().unwrap_or(&vec![]) {
                        match b["type"].as_str().unwrap_or("") {
                            "text" if !crate::jsstr::trim(b["text"].as_str().unwrap_or("")).is_empty() => {
                                // an old assistant text block may still carry inline think tags
                                // written before the stream fold split them: the reasoning becomes
                                // its own thinking item and the answer stays clean
                                let raw = b["text"].as_str().unwrap_or("");
                                if role == "assistant" {
                                    let (thinking, answer) = crate::thinktag::split_text(raw);
                                    if !crate::jsstr::trim(&thinking).is_empty() {
                                        items.push(json!({"kind": "thinking", "text": thinking}));
                                    }
                                    if !crate::jsstr::trim(&answer).is_empty() {
                                        items.push(json!({"kind": role, "text": answer}));
                                    }
                                } else {
                                    let mut it = json!({"kind": role, "text": raw});
                                    if role == "user" {
                                        if let Some(d) = e["display"].as_str().filter(|d| !d.is_empty()) {
                                            it["display"] = json!(d);
                                        }
                                        // the message's display kind ("background": a muted
                                        // harness notice, not a user bubble) drives how a
                                        // resumed session draws it
                                        if let Some(k) = e["displayKind"].as_str().filter(|k| !k.is_empty()) {
                                            it["displayKind"] = json!(k);
                                        }
                                    }
                                    items.push(it);
                                }
                            }
                            "image" => items.push(json!({"kind": role, "text": match b["path"].as_str() { Some(p) if !p.is_empty() => format!("[图片 {p}]"), _ => format!("[图片 {}]", b["mimeType"].as_str().unwrap_or("")) }})),
                            "tool_call" => {
                                let (is_err, output) = results.get(b["id"].as_str().unwrap_or("")).cloned().unwrap_or((false, String::new()));
                                items.push(json!({"kind": "tool", "name": b["name"], "input": b["input"], "isError": is_err, "output": output}));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        drop(st);
        let limit = cmd["limit"]
            .as_f64()
            .filter(|n| *n > 0.0)
            .map(|n| n as usize)
            .unwrap_or(300)
            .max(1);
        let total = items.len();
        let tail: Vec<Value> = items
            .into_iter()
            .skip(total.saturating_sub(limit))
            .collect();
        self.ok(cmd, json!({"items": tail, "total": total}));
    }

    fn set_effort(&self, cmd: &Value) {
        let raw = cmd["level"]
            .as_str()
            .map(|s| crate::jsstr::trim(s).to_lowercase())
            .unwrap_or_else(|| {
                if cmd["level"].is_null() {
                    "off".into()
                } else {
                    js_num_str(&cmd["level"]).to_lowercase()
                }
            });
        let model = self.model();
        let id = model["id"].as_str().unwrap_or("").to_string();
        let efforts = crate::reasoning::efforts_for(&model);
        if raw != "off" && !efforts.contains(&raw) {
            return self.fail(
                cmd,
                if efforts.is_empty() {
                    format!("effort \"{raw}\": {id} has no effort levels (only off)")
                } else {
                    format!("effort \"{raw}\": {id} takes {} | off", efforts.join(" | "))
                },
            );
        }
        self.live.lock().unwrap().effort = (raw != "off").then(|| raw.clone());
        let mut cfg = crate::config::load_config();
        let mut map = cfg["efforts"].as_object().cloned().unwrap_or_default();
        if raw == "off" {
            map.shift_remove(&id);
        } else {
            map.insert(id, json!(raw));
        }
        cfg["efforts"] = Value::Object(map);
        let _ = crate::config::save_config(&cfg);
        self.ok(cmd, json!({"effort": raw, "efforts": efforts}));
    }
}

fn holder_pid(id: &str) -> Value {
    crate::session_lock::session_holder(id)
        .map(|h| json!({"pid": h["pid"]}))
        .unwrap_or(Value::Null)
}

impl Serve {
    fn fork(&self, cmd: &Value) {
        if self.flow.lock().unwrap().in_flight {
            return self.fail(cmd, "a turn is running — interrupt it first");
        }
        let list = self.turns();
        let entry = if cmd["entryIndex"].is_null() {
            self.last_visible_entry() as i64
        } else {
            cmd["entryIndex"].as_f64().unwrap_or(0.0) as i64
        };
        let n = self.st().entries().len() as i64;
        let to = list
            .iter()
            .find(|t| t.entry_index as i64 == entry)
            .map(|t| t.end)
            .unwrap_or_else(|| entry.min(n - 1).max(0) as usize);
        let id = crate::session::uuid_v4();
        let name = cmd["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from);
        match self.st().fork_to(&sessions_dir(), &id, to, name.as_deref()) {
            Ok(_) => self.ok(
                cmd,
                json!({"sessionId": id, "name": cmd.get("name").cloned().unwrap_or(Value::Null)}),
            ),
            Err(e) => self.fail(cmd, e.to_string()),
        }
    }

    fn send(&self, cmd: &Value) {
        let r = cmd["session"]
            .as_str()
            .map(crate::jsstr::trim)
            .unwrap_or("")
            .to_string();
        let text =
            crate::jsstr::take16(crate::jsstr::trim(cmd["text"].as_str().unwrap_or("")), 4000);
        if r.is_empty() || text.is_empty() {
            return self.fail(
                cmd,
                "send: which session, and what? (/send <session> <message>)",
            );
        }
        let me = self.st().id.clone();
        match resolve_session_id(&r) {
            Err(e) => self.fail(cmd, e),
            Ok(other) if other == me => self.fail(cmd, "send: that is the current session"),
            Ok(other) => match crate::collab::send_mail(
                &other,
                &me,
                &text,
                Some(cmd["run"] == json!(true)),
                Some(0),
            ) {
                Ok(()) => self.ok(cmd, json!({"to": other, "targetLive": holder_pid(&other)})),
                Err(e) => self.fail(cmd, e.to_string()),
            },
        }
    }

    fn branch(&self, cmd: &Value) {
        if self.flow.lock().unwrap().in_flight {
            return self.fail(cmd, "a turn is running — interrupt it first");
        }
        let list = self.turns();
        let k = if cmd["entryIndex"].is_null() {
            self.last_visible_turn(&list)
        } else {
            list.iter()
                .position(|t| Some(t.entry_index as f64) == cmd["entryIndex"].as_f64())
                .map(|k| k as i64)
                .unwrap_or(-1)
        };
        if k < 0 || k as usize >= list.len() {
            return self.fail(cmd, "branch: no such turn");
        }
        match self.rewind_to_turn(k as usize + 1) {
            Err(e) => self.fail(cmd, e),
            Ok(d) => {
                let mut data = json!({"branch": true, "branchedAt": list[k as usize].entry_index});
                for (key, v) in d.as_object().unwrap() {
                    data[key] = v.clone();
                }
                self.ok(cmd, data)
            }
        }
    }

    fn hygiene(&self, cmd: &Value) {
        let snoozed = self.config.lock().unwrap()["hygieneSnooze"] == json!(true);
        self.ok(cmd, json!({"items": self.hygiene_items(), "days": jsnum(*self.hygiene_days.lock().unwrap()), "snoozed": snoozed}));
    }

    fn hygiene_snooze(&self, cmd: &Value) {
        // `snoozed` (default true) lets the manager toggle reminders back on, not only off
        let snoozed = cmd["snoozed"].as_bool().unwrap_or(true);
        let mut cfg = crate::config::load_config();
        cfg["hygieneSnooze"] = json!(snoozed);
        let _ = crate::config::save_config(&cfg);
        self.config.lock().unwrap()["hygieneSnooze"] = json!(snoozed);
        self.ok(cmd, json!({"snoozed": snoozed}));
    }
}

fn cwd_choices() -> Vec<String> {
    let cwds: Vec<String> = SessionStore::list(&sessions_dir(), false)
        .iter()
        .filter_map(|s| s["cwd"].as_str().map(String::from))
        .collect();
    crate::misc::list_cwds(&cwds)
}

/// The same-directory guard: warn when another live serve holds this cwd.
fn cwd_lock(
    out: &Out,
    sv_ui: &dyn Fn(&str, &str) -> String,
    cwd: &str,
    sid: &str,
) -> std::path::PathBuf {
    let key = &sha1_hex(cwd.as_bytes())[..16];
    let dir = crate::paths::tango_dir().join("locks");
    let file = dir.join(format!("{key}.json"));
    if let Some(prev) = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        let pid = prev["pid"].as_f64().unwrap_or(0.0);
        if pid > 1.0
            && pid as u32 != std::process::id()
            && crate::liveness::still_holds(pid as u32, prev["at"].as_str())
        {
            let sess = prev["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!(", session {}", short_id(s)))
                .unwrap_or_default();
            let p = pid as u64;
            out.send(json!({"type": "notice", "text": sv_ui(
                &format!("⚠ 另一个 tango 会话正在此目录运行（pid {p}{sess}）— 主工作区是单写者约定，回滚/快照可能互相冲突；建议在不同 worktree 里并行（/worktree、/bg）"),
                &format!("⚠ Another tango session is running in this directory (pid {p}{sess}) — the main workspace is single-writer by convention; rewinds/snapshots could conflict. Run in separate worktrees (/worktree, /bg) instead."),
            )}));
        }
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&file, json!({"pid": std::process::id(), "sessionId": sid, "cwd": cwd, "at": crate::session::iso_of(std::time::SystemTime::now())}).to_string());
    file
}

fn release_cwd_lock(file: &std::path::Path) {
    let mine = std::fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map(|v| v["pid"].as_u64() == Some(std::process::id() as u64))
        .unwrap_or(false);
    if mine {
        let _ = std::fs::remove_file(file);
    }
}

/// Files that belong to a session besides its log: its checkpoints under
/// `~/.tango/snapshots/<id>/` and its goal file `~/.tango/goal/<id>.json`. Removed when
/// `/exit --purge` deletes the session for good, so no orphan is left behind.
fn remove_session_sidecars(session_id: &str) {
    let home = crate::paths::tango_dir();
    let _ = std::fs::remove_dir_all(home.join("snapshots").join(session_id));
    let _ = std::fs::remove_file(home.join("goal").join(format!("{session_id}.json")));
}

/// MCP servers from config, bridged as tools: (tools, chars per server for hygiene).
fn connect_mcp(
    cfg: &Value,
) -> (
    Vec<crate::host::McpTool>,
    HashMap<String, usize>,
    Vec<String>,
) {
    let mut tools = Vec::new();
    let mut chars: HashMap<String, usize> = HashMap::new();
    let mut taken: Vec<String> = Vec::new();
    let statuses = crate::mcp::connect_servers(&cfg["mcpServers"]);
    let names: Vec<String> = statuses
        .iter()
        .filter_map(|s| s["name"].as_str().map(String::from))
        .collect();
    for s in statuses {
        if s["connected"] != json!(true) {
            continue;
        }
        let name = s["name"].as_str().unwrap_or("").to_string();
        let server = crate::mcp::server(&name, cfg["mcpServers"][&name].clone());
        for t in server.list_tools().unwrap_or_default() {
            let desc = t["description"].as_str().unwrap_or("").to_string();
            let schema = if t["inputSchema"].is_null() {
                json!({})
            } else {
                t["inputSchema"].clone()
            };
            *chars.entry(name.clone()).or_default() +=
                crate::jsstr::len16(&desc) + crate::jsstr::len16(&schema.to_string());
            let remote = t["name"].as_str().unwrap_or("").to_string();
            let bridged = crate::mcp::bridge_name(&name, &remote, &mut taken);
            tools.push(crate::host::McpTool {
                schema: json!({"name": bridged, "description": desc, "input": t["inputSchema"]}),
                server: server.clone(),
                remote_name: remote,
            });
        }
    }
    (tools, chars, names)
}

/// Jobs for the worker thread (the serial queue).
pub enum Job {
    Cmd(Value, u64, bool),
    /// close: SessionEnd hooks, then (for `shutdown`) answer and exit. The third field is the
    /// session's fate on the way out: `Some("trash")` moves its file to the recycle bin,
    /// `Some("purge")` deletes it — after the session is closed and its lock released.
    End(String, Option<Value>, Option<String>),
    /// signalled when the queue reaches it (the /loop timer re-arms after its tick ran)
    Notify(mpsc::Sender<()>),
    /// a keep-alive ask on the worker (session warming)
    Warm,
    /// predict the user's next message (after a finished turn)
    Predict,
}

pub fn run(mut args: Args) -> i32 {
    let out = Out(Arc::new(Mutex::new(())));
    if args.resume.is_none() {
        args.resume = std::env::var("TANGO_RESUME").ok().filter(|s| !s.is_empty());
    }
    if args.model.is_none() {
        args.model = std::env::var("TANGO_MODEL").ok().filter(|s| !s.is_empty());
    }
    let mut mode = if args.readonly {
        "readonly".to_string()
    } else {
        "ask".to_string()
    };
    if let Ok(m) = std::env::var("TANGO_MODE") {
        if !args.readonly && ["confirm", "ask", "auto", "readonly"].contains(&m.as_str()) {
            mode = m;
        }
    }
    let opened = match open_session(&args) {
        Ok(o) => o,
        Err(e) => {
            out.send(json!({"type": "error", "fatal": true, "message": e}));
            return 1;
        }
    };
    let Opened {
        store,
        cwd,
        moved_from,
        config,
        sources,
        project,
        model,
        chain,
        group,
        effort,
        model_note,
    } = opened;
    let sid = store.id.clone();
    let resumed_at_open = store.message_count() > 0;
    let _ = resumed_at_open;
    let store = Arc::new(Mutex::new(store));
    let mut perm = PermState::new(&mode);
    // `/plan on` carried across a `/restart`: the fresh serve starts in plan mode; the TUI's
    // badge comes from hello's `plan` field. Anything else (unset, "0", garbage) is off.
    perm.plan = plan_env_on(std::env::var("TANGO_PLAN").ok().as_deref());
    perm.rules = config["permissions"]["allow"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    perm.extra_dirs = config["extraDirs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let perm = Arc::new(Mutex::new(perm));
    let compact_at = match &config["autocompact"] {
        Value::String(s) if s == "off" => 0.0,
        Value::Number(n) => n.as_f64().unwrap_or(0.75),
        _ => 0.75,
    };
    // the session budget: `config.json`'s `budget`, overridden by this run's `--budget`
    let budget = crate::budget::resolve_with(&config, args.budget, args.budget_hard);
    let live = Arc::new(Mutex::new(Live {
        model: model.clone(),
        cwd: cwd.clone(),
        effort,
        system_suffix: None,
        compact_at,
        total_cost_usd: 0.0,
        turn_cost_usd: 0.0,
        budget,
        budget_warned: false,
        budget_ignored: false,
        per_call_warned: false,
        cheap_hint_said: false,
        merge_hint_said: false,
        handoff_nudged: false,
        flow: Default::default(),
        discuss: false,
        discuss_before: None,
        discuss_route: None,
        chain,
        group,
        skipped: Arc::new(Mutex::new(Vec::new())),
    }));
    let inbox: Shared<Inbox> = Default::default();
    let abort = Arc::new(AtomicBool::new(false));
    let lang = config["language"].as_str().unwrap_or("auto").to_string();
    let ui0 = {
        let l = lang.clone();
        move |zh: &str, en: &str| -> String {
            let over = parse_language(&std::env::var("TANGO_LANGUAGE").unwrap_or_default());
            let s = match over {
                Some(o) if o != "auto" => o.to_string(),
                _ => l.clone(),
            };
            if interface_language(&s) == "zh" {
                zh.to_string()
            } else {
                en.to_string()
            }
        }
    };
    let lock_file = cwd_lock(&out, &ui0, &cwd, &sid);
    let _ = crate::session_lock::hold_session_lock(&sid, &cwd);
    std::thread::spawn(crate::session_lock::clean_stale_locks);
    let (mcp_tools, mcp_chars, mcp_names) = connect_mcp(&config);
    let mcp = Arc::new(Mutex::new(mcp_tools));
    let hygiene_skills = crate::context::discover_skills(&cwd, true);
    let hygiene_disabled: Vec<String> = config["disabledSkills"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let hygiene_days = config["hygieneDays"].as_f64().unwrap_or(14.0);
    let _ = crate::hygiene::mark_seen(
        "skills",
        &hygiene_skills
            .iter()
            .map(|k| k.name.clone())
            .collect::<Vec<_>>(),
    );
    let _ = crate::hygiene::mark_seen(
        "mcp",
        &config["mcpServers"]
            .as_object()
            .map(|m| m.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default(),
    );
    let priced = crate::config::load_models();
    let cost0: f64 = store
        .lock()
        .unwrap()
        .all_messages()
        .iter()
        .filter(|m| m["role"] == "assistant" && m["usage"].is_object())
        .map(|m| {
            let spec = priced
                .iter()
                .find(|p| p["id"] == m["model"])
                .cloned()
                .unwrap_or_else(|| model.clone());
            crate::cost::cost_usd(&spec, &m["usage"])
        })
        .sum();
    let sv = Arc::new(Serve {
        out: out.clone(),
        store: store.clone(),
        live: live.clone(),
        perm: perm.clone(),
        inbox: inbox.clone(),
        abort: abort.clone(),
        flow: Default::default(),
        stats: Arc::new(Mutex::new(Stats {
            cost: cost0,
            ..Default::default()
        })),
        pending: Default::default(),
        secret_pending: Default::default(),
        secret_seq: AtomicU64::new(0),
        edit_last: Mutex::new(()),
        req_seq: AtomicU64::new(0),
        config: Arc::new(Mutex::new(config.clone())),
        lang_setting: Arc::new(Mutex::new(lang)),
        sources,
        project,
        hygiene_skills,
        hygiene_disabled: Arc::new(Mutex::new(hygiene_disabled)),
        hygiene_days: Arc::new(Mutex::new(hygiene_days)),
        mcp_chars,
        goal: Arc::new(Mutex::new(Goal {
            max_rounds: 20,
            ..Default::default()
        })),
        priced,
        bus: Default::default(),
        model_before_plan: Default::default(),
        mcp_names,
        autorun: Arc::new(Mutex::new(more::AutoRun::from_config(&config))),
        jobs: Default::default(),
        looper: Default::default(),
        me: Default::default(),
        bg_watch: Default::default(),
        subagent_prompts: Default::default(),
        background: background::BackgroundCenter::new(Default::default()),
        seen_subtasks: Default::default(),
        checking_subtasks: AtomicBool::new(false),
        warming: Arc::new(Mutex::new(tools2::Warming::from_config(&config))),
        last_stop: Mutex::new(String::new()),
        supervisor_tick_lock: Mutex::new(()),
        one_shot: Mutex::new(None),
    });
    run_serve(sv, args, config, mcp, moved_from, model_note, lock_file)
}

impl Serve {
    fn hello(&self, tools: &[Value], cfg: &Value) {
        let base = crate::paths::tango_dir().join("snapshots");
        let me = self.st().id.clone();
        let now = now_ms() as f64;
        let stale: Vec<_> = crate::git_snapshot::snapshot_inventory(&base)
            .into_iter()
            .filter(|s| {
                s.id != me
                    && now - s.mtime_ms as f64 >= crate::git_snapshot::STALE_SESSION_MS as f64
            })
            .collect();
        let bytes: u64 = stale.iter().map(|s| s.bytes).sum();
        let (model, effort, compact_at, cwd, group, home, flow_level) = {
            let l = self.live.lock().unwrap();
            let home = l
                .chain
                .first()
                .and_then(|m| m["id"].as_str())
                .unwrap_or("")
                .to_string();
            (
                l.model.clone(),
                l.effort.clone(),
                l.compact_at,
                l.cwd.clone(),
                l.group.clone(),
                home,
                l.flow,
            )
        };
        let st = self.st();
        let meta = st.meta().unwrap_or(json!({}));
        let last_in = st
            .all_messages()
            .iter()
            .filter(|m| m["role"] == "assistant")
            .last()
            .and_then(|m| m["usage"]["input"].as_u64())
            .unwrap_or(0);
        let holds = st.holds_content();
        drop(st);
        let ctx_tokens = if last_in > 0 {
            last_in
        } else {
            self.token_estimate()
        };
        let mode = self.perm.lock().unwrap().mode.clone();
        let mut f = json!({
            "type": "hello", "protocol": PROTOCOL, "version": VERSION, "sessionId": me, "holdsContent": holds,
            "staleSnapshots": {"sessions": stale.len(), "bytes": bytes, "days": crate::git_snapshot::STALE_SESSION_MS / 86_400_000},
            "snapshotAsk": cfg["snapshotAsk"] != json!(false), "model": model["id"], "modelHome": home, "cwd": cwd,
            "branch": meta["branch"].as_str().unwrap_or(""), "sessionName": meta["name"].as_str().unwrap_or(""),
            "mode": mode, "plan": self.perm.lock().unwrap().plan, "effort": effort.unwrap_or_else(|| "off".into()), "efforts": crate::reasoning::efforts_for(&model),
            "discuss": self.live.lock().unwrap().discuss,
            "modelBefore": self.live.lock().unwrap().discuss_route.as_ref().and_then(|r| r["model"].as_str()),
            "effortBefore": self.live.lock().unwrap().discuss_route.as_ref().and_then(|r| r["effort"].as_str()),
            "flow": flow_level.enabled(), "flowLevel": flow_level.name(),
            "totalCostUsd": jsnum(self.stats.lock().unwrap().cost), "contextTokens": ctx_tokens, "contextWindow": self.window(),
            "totalCostCny": jsnum(crate::cost::usd_to_cny(self.stats.lock().unwrap().cost, crate::cost::cny_rate())),
            "costPriced": crate::cost::priced(&model), "cnyRate": jsnum(crate::cost::cny_rate()),
            "budget": json!({"warnCny": self.live.lock().unwrap().budget.warn_cny,
                             "pauseCny": self.live.lock().unwrap().budget.pause_cny,
                             "perCallCny": self.live.lock().unwrap().budget.per_call_cny,
                             "hard": self.live.lock().unwrap().budget.hard}),
        });
        let o = f.as_object_mut().unwrap();
        if let Some(g) = group {
            o.insert("modelGroup".into(), json!(g));
        }
        let opt = |k: &str| cfg.get(k).filter(|v| !v.is_null()).cloned();
        if let Some(last) = opt("lastOneShotModel") {
            o.insert("lastOneShotModel".into(), last);
        }
        if let Some(v) = opt("theme") {
            o.insert("theme".into(), v);
        }
        o.insert("language".into(), opt("language").unwrap_or(json!("auto")));
        o.insert("mouse".into(), opt("mouse").unwrap_or(json!(true)));
        o.insert("bubble".into(), opt("bubble").unwrap_or(json!(true)));
        o.insert(
            "bubbleFill".into(),
            opt("bubbleFill").unwrap_or(json!(false)),
        );
        o.insert(
            "animations".into(),
            opt("animations").unwrap_or(json!(true)),
        );
        o.insert("ascii".into(), opt("ascii").unwrap_or(json!(false)));
        o.insert(
            "clipboard".into(),
            opt("clipboard").unwrap_or(json!("auto")),
        );
        for k in ["editor", "keys", "nvimViewer"] {
            if let Some(v) = opt(k) {
                o.insert(k.into(), v);
            }
        }
        o.insert("autocompact".into(), jsnum(compact_at));
        if let Some(v) = opt("statusline") {
            o.insert("statusline".into(), v);
        }
        // only when set: the frame stays byte-identical for sessions without one
        if let Some(a) = meta["alias"].as_str().filter(|a| !a.is_empty()) {
            o.insert("sessionAlias".into(), json!(a));
        }
        // a goal carried over from before a restart/resume: the client shows its badge at once
        if let Some(g) = self.goal.lock().unwrap().text.clone() {
            o.insert("goal".into(), json!(g));
        }
        o.insert(
            "tools".into(),
            Value::Array(
                tools
                    .iter()
                    .map(|t| json!({"name": t["name"], "description": t["description"]}))
                    .collect(),
            ),
        );
        self.out.send(f);
    }
}

impl Serve {
    /// The serve's own listeners on the agent bus: frames, stats, hygiene marks.
    fn frames_listener(self: &Arc<Self>) -> crate::host::Listener {
        let sv = self.clone();
        Box::new(move |name: &str, p: &mut Value| match name {
            "message" => {
                if p["message"]["role"] == "assistant" {
                    if let Some(t) = sv.autorun.lock().unwrap().turn.as_mut() {
                        t.2 = p["message"]["content"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter(|b| b["type"] == "text")
                                    .map(|b| b["text"].as_str().unwrap_or(""))
                                    .collect()
                            })
                            .unwrap_or_default();
                    }
                }
                sv.out
                    .send(json!({"type": "message", "message": p["message"]}))
            }
            "turn_end" => {
                let input = p["usage"]["input"].as_u64().unwrap_or(0);
                {
                    // real activity restarts the warming window; warming itself never extends it
                    let mut w = sv.warming.lock().unwrap();
                    if !w.in_flight {
                        w.last_real_at = now_ms() as f64;
                    }
                }
                let total = {
                    let mut s = sv.stats.lock().unwrap();
                    s.cost += p["costUsd"].as_f64().unwrap_or(0.0);
                    s.input += input;
                    s.output += p["usage"]["output"].as_u64().unwrap_or(0);
                    s.cache_read += p["usage"]["cacheRead"].as_u64().unwrap_or(0);
                    for (i, key) in ["input", "output", "cacheRead", "cacheWrite"].iter().enumerate() {
                        s.main_usage[i] += p["usage"][*key].as_u64().unwrap_or(0);
                    }
                    s.main_cost += p["costUsd"].as_f64().unwrap_or(0.0);
                    s.cost
                };
                let mut f = json!({"type": "turn_end"});
                for (k, v) in p.as_object().unwrap() {
                    f[k] = if k == "costUsd" {
                        jsnum(v.as_f64().unwrap_or(0.0))
                    } else {
                        v.clone()
                    };
                }
                // the client measures the speed of the main turn from this frame: say when the
                // call ran on a quiet harness lane (ask_quiet), not the session model, and on
                // which model — sub-agent usage never lands here, only the main prompt's
                f["main"] = json!(p.get("main").unwrap_or(&json!(true)));
                if f["modelId"].is_null() {
                    f["modelId"] = sv.model()["id"].clone();
                }
                // the request's own wall time (agent.rs) — the denominator of the tps readout.
                // Absent on a turn_end that came from a lane without a clock.
                f["seconds"] = p.get("seconds").cloned().unwrap_or(Value::Null);
                f["totalCostUsd"] = jsnum(total);
                // P0-3: the same amounts in CNY, the currency the bill is paid in, plus whether
                // the price is known at all. `costUsd` keeps its meaning; these are added.
                let rate = crate::cost::cny_rate();
                f["costCny"] = jsnum(crate::cost::usd_to_cny(p["costUsd"].as_f64().unwrap_or(0.0), rate));
                f["totalCostCny"] = jsnum(crate::cost::usd_to_cny(total, rate));
                f["costPriced"] = json!(crate::cost::priced(&sv.model()));
                f["cnyRate"] = jsnum(rate);
                // P0-3 asks the status bar for the turn's own cost *and* the session total: the
                // agent tracks this round's share (reset at the start of each prompt), and it
                // has to reach the UI for the bar to show it.
                let turn_usd = sv.live.lock().unwrap().turn_cost_usd;
                f["turnCostUsd"] = jsnum(turn_usd);
                f["turnCostCny"] = jsnum(crate::cost::usd_to_cny(turn_usd, rate));
                f["contextTokens"] = json!(if input > 0 {
                    input
                } else {
                    sv.token_estimate()
                });
                f["contextWindow"] = sv.window();
                // A one-shot model switch lasts this prompt only: the next prompt starts on
                // the session's own model, so `model` carries that one, not the borrowed id
                // (`modelId` above is what actually produced the turn).
                let one_shot_home = sv.one_shot.lock().unwrap().as_ref().map(|r| r.home.clone());
                f["model"] = if p["routed"] == true {
                    p["modelId"].clone()
                } else if let Some(home) = one_shot_home {
                    json!(home)
                } else {
                    json!(sv.settle_model())
                };
                sv.out.send(f);
            }
            "after_tool" => {
                let call = &p["call"];
                let name = call["name"].as_str().unwrap_or("");
                if let Some(rest) = name.strip_prefix("mcp_") {
                    if let Some(server) = rest.split('_').next().filter(|s| !s.is_empty()) {
                        let _ = crate::hygiene::mark_used("mcp", server);
                    }
                } else {
                    let path = call["input"]["path"]
                        .as_str()
                        .or(call["input"]["file_path"].as_str())
                        .unwrap_or("");
                    if let Some(k) = sv.hygiene_skills.iter().find(|k| {
                        !path.is_empty()
                            && path.starts_with(&k.path[..k.path.rfind('/').unwrap_or(0)])
                    }) {
                        let _ = crate::hygiene::mark_used("skills", &k.name);
                    }
                }
                sv.out.send(json!({"type": "tool_result", "call": {"id": call["id"], "name": call["name"], "input": call["input"]}, "isError": p["result"]["isError"] == json!(true), "ms": p["ms"], "output": crate::jsstr::take16(&result_text(&p["result"]["content"]), 4000)}));
            }
            "flow_model" => {
                let id = p["to"].as_str().unwrap_or("?");
                let group = p["group"].as_str().unwrap_or("?");
                sv.model_notice(sv.ui(&format!("[flow] 本轮模型：{group} → {id}"),
                    &format!("[flow] Model this round: {group} → {id}")), id);
            }
            "flow_return" => {
                sv.out.send(json!({"type":"notice", "model":p["model"]}));
            }
            "flow_unavailable" => {
                let group = p["group"].as_str().unwrap_or("?");
                sv.notice(sv.ui(&format!("[flow] {group} 组不可用，保留会话模型"),
                    &format!("[flow] No usable {group} model; keeping the session model")));
            }
            "flow_effort" => {
                let from = p["from"].as_str().unwrap_or("off");
                let to = p["to"].as_str().unwrap_or("");
                sv.notice(sv.ui(&format!("[flow] 本轮推理力度：{from} → {to}"),
                    &format!("[flow] Effort this round: {from} → {to}")));
            }
            "reviewing" => {
                let text = crate::agent::reviewing_notice(sv.ui("zh", "en") == "zh");
                sv.out.send(json!({"type": "notice", "text": text}));
            }
            "compacting" => {
                let trigger = p["trigger"].as_str().unwrap_or("");
                if trigger == "auto" || trigger == "overflow" {
                    let text = sv.ui(
                        "上下文接近上限，正在压缩较早的对话，然后继续",
                        "Context is near the limit; compacting earlier turns, then continuing",
                    );
                    sv.out.send(json!({"type": "notice", "text": text}));
                }
            }
            "after_compact" => {
                let tokens = sv.token_estimate();
                let window = sv.window();
                sv.out.send(json!({
                    "type": "notice",
                    "text": sv.ui("上下文已压缩，继续执行", "Context compacted, continuing"),
                    "contextTokens": tokens,
                    "contextWindow": window,
                }));
            }
            "compact_failed" => {
                let why = p["error"].as_str().unwrap_or("unknown error");
                sv.out.send(json!({
                    "type": "notice",
                    "text": sv.ui(
                        &format!("上下文压缩未完成（{why}）；保留原上下文"),
                        &format!("Context compaction failed ({why}); keeping the current context"),
                    ),
                }));
            }
            "error" => sv.out.send(json!({"type": "error", "message": p["error"]})),
            "omit_images" => {
                let text = crate::modelutil::text_only_notice(sv.ui("zh", "en") == "zh");
                sv.out.send(json!({"type": "notice", "text": text}));
            }
            "model_switch" => {
                let from = p["from"].as_str().unwrap_or("?");
                let to = p["to"].as_str().unwrap_or("?");
                let why = p["why"].as_str().unwrap_or("");
                let f = json!({"type": "notice", "text": sv.ui(
                    &format!("↯ {from} 失败（{why}），改用 {to}"),
                    &format!("↯ {from} failed ({why}), switching to {to}"),
                ), "model": to});
                sv.out.send(f);
            }
            "retry" => {
                let text = crate::modelutil::retry_text(
                    p["attempt"].as_u64().unwrap_or(0),
                    p["max"].as_u64().unwrap_or(0),
                    p["reason"].as_str().unwrap_or(""),
                    p["delayMs"].as_f64().unwrap_or(0.0),
                );
                let mut f = json!({"type": "retry"});
                for (k, v) in p.as_object().unwrap() {
                    f[k] = v.clone();
                }
                f["text"] = json!(text);
                sv.out.send(f);
            }
            _ => {}
        })
    }

    /// The gate's ask: a permission_request frame, answered by a `permission` command.
    fn ask_fn(self: &Arc<Self>) -> crate::host::AskFn {
        let sv = self.clone();
        Arc::new(move |call: &Value, reason: &str| {
            let request = sv.req_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let (tx, rx) = mpsc::channel();
            sv.pending.lock().unwrap().insert(request, tx);
            let brief = call["input"]["command"]
                .as_str()
                .map(crate::bash_brief::brief_command)
                .unwrap_or_default();
            sv.out.send(json!({"type": "permission_request", "request": request, "call": {"id": call["id"], "name": call["name"], "input": call["input"]}, "reason": reason, "brief": brief, "rules": crate::permissions::suggest_rules(call)}));
            // an aborted turn (interrupt, SIGTERM) must not stay parked on an unanswered gate
            loop {
                match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                    Ok(v) => break v,
                    Err(mpsc::RecvTimeoutError::Timeout) if !sv.abort.load(Ordering::SeqCst) => {}
                    Err(_) => break false,
                }
            }
        })
    }

    /// The `ask_secret` tool's ask: a `secret_request` frame, answered by a `secret_answer`
    /// command (a string value, or null/empty when cancelled). Blocking, like `ask_fn`.
    fn ask_secret_fn(self: &Arc<Self>) -> crate::host::SecretAskFn {
        let sv = self.clone();
        Arc::new(move |name: &str, prompt: &str| {
            let request = sv.secret_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let (tx, rx) = mpsc::channel();
            sv.secret_pending.lock().unwrap().insert(request, tx);
            sv.out.send(json!({
                "type": "secret_request",
                "request": request,
                "name": name,
                "prompt": if prompt.is_empty() { Value::Null } else { json!(prompt) },
            }));
            loop {
                match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                    Ok(v) => break v,
                    Err(mpsc::RecvTimeoutError::Timeout) if !sv.abort.load(Ordering::SeqCst) => {}
                    Err(_) => break None,
                }
            }
        })
    }

    fn deny_pending(&self) {
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(false);
        }
        for (_, tx) in self.secret_pending.lock().unwrap().drain() {
            let _ = tx.send(None);
        }
    }
}

impl Serve {
    /// The words after `/discuss ` may open with the model to talk with: the first token, and
    /// only when it is exactly a configured model id (it holds a `/`) or the name of a
    /// configured group, with something left to discuss. Nothing is guessed — a topic that
    /// merely starts with a word that looks like one keeps every word it has.
    pub(super) fn discuss_split(&self, text: &str) -> (Option<String>, String) {
        let models = crate::config::load_models();
        let groups = self.effective().0["groups"].clone();
        discuss_split(text, |t| {
            if t.contains('/') {
                models.iter().any(|m| m["id"].as_str() == Some(t))
            } else {
                groups.get(t).is_some()
            }
        })
    }

    /// The model a discussion runs on when the person did not name one: config `discussModel`,
    /// an id or a group name, and otherwise no override — the model already in force talks.
    /// A configured value that is only whitespace counts as unset.
    pub(super) fn discuss_default_sel(&self) -> Option<String> {
        self.effective().0["discussModel"]
            .as_str()
            .map(crate::jsstr::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    }

    /// Resolve a selector with the same catalog and group logic `/model` uses, so an unknown
    /// id or an empty group fails here with the message that names it — not later, mid-turn.
    fn discuss_chain(&self, sel: &str) -> Result<Vec<Value>, String> {
        let models = crate::config::load_models();
        let groups = self.effective().0["groups"].clone();
        crate::config::model_chain(&json!(sel), &models, &groups)
    }

    /// Turn `/discuss` on, optionally borrowing a model for the talking part. The session's
    /// route moves and nothing else does: no global model preference is written, and the route
    /// it interrupts — model, chain, group, effort, permission mode — is kept in the log so
    /// the end of the discussion can go back to it even after a restart. Re-entering with a
    /// different model changes what the discussion runs on but never the return point.
    pub(super) fn begin_discuss(&self, sel: Option<&str>) -> Result<Value, String> {
        // resolve first: a bad selector must leave the session exactly as it was
        let chain = match sel {
            Some(s) => Some(self.discuss_chain(s).map_err(|e| {
                self.ui(
                    &format!("{e}。讨论模型未切换"),
                    &format!("{e} (the discussion model was not switched)"),
                )
            })?),
            None => None,
        };
        let before_mode = self.perm.lock().unwrap().mode.clone();
        let mut logged_model: Option<String> = None;
        {
            let mut live = self.live.lock().unwrap();
            if !live.discuss {
                let ids: Vec<String> = live
                    .chain
                    .iter()
                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                    .collect();
                live.discuss_before = Some(before_mode.clone());
                live.discuss_route = Some(discuss_route(
                    live.model["id"].as_str().unwrap_or(""),
                    &ids,
                    live.group.as_deref(),
                    live.effort.as_deref(),
                    &before_mode,
                ));
                live.discuss = true;
            }
            if let Some(c) = chain {
                let m0 = c[0].clone();
                let id = m0["id"].as_str().unwrap_or("").to_string();
                // an effort level the borrowed model does not take is dropped for the
                // discussion and comes back with the original model
                let efforts = crate::reasoning::efforts_for(&m0);
                live.effort = live.effort.clone().filter(|e| efforts.contains(e));
                live.model = m0;
                live.chain = c;
                live.group = sel.filter(|s| !s.contains('/')).map(String::from);
                live.skipped.lock().unwrap().clear();
                // what the log keeps is the selector as typed, so a group stays a group (with
                // its fallback chain) across a restart instead of collapsing to its first model
                logged_model = sel.map(String::from).or(Some(id));
            }
        }
        // switch_model would take the same lock; the log records the borrowed model directly
        if let Some(id) = &logged_model {
            let _ = self.st().set_model(id);
        }
        {
            let mut perm = self.perm.lock().unwrap();
            perm.mode = "readonly".into();
        }
        let route = self.live.lock().unwrap().discuss_route.clone();
        let _ = self.st().set_discuss(
            true,
            Some(&before_mode),
            Some(&json!({"route": route, "discussModel": logged_model})),
        );
        Ok(json!({
            "on": true,
            "mode": self.perm.lock().unwrap().mode,
            "modeBefore": before_mode,
            "model": self.live.lock().unwrap().model["id"],
            "modelBefore": route.as_ref().and_then(|r| r["model"].as_str()),
            "effort": self.live.lock().unwrap().effort.clone().unwrap_or_else(|| "off".into()),
            "efforts": crate::reasoning::efforts_for(&self.live.lock().unwrap().model),
        }))
    }

    /// End the discussion. The route it borrowed goes back **before** anything else runs, so
    /// the first implementation call uses the model the person was on — never the borrowed
    /// one — and the permission mode returns with it. If that model and its group have both
    /// left the config, the session stays read-only and says what is missing rather than
    /// acting on a model nobody chose.
    pub(super) fn end_discuss(&self) -> Result<Value, String> {
        let route = self.live.lock().unwrap().discuss_route.clone();
        // resolve the way back first, so a failure changes nothing
        let back: Option<Vec<Value>> = match &route {
            Some(r) => {
                let models = crate::config::load_models();
                let groups = self.effective().0["groups"].clone();
                let gone = |e: String| {
                    self.ui(
                        &format!("讨论前的模型已不在配置里（{}），会话保持只读：先 /model 选一个，再重复这句；{e}", r["model"].as_str().unwrap_or("?")),
                        &format!("the model this discussion interrupted is gone from the config ({}); the session stays read-only — pick one with /model, then repeat this ({e})", r["model"].as_str().unwrap_or("?")),
                    )
                };
                Some(discuss_back(r, &models, &groups).map_err(gone)?)
            }
            None => None,
        };
        let mut restored: Option<String> = None;
        if let Some(c) = back {
            let m0 = c[0].clone();
            let id = m0["id"].as_str().unwrap_or("").to_string();
            let effort = route.as_ref().and_then(|r| discuss_back_effort(r, &m0));
            {
                let mut live = self.live.lock().unwrap();
                live.model = m0;
                live.chain = c;
                live.group = route.as_ref().and_then(|r| r["group"].as_str()).map(String::from);
                live.effort = effort;
                live.skipped.lock().unwrap().clear();
            }
            let _ = self.st().set_model(&id);
            restored = Some(id);
        }
        {
            let mut live = self.live.lock().unwrap();
            live.discuss = false;
            live.discuss_route = None;
        }
        let before = self.live.lock().unwrap().discuss_before.take();
        if let Some(m) = before.filter(|m| ["confirm", "ask", "auto", "readonly"].contains(&m.as_str())) {
            self.perm.lock().unwrap().mode = m;
        }
        let _ = self.st().set_discuss(false, None, None);
        Ok(json!({
            "on": false,
            "mode": self.perm.lock().unwrap().mode,
            "model": self.live.lock().unwrap().model["id"],
            "modelBack": restored,
            "effort": self.live.lock().unwrap().effort.clone().unwrap_or_else(|| "off".into()),
            "efforts": crate::reasoning::efforts_for(&self.live.lock().unwrap().model),
        }))
    }

/// The user-facing answer for a `?choice` stays the bare label in the session's display
/// field; this is the *model-facing* prompt: the question and the chosen/typed answer
/// travel together, with no option list copied into the conversation.
fn choice_prompt(zh: bool, question: &str, answer: &str) -> String {
    if zh {
        format!("我回答的问题是：{question}\n我的回答：{answer}")
    } else {
        format!("The question I am answering: {question}\nMy answer: {answer}")
    }
}

/// What the model is actually asked while /discuss is on. The person's own words are the
    /// display either way: the discussion brief rides in front of them, and the confirm line
    /// becomes the execution brief (and ends the discussion).
    fn discuss_rewrite(&self, text: String, answer: &str) -> String {
        if !self.live.lock().unwrap().discuss {
            return text;
        }
        let zh = self.ui("zh", "en") == "zh";
        if discuss_confirm(answer) {
            let borrowed = self.live.lock().unwrap().model["id"].as_str().unwrap_or("").to_string();
            let ended = self.end_discuss();
            let decision = ended.as_ref().map(|_| ()).map_err(|e| e.clone());
            let (run, prompt) = discuss_confirmed_prompt(zh, decision);
            return if run {
                // Confirming is a prompt, so there is no Pending::Discuss command result to
                // update the client's badges. Publish the same restored state that /discuss off
                // returns, before prompt_body dispatches the first implementation request.
                if let Ok(v) = &ended {
                    let back = v["modelBack"].as_str().unwrap_or("");
                    let changed = !back.is_empty() && back != borrowed;
                    let text = if changed {
                        self.ui(
                            &format!("· 讨论结束，这几轮的结论交给 {back} 执行"),
                            &format!("· discussion over — {back} now carries out what was agreed"),
                        )
                    } else {
                        let mode = v["mode"].as_str().unwrap_or("?");
                        self.ui(
                            &format!("· 讨论结束，权限回到 {mode}，开始执行"),
                            &format!("· discussion over — permission back to {mode}; acting on what was agreed"),
                        )
                    };
                    self.out.send(json!({
                        "type": "notice",
                        "text": text,
                        "discuss": false,
                        "mode": v["mode"],
                        "model": v["model"],
                        "effort": v["effort"],
                        "efforts": v["efforts"],
                    }));
                }
                prompt
            } else {
                if let Err(e) = ended {
                    self.notice(e);
                }
                format!("{prompt}\n\n{text}")
            };
        }
        format!("{}\n\n{}", discuss_directive(zh), text)
    }

    /// Read the budget pause's answers off the person's next message (P0-1).
    ///
    /// The pause ends the turn with a `?choice`, so the answer arrives as an ordinary prompt. Two
    /// of the four options are commands the person types anyway (`/compact`, `/model …`) and the
    /// harness sees them as such; "停下" is simply not sending anything. "Continue anyway" is the
    /// one that has to be recorded, or the very next round pauses again — which is exactly the
    /// nagging the option promises to stop.
    ///
    /// Matching is on the option's own label (and its English form), case- and space-insensitive:
    /// a `?choice` answer is the label text, and nothing else in the conversation looks like it.
    fn note_budget_answer(&self, text: &str) {
        let t = crate::jsstr::trim(text).to_lowercase();
        // The labels the pause itself offers, taken from the one place that builds them so the
        // option and the recognition cannot drift apart. The *third* option is the one that means
        // "keep going": the first two are `/compact` and `/model`, which the person types as
        // commands and which must NOT be read as an answer here — matching on the word 继续 would
        // swallow "压缩上下文后继续" as well.
        let continues: Vec<String> = [true, false]
            .iter()
            .filter_map(|zh| {
                // `get(2)`, not `["2"]`: serde_json's string index does NOT address an array by
                // string number — `opts["2"]` on a JSON array is null, which silently made this
                // candidate list empty and the answer unrecognizable.
                crate::budget::pause_options(*zh)
                    .get(2)
                    .and_then(|o| o["label"].as_str())
                    .map(|l| l.to_lowercase())
            })
            .collect();
        if !continues.iter().any(|c| t == c.to_lowercase()) {
            return;
        }
        let mut lv = self.live.lock().unwrap();
        lv.budget_ignored = true;
        // and say so, so the person knows the choice took effect
        let spent = crate::cost::usd_to_cny(lv.total_cost_usd, crate::cost::cny_rate());
        let pause = lv.budget.pause_cny;
        drop(lv);
        let zh = crate::serve::interface_language(
            self.config.lock().unwrap()["language"].as_str().unwrap_or("auto"),
        ) == "zh";
        self.out.send(json!({"type": "notice", "text": if zh {
            format!("费用闸门：本轮继续（已花 {}，暂停线 {}）· 本次会话不再暂停；/budget <金额> 可重设", crate::cost::cny(spent), crate::cost::cny(pause))
        } else {
            format!("cost gate: continuing ({} spent, pause line {}) · no further pauses this session; /budget <amount> resets", crate::cost::cny(spent), crate::cost::cny(pause))
        }}));
    }

    /// Advance the serial queue after one prompt slot finishes or is retired. Returns whether
    /// the worker is now idle. Shared by the normal end of a prompt and stale-generation drops
    /// so a retired continuation never wedges the queue.
    fn advance_prompt_queue(self: &Arc<Self>) -> bool {
        let idle = {
            let mut f = self.flow.lock().unwrap();
            if f.queued.is_empty() {
                f.running_text = None;
                f.in_flight = false;
            } else {
                let (t, _) = f.queued.remove(0);
                f.running_text = Some(t);
            }
            !f.in_flight
        };
        if idle {
            self.check_subtasks_later();
        }
        idle
    }

    fn prompt(self: &Arc<Self>, agent: &mut A, cmd: &Value) {
        // a queued goal continuation whose goal moved on since it was enqueued (/goal off,
        // pause, a new goal, an external adopt): retire it at the head of the queue — no
        // model call — so off really ends the goal and the queued round cannot wake it
        let stale_goal = cmd["goalGen"]
            .as_u64()
            .is_some_and(|g| self.goal.lock().unwrap().gen != g as u32);
        if stale_goal {
            self.ok(cmd, json!({"goalRetired": true}));
            let idle = self.advance_prompt_queue();
            if idle {
                self.pump_auto();
            }
            return;
        }
        let text = cmd["text"].as_str().unwrap_or("").to_string();
        let paths: Vec<String> = cmd["images"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|v| {
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        if crate::jsstr::trim(&text).is_empty() && paths.is_empty() {
            let idle = self.advance_prompt_queue();
            if idle {
                self.pump_auto();
            }
            return self.fail(cmd, "prompt: empty text");
        }
        if cmd["auto"] != json!(true) {
            self.prepare_goal_for_user_prompt();
        }
        // The budget pause's own answers (P0-1). The pause ends the turn with a `?choice`, so the
        // person answers it the way they answer any other: with their next message. Three of the
        // four answers are things they do themselves (`/compact`, `/model`, stop); "continue
        // anyway" is the one the harness has to honor, and honoring it means remembering it.
        // A choice answer may arrive with the question that prompted it. Keep the bare answer
        // for the budget/discuss controls, and give the model the pairing explicitly so a
        // later compaction cannot leave an answer floating without its question.
        let answer = text.clone();
        let text = match cmd["choiceQuestion"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => Self::choice_prompt(self.ui("zh", "en") == "zh", q, &text),
            None => text,
        };
        self.note_budget_answer(&answer);
        // /discuss rewrites what the model is asked (the person's words stay the display):
        // a discussion turn while it is on, an execution turn on the confirm line
        let text = self.discuss_rewrite(text, &answer);
        self.merge_inbox();
        self.receive_mail();
        self.live.lock().unwrap().system_suffix = self.perm.lock().unwrap().plan.then(|| "\n# Plan mode\n当前处于 plan 模式：只做研究和计划，不要尝试写入或执行修改；产出清晰执行计划，等用户批准后 /plan off 再执行。".to_string());
        let mut one_shot_applied = false;
        if let Some(sel) = cmd["oneShotModel"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            match self.begin_one_shot(sel) {
                Ok(_) => one_shot_applied = true,
                Err(e) => {
                    let text = self.ui(
                        &format!("这一轮切不到模型「{sel}」：{e} · 本轮用当前模型"),
                        &format!("cannot switch to model \"{sel}\" for this prompt: {e} · this round uses the current model"),
                    );
                    self.notice(text);
                }
            }
        }
        self.prompt_body(agent, cmd, text, paths);
        if one_shot_applied {
            self.end_one_shot();
        }
        // finally: an auto-started turn reports back; the next queued prompt is promoted
        let auto_turn = self.autorun.lock().unwrap().turn.take();
        if let Some(a) = auto_turn {
            self.auto_feedback(&a);
        }
        let idle = self.advance_prompt_queue();
        // the prediction rides on the worker like any turn: never concurrent with one
        // no guesses of a next reply while a discussion is on: the only next step offered is
        // the discussion's own "理解正确，请执行" row, and a second suggestion would crowd it
        if idle && !self.live.lock().unwrap().discuss && self.last_stop.lock().unwrap().as_str() == "stop" {
            if let Some(tx) = self.jobs.lock().unwrap().as_ref() {
                let _ = tx.send(Job::Predict);
            }
        }
        // a picture was dropped and the user still has to describe it: do not start the next
        // goal round over that unfinished turn
        if self.goal.lock().unwrap().text.is_some()
            && self.last_stop.lock().unwrap().as_str() != "omit_images"
        {
            self.maybe_continue_goal(agent);
        }
        self.pump_auto();
    }

    /// Switch the session onto `selector` for one prompt: a model id, or a `groups` name
    /// (the whole list, in order). The state it replaced is kept until `end_one_shot` puts
    /// it back, and the resolved model is remembered as the last one-shot model for
    /// `/lastmodel` (persisted, so it survives `/restart`).
    fn begin_one_shot(&self, selector: &str) -> Result<String, String> {
        let q = selector.trim();
        if q.is_empty() {
            return Err("empty model name".into());
        }
        let models = crate::config::load_models();
        let groups = self.effective().0["groups"].clone();
        let cfg = json!({"groups": groups.clone()});
        let (model, chain, group) = if !q.contains('/') {
            match crate::config::model_chain(&json!(q), &models, &groups) {
                Ok(chain) => {
                    let m0 = chain[0].clone();
                    (m0, chain, Some(q.to_string()))
                }
                Err(_) => {
                    let m = crate::config::pick_model(&models, &cfg, Some(q))?;
                    let chain = vec![m.clone()];
                    (m, chain, None)
                }
            }
        } else {
            let m = crate::config::pick_model(&models, &cfg, Some(q))?;
            let chain = vec![m.clone()];
            (m, chain, None)
        };
        let id = model["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return Err("model has no id".into());
        }
        let home = self.settle_model();
        let efforts = crate::reasoning::efforts_for(&model);
        let mut live = self.live.lock().unwrap();
        let saved_model = live.model.clone();
        let saved_chain = live.chain.clone();
        let saved_group = live.group.clone();
        let saved_effort = live.effort.clone();
        let saved_skipped = live.skipped.lock().unwrap().clone();
        let effort = saved_effort.clone().filter(|e| efforts.contains(e));
        live.model = model;
        live.chain = chain;
        live.group = group;
        live.effort = effort;
        live.skipped.lock().unwrap().clear();
        drop(live);
        *self.one_shot.lock().unwrap() = Some(OneShotRun {
            saved_model,
            saved_chain,
            saved_group,
            saved_effort,
            saved_skipped,
            home,
        });
        let _ = crate::config::update_config(|m| {
            m.insert("lastOneShotModel".into(), json!(id));
        });
        self.out.send(json!({
            "type": "notice",
            "text": self.ui(
                &format!("↯ 单次模型 → {id}（仅本轮，下一句回到会话模型）"),
                &format!("↯ one-shot model → {id} (this round only; the next prompt returns to the session model)"),
            ),
            "oneShotModel": id,
        }));
        Ok(id)
    }

    /// Put back what `begin_one_shot` borrowed. The session's own model, its group, effort
    /// and skipped list are exactly what they were before the prompt ran.
    fn end_one_shot(&self) {
        let run = { self.one_shot.lock().unwrap().take() };
        let Some(run) = run else {
            return;
        };
        let mut live = self.live.lock().unwrap();
        live.model = run.saved_model;
        live.chain = run.saved_chain;
        live.group = run.saved_group;
        live.effort = run.saved_effort;
        *live.skipped.lock().unwrap() = run.saved_skipped;
    }

    fn prompt_body(&self, agent: &mut A, cmd: &Value, text: String, paths: Vec<String>) {
        let cwd = self.cwd();
        let auto = cmd["auto"] == json!(true);
        if !std::path::Path::new(&cwd).exists() {
            self.out
                .send(json!({"type": "cwd_missing", "cwd": cwd, "dirs": cwd_choices()}));
            return self.fail(cmd, crate::agent::cwd_missing_message(&cwd));
        }
        let images = if paths.is_empty() {
            vec![]
        } else {
            match crate::misc::load_images(&paths, &cwd) {
                Ok(i) => i,
                Err(e) => {
                    if !auto {
                        self.fail(cmd, e);
                    }
                    return;
                }
            }
        };
        if !images.is_empty() && self.model()["vision"] != json!(true) {
            let id = self.model()["id"].as_str().unwrap_or("").to_string();
            self.notice(self.ui(&format!("▣ 当前模型 {id} 未标注视觉能力，图片仍会发送。若接口拒绝图片，tango 会摘掉图片并请你用文字描述后继续"), &format!("▣ The current model {id} is not marked vision-capable; the image is still sent. If the API rejects it, tango drops the picture and asks you to describe it.")));
        }
        let display = cmd["display"]
            .as_str()
            .map(crate::jsstr::trim)
            .filter(|d| !d.is_empty())
            .map(String::from);
        let display_kind = cmd["displayKind"]
            .as_str()
            .map(crate::jsstr::trim)
            .filter(|k| !k.is_empty())
            .map(String::from);
        let out = self.out.clone();
        let (mut text, mut images, mut display, mut display_kind) = (text, images, display, display_kind);
        // a continuation is the steered sentence alone, so /flow on does not plan it
        let mut continued = false;
        if !auto {
            self.flow.lock().unwrap().steer_open = true;
        }
        // Background Center: when no turn has claimed a batch yet (a reconcile replay already
        // claimed its own, and one running concurrently wins), this turn claims the pending
        // `continue` completions now. The claim is settled below: marked handled (and the
        // watermark advanced) only when this turn's outcome is recorded as Ok.
        if !auto {
            self.mark_background_prompted();
            let _ = self.claim_background(None, false);
        }
        let r = loop {
            let flow_level = self.live.lock().unwrap().flow;
            // P1-2: read the mode per round, so a `/mode readonly` mid-session takes effect on the
            // very next prompt (and `/mode auto` stops the batching just as promptly)
            agent.readonly = self.perm.lock().unwrap().mode == "readonly";
            agent.flow_once = !continued && flow_level.enabled()
                && !(flow_level == crate::session::FlowLevel::AutoModel && self.perm.lock().unwrap().plan);
            let r = agent.prompt_with_kind(
                &text,
                images.clone(),
                display.as_deref(),
                display_kind.as_deref(),
                &mut |ev: &Value| {
                    if ev["type"] != "done" {
                        out.send(json!({"type": "stream", "event": ev}));
                    }
                },
            );
            // Steer: the model call stopped for it. Keep the turn. The new sentence is the
            // next user message, same result id. The model already has the work so far.
            let steers = {
                let mut f = self.flow.lock().unwrap();
                // Keep a steer only when it was posted at the generation still current. An
                // interrupt bumps gen and cancels a steer already waiting; a steer posted
                // after that interrupt, while this turn is still stopping, continues the turn.
                let gen = f.gen;
                let s: Vec<(String, Vec<String>)> = std::mem::take(&mut f.steer)
                    .into_iter()
                    .filter(|(_, _, g)| *g == gen)
                    .map(|(t, p, _)| (t, p))
                    .collect();
                if s.is_empty() {
                    f.steer_open = false;
                }
                s
            };
            if steers.is_empty() {
                break r;
            }
            continued = true;
            let mut next = String::new();
            let mut next_images = Vec::new();
            for (t, paths) in steers {
                let t = crate::jsstr::trim(&t).to_string();
                if !t.is_empty() {
                    if !next.is_empty() {
                        next.push_str("\n\n");
                    }
                    next.push_str(&t);
                }
                match crate::misc::load_images(&paths, &cwd) {
                    Ok(i) => next_images.extend(i),
                    Err(e) => self.notice(e),
                }
            }
            text = next;
            images = next_images;
            display = None;
            display_kind = None;
            self.deny_pending();
            self.abort.store(false, Ordering::SeqCst);
            out.send(json!({"type": "steered", "text": text}));
        };
        match &r {
            // auto-started turns (goal, loop, autorun) are not answered by the user: no prediction
            Ok(m) => {
                *self.last_stop.lock().unwrap() = if auto {
                    String::new()
                } else {
                    m["stopReason"].as_str().unwrap_or("stop").to_string()
                }
            }
            Err(_) => *self.last_stop.lock().unwrap() = String::new(),
        }
        // The claimed background batch's receipt: recorded only when this turn succeeded and
        // was not interrupted. An error, a content block, an abort, a `?choice` question, a
        // budget pause or a hook-blocked prompt leaves every uid pending, to be offered again.
        let bg_interrupted = self.abort.load(Ordering::SeqCst)
            || matches!(&r, Ok(m) if m["stopReason"].as_str() == Some("aborted"));
        let result_text: String = match &r {
            Ok(m) => m["content"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            Err(_) => String::new(),
        };
        let turn_choice = !result_text.is_empty()
            && crate::markers::strip_choice_blocks(&result_text) != result_text;
        let budget_paused = {
            let lv = self.live.lock().unwrap();
            crate::budget::verdict_for_model(
                &lv.model,
                lv.total_cost_usd,
                crate::cost::cny_rate(),
                &lv.budget,
                lv.budget_ignored,
            ) == crate::budget::Verdict::Pause
        };
        let turn_failed = r.is_err()
            || matches!(
                &r,
                Ok(m) if matches!(
                    m["stopReason"].as_str(),
                    Some("aborted" | "content_filter" | "error" | "omit_images")
                )
            );
        let bg_ok = matches!(
            &r,
            Ok(m) if !matches!(m["stopReason"].as_str(), Some("aborted" | "content_filter" | "error" | "omit_images"))
                && !bg_interrupted
                && !turn_choice
                && !budget_paused
        );
        self.settle_background(agent, bg_ok);
        // A question, budget pause or failed turn must not bypass supervision or clear a
        // failed background item silently. Interrupts are respected and do not count as failures.
        self.note_goal_turn_outcome(turn_failed && !bg_interrupted, turn_choice, budget_paused);
        if cmd["reconcile"].is_array() && cmd["waitForOutcome"] == true {
            self.ok(cmd, json!({
                "started": true, "batch": cmd["reconcile"],
                "completed": bg_ok, "interrupted": bg_interrupted
            }));
        }
        if !auto {
            match r {
                Ok(msg) => {
                    let stop = msg["stopReason"].as_str().unwrap_or("stop").to_string();
                    let mut d = json!({"stopReason": stop});
                    if stop == "content_filter" {
                        d["blocked"] = json!(true);
                        d["text"] = json!(text);
                    }
                    self.ok(cmd, d);
                }
                Err(crate::agent::ModelError::Blocked { spec_id, detail }) => self.reply(cmd, false, Some(json!({"blocked": true, "text": text})), Some(format!("{spec_id} 的内容审查拒绝了这条提问（{detail}）。\n原文已移出后续上下文（会话文件仍保留，/find 可找回）；原句已放回输入框，改写后重发，或 /model 换一个模型。"))),
                Err(e) => self.fail(cmd, e.message()),
            }
        }
    }

    fn compact(&self, agent: &mut A, cmd: &Value) {
        match agent.compact("manual") {
            Ok(c) => self.ok(cmd, json!({"compacted": c, "contextMessages": self.st().message_count(), "contextTokens": self.token_estimate(), "contextWindow": self.window()})),
            Err(e) => self.fail(cmd, e.message()),
        }
    }
}

impl Serve {
    fn handoff(&self, agent: &mut A, cmd: &Value) {
        let what = if cmd["cmd"] == "takeover" {
            "takeover"
        } else {
            "handoff"
        };
        let full = what == "handoff" && cmd["full"] == json!(true);
        if self.flow.lock().unwrap().in_flight && !full {
            return self.fail(cmd, "a turn is running — interrupt it first");
        }
        let r = cmd["session"]
            .as_str()
            .map(crate::jsstr::trim)
            .unwrap_or("")
            .to_string();
        if r.is_empty() {
            return self.fail(cmd, format!("{what}: which session? (id or prefix)"));
        }
        if !full {
            self.flow.lock().unwrap().running_text = Some(format!("/{what}"));
        }
        let res = self.handoff_inner(agent, cmd, what, full, &r);
        if !full {
            self.flow.lock().unwrap().running_text = None;
        }
        match res {
            Ok(d) => self.ok(cmd, d),
            Err(e) => self.fail(cmd, e),
        }
    }

    fn handoff_inner(
        &self,
        agent: &mut A,
        cmd: &Value,
        what: &str,
        full: bool,
        r: &str,
    ) -> Result<Value, String> {
        let other = resolve_session_id(r)?;
        let me = self.st().id.clone();
        if other == me {
            return Err(format!("{what}: that is the current session"));
        }
        let note = cmd["note"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(String::from);
        let wake = Some(cmd["run"] == json!(true));
        if full {
            let msgs: Vec<crate::types::Message> = self
                .st()
                .messages()
                .into_iter()
                .filter_map(|m| serde_json::from_value(m).ok())
                .collect();
            let body = crate::collab::full_transcript(&msgs, crate::collab::FULL_COPY_TOKENS);
            if body.is_empty() {
                return Err("handoff: nothing to copy yet".into());
            }
            let t = match &note {
                Some(n) => format!("Note from the sender: {n}\n\n{body}"),
                None => body,
            };
            let q = crate::collab::queue_handoff(&other, &me, &t, Some("copy"), wake, Some(0))
                .map_err(|e| e.to_string())?;
            return Ok(
                json!({"target": other, "full": true, "chars": crate::jsstr::len16(&t), "queueId": q, "targetLive": holder_pid(&other)}),
            );
        }
        if what == "handoff" {
            let msgs = self.st().messages();
            let brief = agent
                .handoff_brief(&msgs, note.as_deref())
                .map_err(|e| e.message())?;
            if brief.is_empty() {
                return Err("handoff: nothing to hand over yet".into());
            }
            let q = crate::collab::queue_handoff(&other, &me, &brief, None, wake, Some(0))
                .map_err(|e| e.to_string())?;
            return Ok(
                json!({"target": other, "brief": brief, "queueId": q, "targetLive": holder_pid(&other)}),
            );
        }
        let source = SessionStore::open(&sessions_dir(), &other).map_err(|e| e.to_string())?;
        let brief = agent
            .handoff_brief(&source.messages(), note.as_deref())
            .map_err(|e| e.message())?;
        if brief.is_empty() {
            return Err("takeover: that session has nothing to take over".into());
        }
        let _ = self
            .st()
            .add_handoff(&other, &brief, "takeover", None, None);
        Ok(json!({"from": other, "brief": brief, "sourceLive": holder_pid(&other)}))
    }
}

impl Serve {
    /// The serial lane: prompts and what asks the model about the context.
    fn handle_queued(self: &Arc<Self>, agent: &mut A, cmd: &Value) {
        match cmd["cmd"].as_str().unwrap_or("") {
            "prompt" => self.prompt(agent, cmd),
            "compact" => self.compact(agent, cmd),
            "handoff" | "share" | "takeover" => self.handoff(agent, cmd),
            n if self.ask_cmds(agent, cmd, n) => {}
            other => {
                // non-prompt queued commands are a safe write-back moment too (never mid-turn)
                self.check_subtasks_later();
                self.handle_immediate(cmd, other)
            }
        }
    }

    /// checkSubtasks() fire-and-forget: hooks and registry reads stay off the calling lane.
    fn check_subtasks_later(self: &Arc<Self>) {
        let sv = self.clone();
        std::thread::spawn(move || sv.check_subtasks());
    }

    /// The immediate lane: state reads and writes that never touch the running context.
    fn handle_immediate(self: &Arc<Self>, cmd: &Value, name: &str) {
        match name {
            "status" => self.status(cmd),
            "models" => self.models(cmd),
            "sessions" => self.sessions(cmd),
            "history" => self.history(cmd),
            "set_effort" => self.set_effort(cmd),
            "send" => self.send(cmd),
            "fork" => self.fork(cmd),
            "branch" => self.branch(cmd),
            "hygiene" => self.hygiene(cmd),
            "hygiene_snooze" => self.hygiene_snooze(cmd),
            "rewind" | "undo" | "redo" | "timeline" => self.time_travel(cmd),
            "cut_context" => self.cut_context(cmd),
            "version" => self.version(cmd),
            "usage" | "stats" | "insights" => self.usage(cmd),
            "set_mode" => {
                let m = cmd["mode"].as_str().unwrap_or("");
                if !["confirm", "ask", "auto", "readonly"].contains(&m) {
                    return self.fail(
                        cmd,
                        format!(
                            "bad mode \"{}\" (confirm|ask|auto|readonly)",
                            cmds::js_field(cmd, "mode")
                        ),
                    );
                }
                self.perm.lock().unwrap().mode = m.to_string();
                self.ok(cmd, json!({"mode": m}));
            }
            other => {
                if !(self.misc_queued(cmd, other)
                    || self.task_cmds(cmd, other)
                    || background::background_cmds(self, cmd, other)
                    || self.tool_cmds(cmd, other)
                    || self.more_cmds(cmd, other)
                    || self.session_cmds(cmd, other)
                    || self.manager_cmds(cmd, other)
                    || self.setting(cmd, other)
                    || self.config_cmds(cmd, other)
                    || self.dir_cmds(cmd, other)
                    || self.misc_settings(cmd, other)
                    || self.model_cmds(cmd, other))
                {
                    self.fail(cmd, format!("unknown command \"{other}\""))
                }
            }
        }
    }
}

const IMMEDIATE: &[&str] = &[
    "set_mode",
    "discuss",
    "set_plan",
    "set_effort",
    "status",
    "timeline",
    "context",
    "budget",
    "cache",
    "queue",
    "goal",
    "loop",
    "models",
    "set_model",
    "agents_show",
    "agents_set",
    "set_language",
    "set_theme",
    "set_mouse",
    "set_bubble",
    "set_animations",
    "set_ascii",
    "set_clipboard",
    "set_statusline",
    "set_autocompact",
    "set_nvim_viewer",
    "set_snapshot_ask",
    "autorun",
    "flow",
    "set_bubble_fill",
    "hygiene",
    "hygiene_set",
    "hygiene_close_all",
    "hygiene_open_all",
    "hygiene_days",
    "hygiene_snooze",
    "cleanup_plan",
    "cleanup_run",
    "config_show",
    "trust_status",
    "set_trust",
    "permissions_list",
    "permissions_add",
    "permissions_remove",
    "import",
    "cd",
    "pwd",
    "cwds",
    "add_dir",
    "bg",
    "subtask",
    "tasks",
    "stop_task",
    "worktree_create",
    "worktree_list",
    "worktree_merge",
    "worktree_remove",
    "background_list",
    "background_show",
    "background_mark_read",
    "background_stop",
    "sessions",
    "session_preview",
    "session_resolve",
    "session_rename",
    "session_alias",
    "find",
    "transcript",
    "export",
    "rename",
    "handoff_list",
    "handoff_cancel",
    "send",
    "diff",
    "snapshot",
    "history",
    "version",
    "usage",
    "stats",
    "insights",
    "doctor",
    "debug_zip",
    "init",
    "memory",
    "remember",
    "skills",
    "preset_save",
    "preset_list",
    "preset_get",
    "someday",
    "login",
    "logout",
    "mcp_list",
    "mcp_add",
    "plugins_list",
    "git_state",
    "git_commit",
    "git_push",
    "shell",
];

fn run_serve(
    sv: Arc<Serve>,
    args: Args,
    config: Value,
    mcp: Shared<Vec<crate::host::McpTool>>,
    moved_from: Option<String>,
    model_note: Option<String>,
    lock_file: std::path::PathBuf,
) -> i32 {
    let project_dir = sv
        .project
        .as_ref()
        .and_then(|p| p["root"].as_str().map(String::from));
    // Live Background Center transitions reach the UI in real time as typed `background`
    // frames. Registration happens once, at serve start, and fires only on live transitions:
    // a restart replays nothing for old history (the book is cache-only at startup, and only
    // a live spawn or exit is an event). The finished frame is this listener's, exactly once,
    // and the TUI turns it into the one chat notice for a shell process; the ✓/✗ notice is
    // never a second message from the 2s poll.
    crate::processes::on_start({
        let out = sv.out.clone();
        let weak = Arc::downgrade(&sv);
        Arc::new(move |p: &crate::processes::BgProcess| {
            if let Some(sv) = weak.upgrade() {
                sv.supervise_process_start(p);
            }
            let item = crate::background::process_item(p);
            out.send(crate::background::background_frame("started", &item));
        })
    });
    crate::processes::on_finish({
        let out = sv.out.clone();
        let coordination = sv.background.coordination.clone();
        let weak = Arc::downgrade(&sv);
        Arc::new(move |p: &crate::processes::BgProcess| {
            if let Some(sv) = weak.upgrade() {
                sv.supervise_process_finish(p);
            }
            let item = crate::background::finished_process_item(p);
            // a live finish settles its unread marker in persisted coordination (the source of
            // truth for list/show replies and restarts) before the frame goes out: only a
            // failure or an unhandled `notify` completion is unread, and the frame's item
            // carries that same answer so the TUI cache agrees without a second rule
            let item = {
                let mut co = coordination.lock().unwrap_or_else(|p| p.into_inner());
                crate::background::mark_finished(&mut co, item)
            };
            out.send(crate::background::background_frame("finished", &item));
        })
    });
    sv.perm.lock().unwrap().ask = Some(sv.ask_fn());
    let max_turns = crate::host::resolve_max_turns(args.max_tool_rounds, &config);
    let sub = {
        let svc = sv.clone();
        Arc::new(crate::host::SubCtx {
            cfg: config.clone(),
            perm: sv.perm.clone(),
            live: sv.live.clone(),
            store: sv.store.clone(),
            inbox: sv.inbox.clone(),
            mcp: mcp.clone(),
            project_dir: project_dir.clone(),
            seq: Default::default(),
            running: Default::default(),
            emit: Arc::new(move |name: &str, p: Value| svc.on_task_event(name, p)),
            max_turns,
            workers: sv.background.workers.clone(),
            child_env: Default::default(),
        })
    };
    let tools = crate::host::Toolset {
        mcp: mcp.clone(),
        sub_agents: config["subAgents"].as_array().cloned().unwrap_or_default(),
        task: Some(crate::host::task_runner(sub)),
        ask_secret: Some(sv.ask_secret_fn()),
        readonly: false,
        child_env: Default::default(),
    };
    let mut bus = HostBus::new(
        &config,
        sv.perm.clone(),
        sv.live.clone(),
        sv.inbox.clone(),
        sv.store.clone(),
        project_dir,
        None,
    );
    bus.listeners.push(sv.frames_listener());
    bus.abort = Some(sv.abort.clone());
    {
        let svd = sv.clone();
        bus.on_diagnostics = Some(Arc::new(move |d: Value| {
            let mut f = json!({"type": "diagnostics"});
            for (k, v) in d.as_object().unwrap() {
                f[k] = v.clone();
            }
            svd.out.send(f);
        }));
    }
    let model = sv.model();
    let cwd = sv.cwd();
    let bus = crate::host::SharedBus(Arc::new(Mutex::new(bus)));
    *sv.bus.lock().unwrap() = Some(bus.clone());
    let mut agent: A = Agent::new(
        sv.store.clone(),
        HttpModel,
        tools,
        bus,
        ServeLiveContext {
            inner: LiveContext,
            serve: sv.clone(),
        },
        model,
        &cwd,
    );
    agent.live = sv.live.clone();
    // P1-2: batch small lookups automatically in a read-only session. The mode is the live one
    // (a `/mode readonly` mid-session counts), read here and refreshed on each prompt below.
    agent.readonly = sv.perm.lock().unwrap().mode == "readonly";
    let level = sv.st().flow_level();
    sv.live.lock().unwrap().flow = level;
    // a resumed discussion is still a discussion, and the mode it goes back to is in the log
    if sv.st().discuss_on() {
        sv.live.lock().unwrap().discuss = true;
        let before = sv.st().discuss_mode_before();
        // both ends of the borrowed route come back from the log, so a restart in the middle
        // of a discussion keeps talking on the same model and still knows where to return
        let route = sv.st().discuss_route();
        if let Some(r) = &route {
            sv.live.lock().unwrap().discuss_route = Some(r.clone());
        }
        let mut perm = sv.perm.lock().unwrap();
        perm.mode = "readonly".into();
        sv.live.lock().unwrap().discuss_before = before;
        // the selector as recorded (an id or a group) is what the discussion runs on again; a
        // group keeps its whole chain, and a model that has gone is simply left alone
        if let Some(sel) = sv.st().discuss_model() {
            let models = crate::config::load_models();
            let groups = sv.effective().0["groups"].clone();
            if let Ok(chain) = crate::config::model_chain(&json!(sel), &models, &groups) {
                let mut live = sv.live.lock().unwrap();
                live.model = chain[0].clone();
                live.chain = chain;
                live.group = if sel.contains('/') { None } else { Some(sel.clone()) };
            }
        }
    }
    agent.inbox = sv.inbox.clone();
    agent.abort = sv.abort.clone();
    agent.max_turns = max_turns;
    if let Some(r) = config["retries"].as_f64() {
        agent.retries = Some(r.floor().clamp(0.0, crate::modelutil::MAX_RETRIES as f64));
    }
    agent.wait_guard = crate::waitguard::WaitGuard::from_config(&config);
    let schemas = crate::agent::ToolExec::schemas(&agent.tools);
    sv.startup(&schemas, &config, moved_from, model_note);
    sv.clone().background_refresh();
    sv.clone().idle_poll();
    let (tx, rx) = mpsc::channel::<Job>();
    *sv.jobs.lock().unwrap() = Some(tx.clone());
    *sv.me.lock().unwrap() = Arc::downgrade(&sv);
    // a polite kill (not the UI's SIGKILL fallback) still lets SessionEnd hooks run
    #[cfg(unix)]
    {
        let (sv2, tx2) = (sv.clone(), tx.clone());
        signal::sigterm(move || {
            // unwind a running turn and drop what is queued; the goal file stays as it is
            sv2.abort.store(true, Ordering::SeqCst);
            sv2.deny_pending();
            {
                let mut f = sv2.flow.lock().unwrap();
                f.queued.clear();
                f.gen += 1;
            }
            sv2.stop_loop();
            let _ = tx2.send(Job::End("sigterm".into(), None, None));
        });
    }
    let svw = sv.clone();
    let svc = sv.clone();
    let cleanup = move || {
        crate::session_lock::release_session_lock(&svc.st().id);
        release_cwd_lock(&lock_file);
        // nothing started by this session's bash background calls may outlive it
        crate::processes::stop_all(crate::processes::STOP_ALL_GRACE_MS);
        for t in mcp.lock().unwrap().iter() {
            t.server.stop();
        }
    };
    let worker = std::thread::spawn(move || {
        for job in rx {
            match job {
                Job::Cmd(cmd, gen, was_queued) => {
                    if was_queued && gen != svw.flow.lock().unwrap().gen {
                        // an interrupted-away queued prompt: whatever it claimed (if anything)
                        // never ran — drop the claim unmarked so its uids stay pending
                        svw.settle_background(&mut agent, false);
                        if !cmd["id"].is_null() {
                            svw.out.send(json!({"type": "result", "id": cmd["id"], "ok": false, "error": "interrupted (dropped from queue)"}));
                        }
                        // retire this queue slot too, or the stale retirement wedges the flow
                        let idle = svw.advance_prompt_queue();
                        if idle {
                            svw.pump_auto();
                        }
                        continue;
                    }
                    // A background reconcile whose claim was settled before it started (a
                    // user-turn race the reader lane resolved): the batch already rode that
                    // turn, so no second turn starts here.
                    if cmd["reconcile"].is_array()
                        && svw.background.claimed.lock().unwrap_or_else(|p| p.into_inner()).is_none()
                    {
                        let uids = cmd["reconcile"]
                            .as_array()
                            .map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect::<Vec<_>>())
                            .unwrap_or_default();
                        svw.ok(&cmd, json!({"started": false, "reason": "busy", "batch": uids}));
                        continue;
                    }
                    if cmd["cmd"].as_str() == Some("prompt") {
                        // replay: a reconcile replay re-derives its own batch (`only` = its uids,
                        // already claimed); an ordinary prompt re-claims when its claim was
                        // settled or taken meanwhile (the same idempotent claim `prompt_body` makes)
                        let only: Option<Vec<String>> = cmd["reconcile"]
                            .as_array()
                            .map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect());
                        let is_reconcile = cmd["reconcile"].is_array();
                        let _ = svw.claim_background(only.as_deref(), is_reconcile);
                    }
                    // A turn starts with a clean abort flag — unless an interrupt landed since
                    // the command was dispatched (it bumped flow.gen on the reader lane): then
                    // the flag stays and the turn unwinds at once. The agent no longer clears
                    // the flag itself, so a Ctrl+C between dispatch and start is never erased.
                    if svw.flow.lock().unwrap().gen == gen {
                        svw.abort.store(false, Ordering::SeqCst);
                    }
                    svw.handle_queued(&mut agent, &cmd);
                    // nothing of this turn is running any more: the next one must not inherit it
                    svw.abort.store(false, Ordering::SeqCst);
                }
                Job::Notify(tx) => {
                    let _ = tx.send(());
                }
                Job::Warm => svw.warm(&mut agent),
                Job::Predict => svw.predict(),
                Job::End(reason, id, discard) => {
                    // P0-3: the session's bill, so a long session ends by saying what it cost
                    // rather than leaving the number to the provider's statement. Only when
                    // something was actually spent, and never for an unpriced model (a confident
                    // ¥0.00 would be a lie).
                    if crate::cost::priced(&agent.model()) {
                        let bill = agent.bill();
                        if bill.total_usd > 0.0 {
                            let zh = crate::serve::interface_language(
                                config["language"].as_str().unwrap_or("auto"),
                            ) == "zh";
                            svw.out.send(json!({"type": "notice", "text": crate::budget::summary(
                                zh,
                                bill.calls,
                                bill.usage,
                                crate::cost::usd_to_cny(bill.total_usd, crate::cost::cny_rate()),
                                &bill.priciest,
                            )}));
                        }
                    }
                    agent.end(&reason);
                    cleanup();
                    // `/exit --discard` / `/exit --purge`: the session is closed and its lock
                    // released, so the file can be trashed or deleted now
                    if let Some(fate) = discard {
                        let sid = svw.st().id.clone();
                        let dir = sessions_dir();
                        let done = if fate == "purge" {
                            crate::session_index::purge_sessions(&dir, std::slice::from_ref(&sid))
                                .map(|_| remove_session_sidecars(&sid))
                        } else {
                            crate::session_index::trash(&dir, std::slice::from_ref(&sid)).map(|_| ())
                        };
                        if let Err(e) = done {
                            svw.out.send(json!({"type": "error", "message": format!("session {fate}: {e}")}));
                        }
                    }
                    if let Some(id) = id {
                        svw.out
                            .send(json!({"type": "result", "id": id, "ok": true, "data": {}}));
                    }
                    std::process::exit(0);
                }
            }
        }
    });
    sv.warming_thread();
    sv.read_loop(&tx);
    sv.warming.lock().unwrap().closing = true;
    sv.stop_loop();
    let _ = tx.send(Job::End("eof".into(), None, None));
    let _ = worker.join();
    0
}

impl Serve {
    fn startup(
        &self,
        schemas: &[Value],
        cfg: &Value,
        moved_from: Option<String>,
        model_note: Option<String>,
    ) {
        self.merge_inbox();
        self.receive_mail();
        self.adopt_goal_file(false);
        self.hello(schemas, cfg);
        if let Some(text) = model_note {
            self.notice(text);
        }
        if let Some((zh, en)) = crate::gateways::hub_key_notice() {
            self.notice(self.ui(&zh, &en));
        }
        let idle: Vec<Value> = self
            .hygiene_items()
            .into_iter()
            .filter(|i| i["stale"] == json!(true))
            .collect();
        if !idle.is_empty() && cfg["hygieneSnooze"] != json!(true) {
            let tok: u64 = idle.iter().map(|i| i["tokens"].as_u64().unwrap_or(0)).sum();
            let (n, d) = (idle.len(), jsnum(*self.hygiene_days.lock().unwrap()));
            self.notice(self.ui(&format!("🧹 {n} 项技能/MCP 已 ≥{d} 天未使用，约 {tok} token 随每次请求携带 · /hygiene 查看或一键关闭"), &format!("🧹 {n} skill(s)/MCP unused for ≥{d} days, ~{tok} tokens riding every request · /hygiene to review or close them")));
        }
        let rescued = std::env::var("TANGO_LAUNCH_NOTICE")
            .ok()
            .filter(|s| !s.is_empty());
        std::env::remove_var("TANGO_LAUNCH_NOTICE");
        let cwd = self.cwd();
        if rescued.is_some() || moved_from.is_some() {
            let mut what: Vec<String> = Vec::new();
            what.extend(rescued.clone());
            if let Some(m) = &moved_from {
                what.push(self.ui(
                    &format!("会话目录 {m} 已不存在"),
                    &format!("the session directory {m} no longer exists"),
                ));
            }
            let what = what.join(&self.ui("；", "; "));
            let here = std::fs::canonicalize(&cwd)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let pcwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tail = if moved_from.is_some() || here == pcwd {
                self.ui(
                    &format!("— 本次改用 {cwd}；/cd <目录> 可切换"),
                    &format!("— using {cwd} this run; switch with /cd <dir>"),
                )
            } else {
                self.ui(
                    &format!("— 会话仍在 {cwd} 里运行，不受影响"),
                    &format!("— the session still runs in {cwd}, unaffected"),
                )
            };
            self.notice(format!(
                "⚠ {} {tail}",
                what.strip_prefix("⚠ ").unwrap_or(&what)
            ));
        }
        if std::path::Path::new(&cwd).exists() {
            crate::misc::remember_cwd(&cwd);
        } else {
            self.out
                .send(json!({"type": "cwd_missing", "cwd": cwd, "dirs": cwd_choices()}));
        }
        for s in &self.sources {
            if let Some(e) = s["error"].as_str() {
                let p = s["path"].as_str().unwrap_or("");
                self.notice(self.ui(
                    &format!("⚠ 配置文件已跳过：{p}（{e}）"),
                    &format!("⚠ Config file skipped: {p} ({e})"),
                ));
            }
        }
        if let Some(p) = &self.project {
            if p["needsTrust"] == json!(true) {
                let files: Vec<Value> = self
                    .sources
                    .iter()
                    .filter(|x| {
                        x["scope"] != "global"
                            && x["ignored"]
                                .as_array()
                                .map(|a| a.iter().any(|i| i["why"] == "untrusted"))
                                .unwrap_or(false)
                    })
                    .map(|x| x["path"].clone())
                    .collect();
                self.out.send(json!({"type": "trust_request", "root": p["localRoot"], "keys": p["gated"], "files": files}));
            }
        }
    }
}

impl Serve {
    fn background_refresh(self: Arc<Self>) {
        std::thread::spawn(move || {
            crate::remote_presets::check_gateway_models(
                &crate::config::load_models(),
                now_ms() as f64,
            );
        });
    }

    /// The 2s idle poll: /send mail and queued briefs land while no turn runs, and every ~20s
    /// the scheduler tick starts the due tasks if no other tango is already on them.
    fn idle_poll(self: Arc<Self>) {
        std::thread::spawn(move || {
            let mut ticks = 0u32;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(2000));
                if !self.flow.lock().unwrap().in_flight {
                    self.adopt_goal_file(true);
                    self.receive_mail();
                    self.merge_inbox();
                }
                // Reap owned temporary resources and advance bounded goal recovery at a safe
                // idle boundary every 2s.
                let idle = {
                    let f = self.flow.lock().unwrap();
                    !f.in_flight && f.queued.is_empty()
                };
                if idle {
                    crate::processes::reap_idle_resources(now_ms());
                }
                self.supervisor_tick();
                self.check_subtasks();
                ticks += 1;
                if ticks >= 10 {
                    ticks = 0;
                    crate::scheduler::tick();
                }
            }
        });
    }

    fn on_task_event(&self, name: &str, p: Value) {
        match name {
            // a typed Background Center transition frame (built by
            // `background::background_frame`, from the process listeners and the task runner):
            // a live finished frame settles its unread marker in persisted coordination here
            // too (the emitter may be the task runner rather than a process listener) — only
            // a failure or an unhandled `notify` completion becomes unread — and the forwarded
            // frame carries the same `unread` the coordination file now holds
            "background" => {
                if p["event"] == "finished" {
                    if let Ok(item) = serde_json::from_value::<crate::background::BgWorkItem>(
                        p["item"].clone(),
                    ) {
                        let item = self.background.note_finished(item);
                        let mut f = p;
                        f["item"]["unread"] = json!(item.unread);
                        self.out.send(f);
                        return;
                    }
                }
                self.out.send(p)
            }
            "task_progress" => {
                let mut f = json!({"type": "task_progress"});
                for (k, v) in p.as_object().unwrap() {
                    f[k] = v.clone();
                }
                self.out.send(f);
            }
            "task_done" => {
                {
                    // Every task_done (foreground included) is the child's one accounting
                    // moment: it is charged here and never again. A timed-out wait's record
                    // carries zero usage, so adding it adds nothing.
                    let mut s = self.stats.lock().unwrap();
                    s.cost += p["costUsd"].as_f64().unwrap_or(0.0);
                    s.input += p["usage"]["input"].as_u64().unwrap_or(0);
                    s.output += p["usage"]["output"].as_u64().unwrap_or(0);
                    s.cache_read += p["usage"]["cacheRead"].as_u64().unwrap_or(0);
                    for (i, key) in ["input", "output", "cacheRead", "cacheWrite"].iter().enumerate() {
                        s.sub_usage[i] += p["usage"][*key].as_u64().unwrap_or(0);
                    }
                    s.sub_cost += p["costUsd"].as_f64().unwrap_or(0.0);
                }
                if p["background"] != json!(true) {
                    return;
                }
                let busy = self.inbox.lock().unwrap().is_busy();
                let tail = if busy {
                    self.ui("报告已交给模型", "report handed to the model")
                } else {
                    self.ui(
                        "报告已写入会话，下一条消息时模型会读到",
                        "report written to the session; the model reads it with the next message",
                    )
                };
                let (a, id, desc, ok, sid, m) = (
                    p["agent"].as_str().unwrap_or(""),
                    p["id"].as_str().unwrap_or(""),
                    p["description"].as_str().unwrap_or(""),
                    p["ok"] == json!(true),
                    short_id(p["sessionId"].as_str().unwrap_or("")),
                    p["model"].as_str().unwrap_or(""),
                );
                let on = if m.is_empty() {
                    String::new()
                } else {
                    self.ui(&format!(" · 模型 {m}"), &format!(" · on {m}"))
                };
                self.notice(self.ui(
                    &format!("⑂ 后台 {a} {id}「{desc}」{}{on} · {tail} · /resume {sid} 看全程", if ok { "完成" } else { "失败" }),
                    &format!("⑂ background {a} {id} \"{desc}\" {}{on} · {tail} · /resume {sid} for the full run", if ok { "done" } else { "failed" }),
                ));
            }
            _ => {}
        }
    }
}

/// TANGO_PLAN values that mean `/plan on`; everything else is off.
fn plan_env_on(raw: Option<&str>) -> bool {
    raw.map(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
    .unwrap_or(false)
}

impl Serve {
    /// stdin → the two lanes, until EOF.
    fn read_loop(self: &Arc<Self>, tx: &mpsc::Sender<Job>) {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let line = crate::jsstr::trim(&line).to_string();
            if line.is_empty() {
                continue;
            }
            let cmd: Value = match serde_json::from_str::<Value>(&line) {
                Ok(v) if v.is_object() => v,
                _ => {
                    self.out.send(json!({"type": "error", "message": format!("not JSON: {}", crate::jsstr::take16(&line, 120))}));
                    continue;
                }
            };
            self.dispatch(cmd, tx);
        }
    }

    fn interrupt(&self) {
        self.deny_pending();
        {
            let mut f = self.flow.lock().unwrap();
            f.queued.clear();
            f.gen += 1;
        }
        // the goal stays: an interrupt stops this round (and its auto-continuation), not the
        // goal — /goal off is how a goal ends. Automatic failure recovery stays off until the
        // next explicit user prompt or /goal resume.
        self.mark_goal_interrupted();
        self.stop_loop();
        self.abort.store(true, Ordering::SeqCst);
    }

    pub(super) fn dispatch(self: &Arc<Self>, cmd: Value, tx: &mpsc::Sender<Job>) {
        let name = cmd["cmd"].as_str().unwrap_or("").to_string();
        match name.as_str() {
            "supplement" => {
                let text = cmd["text"].as_str().unwrap_or("").to_string();
                let paths: Vec<String> = cmd["images"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| v.as_str().unwrap_or("").to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                if crate::jsstr::trim(&text).is_empty() && paths.is_empty() {
                    return self
                        .out
                        .send(json!({"type": "error", "message": "supplement: empty text"}));
                }
                if !self.flow.lock().unwrap().in_flight {
                    return self.out.send(json!({"type": "error", "message": "当前没有进行中的回合 — 直接发新提问即可"}));
                }
                let images = if paths.is_empty() {
                    Ok(vec![])
                } else {
                    crate::misc::load_images(&paths, &self.cwd())
                };
                match images {
                    Ok(i) => crate::agent::supplement(&self.inbox, &text, i),
                    Err(e) => self.out.send(json!({"type": "error", "message": e})),
                }
            }
            "shutdown" => {
                self.interrupt();
                let reason = cmd["reason"].as_str().unwrap_or("exit").to_string();
                let id = cmd.get("id").filter(|v| !v.is_null()).cloned();
                // `discard`: what happens to this session's file once it is closed —
                // "trash" moves it to the recycle bin, "purge" deletes it (anything else: keep)
                let discard = cmd["discard"]
                    .as_str()
                    .filter(|d| matches!(*d, "trash" | "purge"))
                    .map(String::from);
                let _ = tx.send(Job::End(reason, id, discard));
            }
            "interrupt" => {
                self.interrupt();
                self.persist_goal();
            }
            "steer" => {
                // Steer: the running model call stops now. The turn stays, and these words
                // are the next user message.
                let text = cmd["text"].as_str().unwrap_or("").to_string();
                let paths: Vec<String> = cmd["images"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                if crate::jsstr::trim(&text).is_empty() && paths.is_empty() {
                    return self.fail(&cmd, "steer: empty text");
                }
                let taken = {
                    let mut f = self.flow.lock().unwrap();
                    if f.steer_open {
                        let gen = f.gen;
                        f.steer.push((text, paths, gen));
                    }
                    f.steer_open
                };
                if !taken {
                    // nothing to steer (the turn just ended, or it is not a user prompt):
                    // the client sends the words as a prompt of their own
                    return self.ok(&cmd, json!({"steered": false}));
                }
                self.deny_pending();
                self.abort.store(true, Ordering::SeqCst);
                self.ok(&cmd, json!({"steered": true}));
            }
            "background_reconcile" => {
                // The model channel's Background Center request: never immediate (not in
                // IMMEDIATE). `uids` (an array) restricts the batch; absent = every eligible
                // continue completion. `background_reconcile` replies itself and enqueues the
                // single prompt job when it starts one.
                let only: Option<Vec<String>> = match &cmd["uids"] {
                    Value::Array(a) => Some(
                        a.iter()
                            .filter_map(|v| v.as_str().filter(|s| !s.is_empty()).map(String::from))
                            .collect(),
                    ),
                    _ if cmd["uids"].is_null() => None,
                    _ => {
                        return self.fail(&cmd, "background_reconcile: uids must be an array of uid strings");
                    }
                };
                let _ = self.background_reconcile(&cmd, only);
            }
            "editlast" => {
                // one-key "edit my last prompt": interrupt the running turn (wait for the abort to
                // settle so the rewind lands clean), rewind to before the turn, and return its
                // original text verbatim for the client to preload. Off the reader thread: the wait
                // can take seconds, and other commands keep flowing meanwhile.
                let sv = self.clone();
                std::thread::spawn(move || {
                    let _serial = sv.edit_last.lock().unwrap_or_else(|p| p.into_inner());
                    if sv.flow.lock().unwrap().in_flight {
                        sv.deny_pending();
                        {
                            let mut f = sv.flow.lock().unwrap();
                            f.queued.clear();
                            f.gen += 1;
                        }
                        sv.abort.store(true, Ordering::SeqCst);
                        for _ in 0..100 {
                            if !sv.flow.lock().unwrap().in_flight {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                    }
                    if sv.flow.lock().unwrap().in_flight {
                        return sv.fail(&cmd, sv.ui("回合还在运行 — 先中断它", "a turn is still running — interrupt it first"));
                    }
                    let list = sv.turns();
                    let last = editlast_target(&list, &cmd["entryIndex"], sv.last_visible_turn(&list));
                    if last < 0 {
                        return sv.fail(&cmd, "editlast: no turn to edit");
                    }
                    let prompt = editlast_prompt(&sv.st().entries()[list[last as usize].entry_index]);
                    match sv.rewind_to_turn(last as usize) {
                        Err(e) => sv.fail(&cmd, e),
                        Ok(d) => {
                            let mut d = d;
                            d["prompt"] = json!(prompt);
                            sv.ok(&cmd, d);
                        }
                    }
                });
            }
            "permission" => {
                let req = cmd["request"]
                    .as_f64()
                    .map(|n| n as u64)
                    .or_else(|| cmd["request"].as_str().and_then(|s| s.parse().ok()));
                if let Some(tx) = req.and_then(|r| self.pending.lock().unwrap().remove(&r)) {
                    let allow = match &cmd["allow"] {
                        Value::Bool(b) => *b,
                        Value::Null => false,
                        Value::Number(n) => n.as_f64() != Some(0.0),
                        Value::String(s) => !s.is_empty(),
                        _ => true,
                    };
                    let _ = tx.send(allow);
                }
            }
            "secret_answer" => {
                let req = cmd["request"]
                    .as_f64()
                    .map(|n| n as u64)
                    .or_else(|| cmd["request"].as_str().and_then(|s| s.parse().ok()));
                if let Some(tx) = req.and_then(|r| self.secret_pending.lock().unwrap().remove(&r)) {
                    let value = cmd["value"]
                        .as_str()
                        .filter(|v| !v.trim().is_empty())
                        .map(String::from);
                    let _ = tx.send(value);
                }
            }
            n if IMMEDIATE.contains(&n) => {
                self.handle_immediate(&cmd, n);
                self.check_subtasks_later();
            }
            n if [
                "rewind",
                "undo",
                "redo",
                "fork",
                "branch",
                "tree",
                "find",
                "export",
                "transcript",
                "rename",
                "cut_context",
            ]
            .contains(&n) =>
            {
                self.handle_immediate(&cmd, n);
            }
            _ => {
                let mut was_queued = false;
                // Queueing a later prompt must not release the running worker's claim.
                let mut f = self.flow.lock().unwrap();
                if name == "prompt" {
                    let text = cmd["text"].as_str().unwrap_or("").to_string();
                    let has = !crate::jsstr::trim(&text).is_empty()
                        || cmd["images"]
                            .as_array()
                            .map(|a| !a.is_empty())
                            .unwrap_or(false);
                    if f.in_flight && has {
                        f.queued.push((text, now_ms()));
                        was_queued = true;
                    } else if has {
                        f.in_flight = true;
                        f.running_text = Some(text);
                    }
                }
                let gen = f.gen;
                let _ = tx.send(Job::Cmd(cmd, gen, was_queued));
            }
        }
    }
}

#[path = "serve_ask.rs"]
mod ask;
#[path = "serve_background.rs"]
mod background;
#[path = "serve_cmds.rs"]
mod cmds;
#[path = "serve_more.rs"]
mod more;
#[path = "serve_manager.rs"]
mod manager;
#[path = "serve_sessions.rs"]
mod sessions_cmds;
#[path = "serve_tasks.rs"]
mod tasks;
#[path = "serve_tools.rs"]
mod tools2;

/// SIGTERM → a worker job (handlers may only write to a pipe).
#[cfg(unix)]
mod signal {
    use std::sync::atomic::{AtomicI32, Ordering};
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn on_term(_: libc::c_int) {
        let fd = WRITE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            unsafe {
                libc::write(fd, b"x".as_ptr() as *const libc::c_void, 1);
            }
        }
    }
    pub(super) fn sigterm(mut then: impl FnMut() + Send + 'static) {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        WRITE_FD.store(fds[1], Ordering::SeqCst);
        unsafe {
            libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        }
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            if unsafe { libc::read(fds[0], b.as_mut_ptr() as *mut libc::c_void, 1) } > 0 {
                then();
            }
        });
    }
}
#[path = "serve_predict.rs"]
mod predict;

#[cfg(test)]
mod plan_env_tests {
    use super::plan_env_on;

    #[test]
    fn restart_plan_flag_reads_truthy_values_only() {
        for v in ["1", "on", "ON", " true ", "yes"] {
            assert!(plan_env_on(Some(v)), "{v:?} keeps plan on");
        }
        for v in ["", "0", "off", "false", "no", "garbage"] {
            assert!(!plan_env_on(Some(v)), "{v:?} is plan off");
        }
        assert!(!plan_env_on(None));
    }
}
