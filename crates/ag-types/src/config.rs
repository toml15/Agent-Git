//! @ag:role 5-layer runtime configuration schema, loader, and per-field provenance tracker.
//! @ag:gotcha Precedence is strictly `Default` -> `GlobalFile` -> `RepoFile` -> `Env` (`AG_*`) -> `CliFlag`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::error::{AgError, AgResult};

/// Default repository config file written by `ag init` when `.ag/config.toml` does not yet exist.
pub const DEFAULT_CONFIG_TOML: &str = r#"# Project configuration for agent-git (`ag`)
# Precedence: Defaults -> ~/.config/ag/config.toml -> .ag/config.toml -> AG_* env -> CLI flags

[mode]
backend = "auto"               # "auto" | "standalone" | "daemon"
auto_spawn_daemon = false
daemon_idle_timeout_s = 900
socket_connect_timeout_ms = 50

[features]
worktrees = true
checkpoints = true
verify_gate = true
leases = true
ast_leases = false             # Enable for tree-sitter symbol-level leases & AST diff summaries
comms = false                  # Enable for multi-agent event bus & conflict tickets
shadow_merge = false           # Enable for speculative cross-worktree conflict checks
repo_map = true                # Deterministic STRUCTURE.md / compact repo map generator
metrics_collection = true

[repo_map]
output_path = "STRUCTURE.md"
auto_update_on_promote = true  # Regenerate on promote to avoid parallel worktree conflicts
verify_mode = "warn"           # "off" | "warn" | "strict"
require_annotations = false    # true = flag source files missing @ag:role
max_depth = 4
split_threshold_files = 40
include_ast_symbols = false

[verify]
commands = []                  # e.g. ["cargo test --quiet"]
timeout_s = 300
fail_fast = true

[limits]
max_active_worktrees = 8
max_event_retention_days = 7
sqlite_cache_kb = 4096
conflict_ticket_max_rounds = 2
broadcast_channel_capacity = 256
max_output_bytes = 8192        # Hard cap for compact/MCP outputs (0 = unlimited)
verify_log_tail_lines = 40

[observability]
verbosity = "warn"             # "off" | "error" | "warn" | "info" | "debug" | "trace"
format = "human"               # "human" | "json" | "jsonl" | "compact"
timing = false
trace_export = "off"           # "off" | "jsonl" | "chrome-trace"
trace_dir = ".ag/traces"
"#;

/// Layer from which a configuration setting's final value originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    Default,
    GlobalFile,
    RepoFile,
    Env,
    CliFlag,
}

impl ConfigSource {
    /// Short label used in human tables and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::GlobalFile => "global",
            Self::RepoFile => "repo",
            Self::Env => "env",
            Self::CliFlag => "cli",
        }
    }
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Single resolved configuration key-value pair with provenance metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEntry {
    /// Dotted setting key (e.g. `features.repo_map`).
    pub key: String,
    /// Rendered effective value.
    pub value: String,
    /// Layer that supplied this effective value.
    pub source: ConfigSource,
    /// Optional provenance detail (file path, environment variable name, or CLI flag).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Internal provenance record stored per dotted key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub source: ConfigSource,
    pub detail: Option<String>,
}

impl Provenance {
    fn default_origin() -> Self {
        Self {
            source: ConfigSource::Default,
            detail: None,
        }
    }

    fn with_detail(source: ConfigSource, detail: impl Into<String>) -> Self {
        Self {
            source,
            detail: Some(detail.into()),
        }
    }
}

/// Execution backend mode (`auto`, `standalone`, or `daemon`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendMode {
    Auto,
    Standalone,
    Daemon,
}

impl BackendMode {
    /// Canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Standalone => "standalone",
            Self::Daemon => "daemon",
        }
    }
}

impl fmt::Display for BackendMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackendMode {
    type Err = AgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "standalone" => Ok(Self::Standalone),
            "daemon" => Ok(Self::Daemon),
            other => Err(AgError::Config {
                message: format!(
                    "invalid mode.backend `{other}`; expected one of: auto, standalone, daemon"
                ),
            }),
        }
    }
}

/// Repo-map verification strictness during `ag verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepoMapVerifyMode {
    Off,
    Warn,
    Strict,
}

impl RepoMapVerifyMode {
    /// Canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Strict => "strict",
        }
    }
}

impl fmt::Display for RepoMapVerifyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RepoMapVerifyMode {
    type Err = AgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "warn" => Ok(Self::Warn),
            "strict" => Ok(Self::Strict),
            other => Err(AgError::Config {
                message: format!(
                    "invalid repo_map.verify_mode `{other}`; expected one of: off, warn, strict"
                ),
            }),
        }
    }
}

/// Logging verbosity levels written exclusively to `stderr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verbosity {
    Off,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Verbosity {
    /// Canonical string identifier compatible with `tracing` directives.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl fmt::Display for Verbosity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Verbosity {
    type Err = AgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "error" => Ok(Self::Error),
            "warn" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            other => Err(AgError::Config {
                message: format!(
                    "invalid observability.verbosity `{other}`; expected one of: off, error, warn, info, debug, trace"
                ),
            }),
        }
    }
}

/// Supported command output formats written exclusively to `stdout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    Human,
    Json,
    Jsonl,
    Compact,
}

impl OutputFormat {
    /// Canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
            Self::Compact => "compact",
        }
    }
}

impl fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OutputFormat {
    type Err = AgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "human" => Ok(Self::Human),
            "json" => Ok(Self::Json),
            "jsonl" => Ok(Self::Jsonl),
            "compact" => Ok(Self::Compact),
            other => Err(AgError::Config {
                message: format!(
                    "invalid observability.format `{other}`; expected one of: human, json, jsonl, compact"
                ),
            }),
        }
    }
}

/// Trace export format configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TraceExport {
    Off,
    Jsonl,
    ChromeTrace,
}

impl TraceExport {
    /// Canonical string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Jsonl => "jsonl",
            Self::ChromeTrace => "chrome-trace",
        }
    }
}

impl fmt::Display for TraceExport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TraceExport {
    type Err = AgError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "jsonl" => Ok(Self::Jsonl),
            "chrome-trace" | "chrome_trace" => Ok(Self::ChromeTrace),
            other => Err(AgError::Config {
                message: format!(
                    "invalid observability.trace_export `{other}`; expected one of: off, jsonl, chrome-trace"
                ),
            }),
        }
    }
}

/// `[mode]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeConfig {
    pub backend: BackendMode,
    pub auto_spawn_daemon: bool,
    pub daemon_idle_timeout_s: u64,
    pub socket_connect_timeout_ms: u64,
}

impl Default for ModeConfig {
    fn default() -> Self {
        Self {
            backend: BackendMode::Auto,
            auto_spawn_daemon: false,
            daemon_idle_timeout_s: 900,
            socket_connect_timeout_ms: 50,
        }
    }
}

/// `[features]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct FeaturesConfig {
    pub worktrees: bool,
    pub checkpoints: bool,
    pub verify_gate: bool,
    pub leases: bool,
    pub ast_leases: bool,
    pub comms: bool,
    pub shadow_merge: bool,
    pub repo_map: bool,
    pub metrics_collection: bool,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            worktrees: true,
            checkpoints: true,
            verify_gate: true,
            leases: true,
            ast_leases: false,
            comms: false,
            shadow_merge: false,
            repo_map: true,
            metrics_collection: true,
        }
    }
}

/// `[repo_map]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMapConfig {
    pub output_path: String,
    pub auto_update_on_promote: bool,
    pub verify_mode: RepoMapVerifyMode,
    pub require_annotations: bool,
    pub max_depth: usize,
    pub split_threshold_files: usize,
    pub include_ast_symbols: bool,
}

impl Default for RepoMapConfig {
    fn default() -> Self {
        Self {
            output_path: "STRUCTURE.md".to_string(),
            auto_update_on_promote: true,
            verify_mode: RepoMapVerifyMode::Warn,
            require_annotations: false,
            max_depth: 4,
            split_threshold_files: 40,
            include_ast_symbols: false,
        }
    }
}

/// `[verify]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyConfig {
    pub commands: Vec<String>,
    pub timeout_s: u64,
    pub fail_fast: bool,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            timeout_s: 300,
            fail_fast: true,
        }
    }
}

/// `[limits]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsConfig {
    pub max_active_worktrees: usize,
    pub max_event_retention_days: u64,
    pub sqlite_cache_kb: u32,
    pub conflict_ticket_max_rounds: u32,
    pub broadcast_channel_capacity: usize,
    pub max_output_bytes: usize,
    pub verify_log_tail_lines: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_active_worktrees: 8,
            max_event_retention_days: 7,
            sqlite_cache_kb: 4096,
            conflict_ticket_max_rounds: 2,
            broadcast_channel_capacity: 256,
            max_output_bytes: 8192,
            verify_log_tail_lines: 40,
        }
    }
}

/// `[observability]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservabilityConfig {
    pub verbosity: Verbosity,
    pub format: OutputFormat,
    pub timing: bool,
    pub trace_export: TraceExport,
    pub trace_dir: String,
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        Self {
            verbosity: Verbosity::Warn,
            format: OutputFormat::Human,
            timing: false,
            trace_export: TraceExport::Off,
            trace_dir: ".ag/traces".to_string(),
        }
    }
}

/// Complete runtime configuration for `agent-git`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub mode: ModeConfig,
    pub features: FeaturesConfig,
    pub repo_map: RepoMapConfig,
    pub verify: VerifyConfig,
    pub limits: LimitsConfig,
    pub observability: ObservabilityConfig,
}

/// Layer 5 CLI flag overrides applied on top of files and environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct CliConfigOverrides {
    pub backend: Option<(BackendMode, &'static str)>,
    pub no_comms: bool,
    pub no_repo_map: bool,
    pub no_ast_leases: bool,
    pub no_shadow_merge: bool,
    pub max_output_bytes: Option<(usize, &'static str)>,
    pub format: Option<OutputFormat>,
    pub verbosity: Option<(Verbosity, &'static str)>,
    pub timing: bool,
}

/// Resolved configuration paired with per-key provenance across all 5 layers.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub config: Config,
    pub provenance: BTreeMap<String, Provenance>,
    pub global_config_path: Option<PathBuf>,
    pub repo_config_path: Option<PathBuf>,
}

impl ResolvedConfig {
    /// Returns the provenance record for a dotted key (e.g. `features.comms`).
    #[must_use]
    pub fn provenance_of(&self, key: &str) -> ConfigSource {
        self.provenance
            .get(key)
            .map_or(ConfigSource::Default, |p| p.source)
    }

    /// Returns all resolved configuration entries in canonical section order for `ag doctor --config`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn entries(&self) -> Vec<ConfigEntry> {
        let c = &self.config;
        let rows: Vec<(&str, String)> = vec![
            ("mode.backend", c.mode.backend.to_string()),
            (
                "mode.auto_spawn_daemon",
                c.mode.auto_spawn_daemon.to_string(),
            ),
            (
                "mode.daemon_idle_timeout_s",
                c.mode.daemon_idle_timeout_s.to_string(),
            ),
            (
                "mode.socket_connect_timeout_ms",
                c.mode.socket_connect_timeout_ms.to_string(),
            ),
            ("features.worktrees", c.features.worktrees.to_string()),
            ("features.checkpoints", c.features.checkpoints.to_string()),
            ("features.verify_gate", c.features.verify_gate.to_string()),
            ("features.leases", c.features.leases.to_string()),
            ("features.ast_leases", c.features.ast_leases.to_string()),
            ("features.comms", c.features.comms.to_string()),
            ("features.shadow_merge", c.features.shadow_merge.to_string()),
            ("features.repo_map", c.features.repo_map.to_string()),
            (
                "features.metrics_collection",
                c.features.metrics_collection.to_string(),
            ),
            ("repo_map.output_path", c.repo_map.output_path.clone()),
            (
                "repo_map.auto_update_on_promote",
                c.repo_map.auto_update_on_promote.to_string(),
            ),
            ("repo_map.verify_mode", c.repo_map.verify_mode.to_string()),
            (
                "repo_map.require_annotations",
                c.repo_map.require_annotations.to_string(),
            ),
            ("repo_map.max_depth", c.repo_map.max_depth.to_string()),
            (
                "repo_map.split_threshold_files",
                c.repo_map.split_threshold_files.to_string(),
            ),
            (
                "repo_map.include_ast_symbols",
                c.repo_map.include_ast_symbols.to_string(),
            ),
            (
                "verify.commands",
                serde_json::to_string(&c.verify.commands).unwrap_or_else(|_| "[]".to_string()),
            ),
            ("verify.timeout_s", c.verify.timeout_s.to_string()),
            ("verify.fail_fast", c.verify.fail_fast.to_string()),
            (
                "limits.max_active_worktrees",
                c.limits.max_active_worktrees.to_string(),
            ),
            (
                "limits.max_event_retention_days",
                c.limits.max_event_retention_days.to_string(),
            ),
            (
                "limits.sqlite_cache_kb",
                c.limits.sqlite_cache_kb.to_string(),
            ),
            (
                "limits.conflict_ticket_max_rounds",
                c.limits.conflict_ticket_max_rounds.to_string(),
            ),
            (
                "limits.broadcast_channel_capacity",
                c.limits.broadcast_channel_capacity.to_string(),
            ),
            (
                "limits.max_output_bytes",
                c.limits.max_output_bytes.to_string(),
            ),
            (
                "limits.verify_log_tail_lines",
                c.limits.verify_log_tail_lines.to_string(),
            ),
            (
                "observability.verbosity",
                c.observability.verbosity.to_string(),
            ),
            ("observability.format", c.observability.format.to_string()),
            ("observability.timing", c.observability.timing.to_string()),
            (
                "observability.trace_export",
                c.observability.trace_export.to_string(),
            ),
            ("observability.trace_dir", c.observability.trace_dir.clone()),
        ];

        rows.into_iter()
            .map(|(key, value)| {
                let prov = self
                    .provenance
                    .get(key)
                    .cloned()
                    .unwrap_or_else(Provenance::default_origin);
                ConfigEntry {
                    key: key.to_string(),
                    value,
                    source: prov.source,
                    detail: prov.detail,
                }
            })
            .collect()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialConfig {
    mode: Option<PartialModeConfig>,
    features: Option<PartialFeaturesConfig>,
    repo_map: Option<PartialRepoMapConfig>,
    verify: Option<PartialVerifyConfig>,
    limits: Option<PartialLimitsConfig>,
    observability: Option<PartialObservabilityConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialModeConfig {
    backend: Option<BackendMode>,
    auto_spawn_daemon: Option<bool>,
    daemon_idle_timeout_s: Option<u64>,
    socket_connect_timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialFeaturesConfig {
    worktrees: Option<bool>,
    checkpoints: Option<bool>,
    verify_gate: Option<bool>,
    leases: Option<bool>,
    ast_leases: Option<bool>,
    comms: Option<bool>,
    shadow_merge: Option<bool>,
    repo_map: Option<bool>,
    metrics_collection: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialRepoMapConfig {
    output_path: Option<String>,
    auto_update_on_promote: Option<bool>,
    verify_mode: Option<RepoMapVerifyMode>,
    require_annotations: Option<bool>,
    max_depth: Option<usize>,
    split_threshold_files: Option<usize>,
    include_ast_symbols: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialVerifyConfig {
    commands: Option<Vec<String>>,
    timeout_s: Option<u64>,
    fail_fast: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialLimitsConfig {
    max_active_worktrees: Option<usize>,
    max_event_retention_days: Option<u64>,
    sqlite_cache_kb: Option<u32>,
    conflict_ticket_max_rounds: Option<u32>,
    broadcast_channel_capacity: Option<usize>,
    max_output_bytes: Option<usize>,
    verify_log_tail_lines: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialObservabilityConfig {
    verbosity: Option<Verbosity>,
    format: Option<OutputFormat>,
    timing: Option<bool>,
    trace_export: Option<TraceExport>,
    trace_dir: Option<String>,
}

impl Config {
    /// Resolves configuration using the 5-layer precedence chain from the current environment.
    ///
    /// Layers: `Default -> GlobalFile -> RepoFile -> Env (AG_*) -> CliFlag`.
    ///
    /// # Errors
    /// Returns [`AgError::Config`] if a config file is unreadable/malformed or an `AG_*` env var is invalid.
    pub fn load(
        repo_root: Option<&Path>,
        cli_overrides: &CliConfigOverrides,
    ) -> AgResult<ResolvedConfig> {
        let global_path = discover_global_config_path();
        let repo_path = repo_root.map(|root| root.join(".ag").join("config.toml"));
        let env_vars: BTreeMap<String, String> = std::env::vars().collect();

        Self::load_with_sources(
            global_path.as_deref(),
            repo_path.as_deref(),
            &env_vars,
            cli_overrides,
        )
    }

    /// Deterministic loader accepting explicit paths and environment map (ideal for unit tests).
    ///
    /// # Errors
    /// Returns [`AgError::Config`] if any TOML file or `AG_*` environment variable is invalid.
    pub fn load_with_sources(
        global_path: Option<&Path>,
        repo_path: Option<&Path>,
        env_vars: &BTreeMap<String, String>,
        cli_overrides: &CliConfigOverrides,
    ) -> AgResult<ResolvedConfig> {
        let mut config = Self::default();
        let mut provenance = BTreeMap::new();
        let mut loaded_global = None;
        let mut loaded_repo = None;

        // Layer 2: Global User Config
        if let Some(path) = global_path {
            if path.is_file() {
                apply_toml_file(&mut config, &mut provenance, path, ConfigSource::GlobalFile)?;
                loaded_global = Some(path.to_path_buf());
            }
        }

        // Layer 3: Repository Config (<repo-root>/.ag/config.toml)
        if let Some(path) = repo_path {
            if path.is_file() {
                apply_toml_file(&mut config, &mut provenance, path, ConfigSource::RepoFile)?;
                loaded_repo = Some(path.to_path_buf());
            }
        }

        // Layer 4: Environment Variables (AG_<SECTION>__<KEY>)
        apply_env_vars(&mut config, &mut provenance, env_vars)?;

        // Layer 5: CLI Flag Overrides
        apply_cli_overrides(&mut config, &mut provenance, cli_overrides);

        Ok(ResolvedConfig {
            config,
            provenance,
            global_config_path: loaded_global,
            repo_config_path: loaded_repo,
        })
    }
}

/// Locates the global user configuration file according to XDG / platform conventions.
#[must_use]
pub fn discover_global_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("ag").join("config.toml"));
        }
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let candidate = PathBuf::from(&home)
            .join(".config")
            .join("ag")
            .join("config.toml");
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let appdata_candidate = PathBuf::from(appdata).join("ag").join("config.toml");
            if appdata_candidate.is_file() {
                return Some(appdata_candidate);
            }
        }
        return Some(candidate);
    }

    None
}

fn apply_toml_file(
    config: &mut Config,
    provenance: &mut BTreeMap<String, Provenance>,
    path: &Path,
    source: ConfigSource,
) -> AgResult<()> {
    let raw = std::fs::read_to_string(path).map_err(|err| AgError::Config {
        message: format!("failed to read config file `{}`: {err}", path.display()),
    })?;

    let partial: PartialConfig = toml::from_str(&raw).map_err(|err| AgError::Config {
        message: format!("failed to parse TOML in `{}`: {err}", path.display()),
    })?;

    let detail = path.display().to_string();
    apply_partial(config, provenance, partial, source, &detail);
    Ok(())
}

macro_rules! set_opt {
    ($target:expr, $prov:expr, $key:expr, $opt:expr, $source:expr, $detail:expr) => {
        if let Some(val) = $opt {
            $target = val;
            $prov.insert($key.to_string(), Provenance::with_detail($source, $detail));
        }
    };
}

#[allow(clippy::too_many_lines)]
fn apply_partial(
    config: &mut Config,
    provenance: &mut BTreeMap<String, Provenance>,
    partial: PartialConfig,
    source: ConfigSource,
    detail: &str,
) {
    if let Some(mode) = partial.mode {
        set_opt!(
            config.mode.backend,
            provenance,
            "mode.backend",
            mode.backend,
            source,
            detail
        );
        set_opt!(
            config.mode.auto_spawn_daemon,
            provenance,
            "mode.auto_spawn_daemon",
            mode.auto_spawn_daemon,
            source,
            detail
        );
        set_opt!(
            config.mode.daemon_idle_timeout_s,
            provenance,
            "mode.daemon_idle_timeout_s",
            mode.daemon_idle_timeout_s,
            source,
            detail
        );
        set_opt!(
            config.mode.socket_connect_timeout_ms,
            provenance,
            "mode.socket_connect_timeout_ms",
            mode.socket_connect_timeout_ms,
            source,
            detail
        );
    }

    if let Some(features) = partial.features {
        set_opt!(
            config.features.worktrees,
            provenance,
            "features.worktrees",
            features.worktrees,
            source,
            detail
        );
        set_opt!(
            config.features.checkpoints,
            provenance,
            "features.checkpoints",
            features.checkpoints,
            source,
            detail
        );
        set_opt!(
            config.features.verify_gate,
            provenance,
            "features.verify_gate",
            features.verify_gate,
            source,
            detail
        );
        set_opt!(
            config.features.leases,
            provenance,
            "features.leases",
            features.leases,
            source,
            detail
        );
        set_opt!(
            config.features.ast_leases,
            provenance,
            "features.ast_leases",
            features.ast_leases,
            source,
            detail
        );
        set_opt!(
            config.features.comms,
            provenance,
            "features.comms",
            features.comms,
            source,
            detail
        );
        set_opt!(
            config.features.shadow_merge,
            provenance,
            "features.shadow_merge",
            features.shadow_merge,
            source,
            detail
        );
        set_opt!(
            config.features.repo_map,
            provenance,
            "features.repo_map",
            features.repo_map,
            source,
            detail
        );
        set_opt!(
            config.features.metrics_collection,
            provenance,
            "features.metrics_collection",
            features.metrics_collection,
            source,
            detail
        );
    }

    if let Some(repo_map) = partial.repo_map {
        set_opt!(
            config.repo_map.output_path,
            provenance,
            "repo_map.output_path",
            repo_map.output_path,
            source,
            detail
        );
        set_opt!(
            config.repo_map.auto_update_on_promote,
            provenance,
            "repo_map.auto_update_on_promote",
            repo_map.auto_update_on_promote,
            source,
            detail
        );
        set_opt!(
            config.repo_map.verify_mode,
            provenance,
            "repo_map.verify_mode",
            repo_map.verify_mode,
            source,
            detail
        );
        set_opt!(
            config.repo_map.require_annotations,
            provenance,
            "repo_map.require_annotations",
            repo_map.require_annotations,
            source,
            detail
        );
        set_opt!(
            config.repo_map.max_depth,
            provenance,
            "repo_map.max_depth",
            repo_map.max_depth,
            source,
            detail
        );
        set_opt!(
            config.repo_map.split_threshold_files,
            provenance,
            "repo_map.split_threshold_files",
            repo_map.split_threshold_files,
            source,
            detail
        );
        set_opt!(
            config.repo_map.include_ast_symbols,
            provenance,
            "repo_map.include_ast_symbols",
            repo_map.include_ast_symbols,
            source,
            detail
        );
    }

    if let Some(verify) = partial.verify {
        set_opt!(
            config.verify.commands,
            provenance,
            "verify.commands",
            verify.commands,
            source,
            detail
        );
        set_opt!(
            config.verify.timeout_s,
            provenance,
            "verify.timeout_s",
            verify.timeout_s,
            source,
            detail
        );
        set_opt!(
            config.verify.fail_fast,
            provenance,
            "verify.fail_fast",
            verify.fail_fast,
            source,
            detail
        );
    }

    if let Some(limits) = partial.limits {
        set_opt!(
            config.limits.max_active_worktrees,
            provenance,
            "limits.max_active_worktrees",
            limits.max_active_worktrees,
            source,
            detail
        );
        set_opt!(
            config.limits.max_event_retention_days,
            provenance,
            "limits.max_event_retention_days",
            limits.max_event_retention_days,
            source,
            detail
        );
        set_opt!(
            config.limits.sqlite_cache_kb,
            provenance,
            "limits.sqlite_cache_kb",
            limits.sqlite_cache_kb,
            source,
            detail
        );
        set_opt!(
            config.limits.conflict_ticket_max_rounds,
            provenance,
            "limits.conflict_ticket_max_rounds",
            limits.conflict_ticket_max_rounds,
            source,
            detail
        );
        set_opt!(
            config.limits.broadcast_channel_capacity,
            provenance,
            "limits.broadcast_channel_capacity",
            limits.broadcast_channel_capacity,
            source,
            detail
        );
        set_opt!(
            config.limits.max_output_bytes,
            provenance,
            "limits.max_output_bytes",
            limits.max_output_bytes,
            source,
            detail
        );
        set_opt!(
            config.limits.verify_log_tail_lines,
            provenance,
            "limits.verify_log_tail_lines",
            limits.verify_log_tail_lines,
            source,
            detail
        );
    }

    if let Some(obs) = partial.observability {
        set_opt!(
            config.observability.verbosity,
            provenance,
            "observability.verbosity",
            obs.verbosity,
            source,
            detail
        );
        set_opt!(
            config.observability.format,
            provenance,
            "observability.format",
            obs.format,
            source,
            detail
        );
        set_opt!(
            config.observability.timing,
            provenance,
            "observability.timing",
            obs.timing,
            source,
            detail
        );
        set_opt!(
            config.observability.trace_export,
            provenance,
            "observability.trace_export",
            obs.trace_export,
            source,
            detail
        );
        set_opt!(
            config.observability.trace_dir,
            provenance,
            "observability.trace_dir",
            obs.trace_dir,
            source,
            detail
        );
    }
}

fn parse_env_bool(env_name: &str, raw: &str) -> AgResult<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(AgError::Config {
            message: format!("invalid boolean in `{env_name}`: `{raw}`"),
        }),
    }
}

fn parse_env_num<T: FromStr>(env_name: &str, raw: &str) -> AgResult<T>
where
    T::Err: fmt::Display,
{
    raw.trim().parse::<T>().map_err(|err| AgError::Config {
        message: format!("invalid number in `{env_name}` (`{raw}`): {err}"),
    })
}

fn parse_env_commands(env_name: &str, raw: &str) -> AgResult<Vec<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<String>>(trimmed).map_err(|err| AgError::Config {
            message: format!("invalid JSON array in `{env_name}`: {err}"),
        });
    }
    Ok(trimmed
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

#[allow(clippy::too_many_lines)]
fn apply_env_vars(
    config: &mut Config,
    provenance: &mut BTreeMap<String, Provenance>,
    env_vars: &BTreeMap<String, String>,
) -> AgResult<()> {
    for (name, val) in env_vars {
        let Some(rest) = name.strip_prefix("AG_") else {
            continue;
        };
        let Some((section, key)) = rest.split_once("__") else {
            // Non-config AG_* variables such as AG_LOG, AG_SESSION_ID, AG_PORT_BASE are ignored here.
            continue;
        };

        let dotted = format!(
            "{}.{}",
            section.to_ascii_lowercase(),
            key.to_ascii_lowercase()
        );
        match dotted.as_str() {
            "mode.backend" => config.mode.backend = val.parse()?,
            "mode.auto_spawn_daemon" => config.mode.auto_spawn_daemon = parse_env_bool(name, val)?,
            "mode.daemon_idle_timeout_s" => {
                config.mode.daemon_idle_timeout_s = parse_env_num(name, val)?;
            }
            "mode.socket_connect_timeout_ms" => {
                config.mode.socket_connect_timeout_ms = parse_env_num(name, val)?;
            }
            "features.worktrees" => config.features.worktrees = parse_env_bool(name, val)?,
            "features.checkpoints" => config.features.checkpoints = parse_env_bool(name, val)?,
            "features.verify_gate" => config.features.verify_gate = parse_env_bool(name, val)?,
            "features.leases" => config.features.leases = parse_env_bool(name, val)?,
            "features.ast_leases" => config.features.ast_leases = parse_env_bool(name, val)?,
            "features.comms" => config.features.comms = parse_env_bool(name, val)?,
            "features.shadow_merge" => config.features.shadow_merge = parse_env_bool(name, val)?,
            "features.repo_map" => config.features.repo_map = parse_env_bool(name, val)?,
            "features.metrics_collection" => {
                config.features.metrics_collection = parse_env_bool(name, val)?;
            }
            "repo_map.output_path" => config.repo_map.output_path.clone_from(val),
            "repo_map.auto_update_on_promote" => {
                config.repo_map.auto_update_on_promote = parse_env_bool(name, val)?;
            }
            "repo_map.verify_mode" => config.repo_map.verify_mode = val.parse()?,
            "repo_map.require_annotations" => {
                config.repo_map.require_annotations = parse_env_bool(name, val)?;
            }
            "repo_map.max_depth" => config.repo_map.max_depth = parse_env_num(name, val)?,
            "repo_map.split_threshold_files" => {
                config.repo_map.split_threshold_files = parse_env_num(name, val)?;
            }
            "repo_map.include_ast_symbols" => {
                config.repo_map.include_ast_symbols = parse_env_bool(name, val)?;
            }
            "verify.commands" => config.verify.commands = parse_env_commands(name, val)?,
            "verify.timeout_s" => config.verify.timeout_s = parse_env_num(name, val)?,
            "verify.fail_fast" => config.verify.fail_fast = parse_env_bool(name, val)?,
            "limits.max_active_worktrees" => {
                config.limits.max_active_worktrees = parse_env_num(name, val)?;
            }
            "limits.max_event_retention_days" => {
                config.limits.max_event_retention_days = parse_env_num(name, val)?;
            }
            "limits.sqlite_cache_kb" => {
                config.limits.sqlite_cache_kb = parse_env_num(name, val)?;
            }
            "limits.conflict_ticket_max_rounds" => {
                config.limits.conflict_ticket_max_rounds = parse_env_num(name, val)?;
            }
            "limits.broadcast_channel_capacity" => {
                config.limits.broadcast_channel_capacity = parse_env_num(name, val)?;
            }
            "limits.max_output_bytes" => {
                config.limits.max_output_bytes = parse_env_num(name, val)?;
            }
            "limits.verify_log_tail_lines" => {
                config.limits.verify_log_tail_lines = parse_env_num(name, val)?;
            }
            "observability.verbosity" => config.observability.verbosity = val.parse()?,
            "observability.format" => config.observability.format = val.parse()?,
            "observability.timing" => config.observability.timing = parse_env_bool(name, val)?,
            "observability.trace_export" => config.observability.trace_export = val.parse()?,
            "observability.trace_dir" => config.observability.trace_dir.clone_from(val),
            _ => {
                return Err(AgError::Config {
                    message: format!("unknown configuration environment variable `{name}`"),
                });
            }
        }

        provenance.insert(dotted, Provenance::with_detail(ConfigSource::Env, name));
    }
    Ok(())
}

fn apply_cli_overrides(
    config: &mut Config,
    provenance: &mut BTreeMap<String, Provenance>,
    cli: &CliConfigOverrides,
) {
    if let Some((backend, flag)) = cli.backend {
        config.mode.backend = backend;
        provenance.insert(
            "mode.backend".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, flag),
        );
    }
    if cli.no_comms {
        config.features.comms = false;
        provenance.insert(
            "features.comms".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--no-comms"),
        );
    }
    if cli.no_repo_map {
        config.features.repo_map = false;
        provenance.insert(
            "features.repo_map".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--no-repo-map"),
        );
    }
    if cli.no_ast_leases {
        config.features.ast_leases = false;
        provenance.insert(
            "features.ast_leases".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--no-ast-leases"),
        );
    }
    if cli.no_shadow_merge {
        config.features.shadow_merge = false;
        provenance.insert(
            "features.shadow_merge".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--no-shadow-merge"),
        );
    }
    if let Some((bytes, flag)) = cli.max_output_bytes {
        config.limits.max_output_bytes = bytes;
        provenance.insert(
            "limits.max_output_bytes".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, flag),
        );
    }
    if let Some(format) = cli.format {
        config.observability.format = format;
        provenance.insert(
            "observability.format".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--format"),
        );
    }
    if let Some((verbosity, flag)) = cli.verbosity {
        config.observability.verbosity = verbosity;
        provenance.insert(
            "observability.verbosity".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, flag),
        );
    }
    if cli.timing {
        config.observability.timing = true;
        provenance.insert(
            "observability.timing".to_string(),
            Provenance::with_detail(ConfigSource::CliFlag, "--timing"),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_config_matches_spec_toml() {
        let parsed: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn five_layer_precedence_and_provenance() {
        let dir = TempDir::new().unwrap();
        let global_path = dir.path().join("global.toml");
        let repo_path = dir.path().join("repo.toml");

        std::fs::write(
            &global_path,
            r#"
[mode]
backend = "daemon"
daemon_idle_timeout_s = 1200

[features]
comms = true
repo_map = true

[limits]
max_output_bytes = 16384
"#,
        )
        .unwrap();

        std::fs::write(
            &repo_path,
            r#"
[mode]
backend = "auto"

[repo_map]
verify_mode = "strict"
split_threshold_files = 60
"#,
        )
        .unwrap();

        let mut env = BTreeMap::new();
        env.insert("AG_FEATURES__COMMS".to_string(), "false".to_string());
        env.insert(
            "AG_LIMITS__MAX_OUTPUT_BYTES".to_string(),
            "4096".to_string(),
        );
        // Non-config AG_* env vars should be ignored cleanly
        env.insert("AG_LOG".to_string(), "ag_core=debug".to_string());

        let cli = CliConfigOverrides {
            backend: Some((BackendMode::Standalone, "--standalone")),
            max_output_bytes: Some((2048, "--max-tokens")),
            timing: true,
            ..CliConfigOverrides::default()
        };

        let resolved =
            Config::load_with_sources(Some(&global_path), Some(&repo_path), &env, &cli).unwrap();

        // Layer 1: Default
        assert_eq!(resolved.config.limits.sqlite_cache_kb, 4096);
        assert_eq!(
            resolved.provenance_of("limits.sqlite_cache_kb"),
            ConfigSource::Default
        );

        // Layer 2: GlobalFile
        assert_eq!(resolved.config.mode.daemon_idle_timeout_s, 1200);
        assert_eq!(
            resolved.provenance_of("mode.daemon_idle_timeout_s"),
            ConfigSource::GlobalFile
        );

        // Layer 3: RepoFile overrides Global/Default
        assert_eq!(
            resolved.config.repo_map.verify_mode,
            RepoMapVerifyMode::Strict
        );
        assert_eq!(
            resolved.provenance_of("repo_map.verify_mode"),
            ConfigSource::RepoFile
        );
        assert_eq!(resolved.config.repo_map.split_threshold_files, 60);

        // Layer 4: Env overrides Global/Repo
        assert!(!resolved.config.features.comms);
        assert_eq!(resolved.provenance_of("features.comms"), ConfigSource::Env);

        // Layer 5: CLI overrides Env/Repo/Global/Default
        assert_eq!(resolved.config.mode.backend, BackendMode::Standalone);
        assert_eq!(
            resolved.provenance_of("mode.backend"),
            ConfigSource::CliFlag
        );
        assert_eq!(resolved.config.limits.max_output_bytes, 2048);
        assert_eq!(
            resolved.provenance_of("limits.max_output_bytes"),
            ConfigSource::CliFlag
        );
        assert!(resolved.config.observability.timing);
        assert_eq!(
            resolved.provenance_of("observability.timing"),
            ConfigSource::CliFlag
        );
    }

    #[test]
    fn invalid_toml_key_returns_usage_error() {
        let dir = TempDir::new().unwrap();
        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "[features]\nnonexistent_flag = true\n").unwrap();

        let err = Config::load_with_sources(
            None,
            Some(&bad),
            &BTreeMap::new(),
            &CliConfigOverrides::default(),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), crate::ExitCode::UsageError);
    }

    #[test]
    fn invalid_env_var_returns_usage_error() {
        let mut env = BTreeMap::new();
        env.insert("AG_FEATURES__COMMS".to_string(), "notabool".to_string());

        let err = Config::load_with_sources(None, None, &env, &CliConfigOverrides::default())
            .unwrap_err();
        assert_eq!(err.exit_code(), crate::ExitCode::UsageError);
    }
}
