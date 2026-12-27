mod common;
use common::TestRoot;
use serde_json::json;
use tango_swarm::client::Client;
use tango_swarm::config::SwarmConfig;
use tango_swarm::lifecycle::{RunningServer, ServerOptions};
use tango_swarm::paths::SwarmRoot;

#[test]
fn secret_references_list_availability_without_exposing_or_persisting_values() {
    let marker = "sk-secret-broker-marker-9f3a7c";
    std::env::set_var("TANGO_TEST_BROKER_SECRET", marker);
    let t = TestRoot::new("secrets-broker");
    let root = SwarmRoot::at(&t.path);
    let srv =
        RunningServer::start(ServerOptions::new(root.clone(), SwarmConfig::default())).unwrap();
    let c = Client::connect_local(&root).unwrap();
    let swarm_id = c
        .request(
            "swarm.create",
            json!({ "goal": "secret refs", "autonomy": "guarded", "budgetCny": 5 }),
        )
        .unwrap()["swarmId"]
        .as_str()
        .unwrap()
        .to_string();

    let bad = c
        .request(
            "secret.register",
            json!({
                "name": "bad",
                "source": "environment",
                "variable": "NOT-A-VAR",
            }),
        )
        .unwrap_err();
    assert_eq!(bad.code, tango_swarm::protocol::ErrorCode::InvalidRequest);

    let registered = c
        .request(
            "secret.register",
            json!({
                "name": "provider-key",
                "source": "environment",
                "variable": "TANGO_TEST_BROKER_SECRET",
                "swarmId": swarm_id,
            }),
        )
        .unwrap();
    assert_eq!(registered["name"], "provider-key");
    assert!(registered.get("value").is_none());
    assert!(registered.to_string().find(marker).is_none());

    let listed = c
        .request("secret.list", json!({ "swarmId": swarm_id }))
        .unwrap();
    assert_eq!(listed["secrets"][0]["name"], "provider-key");
    assert_eq!(listed["secrets"][0]["available"], true);
    assert!(listed.to_string().find(marker).is_none());

    // The broker resolves internally, never over the protocol.
    let value = tango_swarm::secrets::resolve_value(
        "environment",
        "TANGO_TEST_BROKER_SECRET",
        &root.path().join("unused-env-file"),
    )
    .unwrap();
    assert_eq!(value.as_deref(), Some(marker));
    assert_eq!(
        tango_swarm::secrets::fingerprint(marker).len(),
        12
    );

    // No event payload/audit row contains the secret value.
    let audit = c
        .request("audit.query", json!({ "swarmId": swarm_id, "limit": 1000 }))
        .unwrap();
    assert!(audit.to_string().find(marker).is_none());
    let db_bytes = std::fs::read(root.db_path()).unwrap();
    assert!(
        !db_bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
        "secret value must never be persisted in SQLite"
    );

    // Removing the source flips availability to false without revealing values.
    std::env::remove_var("TANGO_TEST_BROKER_SECRET");
    let listed = c
        .request("secret.list", json!({}))
        .unwrap();
    assert_eq!(listed["secrets"][0]["available"], false);

    let revoked = c
        .request("secret.revoke", json!({ "name": "provider-key" }))
        .unwrap();
    assert_eq!(revoked["revoked"], true);
    let missing = c
        .request("secret.revoke", json!({ "name": "provider-key" }))
        .unwrap_err();
    assert_eq!(missing.code, tango_swarm::protocol::ErrorCode::NotFound);
    c.request("runtime.shutdown", json!({ "graceMs": 500 }))
        .unwrap();
    srv.wait().unwrap();
}
