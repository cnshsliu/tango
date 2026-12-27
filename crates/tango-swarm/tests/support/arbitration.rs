mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn tiered_dispute_arbitration_blocks_only_related_work_and_preserves_history() {
    let t = TestRoot::new("arbitration");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({
                "goal": "arbitration drill",
                "autonomy": "autonomous",
                "budgetCny": 40,
                "maxConcurrency": 3,
            }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();
    let add_member = |name: &str, caps: serde_json::Value| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm_id, "role": "implementer", "name": name, "capabilities": caps }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let dev_a = add_member("dev-a", json!(["code"]));
    let disputed_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "disputed task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let dev_b = add_member("dev-b", json!(["code"]));
    let unrelated_task = c
        .request(
            "task.create",
            json!({
                "swarmId": swarm_id,
                "title": "unrelated task",
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer = add_member("reviewer", json!(["review"]));
    let before_disputed = c
        .request("task.get", json!({ "taskId": disputed_task }))
        .unwrap();
    let old_lease = before_disputed["leases"][0]["leaseId"]
        .as_str()
        .unwrap()
        .to_string();
    let old_token = before_disputed["leases"][0]["fencingToken"]
        .as_i64()
        .unwrap();
    assert_eq!(before_disputed["task"]["assigneeMemberId"], dev_a);
    let before_unrelated = c
        .request("task.get", json!({ "taskId": unrelated_task }))
        .unwrap();
    assert_eq!(before_unrelated["task"]["status"], "assigned");
    assert_eq!(before_unrelated["task"]["assigneeMemberId"], dev_b);

    // Open a technical dispute with evidence-backed and unsupported claims. Only the related
    // task is blocked; the unrelated task keeps its lease and assignment.
    let opened = c
        .request(
            "dispute.open",
            json!({
                "swarmId": swarm_id,
                "title": "API style disagreement",
                "category": "technical",
                "parties": [dev_a, dev_b],
                "taskIds": [disputed_task],
                "claims": [
                    {
                        "claimId": "c1",
                        "authorMemberId": dev_a,
                        "statement": "use REST per approved contract",
                        "evidence": [{
                            "kind": "contract_test",
                            "summary": "approved API contract test passes",
                            "reproducible": true,
                            "outcome": "passed"
                        }]
                    },
                    {
                        "claimId": "c2",
                        "authorMemberId": dev_b,
                        "statement": "use GraphQL instead"
                    }
                ]
            }),
        )
        .unwrap();
    let dispute_id = opened["disputeId"].as_str().unwrap().to_string();
    assert_eq!(opened["requiresUser"], false);
    assert_eq!(opened["blockedTasks"].as_array().unwrap().len(), 1);
    let blocked = c
        .request("task.get", json!({ "taskId": disputed_task }))
        .unwrap();
    assert_eq!(blocked["task"]["status"], "blocked");
    assert!(blocked["leases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["leaseId"] == old_lease.as_str() && l["status"] == "revoked"));
    let stale = c
        .request(
            "task.progress",
            json!({
                "leaseId": old_lease,
                "fencingToken": old_token,
                "stage": "progress",
                "message": "stale writer while dispute open",
            }),
        )
        .unwrap_err();
    assert_eq!(stale.code, tango_swarm::protocol::ErrorCode::Conflict);
    let unrelated = c
        .request("task.get", json!({ "taskId": unrelated_task }))
        .unwrap();
    assert_eq!(unrelated["task"]["status"], "assigned");
    assert_eq!(unrelated["task"]["assigneeMemberId"], dev_b);

    // L1 cannot pick the unsupported claim, and a stale evidence version is rejected.
    let majority_override = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L1",
                "decision": "upheld",
                "chosenClaimId": "c2",
                "decidedBy": "coordinator",
                "reason": "majority prefers GraphQL",
            }),
        )
        .unwrap_err();
    assert_eq!(majority_override.code, tango_swarm::protocol::ErrorCode::Conflict);
    let stale_version = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L1",
                "chosenClaimId": "c1",
                "decidedBy": "coordinator",
                "reason": "contract wins",
                "evidenceVersion": 99,
            }),
        )
        .unwrap_err();
    assert_eq!(stale_version.code, tango_swarm::protocol::ErrorCode::Conflict);
    let resolved = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L1",
                "decision": "upheld",
                "chosenClaimId": "c1",
                "decidedBy": "coordinator",
                "reason": "reproducible contract test decides",
                "evidenceVersion": 1,
            }),
        )
        .unwrap();
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["tier"], "L1");
    assert_eq!(resolved["restoredTasks"], json!([disputed_task]));
    let restored = c
        .request("task.get", json!({ "taskId": disputed_task }))
        .unwrap();
    assert_ne!(restored["task"]["status"], "blocked");
    assert!(restored["leases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["status"] == "active" && l["fencingToken"].as_i64().unwrap() > old_token));
    let unrelated_after = c
        .request("task.get", json!({ "taskId": unrelated_task }))
        .unwrap();
    assert_eq!(unrelated_after["task"]["assigneeMemberId"], dev_b);

    // New evidence reopens the dispute without rewriting prior decisions.
    let added = c
        .request(
            "dispute.addEvidence",
            json!({
                "disputeId": dispute_id,
                "claimId": "c1",
                "authorMemberId": dev_a,
                "evidence": {
                    "kind": "runtime_result",
                    "summary": "same result reproduced on CI",
                    "reproducible": true
                }
            }),
        )
        .unwrap();
    assert_eq!(added["reopened"], true);
    assert_eq!(added["evidenceVersion"], 2);
    let reopened_doc = c
        .request("dispute.get", json!({ "disputeId": dispute_id }))
        .unwrap();
    assert_eq!(reopened_doc["dispute"]["status"], "reopened");
    assert_eq!(reopened_doc["dispute"]["decisions"].as_array().unwrap().len(), 1);
    let rerun = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L1",
                "decision": "upheld",
                "chosenClaimId": "c1",
                "decidedBy": "coordinator",
                "reason": "new evidence reconfirms contract",
                "evidenceVersion": 2,
            }),
        )
        .unwrap();
    assert_eq!(rerun["status"], "resolved");
    let history = c
        .request("dispute.get", json!({ "disputeId": dispute_id }))
        .unwrap();
    assert_eq!(history["dispute"]["decisions"].as_array().unwrap().len(), 2);

    // L2 negotiation is bounded, and L3 requires at least one negotiation attempt.
    let neg = c
        .request(
            "dispute.open",
            json!({
                "swarmId": swarm_id,
                "title": "interface naming",
                "category": "interface",
                "parties": [dev_a, dev_b],
                "maxNegotiationRounds": 2,
                "blockTasks": false,
                "claims": [
                    {"claimId": "n1", "authorMemberId": dev_a, "statement": "name it items"},
                    {"claimId": "n2", "authorMemberId": dev_b, "statement": "name it records"}
                ]
            }),
        )
        .unwrap()["disputeId"]
        .as_str()
        .unwrap()
        .to_string();
    let l3_too_early = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": neg,
                "tier": "L3",
                "decision": "compromise",
                "decidedBy": "coordinator",
                "reason": "no negotiation yet",
            }),
        )
        .unwrap_err();
    assert_eq!(l3_too_early.code, tango_swarm::protocol::ErrorCode::Conflict);
    for round in 1..=2 {
        let actor = if round == 1 {
            dev_a.clone()
        } else {
            dev_b.clone()
        };
        let result = c
            .request(
                "dispute.negotiate",
                json!({
                    "disputeId": neg,
                    "actorMemberId": actor,
                    "position": format!("round {round} proposal"),
                }),
            )
            .unwrap();
        assert_eq!(result["round"], round);
    }
    let exhausted = c
        .request(
            "dispute.negotiate",
            json!({
                "disputeId": neg,
                "actorMemberId": dev_a,
                "position": "one more round",
            }),
        )
        .unwrap_err();
    assert_eq!(exhausted.code, tango_swarm::protocol::ErrorCode::Conflict);
    let l2 = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": neg,
                "tier": "L2",
                "decision": "compromise",
                "decidedBy": "dev-a + dev-b",
                "reason": "agreed on items alias",
            }),
        )
        .unwrap();
    assert_eq!(l2["tier"], "L2");
    assert_eq!(l2["status"], "resolved");

    // Objective evidence cannot be overridden by L3/L4; independent review must not be a party.
    let objective = c
        .request(
            "dispute.open",
            json!({
                "swarmId": swarm_id,
                "title": "schema compatibility",
                "category": "technical",
                "parties": [dev_a, dev_b],
                "blockTasks": false,
                "claims": [
                    {
                        "claimId": "o1",
                        "authorMemberId": dev_a,
                        "statement": "keep v1 schema",
                        "evidence": [{"kind": "test_result", "reproducible": true, "summary": "v1 compatibility test"}]
                    },
                    {"claimId": "o2", "authorMemberId": dev_b, "statement": "break schema"}
                ]
            }),
        )
        .unwrap()["disputeId"]
        .as_str()
        .unwrap()
        .to_string();
    c.request(
        "dispute.negotiate",
        json!({ "disputeId": objective, "actorMemberId": dev_b, "position": "still want v2" }),
    )
    .unwrap();
    let evidence_override = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": objective,
                "tier": "L3",
                "chosenClaimId": "o2",
                "decidedBy": "coordinator",
                "reason": "prefer faster migration",
            }),
        )
        .unwrap_err();
    assert_eq!(evidence_override.code, tango_swarm::protocol::ErrorCode::Conflict);
    let l4_party = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": objective,
                "tier": "L4",
                "chosenClaimId": "o1",
                "decidedBy": dev_a,
                "independentReviewerMemberId": dev_a,
                "reason": "self-review",
            }),
        )
        .unwrap_err();
    assert_eq!(l4_party.code, tango_swarm::protocol::ErrorCode::Conflict);
    let l4 = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": objective,
                "tier": "L4",
                "decision": "finding",
                "chosenClaimId": "o1",
                "decidedBy": reviewer,
                "independentReviewerMemberId": reviewer,
                "reason": "independent review upholds compatibility test",
            }),
        )
        .unwrap();
    assert_eq!(l4["tier"], "L4");
    assert_eq!(l4["status"], "resolved");

    // Permission/budget/scope disputes require L5 user arbitration.
    let permission = c
        .request(
            "dispute.open",
            json!({
                "swarmId": swarm_id,
                "title": "need extra directory access",
                "category": "permission",
                "parties": [dev_a],
                "blockTasks": false,
                "claims": [{"claimId": "p1", "authorMemberId": dev_a, "statement": "grant /secrets"}]
            }),
        )
        .unwrap();
    let permission_id = permission["disputeId"].as_str().unwrap().to_string();
    assert_eq!(permission["requiresUser"], true);
    let coordinator_attempt = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": permission_id,
                "tier": "L3",
                "decidedBy": "coordinator",
                "reason": "coordinator tries to grant",
            }),
        )
        .unwrap_err();
    assert_eq!(coordinator_attempt.code, tango_swarm::protocol::ErrorCode::Conflict);
    let user_decision = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": permission_id,
                "tier": "L5",
                "decision": "dismissed",
                "decidedBy": "local-user",
                "reason": "permission expansion denied",
            }),
        )
        .unwrap();
    assert_eq!(user_decision["tier"], "L5");
    assert_eq!(user_decision["status"], "resolved");

    let all = c
        .request("dispute.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(all["disputes"].as_array().unwrap().len(), 4);
    let filtered = c
        .request(
            "dispute.list",
            json!({ "swarmId": swarm_id, "category": "permission" }),
        )
        .unwrap();
    assert_eq!(filtered["disputes"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["disputes"][0]["disputeId"], permission_id);
    let missing = c
        .request("dispute.get", json!({ "disputeId": "disp-missing" }))
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);

    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    let kinds: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "dispute.opened",
        "task.blocked",
        "dispute.resolved",
        "task.unblocked",
        "dispute.reopened",
        "dispute.evidence_added",
        "dispute.negotiated",
    ] {
        assert!(kinds.contains(&expected.to_string()), "missing {expected}: {kinds:?}");
    }

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
