mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

fn kinds(events: &Value) -> Vec<&str> {
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

#[test]
fn audit_query_filters_and_export_cover_swarm_task_member_time_and_kind() {
    let t = TestRoot::new("audit-query");
    let root = SwarmRoot::at(&t.path);
    let _srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "traceable delivery",
                "autonomy": "guarded",
                "budgetCny": 10,
                "acceptance": [{"id": "a1", "text": "done"}],
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let member_id = c
        .request(
            "member.add",
            json!({
                "swarmId": swarm_id,
                "role": "implementer",
                "name": "worker",
                "capabilities": ["code"],
            }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "traceable task",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();

    let all = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 500 }))
        .unwrap();
    let events = all["events"].as_array().unwrap();
    assert!(events.len() >= 5);
    assert_eq!(all["count"].as_u64().unwrap() as usize, events.len());
    assert_eq!(all["nextCursor"], events.last().unwrap()["seq"]);
    let ids: Vec<&str> = events
        .iter()
        .map(|e| e["eventId"].as_str().unwrap())
        .collect();
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "event ids are stable and unique");
    assert!(events.iter().all(|e| e["actor"].is_object()));
    assert!(events.windows(2).all(|w| w[0]["seq"].as_i64() < w[1]["seq"].as_i64()));

    // Kind exact, prefix wildcard and kinds list.
    let by_kind = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "swarm.created" }),
        )
        .unwrap();
    assert_eq!(kinds(&by_kind["events"]), vec!["swarm.created"]);
    let prefix = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kind": "task.*" }),
        )
        .unwrap();
    let prefix_kinds = kinds(&prefix["events"]);
    assert!(!prefix_kinds.is_empty());
    assert!(prefix_kinds.iter().all(|k| k.starts_with("task.")));
    assert!(prefix_kinds.contains(&"task.created"));
    assert!(prefix_kinds.contains(&"task.assigned"));
    let listed = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "kinds": ["swarm.created", "member.added"] }),
        )
        .unwrap();
    assert_eq!(kinds(&listed["events"]), vec!["swarm.created", "member.added"]);

    // Task filter finds creation, assignment and lease events for that task.
    let by_task = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "taskId": task_id, "limit": 100 }),
        )
        .unwrap();
    let task_kinds = kinds(&by_task["events"]);
    assert!(task_kinds.contains(&"task.created"));
    assert!(task_kinds.contains(&"task.assigned"));
    assert!(by_task["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["payload"].to_string().contains(&task_id)
            || e["payload"] == json!({})));

    // Member filter finds membership/grant/dispatch events mentioning the member.
    let by_member = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "memberId": member_id, "limit": 100 }),
        )
        .unwrap();
    let member_kinds = kinds(&by_member["events"]);
    assert!(member_kinds.contains(&"member.added"));
    assert!(by_member["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["payload"].to_string().contains(&member_id)));

    // Time range filters using observed timestamps.
    let first_ms = events.first().unwrap()["occurredAtMs"].as_i64().unwrap();
    let last_ms = events.last().unwrap()["occurredAtMs"].as_i64().unwrap();
    let future = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "sinceMs": last_ms + 60_000 }),
        )
        .unwrap();
    assert_eq!(future["events"].as_array().unwrap().len(), 0);
    let past = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "untilMs": first_ms, "limit": 500 }),
        )
        .unwrap();
    assert!(past["events"].as_array().unwrap().len() >= 1);
    assert!(past["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["occurredAtMs"].as_i64().unwrap() <= first_ms));
    let window = c
        .request(
            "audit.query",
            json!({
                "swarmId": swarm_id,
                "sinceMs": first_ms,
                "untilMs": last_ms,
                "afterSeq": events[0]["seq"].as_i64().unwrap(),
                "beforeSeq": events.last().unwrap()["seq"].as_i64().unwrap(),
                "limit": 500,
            }),
        )
        .unwrap();
    assert!(window["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["seq"].as_i64().unwrap() > events[0]["seq"].as_i64().unwrap()
            && e["seq"].as_i64().unwrap() < last_ms.min(i64::MAX)));

    // Actor filter matches runtime-originated collaboration commits.
    let by_actor = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "actor": "runtime", "limit": 100 }),
        )
        .unwrap();
    assert!(by_actor["events"].as_array().unwrap().len() >= 1);
    assert!(by_actor["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["actor"].to_string().contains("runtime")));

    // Export respects the same filters and labels itself filtered/redacted metadata.
    let exported = c
        .request(
            "audit.export",
            json!({ "swarmId": swarm_id, "kind": "task.*", "limit": 1000 }),
        )
        .unwrap();
    assert_eq!(exported["format"], "json");
    assert_eq!(exported["filtered"], true);
    assert_eq!(exported["count"], prefix["count"]);
    assert_eq!(kinds(&exported["events"]), prefix_kinds);
    assert!(exported["exportedAtMs"].as_i64().unwrap() > 0);
    assert!(exported["redaction"].as_str().unwrap().contains("credentials"));

    // Invalid timestamp shape is rejected rather than silently ignored.
    let bad = c
        .request(
            "audit.query",
            json!({ "swarmId": swarm_id, "sinceMs": "yesterday" }),
        )
        .unwrap_err();
    assert_eq!(bad.code, tango_swarm::protocol::ErrorCode::InvalidRequest);
}
