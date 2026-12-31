use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RiskPolicy {
    /// Action kinds (exact or prefix, e.g. "email.") that are always prohibited.
    pub forbidden_kinds: Vec<String>,
    /// Action kinds that require explicit approval regardless of autonomy mode.
    pub require_approval_kinds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelProxyConfig {
    /// Independent, complete routes keyed by exact Swarm ID. No recursive routing.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub routes: std::collections::BTreeMap<String, ModelProxyConfig>,
    /// Explicit operator-approved model route per full task ID; takes precedence
    /// over its Swarm route. Workers cannot select a model or route.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub task_routes: std::collections::BTreeMap<String, ModelProxyConfig>,
    /// OpenAI-compatible chat-completions endpoint.
    pub url: String,
    /// Secret Broker reference name resolved inside the Runtime only.
    pub secret_name: String,
    /// Provider model id written into the upstream request body.
    pub model: String,
    pub connect_timeout_ms: u64,
    pub read_timeout_ms: u64,
    pub write_timeout_ms: u64,
    /// Maximum buffered SSE body size; defaults below the 1 MiB IPC frame limit.
    pub max_response_bytes: usize,
    /// Optional upstream admission controls; zero concurrency/window means unlimited.
    pub max_concurrent: u64,
    pub rate_window_ms: u64,
    pub rate_burst: u64,
    pub max_retries: u64,
    pub retry_base_delay_ms: u64,
    pub retry_max_delay_ms: u64,
    /// Optional billing price in CNY per million input (prompt) tokens.
    /// Zero disables billing when both rates are zero (historical behavior).
    pub input_price_cny_per_million_tokens: f64,
    /// Optional billing price in CNY per million output (completion) tokens.
    pub output_price_cny_per_million_tokens: f64,
}

impl Default for ModelProxyConfig {
    fn default() -> Self {
        Self {
            routes: Default::default(),
            task_routes: Default::default(),
            url: String::new(),
            secret_name: String::new(),
            model: String::new(),
            connect_timeout_ms: 5_000,
            read_timeout_ms: 180_000,
            write_timeout_ms: 10_000,
            max_response_bytes: 524_288,
            max_concurrent: 4,
            rate_window_ms: 0,
            rate_burst: 1,
            max_retries: 2,
            retry_base_delay_ms: crate::model_proxy::DEFAULT_RETRY_BASE_DELAY_MS,
            retry_max_delay_ms: crate::model_proxy::DEFAULT_RETRY_MAX_DELAY_MS,
            input_price_cny_per_million_tokens: 0.0,
            output_price_cny_per_million_tokens: 0.0,
        }
    }
}

impl ModelProxyConfig {
    /// Billing pricing when at least one rate is positive; `None` keeps the
    /// historical unconfigured billing behavior.
    pub fn model_pricing(&self) -> Option<crate::model_proxy::ModelPricing> {
        crate::model_proxy::ModelPricing::from_rates(
            self.input_price_cny_per_million_tokens,
            self.output_price_cny_per_million_tokens,
        )
    }

    pub(crate) fn upstream_guard(&self) -> Result<crate::model_proxy::UpstreamGuard, ConfigError> {
        use crate::model_proxy::{UpstreamAdmission, UpstreamGuard, UpstreamRetryPolicy};
        UpstreamGuard::new(
            UpstreamAdmission {
                max_concurrent: self.max_concurrent,
                window_ms: self.rate_window_ms,
                burst: self.rate_burst,
            },
            UpstreamRetryPolicy {
                max_retries: self.max_retries,
                base_delay_ms: self.retry_base_delay_ms,
                max_delay_ms: self.retry_max_delay_ms,
                max_retry_after_ms: self.retry_max_delay_ms.min(60_000),
                ..Default::default()
            },
        )
        .map_err(|e| ConfigError::Invalid(format!("modelProxy admission: {e}")))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct SwarmConfig {
    pub root: Option<PathBuf>,
    /// Optional Runtime-arbitrated model upstream for native stdio-relay workers.
    pub model_proxy: Option<ModelProxyConfig>,
    pub idle_exit_seconds: u64,
    pub backup_every_minutes: u64,
    pub backup_keep: usize,
    pub max_connections: usize,
    pub max_frame_bytes: usize,
    pub handshake_timeout_ms: u64,
    pub shutdown_grace_ms: u64,
    pub log_level: String,
    /// Local command-center HTTP port bound to 127.0.0.1; 0 disables the dashboard.
    pub dashboard_port: u16,
    /// Local risk policy applied ahead of Swarm autonomy modes.
    pub risk_policy: RiskPolicy,
    /// Runtime-wide cap on active task leases across all Swarms; 0 means unlimited.
    pub global_max_concurrency: u64,
    pub max_recursion_depth: i64,
    pub stall_timeout_ms: i64,
    /// When true, an idle Runtime probes `upgradeBinary` (or its own replaced
    /// executable) and prepares adoption of a newer version.
    pub upgrade_auto_adopt: bool,
    /// Optional candidate executable for idle upgrade adoption.
    pub upgrade_binary: Option<PathBuf>,
    /// How often idle adoption probes the candidate binary; 0 disables probing.
    pub upgrade_check_seconds: u64,
    /// Maximum proactive proposals per Swarm (0 = unlimited).
    pub proactive_message_budget: u64,
    /// Maximum estimated proactive reasoning cost per Swarm in CNY (0 = unlimited).
    pub proactive_reasoning_budget_cny: f64,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            root: None,
            model_proxy: None,
            idle_exit_seconds: 60,
            backup_every_minutes: 60,
            backup_keep: 7,
            max_connections: 32,
            max_frame_bytes: 1_048_576,
            handshake_timeout_ms: 2000,
            shutdown_grace_ms: 5000,
            log_level: "info".into(),
            dashboard_port: 0,
            risk_policy: RiskPolicy::default(),
            global_max_concurrency: 0,
            max_recursion_depth: 3,
            stall_timeout_ms: 600_000,
            upgrade_auto_adopt: false,
            upgrade_binary: None,
            upgrade_check_seconds: 30,
            proactive_message_budget: 0,
            proactive_reasoning_budget_cny: 0.0,
        }
    }
}

impl SwarmConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.backup_keep == 0 {
            return Err(ConfigError::Invalid("backupKeep must be >= 1".into()));
        }
        if !(4096..=16 * 1024 * 1024).contains(&self.max_frame_bytes) {
            return Err(ConfigError::Invalid(
                "maxFrameBytes must be in 4096..=16777216".into(),
            ));
        }
        if self.max_connections == 0 {
            return Err(ConfigError::Invalid("maxConnections must be > 0".into()));
        }
        if self.handshake_timeout_ms < 100 {
            return Err(ConfigError::Invalid(
                "handshakeTimeoutMs must be >= 100".into(),
            ));
        }
        if !matches!(self.log_level.as_str(), "error" | "warn" | "info" | "debug") {
            return Err(ConfigError::Invalid(
                "logLevel must be error|warn|info|debug".into(),
            ));
        }
        for (field, list) in [
            (
                "riskPolicy.forbiddenKinds",
                &self.risk_policy.forbidden_kinds,
            ),
            (
                "riskPolicy.requireApprovalKinds",
                &self.risk_policy.require_approval_kinds,
            ),
        ] {
            for entry in list {
                if entry.trim().is_empty() {
                    return Err(ConfigError::Invalid(format!(
                        "{field} must contain non-empty strings"
                    )));
                }
            }
        }
        if self.global_max_concurrency > 10_000 {
            return Err(ConfigError::Invalid(
                "globalMaxConcurrency must be <= 10000".into(),
            ));
        }
        if !(0..=16).contains(&self.max_recursion_depth) {
            return Err(ConfigError::Invalid(
                "maxRecursionDepth must be in 0..=16".into(),
            ));
        }
        if !(10..=86_400_000).contains(&self.stall_timeout_ms) {
            return Err(ConfigError::Invalid(
                "stallTimeoutMs must be in 10..=86400000".into(),
            ));
        }
        if let Some(proxy) = &self.model_proxy {
            for (id, route) in &proxy.routes {
                if !id.starts_with("sw-") || id.len() <= 3 || id.chars().any(|c| c.is_whitespace() || c.is_control())
                    || !route.routes.is_empty() || !route.task_routes.is_empty()
                {
                    return Err(ConfigError::Invalid("modelProxy.routes requires full swarm IDs and non-nested routes".into()));
                }
                self.validate_proxy(route).map_err(|e| ConfigError::Invalid(format!("modelProxy.routes.{id}: {e}")))?;
            }
            for (id, route) in &proxy.task_routes {
                if !id.starts_with("t-") || id.len() <= 2 || id.chars().any(|c| c.is_whitespace() || c.is_control())
                    || !route.routes.is_empty() || !route.task_routes.is_empty()
                {
                    return Err(ConfigError::Invalid("modelProxy.taskRoutes requires full task IDs and non-nested routes".into()));
                }
                self.validate_proxy(route).map_err(|e| ConfigError::Invalid(format!("modelProxy.taskRoutes.{id}: {e}")))?;
            }
            if (proxy.routes.is_empty() && proxy.task_routes.is_empty()) || !proxy.url.is_empty() || !proxy.secret_name.is_empty() || !proxy.model.is_empty() {
                self.validate_proxy(proxy)?;
            }
        }
        Ok(())
    }

    fn validate_proxy(&self, proxy: &ModelProxyConfig) -> Result<(), ConfigError> {
            proxy.upstream_guard()?;
            if proxy.url.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "modelProxy.url must not be empty".into(),
                ));
            }
            crate::model_proxy::ProviderTarget::new(&proxy.url)
                .map_err(|error| ConfigError::Invalid(format!("modelProxy.url: {error}")))?;
            if proxy.secret_name.trim().is_empty()
                || proxy
                    .secret_name
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(ConfigError::Invalid(
                    "modelProxy.secretName must be a non-empty secret reference name".into(),
                ));
            }
            if proxy.model.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "modelProxy.model must not be empty".into(),
                ));
            }
            if !(100..=600_000).contains(&proxy.connect_timeout_ms) {
                return Err(ConfigError::Invalid(
                    "modelProxy.connectTimeoutMs must be in 100..=600000".into(),
                ));
            }
            if !(100..=600_000).contains(&proxy.read_timeout_ms) {
                return Err(ConfigError::Invalid(
                    "modelProxy.readTimeoutMs must be in 100..=600000".into(),
                ));
            }
            if !(100..=600_000).contains(&proxy.write_timeout_ms) {
                return Err(ConfigError::Invalid(
                    "modelProxy.writeTimeoutMs must be in 100..=600000".into(),
                ));
            }
            if !(1024..=1_572_864).contains(&proxy.max_response_bytes) {
                return Err(ConfigError::Invalid(
                    "modelProxy.maxResponseBytes must be in 1024..=1572864".into(),
                ));
            }
            if proxy.max_response_bytes >= self.max_frame_bytes {
                return Err(ConfigError::Invalid(
                    "modelProxy.maxResponseBytes must be smaller than maxFrameBytes".into(),
                ));
            }
            for (field, value) in [
                (
                    "modelProxy.inputPriceCnyPerMillionTokens",
                    proxy.input_price_cny_per_million_tokens,
                ),
                (
                    "modelProxy.outputPriceCnyPerMillionTokens",
                    proxy.output_price_cny_per_million_tokens,
                ),
            ] {
                if !value.is_finite() || value < 0.0 {
                    return Err(ConfigError::Invalid(format!(
                        "{field} must be a finite non-negative number"
                    )));
                }
            }
        Ok(())
    }

    pub fn load_from_home(home: &Path) -> Result<Self, ConfigError> {
        let path = home.join("config.json");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path).map_err(|e| ConfigError::Io(e.to_string()))?;
        let doc: Value = serde_json::from_str(&text)
            .map_err(|e| ConfigError::Invalid(format!("config.json: {e}")))?;
        let doc = doc.as_object().ok_or_else(|| {
            ConfigError::Invalid("config.json: top-level JSON value must be an object".into())
        })?;
        let cfg = match doc.get("swarm") {
            None => Self::default(),
            Some(value) => parse_swarm_object(value)?,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

fn parse_swarm_object(value: &Value) -> Result<SwarmConfig, ConfigError> {
    let object = value.as_object().ok_or_else(|| {
        ConfigError::Invalid("config.json: \"swarm\" must be a JSON object".into())
    })?;
    let mut cfg = SwarmConfig::default();
    for (key, value) in object {
        match key.as_str() {
            "root" => cfg.root = parse_field::<Option<PathBuf>>(key, value)?,
            "modelProxy" => cfg.model_proxy = parse_field::<Option<ModelProxyConfig>>(key, value)?,
            "idleExitSeconds" => cfg.idle_exit_seconds = parse_field::<u64>(key, value)?,
            "backupEveryMinutes" => {
                cfg.backup_every_minutes = parse_field::<u64>(key, value)?;
            }
            "backupKeep" => cfg.backup_keep = parse_field::<usize>(key, value)?,
            "maxConnections" => cfg.max_connections = parse_field::<usize>(key, value)?,
            "maxFrameBytes" => cfg.max_frame_bytes = parse_field::<usize>(key, value)?,
            "handshakeTimeoutMs" => {
                cfg.handshake_timeout_ms = parse_field::<u64>(key, value)?;
            }
            "shutdownGraceMs" => {
                cfg.shutdown_grace_ms = parse_field::<u64>(key, value)?;
            }
            "logLevel" => cfg.log_level = parse_field::<String>(key, value)?,
            "dashboardPort" => cfg.dashboard_port = parse_field::<u16>(key, value)?,
            "riskPolicy" => cfg.risk_policy = parse_field::<RiskPolicy>(key, value)?,
            "globalMaxConcurrency" => cfg.global_max_concurrency = parse_field::<u64>(key, value)?,
            "maxRecursionDepth" => cfg.max_recursion_depth = parse_field::<i64>(key, value)?,
            "stallTimeoutMs" => cfg.stall_timeout_ms = parse_field::<i64>(key, value)?,
            unknown => {
                return Err(ConfigError::Invalid(format!(
                    "config.json: unknown key \"swarm.{unknown}\""
                )));
            }
        }
    }
    Ok(cfg)
}

fn parse_field<T: DeserializeOwned>(key: &str, value: &Value) -> Result<T, ConfigError> {
    serde_json::from_value(value.clone())
        .map_err(|e| ConfigError::Invalid(format!("config.json: swarm.{key}: {e}")))
}

#[derive(Debug)]
pub enum ConfigError {
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Invalid(s) => write!(f, "{s}"),
            ConfigError::Io(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for ConfigError {}
