//! JSON-line driver for tool parity (parity/leaf-tools.mjs).
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use tango_core::tools;

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let cwd = req["cwd"].as_str().unwrap_or(".");
        let i = &req["input"];
        let s = |k: &str| i[k].as_str().unwrap_or("").to_string();
        let v = match req["tool"].as_str().unwrap_or("") {
            "read" => tools::read_tool(cwd, &s("path"), i["offset"].as_u64().unwrap_or(1) as usize, i["limit"].as_u64().unwrap_or(2000) as usize),
            "write" => tools::write_tool(cwd, &s("path"), &s("content")),
            "edit" => tools::edit_tool(cwd, &s("path"), &s("old"), &s("new")),
            "grep" => tools::grep_tool(cwd, &s("pattern"), i["path"].as_str().unwrap_or("."), i["glob"].as_str(), i["ignoreCase"].as_bool().unwrap_or(false), i["limit"].as_u64().unwrap_or(200) as usize),
            "find" => tools::find_tool(cwd, &s("pattern"), i["path"].as_str().unwrap_or("."), i["limit"].as_u64().unwrap_or(500) as usize),
            "ls" => tools::ls_tool(cwd, i["path"].as_str().unwrap_or(".")),
            "bash" => tools::bash_tool(cwd, &s("command"), i["timeout"].as_f64().unwrap_or(120.0)),
            "diff" => tools::diff_tool(cwd, &i["paths"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<String>>()).unwrap_or_default(), i["staged"].as_bool().unwrap_or(false)),
            "process_start" => match tango_core::processes::start_process(&s("command"), cwd) {
                Ok(id) => json!({"id":id}),
                Err(e) => json!({"content":[{"type":"text","text":e}],"isError":true}),
            },
            "process_logs" => tools::process_logs_tool(&s("id"), i["lines"].as_u64().unwrap_or(50) as usize),
            "process_stop" => tools::process_stop_tool(&s("id")),
            "process_list" => tools::process_list_tool(),
            "session_search" => tango_core::session_search::session_search(&s("query"), i["limit"].as_u64().unwrap_or(10) as usize, i["cwd"].as_str(), req["current"].as_str().unwrap_or("")),
            "schedule_list" => tools::schedule_list_tool(),
            "schedule_create" => tools::schedule_create_tool(&s("name"), &s("every"), &s("prompt"), i["mode"].as_str().unwrap_or("readonly"), cwd),
            "schedule_remove" => tools::schedule_remove_tool(&s("name")),
            "notify" => tools::notify_tool(i["title"].as_str(), &s("text")),
            "office_read" => tango_core::office::office_read_tool(cwd, &s("path"), i["pages"].as_str(), i["sheet"].as_str(), i["rows"].as_str()),
            "office_write" => tango_core::office::office_write_tool(cwd, &s("path"), &i["content"]),
            "decode_entities" => json!(tango_core::websearch::decode_entities(&s("s"))),
            "strip_tags" => json!(tango_core::websearch::strip_tags(&s("s"))),
            "unwrap_bing" => json!(tango_core::websearch::unwrap_bing(&s("href"))),
            "parse_bing" => tango_core::websearch::results_to_json(&tango_core::websearch::parse_bing(&s("html"))),
            "format_results" => json!(tango_core::websearch::format_results(&i["results"].as_array().map(|a| a.iter().map(|r| tango_core::websearch::SearchResult{title:r["title"].as_str().unwrap_or("").into(),url:r["url"].as_str().unwrap_or("").into(),snippet:r["snippet"].as_str().unwrap_or("").into()}).collect::<Vec<_>>()).unwrap_or_default())),
            "pick_backend" => match tango_core::websearch::pick_backend(&|k| std::env::var(k).ok().filter(|v| !v.is_empty())) { Ok(b) => json!({"backend":b}), Err(e) => json!({"error":e}) },
            "position_on" => json!(tango_core::lspfmt::position_on(&s("lineText"), i["symbol"].as_str(), i["column"].as_u64())),
            "format_locations" => json!(tango_core::lspfmt::format_locations(&i["result"], cwd, i["limit"].as_u64().unwrap_or(100) as usize)),
            "format_symbols" => json!(tango_core::lspfmt::format_symbols(&i["result"], cwd, i["depth"].as_u64().unwrap_or(0) as usize, i["withPath"].as_bool().unwrap_or(false))),
            "format_hover" => json!(tango_core::lspfmt::format_hover(&i["result"])),
            "not_ready" => json!(tango_core::lspfmt::not_ready(&s("op"), &s("out"))),
            "html_to_text" => { let (t, x) = tango_core::webfetch::html_to_text(&s("html"), i["base"].as_str()); json!({"title": t, "text": x}) },
            "server_for" => json!(tango_core::lsp::server_for(&s("file")).map(|d| d.language)),
            "find_root" => json!(tango_core::lsp::find_root(&s("file"), &i["markers"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<&str>>()).unwrap_or_default(), i["stop"].as_str())),
            "search_dirs" => json!(tango_core::lsp::search_dirs()),
            "on_path" => json!(tango_core::lsp::on_path(&s("name"))),
            "install_command" => json!(tango_core::lsp::server_for(&s("file")).and_then(tango_core::lsp::install_command)),
            "resolve_command" => json!(tango_core::lsp::server_for(&s("file")).and_then(|d| tango_core::lsp::resolve_command(d, &s("root"))).map(|(c, a)| json!([c, a]))),
            "lsp_tool" => tango_core::lsp::lsp_tool(cwd, i),
            "all_sub_agents" => json!(tango_core::task::all_sub_agents(&i["custom"].as_array().cloned().unwrap_or_default()).iter().map(|d| serde_json::json!({"name":d.name,"description":d.description,"instruction":d.instruction,"model":d.model,"readonly":d.readonly})).collect::<Vec<_>>()),
            "task_description" => json!(tango_core::task::description(&tango_core::task::all_sub_agents(&i["custom"].as_array().cloned().unwrap_or_default()))),
            "task_write_effect" => json!(tango_core::task::write_effect(&tango_core::task::MockDeps{custom:i["custom"].as_array().cloned().unwrap_or_default()}, i)),
            "parse_presets" => match tango_core::remote_presets::parse_remote_presets(&s("text")) { Ok(v) => json!({"ok": v}), Err(e) => json!({"error": e}) },
            "verify_presets" => json!(tango_core::remote_presets::verify_presets_signature(&i["body"].as_array().map(|a| a.iter().map(|v| v.as_u64().unwrap_or(0) as u8).collect::<Vec<u8>>()).unwrap_or_default(), &s("sig"), &s("pem"))),
            "enrich_preset" => tango_core::remote_presets::enrich_from_known(&i["spec"], i["known"].as_array().unwrap_or(&vec![])),
            "merge_presets" => json!(tango_core::remote_presets::merge_presets(i["builtin"].as_array().unwrap_or(&vec![]), i["remote"].as_object().map(|_| &i["remote"]), i["user"].as_array().unwrap_or(&vec![]))),
            "diff_presets" => tango_core::remote_presets::diff_presets(i["before"].as_array().unwrap_or(&vec![]), i["after"].as_array().unwrap_or(&vec![])),
            "snap_inventory" => json!(tango_core::git_snapshot::snapshot_inventory(std::path::Path::new(&s("base"))).iter().map(tango_core::git_snapshot::session_json).collect::<Vec<_>>()),
            "snap_prune" => match tango_core::git_snapshot::prune_snapshots(std::path::Path::new(&s("base")), i["minIdleMs"].as_i64(), i["all"].as_bool().unwrap_or(false), i["session"].as_str(), i["keep"].as_str(), i["now"].as_i64().unwrap_or(0)) { Ok(v) => v, Err(e) => json!({"error": e}) },
            "fmt_bytes" => json!(tango_core::git_snapshot::fmt_bytes(i["n"].as_u64().unwrap_or(0))),
            "take_snapshot" => json!(tango_core::git_snapshot::take_snapshot(cwd, &s("sessionId"), i["files"].as_u64().unwrap_or(20000), i["bytes"].as_u64().unwrap_or(536870912))),
            "snap_files" => json!(tango_core::git_snapshot::snapshot_file_list(cwd, &s("snap"))),
            "restore_snapshot" => match tango_core::git_snapshot::restore_snapshot(cwd, &s("target"), &i["later"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<String>>()).unwrap_or_default(), &i["protect"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<String>>()).unwrap_or_default()) { Ok(v) => v, Err(e) => json!({"error": e}) },
            "collect_secrets" => tango_core::redact::secrets_to_json(&tango_core::redact::collect_secrets(i)),
            "redact_text" => json!(tango_core::redact::redact_text(&s("text"), &i["secrets"].as_array().map(|a| a.iter().map(|x| tango_core::redact::Secret{name:x["name"].as_str().unwrap_or("").into(),value:x["value"].as_str().unwrap_or("").into()}).collect::<Vec<_>>()).unwrap_or_default())),
            "merge_layer" => tango_core::project_config::merge_layer(&i["base"], &i["layer"], i["layerRoot"].as_str()),
            "strip_layer" => { let (k, g, ig) = tango_core::project_config::strip(&i["cfg"], i["trusted"].as_bool().unwrap_or(false)); json!({"kept": k, "gated": g, "ignored": ig.iter().map(|(k,w)| json!({"key":k,"why":w})).collect::<Vec<_>>()}) },
            "read_layer" => tango_core::project_config::read_layer(&s("path")),
            "trust_of" => json!(tango_core::project_config::trust_of(&s("localRoot"))),
            "set_trust" => { tango_core::project_config::set_trust(&s("localRoot"), i["trusted"].as_bool().unwrap_or(false)); json!({"ok":true}) },
            "project_roots" => json!(tango_core::project_config::project_roots(cwd).map(|(r,l)| json!({"root":r,"localRoot":l}))),
            "describe_sources" => json!(tango_core::project_config::describe_sources(i["sources"].as_array().unwrap_or(&vec![]), i["project"].as_object().map(|_| &i["project"]))),
            "platform_of" => json!(tango_core::registry::platform_of(i)),
            "is_free_model" => json!(tango_core::registry::is_free_model(i)),
            "display_platform" => json!(tango_core::registry::display_platform(i)),
            "group_models" => json!(tango_core::registry::group_models(i["models"].as_array().unwrap_or(&vec![]))),
            "adapter_for" => match tango_core::registry::adapter_for(i) { Ok(a) => json!({"adapter":a}), Err(e) => json!({"error":e}) },
            "openai_body" => tango_core::openai::request_body(&i["spec"], &i["req"]),
            "openai_stream" => match tango_core::openai::stream_events(&i["spec"], &s("body")) { Ok((ev, _)) => json!({"events": ev}), Err(e) => json!({"error": e}) },
            "anthropic_messages" => json!(tango_core::anthropic::to_anthropic_messages(i["messages"].as_array().unwrap_or(&vec![]))),
            "anthropic_usage" => { let mut u = i["usage"].clone(); tango_core::anthropic::read_input_usage(&mut u, &i["u"]); u },
            "anthropic_body" => tango_core::anthropic::request_body(&i["spec"], &i["req"]),
            "anthropic_stream" => match tango_core::anthropic::stream_events(&s("specId"), &s("body")) { Ok(ev) => json!({"events": ev}), Err(e) => json!({"error": e}) },
            "key_env_name" => json!(tango_core::modelutil::key_env_name(i)),
            "retry_count" => json!(tango_core::modelutil::retry_count(i, i["requested"].as_f64())),
            "retry_text" => json!(tango_core::modelutil::retry_text(i["attempt"].as_u64().unwrap_or(0), i["max"].as_u64().unwrap_or(0), &s("reason"), i["delayMs"].as_f64().unwrap_or(0.0))),
            "parse_event" => match tango_core::modelutil::parse_event(&s("specId"), &s("data")) { Ok(v) => json!({"ok":v}), Err(e) => json!({"error":e}) },
            "content_block_detail" => json!(tango_core::modelutil::content_block_detail(&s("text"))),
            "api_error_retry" => json!(tango_core::modelutil::api_error_retry(&i["err"])),
            "stream_api_error" => { let (m, r, reason, blocked) = tango_core::modelutil::stream_api_error(&s("specId"), &i["err"]); json!({"message": m, "retry": r, "reason": reason, "blocked": blocked}) },
            "describe_net_error" => json!(tango_core::modelutil::describe_net_error(&s("message"), i["code"].as_str())),
            "web_search" => tango_core::websearch::search_tool(&s("query"), i["count"].as_u64()),
            "web_fetch" => tango_core::webfetch::fetch_tool(&s("url"), i["raw"].as_bool().unwrap_or(false)),
            "task_tool" => tango_core::task::execute(&tango_core::task::MockDeps{custom:i["custom"].as_array().cloned().unwrap_or_default()}, i),
            "decode_bytes" => json!(tango_core::webfetch::decode(&i["bytes"].as_array().map(|a| a.iter().map(|v| v.as_u64().unwrap_or(0) as u8).collect::<Vec<u8>>()).unwrap_or_default(), &s("contentType"))),
            "sleep" => { std::thread::sleep(std::time::Duration::from_millis(req["ms"].as_u64().unwrap_or(0))); json!({"ok":true}) },
            other => json!({"error": format!("bad tool {other}")}),
        };
        let _ = writeln!(out, "{}", serde_json::to_string(&v).unwrap());
    }
}
