mod common;
use common::TestRoot;
use std::path::Path;
use std::sync::Mutex;
use tango_swarm::{config::SwarmConfig, paths::SwarmRoot};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Saves and restores `TANGO_SWARM_HOME` so tests never leak env changes.
struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn write_config(home: &Path, contents: &str) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), contents).unwrap();
}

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
    write_config(
        &home,
        r#"{"swarm":{"idleExitSeconds":3,"backupKeep":2,"maxConnections":4}}"#,
    );
    let c = SwarmConfig::load_from_home(&home).unwrap();
    assert_eq!(c.idle_exit_seconds, 3);
    assert_eq!(c.backup_keep, 2);
    assert_eq!(c.max_connections, 4);
}

#[test]
fn missing_config_file_uses_defaults() {
    let t = TestRoot::new("cfg-missing");
    let home = t.config_home();
    std::fs::create_dir_all(&home).unwrap();
    assert_eq!(
        SwarmConfig::load_from_home(&home).unwrap(),
        SwarmConfig::default()
    );
}

#[test]
fn malformed_json_error_mentions_config_json() {
    let t = TestRoot::new("cfg-malformed");
    let home = t.config_home();
    write_config(&home, r#"{"swarm":{"backupKeep":}"#);
    let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
    assert!(err.contains("config.json"), "{err}");
}

#[test]
fn non_object_document_and_non_object_swarm_are_rejected() {
    for contents in ["[]", "\"hello\"", "42", "null"] {
        let t = TestRoot::new("cfg-doc");
        let home = t.config_home();
        write_config(&home, contents);
        let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
        assert!(err.contains("config.json"), "{contents}: {err}");
    }
    for contents in [r#"{"swarm":[]}"#, r#"{"swarm":"x"}"#, r#"{"swarm":null}"#] {
        let t = TestRoot::new("cfg-swarm-shape");
        let home = t.config_home();
        write_config(&home, contents);
        let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
        assert!(err.contains("swarm"), "{contents}: {err}");
    }
}

#[test]
fn type_error_names_the_camel_case_key() {
    let t = TestRoot::new("cfg-type");
    let home = t.config_home();
    write_config(&home, r#"{"swarm":{"backupKeep":"7"}}"#);
    let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
    assert!(err.contains("backupKeep"), "{err}");
}

#[test]
fn unknown_swarm_key_is_rejected_by_name() {
    let t = TestRoot::new("cfg-unknown");
    let home = t.config_home();
    write_config(&home, r#"{"swarm":{"backupKept":7}}"#);
    let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
    assert!(err.contains("backupKept"), "{err}");
}

#[test]
fn out_of_range_value_loaded_from_file_names_the_key() {
    let t = TestRoot::new("cfg-range");
    let home = t.config_home();
    write_config(&home, r#"{"swarm":{"backupKeep":0}}"#);
    let err = SwarmConfig::load_from_home(&home).unwrap_err().to_string();
    assert!(err.contains("backupKeep"), "{err}");
}

#[test]
fn root_precedence_is_flag_then_env_then_config_then_home() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env_clear = EnvVarGuard::remove("TANGO_SWARM_HOME");
    let t = TestRoot::new("root");
    let home = t.config_home();
    let explicit = t.path.join("explicit");
    let configured = t.path.join("from-config");
    let from_env = t.path.join("from-env");

    // CLI --root beats env, config, and home.
    {
        let _env = EnvVarGuard::set("TANGO_SWARM_HOME", from_env.to_str().unwrap());
        assert_eq!(
            SwarmRoot::resolve_with_config(Some(&explicit), Some(&configured), Some(&home))
                .path(),
            explicit
        );
        // Non-empty TANGO_SWARM_HOME beats config root and home.
        assert_eq!(
            SwarmRoot::resolve_with_config(None, Some(&configured), Some(&home)).path(),
            from_env
        );
        assert_eq!(
            SwarmRoot::from_env_or_home(Some(&home)).path(),
            from_env
        );
    }

    // Empty TANGO_SWARM_HOME does not count; config root is used next.
    {
        let _env = EnvVarGuard::set("TANGO_SWARM_HOME", "");
        assert_eq!(
            SwarmRoot::resolve_with_config(None, Some(&configured), Some(&home)).path(),
            configured
        );
    }

    // No env, no config root: `<tango home>/swarm`.
    assert_eq!(
        SwarmRoot::resolve_with_config(None, None, Some(&home)).path(),
        home.join("swarm")
    );
    // `resolve` delegates with no config root.
    assert_eq!(
        SwarmRoot::resolve(None, Some(&home)).path(),
        home.join("swarm")
    );
    assert_eq!(
        SwarmRoot::resolve(Some(&explicit), Some(&home)).path(),
        explicit
    );
    assert_eq!(
        SwarmRoot::from_env_or_home(Some(&home)).path(),
        home.join("swarm")
    );
    // Empty config root falls through to home.
    assert_eq!(
        SwarmRoot::resolve_with_config(None, Some(Path::new("")), Some(&home)).path(),
        home.join("swarm")
    );
}

#[test]
fn config_root_from_file_is_used_by_resolve_with_config() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env_clear = EnvVarGuard::remove("TANGO_SWARM_HOME");
    let t = TestRoot::new("root-cfg-file");
    let home = t.config_home();
    let configured = t.path.join("configured-root");
    let doc = serde_json::json!({ "swarm": { "root": configured.to_string_lossy() } });
    write_config(&home, &doc.to_string());
    let cfg = SwarmConfig::load_from_home(&home).unwrap();
    assert_eq!(cfg.root.as_deref(), Some(configured.as_path()));
    let root = SwarmRoot::resolve_with_config(None, cfg.root.as_deref(), Some(&home));
    assert_eq!(root.path(), configured);
}

#[test]
fn ensure_dirs_creates_layout_with_private_root() {
    let t = TestRoot::new("layout");
    let root = SwarmRoot::at(t.path.join("root"));
    root.ensure_dirs().unwrap();
    for p in [
        root.path().to_path_buf(),
        root.db_dir(),
        root.run_dir(),
        root.objects_dir().join("tmp"),
        root.backups_dir(),
        root.restore_dir(),
        root.path().join("logs"),
    ] {
        assert!(p.is_dir(), "missing directory {}", p.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(root.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
}

#[test]
fn short_unix_endpoint_stays_run_r_sock() {
    let t = TestRoot::new("endpoint-short");
    let root = SwarmRoot::at(t.path.join("r"));
    #[cfg(unix)]
    {
        let socket = root.default_socket();
        if socket.as_os_str().len() <= 100 {
            assert_eq!(root.endpoint().as_str(), socket.to_string_lossy());
        }
    }
    let _ = root;
}

#[test]
fn hashed_endpoint_is_stable_before_and_after_root_creation() {
    let t = TestRoot::new("endpoint");
    let deep_name = "a".repeat(120);
    let deep = t.path.join(&deep_name);
    let root = SwarmRoot::at(&deep);
    let before = root.endpoint();
    root.ensure_dirs().unwrap();
    let after = root.endpoint();
    assert_eq!(before, after);

    // `.`/`..` spellings normalize to the same hashed endpoint.
    let dotted = SwarmRoot::at(t.path.join("missing").join("..").join(&deep_name));
    assert_eq!(dotted.endpoint(), after);

    let rendered = after.as_str();
    #[cfg(unix)]
    {
        assert!(rendered.len() <= 108, "{rendered}");
        let uid = unsafe { libc::getuid() }.to_string();
        let prefix = format!("/tmp/tango-swarm-{uid}-");
        assert!(rendered.starts_with(&prefix), "{rendered}");
        assert!(rendered.ends_with(".sock"), "{rendered}");
        let hash = &rendered[prefix.len()..rendered.len() - ".sock".len()];
        assert_eq!(hash.len(), 12, "{rendered}");
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{rendered}");
    }
    #[cfg(not(unix))]
    {
        assert!(
            rendered.starts_with(r"\\.\pipe\tango-swarm-"),
            "{rendered}"
        );
        assert_eq!(
            rendered,
            SwarmRoot::at(&deep).endpoint().as_str()
        );
        assert_ne!(
            rendered,
            SwarmRoot::at(t.path.join("other")).endpoint().as_str()
        );
    }
}

#[cfg(unix)]
#[test]
fn unix_symlink_and_target_share_hashed_endpoint() {
    use std::os::unix::fs::symlink;
    let t = TestRoot::new("endpoint-link");
    let real = t.path.join("real-root");
    std::fs::create_dir_all(&real).unwrap();
    let link = t.path.join("link-root");
    symlink(&real, &link).unwrap();

    let deep_name = "b".repeat(120);
    let via_target = SwarmRoot::at(real.join(&deep_name));
    let via_link = SwarmRoot::at(link.join(&deep_name));
    assert_eq!(via_target.endpoint(), via_link.endpoint());

    // And a symlink spelling of the root itself matches its target root.
    let link_root = SwarmRoot::at(&link);
    let target_root = SwarmRoot::at(&real);
    assert_eq!(link_root.endpoint(), target_root.endpoint());
    link_root.ensure_dirs().unwrap();
    assert_eq!(link_root.endpoint(), target_root.endpoint());
    assert_eq!(via_link.endpoint(), SwarmRoot::at(link.join(&deep_name)).endpoint());
}

#[test]
fn cli_usage_error_exits_2() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tango-swarm-runtime"))
        .arg("definitely-not-a-command")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn proxy_routes_are_independent_and_validated_even_without_a_default() {
    use serde_json::json;
    let t = TestRoot::new("proxy-routes");
    let home = t.config_home();
    let route = json!({"url":"https://b.example/v1/chat/completions","secretName":"key-b","model":"b"});
    let mut proxy = json!({"routes":{"sw-b":route}});
    let load = |proxy: &serde_json::Value| {
        write_config(&home, &json!({"swarm":{"modelProxy":proxy}}).to_string());
        SwarmConfig::load_from_home(&home)
    };
    load(&proxy).unwrap();
    load(&json!({"taskRoutes":{"t-one":route}})).unwrap();
    assert!(load(&json!({"taskRoutes":{"sw-one":route}})).is_err());
    assert!(load(&json!({"taskRoutes":{"t-one":{"model":"missing"}}})).is_err());
    assert!(load(&json!({"routes":{"sw-b":{"model":"x","url":"https://b.example/x","secretName":"k","taskRoutes":{"t-nested":route}}}})).is_err());
    for bad in [json!({"model":"missing"}), json!({"routes":{"sw-b":route}})] {
        assert!(load(&json!({"routes":{"sw-a":bad}})).is_err());
    }
    assert!(load(&json!({"routes":{" ":route}})).is_err());
    proxy["routes"]["sw-b"]["maxResponseBytes"] = json!(1);
    assert!(load(&proxy).is_err());
}

#[test]
fn model_proxy_config_parses_defaults_and_rejects_invalid_targets() {
    let t = TestRoot::new("model-proxy-config");
    let home = t.config_home();
    write_config(
        &home,
        &serde_json::json!({"swarm": {"modelProxy": {
            "url": "https://api.example.com/v1/chat/completions",
            "secretName": "provider-key",
            "model": "provider-model"
        }}})
        .to_string(),
    );
    let cfg = SwarmConfig::load_from_home(&home).unwrap();
    let proxy = cfg.model_proxy.expect("model proxy configured");
    assert_eq!(proxy.url, "https://api.example.com/v1/chat/completions");
    assert_eq!(proxy.secret_name, "provider-key");
    assert_eq!(proxy.model, "provider-model");
    assert_eq!(proxy.max_response_bytes, 524_288);
    assert_eq!(proxy.read_timeout_ms, 180_000);
    assert_eq!(proxy.input_price_cny_per_million_tokens, 0.0);
    assert_eq!(proxy.output_price_cny_per_million_tokens, 0.0);
    assert!(proxy.model_pricing().is_none());

    write_config(
        &home,
        &serde_json::json!({"swarm": {"modelProxy": {
            "url": "https://api.example.com/v1/chat/completions",
            "secretName": "provider-key",
            "model": "provider-model",
            "inputPriceCnyPerMillionTokens": 2.5,
            "outputPriceCnyPerMillionTokens": 10.0
        }}})
        .to_string(),
    );
    let priced = SwarmConfig::load_from_home(&home).unwrap();
    let proxy = priced.model_proxy.expect("model proxy configured");
    assert_eq!(proxy.input_price_cny_per_million_tokens, 2.5);
    assert_eq!(proxy.output_price_cny_per_million_tokens, 10.0);
    let pricing = proxy.model_pricing().expect("pricing enabled");
    assert_eq!(pricing.input_cny_per_million_tokens, 2.5);
    assert_eq!(pricing.output_cny_per_million_tokens, 10.0);

    for bad in [
        serde_json::json!({"url": "http://api.example.com/v1", "secretName": "k", "model": "m"}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "", "model": "m"}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": " "}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": "m", "maxResponseBytes": 2_000_000}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": "m", "maxResponseBytes": 1_048_576}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": "m", "unknown": true}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": "m", "inputPriceCnyPerMillionTokens": -1.0}),
        serde_json::json!({"url": "https://api.example.com/v1", "secretName": "k", "model": "m", "outputPriceCnyPerMillionTokens": -0.5}),
    ] {
        write_config(&home, &serde_json::json!({"swarm": {"modelProxy": bad}}).to_string());
        assert!(SwarmConfig::load_from_home(&home).is_err(), "{bad}");
    }
}
