mod common;
use common::TestRoot;
use serde_json::{json, Value};
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;
use tango_swarm::protocol::ErrorCode;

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

/// spec030 multi-team arbitration: the common ancestor is the anchor, delegated children join as
/// scoped `partyRefs`, only related parties negotiate, L3 is the anchor coordinator's call, L4
/// reviewers get a redacted view, and no tier inside the swarm widens authority.
#[test]
fn multi_team_arbitration_anchors_children_and_redacts_the_review() {
    let t = TestRoot::new("arbitration-multi-team");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();

    let create_swarm = |goal: &str, budget: f64, parent: Option<&str>| -> String {
        let mut params = json!({
            "goal": goal,
            "autonomy": "autonomous",
            "budgetCny": budget,
            "maxConcurrency": 4,
        });
        if let Some(parent) = parent {
            params["parentSwarmId"] = json!(parent);
        }
        c.request("swarm.create", params)
            .unwrap()["swarmId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let add_member = |swarm: &str, role: &str, name: &str, caps: Value| -> String {
        c.request(
            "member.add",
            json!({ "swarmId": swarm, "role": role, "name": name, "capabilities": caps }),
        )
        .unwrap()["memberId"]
        .as_str()
        .unwrap()
        .to_string()
    };
    let create_task = |swarm: &str, title: &str| -> String {
        c.request(
            "task.create",
            json!({
                "swarmId": swarm,
                "title": title,
                "risk": "low",
                "requiredCapabilities": ["code"],
            }),
        )
        .unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_string()
    };

    // The anchor swarm is the common ancestor of both teams and carries its own Coordinator and
    // an independent reviewer.
    let anchor = create_swarm("multi-team arbitration drill", 40.0, None);
    // The anchor members hold no capabilities of their own, so the delegation ceiling stays
    // unnarrowed and each child team can grant its implementers the caps they need.
    let anchor_coordinator = add_member(&anchor, "coordinator", "anchor-coord", json!([]));
    let anchor_reviewer = add_member(&anchor, "reviewer", "anchor-reviewer", json!([]));
    let team_a = create_swarm("team A module", 10.0, Some(&anchor));
    let team_b = create_swarm("team B module", 10.0, Some(&anchor));
    // A root-level swarm that shares no ancestor with the anchor.
    let outsider = create_swarm("unrelated team", 5.0, None);

    let dev_a1 = add_member(&team_a, "implementer", "a-dev-1", json!(["code"]));
    let task_a = create_task(&team_a, "A wire format slice");
    let dev_a2 = add_member(&team_a, "implementer", "a-dev-2", json!(["code"]));
    let task_a2 = create_task(&team_a, "A retry policy slice");
    let dev_b1 = add_member(&team_b, "implementer", "b-dev-1", json!(["code"]));
    let task_b = create_task(&team_b, "B independent slice");
    let dev_out = add_member(&outsider, "implementer", "o-dev-1", json!(["code"]));
    let task_out = create_task(&outsider, "outsider slice");
    assert_eq!(
        c.request("task.get", json!({ "taskId": task_a }))
            .unwrap()["task"]["assigneeMemberId"],
        dev_a1
    );
    assert_eq!(
        c.request("task.get", json!({ "taskId": task_a2 }))
            .unwrap()["task"]["assigneeMemberId"],
        dev_a2
    );

    // partyRefs are validated against the swarm they name: b1 is not a member of team A.
    let wrong_member = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "ref member outside its swarm",
                "category": "interface",
                "partyRefs": [format!("{team_a}/{dev_b1}")],
                "blockTasks": false,
                "claims": [{"claimId": "x1", "statement": "only A matters"}],
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_member.code, ErrorCode::NotFound);
    assert!(
        wrong_member.message.contains("partyRef member"),
        "unexpected message: {}",
        wrong_member.message
    );
    // A team outside the anchor lineage cannot be dragged into this arbitration.
    let outside_party = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "outsider party",
                "category": "interface",
                "partyRefs": [format!("{outsider}/{dev_out}")],
                "blockTasks": false,
                "claims": [{"claimId": "x2", "statement": "unrelated team"}],
            }),
        )
        .unwrap_err();
    assert_eq!(outside_party.code, ErrorCode::Conflict);
    assert!(
        outside_party.message.contains("outside the anchor subtree"),
        "unexpected message: {}",
        outside_party.message
    );
    // Nor can the anchor block work that lives outside its subtree.
    let outside_task = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "foreign task",
                "category": "technical",
                "partyRefs": [format!("{team_a}/{dev_a1}")],
                "taskIds": [task_out.clone()],
                "claims": [{"claimId": "x3", "authorMemberId": dev_a1, "statement": "not ours"}],
            }),
        )
        .unwrap_err();
    assert_eq!(outside_task.code, ErrorCode::Conflict);
    assert!(
        outside_task.message.contains("outside the anchor subtree"),
        "unexpected message: {}",
        outside_task.message
    );
    // A child is not the anchor for a sibling team; the dispute belongs to the common ancestor.
    let wrong_anchor = c
        .request(
            "dispute.open",
            json!({
                "swarmId": team_a,
                "title": "sibling from a child",
                "category": "interface",
                "partyRefs": [format!("{team_b}/{dev_b1}")],
                "blockTasks": false,
                "claims": [{"claimId": "x4", "statement": "sibling"}],
            }),
        )
        .unwrap_err();
    assert_eq!(wrong_anchor.code, ErrorCode::Conflict);
    assert!(wrong_anchor.message.contains("outside the anchor subtree"));
    let malformed = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "malformed ref",
                "category": "interface",
                "partyRefs": [dev_a1.clone()],
                "blockTasks": false,
                "claims": [{"claimId": "x5", "statement": "no swarm"}],
            }),
        )
        .unwrap_err();
    assert_eq!(malformed.code, ErrorCode::InvalidRequest);
    assert!(malformed.message.contains("partyRef must be"));

    // The real cross-team dispute: both delegated children are parties at the anchor.
    let opened = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "wire format conflict between team A and team B",
                "category": "interface",
                "partyRefs": [
                    format!("{team_a}/{dev_a1}"),
                    format!("{team_b}/{dev_b1}")
                ],
                "taskIds": [task_a.clone()],
                "maxNegotiationRounds": 2,
                "claims": [
                    {
                        "claimId": "w1",
                        "authorMemberId": dev_a1,
                        "statement": "keep the v1 wire format",
                        "evidence": [{
                            "kind": "contract_test",
                            "summary": "shared contract suite passes against v1",
                            "reproducible": true
                        }]
                    },
                    {
                        "claimId": "w2",
                        "authorMemberId": dev_b1,
                        "statement": "move to the v2 wire format",
                        "evidence": [{
                            "kind": "data",
                            "summary": "internal latency table for v2",
                            "reproducible": false,
                            "private": true
                        }]
                    }
                ],
            }),
        )
        .unwrap();
    let dispute_id = opened["disputeId"].as_str().unwrap().to_string();
    assert_eq!(opened["anchorSwarmId"], anchor);
    assert_eq!(opened["requiresUser"], false);
    assert_eq!(opened["partyRefs"].as_array().unwrap().len(), 2);
    assert_eq!(opened["partyRefs"][0]["swarmId"], team_a);
    assert_eq!(opened["partyRefs"][1]["label"], "party-2");
    assert_eq!(opened["blockedTasks"].as_array().unwrap().len(), 1);
    assert_eq!(opened["blockedTasks"][0]["swarmId"], team_a);
    let doc = c
        .request("dispute.get", json!({ "disputeId": dispute_id }))
        .unwrap();
    assert_eq!(doc["dispute"]["anchorSwarmId"], anchor);
    assert_eq!(doc["dispute"]["tier"], "L1");

    // Only the related task stops: team B's own work and the unrelated team keep running.
    assert_eq!(
        c.request("task.get", json!({ "taskId": task_a }))
            .unwrap()["task"]["status"],
        "blocked"
    );
    let keep_b = c
        .request("task.get", json!({ "taskId": task_b }))
        .unwrap();
    assert_eq!(keep_b["task"]["status"], "assigned");
    assert_eq!(keep_b["task"]["assigneeMemberId"], dev_b1);
    assert_eq!(
        c.request("task.get", json!({ "taskId": task_out }))
            .unwrap()["task"]["status"],
        "assigned"
    );

    // L2 is for the related parties only: the anchor reviewer and a non-party teammate are denied,
    // while a delegated member of another team negotiates directly.
    let observer = c
        .request(
            "dispute.negotiate",
            json!({
                "disputeId": dispute_id,
                "actorMemberId": anchor_reviewer,
                "position": "observer wants to speak",
            }),
        )
        .unwrap_err();
    assert_eq!(observer.code, ErrorCode::Forbidden);
    assert!(observer.message.contains("only disputing parties"));
    let teammate = c
        .request(
            "dispute.negotiate",
            json!({
                "disputeId": dispute_id,
                "actorMemberId": dev_a2,
                "position": "teammate speaks for A",
            }),
        )
        .unwrap_err();
    assert_eq!(teammate.code, ErrorCode::Forbidden);
    assert!(teammate.message.contains("only disputing parties"));
    c.request(
        "dispute.negotiate",
        json!({
            "disputeId": dispute_id,
            "actorMemberId": dev_a1,
            "position": "A keeps v1 and ships an adapter",
        }),
    )
    .unwrap();
    let round_two = c
        .request(
            "dispute.negotiate",
            json!({
                "disputeId": dispute_id,
                "actorMemberId": dev_b1,
                "position": "B needs the v2 fields added later",
            }),
        )
        .unwrap();
    assert_eq!(round_two["round"], 2);
    assert_eq!(round_two["status"], "negotiating");

    // The reviewer view keeps the reproducible evidence but withholds identities, team references,
    // the private negotiation dialogue and privately-flagged evidence.
    let full = c
        .request("dispute.get", json!({ "disputeId": dispute_id }))
        .unwrap();
    let full_text = serde_json::to_string(&full["dispute"]).unwrap();
    assert!(full_text.contains(&dev_a1) && full_text.contains(&team_a));
    assert!(full_text.contains("A keeps v1 and ships an adapter"));
    let view = c
        .request(
            "dispute.get",
            json!({ "disputeId": dispute_id, "view": "reviewer" }),
        )
        .unwrap();
    assert_eq!(view["view"], "reviewer");
    let view_doc = &view["dispute"];
    let view_text = serde_json::to_string(view_doc).unwrap();
    for secret in [
        dev_a1.as_str(),
        dev_b1.as_str(),
        dev_a2.as_str(),
        team_a.as_str(),
        team_b.as_str(),
        anchor.as_str(),
        "internal latency table for v2",
        "A keeps v1 and ships an adapter",
        "B needs the v2 fields added later",
    ] {
        assert!(
            !view_text.contains(secret),
            "reviewer view leaked {secret}: {view_text}"
        );
    }
    assert!(view_text.contains("shared contract suite passes against v1"));
    assert_eq!(view_doc["swarmId"], Value::Null);
    assert_eq!(view_doc["anchorSwarmId"], Value::Null);
    assert_eq!(view_doc["parties"], json!(["party-1", "party-2"]));
    assert_eq!(view_doc["partyRefs"], json!(["party-1", "party-2"]));
    assert_eq!(view_doc["negotiations"].as_array().unwrap().len(), 0);
    assert_eq!(view_doc["negotiationsRedacted"], true);
    assert_eq!(view_doc["negotiationRounds"], 2);
    assert_eq!(view_doc["claims"][0]["authorMemberId"], "party-1");
    assert_eq!(view_doc["claims"][1]["authorMemberId"], "party-2");
    assert_eq!(view_doc["claims"][1]["evidence"][0]["redacted"], true);
    assert_eq!(view_doc["claims"][1]["evidence"][0]["reason"], "private");
    let bad_view = c
        .request(
            "dispute.get",
            json!({ "disputeId": dispute_id, "view": "auditor" }),
        )
        .unwrap_err();
    assert_eq!(bad_view.code, ErrorCode::InvalidRequest);

    // Contradictory reproducible objective claims are escalated, never resolved by choice at L1.
    let contradictory = c
        .request(
            "dispute.open",
            json!({
                "swarmId": team_a,
                "title": "who owns the migration",
                "category": "technical",
                "parties": [dev_a1.clone(), dev_a2.clone()],
                "blockTasks": false,
                "claims": [
                    {
                        "claimId": "e1",
                        "authorMemberId": dev_a1,
                        "statement": "team A runs the migration",
                        "evidence": [{"kind": "test_result", "reproducible": true, "summary": "A runbook test"}]
                    },
                    {
                        "claimId": "e2",
                        "authorMemberId": dev_a2,
                        "statement": "team B runs the migration",
                        "evidence": [{"kind": "runtime_result", "reproducible": true, "summary": "A staging run"}]
                    }
                ],
            }),
        )
        .unwrap();
    let contradictory_id = contradictory["disputeId"]
        .as_str()
        .unwrap()
        .to_string();
    let l1_conflict = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": contradictory_id,
                "tier": "L1",
                "chosenClaimId": "e1",
                "decidedBy": "coordinator",
                "reason": "A measured it first",
            }),
        )
        .unwrap_err();
    assert_eq!(l1_conflict.code, ErrorCode::Conflict);
    assert!(l1_conflict.message.contains("contradictory"));
    c.request(
        "dispute.negotiate",
        json!({
            "disputeId": contradictory_id,
            "actorMemberId": dev_a1,
            "position": "A prepares, B applies",
        }),
    )
    .unwrap();
    let contradictory_l2 = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": contradictory_id,
                "tier": "L2",
                "decision": "compromise",
                "decidedBy": "a-dev-1 + a-dev-2",
                "reason": "split the migration by ownership",
            }),
        )
        .unwrap();
    assert_eq!(contradictory_l2["status"], "resolved");

    // L3 is the common ancestor's Coordinator: a party cannot self-decide, and the anchor
    // Coordinator still cannot override reproducible evidence.
    let party_self_decides = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L3",
                "decision": "compromise",
                "decidedBy": dev_a1,
                "reason": "team A decides for everyone",
            }),
        )
        .unwrap_err();
    assert_eq!(party_self_decides.code, ErrorCode::Conflict);
    assert!(party_self_decides
        .message
        .contains("coordinator of the anchor swarm"));
    let evidence_override = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L3",
                "chosenClaimId": "w2",
                "decidedBy": anchor_coordinator,
                "reason": "prefer the v2 migration",
            }),
        )
        .unwrap_err();
    assert_eq!(evidence_override.code, ErrorCode::Conflict);
    assert!(evidence_override
        .message
        .contains("override reproducible objective evidence"));
    let l3 = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": dispute_id,
                "tier": "L3",
                "decision": "upheld",
                "chosenClaimId": "w1",
                "decidedBy": anchor_coordinator,
                "reason": "keep v1; team B adds an adapter",
            }),
        )
        .unwrap();
    assert_eq!(l3["tier"], "L3");
    assert_eq!(l3["status"], "resolved");
    assert_eq!(l3["restoredTasks"], json!([task_a]));
    // The blocked task is restored and re-dispatched in the swarm that owns it, not in the anchor.
    let resumed = c
        .request("task.get", json!({ "taskId": task_a }))
        .unwrap();
    assert_ne!(resumed["task"]["status"], "blocked");
    assert_eq!(resumed["task"]["swarmId"], team_a);
    assert!(resumed["leases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["status"] == "active"));
    // History stays queryable, and the resolved record's reviewer view still redacts identities.
    let post = c
        .request(
            "dispute.get",
            json!({ "disputeId": dispute_id, "view": "reviewer" }),
        )
        .unwrap();
    let post_text = serde_json::to_string(&post["dispute"]).unwrap();
    assert!(!post_text.contains(&anchor_coordinator));
    assert_eq!(post["dispute"]["decisions"][0]["decidedBy"], "redacted");
    assert_eq!(post["dispute"]["status"], "resolved");

    // A second cross-team dispute whose task was implemented by a non-party teammate.
    let second = c
        .request(
            "dispute.open",
            json!({
                "swarmId": anchor,
                "title": "retry policy conflict",
                "category": "technical",
                "partyRefs": [
                    format!("{team_a}/{dev_a1}"),
                    format!("{team_b}/{dev_b1}")
                ],
                "taskIds": [task_a2.clone()],
                "claims": [
                    {"claimId": "t1", "authorMemberId": dev_a1, "statement": "exponential backoff"},
                    {"claimId": "t2", "authorMemberId": dev_b1, "statement": "fixed backoff"}
                ],
            }),
        )
        .unwrap();
    let second_id = second["disputeId"].as_str().unwrap().to_string();
    assert_eq!(second["blockedTasks"][0]["swarmId"], team_a);
    // dev_a2 implemented the disputed task but is neither a party nor a claim author, so L4 must
    // still reject it as the "independent" reviewer.
    let implementer_review = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": second_id,
                "tier": "L4",
                "decision": "finding",
                "decidedBy": dev_a2,
                "independentReviewerMemberId": dev_a2,
                "reason": "implementer reviews own work",
            }),
        )
        .unwrap_err();
    assert_eq!(implementer_review.code, ErrorCode::Conflict);
    assert!(implementer_review
        .message
        .contains("implemented a disputed task"));
    let party_review = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": second_id,
                "tier": "L4",
                "decision": "finding",
                "decidedBy": dev_b1,
                "independentReviewerMemberId": dev_b1,
                "reason": "party reviews itself",
            }),
        )
        .unwrap_err();
    assert_eq!(party_review.code, ErrorCode::Conflict);
    assert!(party_review.message.contains("disputing party"));
    let outsider_review = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": second_id,
                "tier": "L4",
                "decision": "finding",
                "decidedBy": dev_out,
                "independentReviewerMemberId": dev_out,
                "reason": "someone from another lineage",
            }),
        )
        .unwrap_err();
    assert_eq!(outsider_review.code, ErrorCode::NotFound);
    assert!(outsider_review.message.contains("anchor subtree"));
    let l4 = c
        .request(
            "dispute.decide",
            json!({
                "disputeId": second_id,
                "tier": "L4",
                "decision": "finding",
                "chosenClaimId": "t1",
                "decidedBy": anchor_reviewer,
                "independentReviewerMemberId": anchor_reviewer,
                "reason": "independent review prefers exponential backoff",
            }),
        )
        .unwrap();
    assert_eq!(l4["tier"], "L4");
    assert_eq!(l4["restoredTasks"], json!([task_a2]));
    let second_after = c
        .request("task.get", json!({ "taskId": task_a2 }))
        .unwrap();
    assert_ne!(second_after["task"]["status"], "blocked");
    assert_eq!(second_after["task"]["swarmId"], team_a);

    // Budget and scope disputes are user-only, and arbitration never carries an authority grant.
    for (category, claim_id, statement) in [
        ("budget", "g1", "reserve another 20 CNY for team B"),
        ("scope", "g2", "extend team A deliverables to the portal"),
    ] {
        let gated = c
            .request(
                "dispute.open",
                json!({
                    "swarmId": anchor,
                    "title": format!("{category} escalation"),
                    "category": category,
                    "partyRefs": [format!("{team_b}/{dev_b1}")],
                    "blockTasks": false,
                    "claims": [{
                        "claimId": claim_id,
                        "authorMemberId": dev_b1,
                        "statement": statement
                    }],
                }),
            )
            .unwrap();
        assert_eq!(gated["requiresUser"], true);
        let gated_id = gated["disputeId"].as_str().unwrap().to_string();
        // No side-channel elevation: decide rejects authority-granting parameters.
        let grant_attempt = c
            .request(
                "dispute.decide",
                json!({
                    "disputeId": gated_id,
                    "tier": "L5",
                    "decidedBy": "local-user",
                    "reason": "approve and grant",
                    "grantCapabilities": ["deploy-prod"],
                }),
            )
            .unwrap_err();
        assert_eq!(grant_attempt.code, ErrorCode::InvalidRequest);
        assert!(grant_attempt.message.contains("cannot elevate policy"));
        let elevate_attempt = c
            .request(
                "dispute.decide",
                json!({
                    "disputeId": gated_id,
                    "tier": "L5",
                    "decidedBy": "local-user",
                    "reason": "approve and raise the ceiling",
                    "policyElevation": true,
                }),
            )
            .unwrap_err();
        assert_eq!(elevate_attempt.code, ErrorCode::InvalidRequest);
        assert!(elevate_attempt.message.contains("cannot elevate policy"));
        // Neither the anchor Coordinator nor an independent reviewer can approve it internally.
        let coordinator_attempt = c
            .request(
                "dispute.decide",
                json!({
                    "disputeId": gated_id,
                    "tier": "L3",
                    "decidedBy": anchor_coordinator,
                    "reason": "coordinator approves the extra budget",
                }),
            )
            .unwrap_err();
        assert_eq!(coordinator_attempt.code, ErrorCode::Conflict);
        assert!(coordinator_attempt.message.contains("require user decision"));
        let reviewer_attempt = c
            .request(
                "dispute.decide",
                json!({
                    "disputeId": gated_id,
                    "tier": "L4",
                    "decidedBy": anchor_reviewer,
                    "independentReviewerMemberId": anchor_reviewer,
                    "reason": "reviewer approves the extra budget",
                }),
            )
            .unwrap_err();
        assert_eq!(reviewer_attempt.code, ErrorCode::Conflict);
        assert!(reviewer_attempt.message.contains("require user decision"));
        let user_choice = c
            .request(
                "dispute.decide",
                json!({
                    "disputeId": gated_id,
                    "tier": "L5",
                    "decision": "dismissed",
                    "decidedBy": "local-user",
                    "reason": "the ceiling stays where the user set it",
                }),
            )
            .unwrap();
        assert_eq!(user_choice["tier"], "L5");
        assert_eq!(user_choice["status"], "resolved");
        let history = c
            .request("dispute.get", json!({ "disputeId": gated_id }))
            .unwrap();
        assert_eq!(history["dispute"]["decisions"].as_array().unwrap().len(), 1);
        assert_eq!(history["dispute"]["anchorSwarmId"], anchor);
    }
    // Nothing about the arbitration widened any member's authority.
    let grants = c
        .request("member.grants", json!({ "memberId": dev_a1 }))
        .unwrap();
    assert_eq!(grants["capabilities"], json!(["code"]));
    assert_eq!(grants["allowedDirs"], json!([]));
    assert_eq!(grants["allowedTools"], json!([]));

    // Disputes are recorded at the anchor; team-local disputes stay with the team.
    let anchor_list = c
        .request("dispute.list", json!({ "swarmId": anchor }))
        .unwrap();
    assert_eq!(anchor_list["disputes"].as_array().unwrap().len(), 4);
    let team_list = c
        .request("dispute.list", json!({ "swarmId": team_a }))
        .unwrap();
    assert_eq!(team_list["disputes"].as_array().unwrap().len(), 1);
    let open_only = c
        .request(
            "dispute.list",
            json!({ "swarmId": anchor, "status": "resolved" }),
        )
        .unwrap();
    assert_eq!(open_only["disputes"].as_array().unwrap().len(), 4);

    let audit = c
        .request("audit.query", json!({ "swarmId": anchor, "limit": 2000 }))
        .unwrap();
    let events = audit["events"].as_array().unwrap();
    let blocked_for_team = events.iter().filter(|e| e["kind"] == "task.blocked").any(|e| {
        e["payload"]["taskSwarmId"] == team_a && e["payload"]["swarmId"] == anchor
    });
    assert!(blocked_for_team, "task.blocked must name the owning swarm");
    let unblocked_for_team = events
        .iter()
        .filter(|e| e["kind"] == "task.unblocked")
        .any(|e| e["payload"]["taskSwarmId"] == team_a);
    assert!(unblocked_for_team, "task.unblocked must name the owning swarm");
    for kind in [
        "dispute.opened",
        "dispute.negotiated",
        "dispute.resolved",
    ] {
        assert!(
            events.iter().any(|e| e["kind"] == kind),
            "missing {kind} in the anchor audit"
        );
    }
    let opened_events: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "dispute.opened" && e["payload"]["disputeId"] == dispute_id)
        .collect();
    assert_eq!(opened_events[0]["payload"]["anchorSwarmId"], anchor);
    assert_eq!(opened_events[0]["payload"]["partyRefCount"], 2);

    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
