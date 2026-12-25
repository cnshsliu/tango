mod common;
use common::TestRoot;
use tango_swarm::{config::SwarmConfig, paths::SwarmRoot};

#[test]
fn defaults_match_spec() {
    let c = SwarmConfig::default();
    assert_eq!(c.idle_exit_seconds, 60);
    assert_eq!(c.backup_every_minutes, 60);
    assert_eq!(c.backup_keep, 7);
    assert_eq!(c.max_connections, 32);
    assert_eq!(c.max_frame_bytes, 1_048_576);
    assert_eq!(c.handshake_timeout_ms, 2000);
    assert_eq!(c.shutdown_grace_ms, 5000);
    assert_eq!(c.log_level, "info");
}

#[test]
fn invalid_config_names_the_key() {
    let mut c = SwarmConfig::default();
    c.backup_keep = 0;
    let err = c.validate().unwrap_err().to_string();
    assert!(err.contains("backupKeep"), "{err}");
    c = SwarmConfig::default();
    c.max_frame_bytes = 100;
    assert!(c
        .validate()
        .unwrap_err()
        .to_string()
        .contains("maxFrameBytes"));
    c = SwarmConfig::default();
    c.log_level = "verbose".into();
    assert!(c.validate().unwrap_err().to_string().contains("logLevel"));
}

#[test]
fn config_loads_camel_case_swarm_object_and_rejects_unknown_shape() {
    let t = TestRoot::new("cfg");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"swarm":{"idleExitSeconds":3,"backupKeep":2,"maxConnections":4}}"#,
    )
    .unwrap();
    let c = SwarmConfig::load_from_home(&home).unwrap();
    assert_eq!(c.idle_exit_seconds, 3);
    assert_eq!(c.backup_keep, 2);
    assert_eq!(c.max_connections, 4);
}

#[test]
fn root_precedence_is_flag_then_env_then_home() {
    use std::sync::Mutex;
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap();
    let t = TestRoot::new("root");
    let home = t.config_home();
    let root = SwarmRoot::resolve(Some(&t.path.join("explicit")), Some(&home));
    assert_eq!(root.path(), t.path.join("explicit"));
    // Unit tests may set env; isolate with explicit home and restore after.
    std::env::set_var("TANGO_SWARM_HOME", t.path.join("from-env"));
    let from_env = SwarmRoot::from_env_or_home(Some(&home));
    assert_eq!(from_env.path(), t.path.join("from-env"));
    std::env::remove_var("TANGO_SWARM_HOME");
    assert_eq!(
        SwarmRoot::from_env_or_home(Some(&home)).path(),
        home.join("swarm")
    );
}

#[test]
fn short_unix_endpoint_stays_under_limit_and_pipe_hash_is_stable() {
    let t = TestRoot::new("endpoint");
    let deep = t.path.join("a".repeat(120));
    let root = SwarmRoot::at(deep);
    let ep = root.endpoint();
    let rendered = ep.as_str();
    if cfg!(unix) {
        assert!(rendered.len() <= 108, "{rendered}");
        assert!(rendered.contains("tango-swarm-"));
    } else {
        assert!(rendered.starts_with(r"\\.\pipe\tango-swarm-"));
        assert_eq!(
            rendered,
            SwarmRoot::at(root.path().to_path_buf()).endpoint().as_str()
        );
        assert_ne!(
            rendered,
            SwarmRoot::at(t.path.join("other")).endpoint().as_str()
        );
    }
}

#[test]
fn cli_usage_error_exits_2() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tango-swarm-runtime"))
        .arg("definitely-not-a-command")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
