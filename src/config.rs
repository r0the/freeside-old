use crate::catalog::{Catalog, NewModel};
use crate::ddns::{DdnsConfig, DdnsFile};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The local listener is not configurable: it always binds to loopback.
pub const LOCAL_LISTEN_HOST: &str = "127.0.0.1";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListenConfig {
    #[serde(default = "default_listen_port")]
    pub port: u16,
}

impl Default for ListenConfig {
    fn default() -> Self {
        Self {
            port: default_listen_port(),
        }
    }
}

fn default_listen_port() -> u16 {
    8000
}

fn default_management_port() -> u16 {
    8002
}

/// Optional, management-only listener for local-network clients. If `bind` is
/// absent no additional listener is started. The regular inference listener
/// remains loopback-only.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManagementFile {
    #[serde(default)]
    pub bind: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireguardPeerFile {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    #[serde(default)]
    pub preshared_key: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireguardConfigFile {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_wg_bind")]
    pub bind: String,
    #[serde(default = "default_wg_port")]
    pub port: u16,
    pub allowed_cidrs: Option<Vec<String>>,
    #[serde(default)]
    pub interface: Option<String>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    #[serde(default)]
    pub server_address: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub preshared_key: Option<bool>,
    #[serde(default)]
    pub peers: Vec<WireguardPeerFile>,
}

fn default_wg_bind() -> String {
    "0.0.0.0".into()
}

fn default_wg_port() -> u16 {
    8080
}

fn default_wg_interface() -> String {
    "utun7".into()
}

fn default_wg_listen_port() -> u16 {
    51820
}

fn default_wg_server_address() -> String {
    "10.77.0.1/24".into()
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireguardAdminFile {
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SplashFile {
    #[serde(default = "default_splash_command")]
    pub command: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default = "default_splash_port")]
    pub port: u16,
    #[serde(default)]
    pub default_args: Vec<String>,
    #[serde(default)]
    pub start_timeout_minutes: Option<f64>,
    #[serde(default)]
    pub shutdown_timeout_seconds: Option<f64>,
    #[serde(default)]
    pub drain_wait_seconds: Option<f64>,
    // `None` = field missing (default path), `Some(None)` = explicit `null`
    // (disabled), `Some(Some(path))` = explicit path.
    #[serde(
        default,
        deserialize_with = "deserialize_log_file",
        skip_serializing_if = "Option::is_none"
    )]
    pub log_file: Option<Option<String>>,
    #[serde(default)]
    pub state_file: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Deserializes a present `splash.logFile` value: JSON `null` becomes
/// `Some(None)`, a string becomes `Some(Some(s))`. A missing field keeps
/// the serde default `None` and therefore triggers the default path.
fn deserialize_log_file<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn default_splash_command() -> String {
    "splash".into()
}

fn default_splash_port() -> u16 {
    8001
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SizeSpec {
    Number(u64),
    Text(String),
}

/// Optional generation parameters stored with a model.
///
/// The values are deliberately optional: a model can override only one of the
/// generation defaults without having to repeat the others.  Validation is
/// performed both when deserializing a catalog and when constructing a
/// `NewModel`, so programmatically built values cannot bypass the limits.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerationDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u64>,
}

impl GenerationDefaults {
    pub fn validate(&self) -> Result<()> {
        if let Some(value) = self.temperature
            && (!value.is_finite() || !(0.0..=2.0).contains(&value))
        {
            bail!("generationDefaults.temperature must be finite and between 0 and 2");
        }
        if let Some(value) = self.top_p
            && (!value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            bail!("generationDefaults.topP must be finite and between 0 and 1");
        }
        // `top_k` is an unsigned integer, which makes negative and fractional
        // values unrepresentable in the typed API.  JSON deserialization also
        // rejects those values instead of silently truncating them.
        Ok(())
    }
}

/// A LoRA adapter referenced by a model.
///
/// `path` is a local path, not a URL or a remote adapter identifier.  Keep the
/// legacy `args` representation on `Model`/`ModelFile` for compatibility, but
/// use this typed value whenever the newer configuration is available.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Lora {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl Lora {
    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            bail!("lora.id must be a non-empty string");
        }
        validate_lora_location(&self.id, "lora.id")?;
        if let Some(revision) = &self.revision
            && revision.trim().is_empty()
        {
            bail!("lora.revision must be a non-empty string when set");
        }
        if let Some(path) = &self.path {
            validate_lora_path(path)?;
        }
        Ok(())
    }
}

fn validate_lora_path(path: &Path) -> Result<()> {
    let value = path.to_string_lossy();
    if value.trim().is_empty() {
        bail!("lora.path must be a non-empty local path");
    }
    validate_lora_location(&value, "lora.path")
}

fn validate_lora_location(value: &str, field: &str) -> Result<()> {
    let lower = value.to_ascii_lowercase();
    if lower.contains("://")
        || ["http:", "https:", "file:", "ftp:", "mailto:", "data:"]
            .iter()
            .any(|scheme| lower.starts_with(scheme))
    {
        bail!("{field} must not be a URL");
    }
    // Check both Unix and Windows separators.  In particular, do not merely
    // reject the substring "..": names such as `adapter..v2` are valid.
    let normalized = value.replace('\\', "/");
    if normalized.split('/').any(|component| component == "..") {
        bail!("{field} must not contain path traversal");
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelFile {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_defaults: Option<GenerationDefaults>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lora: Option<Lora>,
    #[serde(default)]
    pub created: Option<f64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default)]
    pub listen: ListenConfig,
    #[serde(default)]
    pub management: Option<ManagementFile>,
    #[serde(default)]
    pub wireguard: Option<WireguardConfigFile>,
    #[serde(default)]
    pub wireguard_admin: Option<WireguardAdminFile>,
    pub splash: SplashFile,
    #[serde(default)]
    pub max_body_bytes: Option<SizeSpec>,
    /// Deprecated: models live in `models.json`. Kept only so existing
    /// installations can migrate on first start.
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub shutdown: Option<ShutdownFile>,
    #[serde(default)]
    pub ddns: Option<DdnsFile>,
    #[serde(default)]
    pub dependencies: Option<DependenciesFile>,
    /// Deprecated legacy model list (migrated to `models.json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelFile>,
}

/// Runtime dependency settings.
///
/// Splash is bundled as a versioned payload; `command` may point at a
/// system installation instead. See ADR 0003.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DependenciesFile {
    /// Directory the bundled Splash payloads are installed into.
    #[serde(default)]
    pub splash_dir: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShutdownFile {
    #[serde(default)]
    pub grace_seconds: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ShutdownConfig {
    pub grace_ms: u64,
}

/// Runtime dependency settings, resolved.
#[derive(Debug, Clone)]
pub struct DependenciesConfig {
    /// Directory the bundled Splash payloads live in.
    pub splash_dir: PathBuf,
}

impl DependenciesConfig {
    pub fn from_file(file: Option<&DependenciesFile>) -> Self {
        let Some(file) = file else {
            return Self {
                splash_dir: crate::runtime::default_base(),
            };
        };
        let splash_dir = match file.splash_dir.as_deref().map(str::trim) {
            Some(dir) if !dir.is_empty() => expand_home(dir),
            _ => crate::runtime::default_base(),
        };
        Self { splash_dir }
    }
}

pub struct Config {
    pub config_path: PathBuf,
    pub listen: ListenConfig,
    pub management: ManagementConfig,
    pub wireguard: WireguardConfig,
    pub wireguard_admin: WireguardAdminConfig,
    pub splash: SplashConfig,
    pub max_body_bytes: usize,
    pub shutdown: ShutdownConfig,
    pub ddns: DdnsConfig,
    pub dependencies: DependenciesConfig,
    pub catalog: Catalog,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Config")
            .field("config_path", &self.config_path)
            .field("catalog", &self.catalog)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct ManagementConfig {
    /// `None` disables the additional management-only listener.
    pub bind: Option<String>,
    pub port: u16,
}

#[derive(Clone)]
pub struct WireguardConfig {
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
    pub allowed: Vec<Cidr4>,
    /// Name of the server's userspace tunnel interface (`wireguard-go`).
    pub interface: String,
    /// UDP listen port of the WireGuard tunnel.
    pub listen_port: u16,
    /// Server address inside the tunnel network, e.g. `10.77.0.1/24`.
    pub server_address: String,
    /// Endpoint advertised in client profiles (`host:port`).
    pub endpoint: Option<String>,
    /// Whether generated peers get a preshared key by default.
    pub preshared_key: bool,
    /// Configured peers with their per-peer `/32` allowed IP.
    pub peers: Vec<WireguardPeer>,
    /// Directory holding the tunnel state file (`wireguard.json`, mode 0600).
    pub state_dir: PathBuf,
}

#[derive(Clone)]
pub struct WireguardPeer {
    pub name: String,
    pub public_key: String,
    pub allowed_ips: Vec<String>,
    pub preshared_key: Option<String>,
    pub created_at: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WireguardAdminConfig {
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Cidr4 {
    pub network: u32,
    pub prefix: u8,
}

impl Cidr4 {
    pub fn parse(s: &str) -> Result<Self> {
        let (ip_s, prefix_s) = s
            .split_once('/')
            .ok_or_else(|| anyhow!("CIDR requires '/' (example: 10.77.0.0/24)"))?;
        let ip: Ipv4Addr = ip_s
            .trim()
            .parse()
            .with_context(|| format!("invalid IPv4 address in CIDR: {s}"))?;
        let prefix: u8 = prefix_s
            .trim()
            .parse()
            .with_context(|| format!("invalid prefix in CIDR: {s}"))?;
        if prefix > 32 {
            bail!("prefix must be between 0 and 32: {s}");
        }
        let bits = u32::from(ip);
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Ok(Self {
            network: bits & mask,
            prefix,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let IpAddr::V4(v4) = ip else {
            return false;
        };
        let mask = if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix)
        };
        (u32::from(v4) & mask) == self.network
    }
}

#[derive(Clone)]
pub struct SplashConfig {
    pub command: String,
    pub port: u16,
    pub default_args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Internal key generated for every server process and passed to the
    /// Splash children. Never configurable or persisted.
    pub api_key: String,
    pub start_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
    pub drain_wait_ms: u64,
    pub log_file: Option<PathBuf>,
    pub state_file: PathBuf,
    pub stats_file: PathBuf,
}

#[derive(Clone)]
pub struct Model {
    /// Stable, never-reused catalog key (also used as Splash served-model-name
    /// and in log/stat records).
    pub key: String,
    /// Runtime slot index (stable for the lifetime of the process and across
    /// restarts because removed catalog entries stay as tombstones).
    pub slot: usize,
    pub name: String,
    pub id: String,
    pub aliases: Vec<String>,
    /// Legacy command-line arguments remain available to the manager.  New
    /// code should use `generation_defaults` and `lora` instead.
    pub args: Vec<String>,
    /// Legacy environment remains readable for compatibility.  It is never
    /// interpreted as typed generation/LoRA configuration.
    pub env: HashMap<String, String>,
    pub generation_defaults: Option<GenerationDefaults>,
    pub lora: Option<Lora>,
    pub created: f64,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Model")
            .field("key", &self.key)
            .field("slot", &self.slot)
            .field("name", &self.name)
            .field("id", &self.id)
            .field("aliases", &self.aliases)
            .field("args", &"[redacted]")
            .field("env", &"[redacted]")
            .field("generation_defaults", &self.generation_defaults)
            .field("lora", &self.lora.as_ref().map(|lora| lora.id.clone()))
            .field("created", &self.created)
            .finish()
    }
}

impl Model {
    /// Returns the legacy string representation used by the existing status
    /// API.  The typed representation is available as `model.lora`.
    pub fn lora(&self) -> Option<String> {
        self.lora.as_ref().map(|lora| lora.id.clone()).or_else(|| {
            self.args
                .windows(2)
                .find(|w| w[0] == "--lora")
                .map(|w| w[1].clone())
        })
    }
}

/// Converts only the explicitly supported legacy LoRA argument forms.  Unknown
/// arguments (including unknown environment variables) are left untouched and
/// are not guessed to be typed configuration.
pub(crate) fn lora_from_legacy_args(args: &[String]) -> Result<Option<Lora>> {
    let mut id = None;
    let mut revision = None;
    let mut path = None;
    let mut legacy_lora_path = None;
    let mut saw_lora_flag = false;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        let (flag, inline_value) = if let Some(value) = arg.strip_prefix("--lora=") {
            ("--lora", Some(value.to_string()))
        } else if let Some(value) = arg.strip_prefix("--lora-id=") {
            ("--lora-id", Some(value.to_string()))
        } else if let Some(value) = arg.strip_prefix("--lora-revision=") {
            ("--lora-revision", Some(value.to_string()))
        } else if let Some(value) = arg.strip_prefix("--lora-path=") {
            ("--lora-path", Some(value.to_string()))
        } else {
            (arg.as_str(), None)
        };

        let destination = match flag {
            "--lora" => Some(&mut legacy_lora_path),
            "--lora-id" => Some(&mut id),
            "--lora-revision" => Some(&mut revision),
            "--lora-path" => Some(&mut path),
            _ => None,
        };
        let Some(destination) = destination else {
            i += 1;
            continue;
        };
        saw_lora_flag = true;
        let value = match inline_value {
            Some(value) => value,
            None => {
                let Some(value) = args.get(i + 1) else {
                    bail!("{flag} requires a value");
                };
                if value.starts_with("--") {
                    bail!("{flag} requires a value");
                }
                i += 1;
                value.clone()
            }
        };
        if destination.replace(value).is_some() {
            bail!("{flag} must not be specified more than once");
        }
        i += 1;
    }

    if !saw_lora_flag {
        return Ok(None);
    }
    let legacy_path = legacy_lora_path.map(PathBuf::from);
    let id = match id {
        Some(id) => id,
        None => legacy_path
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| anyhow!("legacy LoRA arguments require --lora or --lora-id"))?
            .to_string(),
    };
    let path = path.map(PathBuf::from).or(legacy_path);
    let lora = Lora { id, revision, path };
    lora.validate()?;
    Ok(Some(lora))
}

pub fn expand_home(value: &str) -> PathBuf {
    if value == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(value)
}

pub fn parse_size(value: &SizeSpec) -> Result<usize> {
    match value {
        SizeSpec::Number(n) => Ok(*n as usize),
        SizeSpec::Text(s) => {
            let lower = s.trim().to_lowercase();
            let without_b = lower.strip_suffix('b').unwrap_or(&lower);
            let core = without_b.strip_suffix('i').unwrap_or(without_b);
            let (num_part, mult) = if let Some(rest) = core.strip_suffix('k') {
                (rest, 1024usize)
            } else if let Some(rest) = core.strip_suffix('m') {
                (rest, 1024usize.pow(2))
            } else if let Some(rest) = core.strip_suffix('g') {
                (rest, 1024usize.pow(3))
            } else {
                (core, 1)
            };
            let n: f64 = num_part
                .trim()
                .parse()
                .with_context(|| format!("Invalid size specification: {s:?} (example: 128M)"))?;
            if !n.is_finite() || n < 0.0 {
                bail!("Invalid size specification: {s:?} (example: 128M)");
            }
            Ok((n * mult as f64).floor() as usize)
        }
    }
}

fn default_config_path() -> PathBuf {
    if let Ok(p) = std::env::var("FREESIDE_CONFIG")
        && !p.trim().is_empty()
    {
        return expand_home(&p);
    }
    expand_home("~/Library/Application Support/Freeside/config.json")
}

pub fn resolve_config_path(arg: Option<&Path>) -> PathBuf {
    match arg {
        Some(p) => expand_home(&p.to_string_lossy()),
        None => default_config_path(),
    }
}

/// Generates the per-process internal API key used between Freeside and
/// Splash. The key is never read from the configuration or environment.
fn generate_splash_api_key() -> Result<String> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| anyhow!("failed to generate Splash API key: {err}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let config_path = path.to_path_buf();
        let raw = std::fs::read_to_string(path).with_context(|| {
            format!(
                "Configuration not readable ({}): please create it from config.example.json at \"$HOME/Library/Application Support/Freeside/config.json\"",
                path.display()
            )
        })?;
        let cfg: ConfigFile = serde_json::from_str(&raw).map_err(|err| {
            // An unknown field is a typo the operator has to see; the
            // generic "not valid JSON" message would hide it.
            if err.classify() == serde_json::error::Category::Data {
                anyhow!(
                    "Configuration in {} contains an unknown or invalid field: {err}",
                    path.display()
                )
            } else {
                anyhow!(
                    "Configuration is not valid JSON ({}): {err}",
                    path.display()
                )
            }
        })?;

        if cfg.listen.port == 0 {
            bail!("listen.port must be between 1 and 65535");
        }
        if cfg.listen.port == cfg.splash.port {
            bail!("listen.port and splash.port must be different");
        }
        if let Some(host) = &cfg.splash.host
            && host != "127.0.0.1"
        {
            bail!("splash.host is not supported; the Splash instance always listens on 127.0.0.1");
        }
        if cfg.splash.port == 0 {
            bail!("splash.port must be between 1 and 65535");
        }
        if cfg.splash.command.trim().is_empty() {
            bail!("splash.command must be a non-empty string");
        }

        let start_minutes = cfg.splash.start_timeout_minutes.unwrap_or(30.0);
        if !start_minutes.is_finite() || start_minutes <= 0.0 {
            bail!("splash.startTimeoutMinutes must be a positive number");
        }
        let shutdown_secs = cfg.splash.shutdown_timeout_seconds.unwrap_or(30.0);
        if !shutdown_secs.is_finite() || shutdown_secs <= 0.0 {
            bail!("splash.shutdownTimeoutSeconds must be a positive number");
        }
        let drain_secs = cfg.splash.drain_wait_seconds.unwrap_or(120.0);
        if !drain_secs.is_finite() || drain_secs < 0.0 {
            bail!("splash.drainWaitSeconds must be a number >= 0");
        }

        let api_key = generate_splash_api_key()?;

        let log_file = match &cfg.splash.log_file {
            Some(Some(p)) => Some(expand_home(p)),
            Some(None) => None,
            None => Some(expand_home("~/Library/Logs/Freeside/freeside.log")),
        };
        let state_file = expand_home(
            cfg.splash
                .state_file
                .as_deref()
                .unwrap_or("~/Library/Application Support/Freeside/state.json"),
        );
        let state_dir = state_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let stats_file = state_dir.join("stats.jsonl");
        let ddns = match cfg.ddns.as_ref() {
            Some(file) => DdnsConfig::from_file(file, state_dir.join("ddns.json"))?,
            None => DdnsConfig::disabled(state_dir.join("ddns.json")),
        };

        let wg_file = cfg.wireguard.clone().unwrap_or(WireguardConfigFile {
            enabled: false,
            bind: default_wg_bind(),
            port: default_wg_port(),
            allowed_cidrs: None,
            interface: None,
            listen_port: None,
            server_address: None,
            endpoint: None,
            preshared_key: None,
            peers: Vec::new(),
        });
        if wg_file.port == 0 {
            bail!("wireguard.port must be between 1 and 65535");
        }
        if wg_file.enabled && wg_file.port == cfg.listen.port {
            bail!("wireguard.port and listen.port must be different");
        }
        validate_bind_host(&wg_file.bind)?;
        let cidrs = wg_file
            .allowed_cidrs
            .clone()
            .unwrap_or_else(|| vec!["10.77.0.0/24".into()]);
        if wg_file.enabled && cidrs.is_empty() {
            bail!("wireguard.allowedCidrs must not be empty when WireGuard is enabled");
        }
        let allowed = cidrs
            .iter()
            .map(|s| Cidr4::parse(s))
            .collect::<Result<Vec<_>>>()?;

        let management_file = cfg.management.clone().unwrap_or_default();
        let management = match management_file.bind.as_deref().map(str::trim) {
            Some("") => bail!("management.bind must be a non-empty string when set"),
            Some(bind) => {
                validate_bind_host(bind)?;
                let port = management_file.port.unwrap_or_else(default_management_port);
                if port == 0 {
                    bail!("management.port must be between 1 and 65535");
                }
                if port == cfg.listen.port || port == cfg.splash.port || port == wg_file.port {
                    bail!("management.port must differ from the other HTTP listeners");
                }
                ManagementConfig {
                    bind: Some(bind.to_string()),
                    port,
                }
            }
            None => {
                if management_file.port.is_some() {
                    bail!("management.bind must be set when management.port is configured");
                }
                ManagementConfig {
                    bind: None,
                    port: default_management_port(),
                }
            }
        };

        let interface = match wg_file.interface.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => {
                if value.len() > 32 || value.chars().any(|c| c.is_whitespace()) {
                    bail!(
                        "wireguard.interface must be a non-empty interface name without whitespace"
                    );
                }
                value.to_string()
            }
            Some(_) => bail!("wireguard.interface must not be empty"),
            None => default_wg_interface(),
        };
        let listen_port = wg_file.listen_port.unwrap_or_else(default_wg_listen_port);
        if listen_port == 0 {
            bail!("wireguard.listenPort must be between 1 and 65535");
        }
        let server_address = match wg_file.server_address.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            Some(_) => bail!("wireguard.serverAddress must not be empty"),
            None => default_wg_server_address(),
        };
        let (_, server_prefix) = crate::tunnel::parse_ipv4_cidr(&server_address)
            .map_err(|err| anyhow!("wireguard.serverAddress: {err}"))?;
        if !(1..=30).contains(&server_prefix) {
            bail!("wireguard.serverAddress prefix must be between /1 and /30");
        }
        let endpoint = match wg_file.endpoint.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => Some(
                crate::tunnel::normalize_endpoint(value, listen_port)
                    .map_err(|err| anyhow!("wireguard.endpoint: {err}"))?,
            ),
            Some(_) => bail!("wireguard.endpoint must not be empty"),
            None => {
                if ddns.domain.trim().is_empty() {
                    None
                } else {
                    Some(
                        crate::tunnel::normalize_endpoint(ddns.domain.trim(), listen_port)
                            .map_err(|err| anyhow!("wireguard.endpoint: {err}"))?,
                    )
                }
            }
        };
        // Peer metadata is server-managed and lives in wireguard-peers.json
        // next to the state files. Legacy `wireguard.peers[]` in config.json
        // is only read for migration while that managed file does not exist.
        let managed_peers = state_dir.join(crate::tunnel::PEERS_FILE);
        let peers = if managed_peers.is_file() {
            Vec::new()
        } else {
            crate::tunnel::parse_configured_peers(&wg_file.peers, &server_address)
                .map_err(|err| anyhow!("wireguard.peers: {err}"))?
        };
        let wireguard_admin_file = cfg.wireguard_admin.clone().unwrap_or_default();
        let wireguard_admin = WireguardAdminConfig {
            enabled: wireguard_admin_file.enabled.unwrap_or(wg_file.enabled),
        };

        let catalog_path = Catalog::path_for_state_dir(&state_dir);
        let (catalog, migrate_legacy) = match Catalog::load(catalog_path.clone())? {
            Some(catalog) => (catalog, false),
            None if !cfg.models.is_empty() => (
                Catalog::from_legacy(
                    catalog_path.clone(),
                    &cfg.models,
                    cfg.default_model.as_deref(),
                )?,
                true,
            ),
            None => bail!(
                "No models configured: create {} (e.g. with `freeside models add`) or declare legacy models[] in config.json once for migration",
                catalog_path.display()
            ),
        };

        let max_body_bytes = match &cfg.max_body_bytes {
            Some(s) => parse_size(s)?,
            None => 128 * 1024 * 1024,
        };

        let grace_secs = cfg
            .shutdown
            .as_ref()
            .and_then(|s| s.grace_seconds)
            .unwrap_or(10.0);
        if !grace_secs.is_finite() || grace_secs < 0.0 {
            bail!("shutdown.graceSeconds must be a number >= 0");
        }
        let grace_ms = (grace_secs * 1000.0).round() as u64;

        let config = Self {
            config_path,
            listen: cfg.listen,
            management,
            wireguard: WireguardConfig {
                enabled: wg_file.enabled,
                bind: wg_file.bind,
                port: wg_file.port,
                allowed,
                interface,
                listen_port,
                server_address,
                endpoint,
                preshared_key: wg_file.preshared_key.unwrap_or(true),
                peers,
                state_dir: state_dir.clone(),
            },
            wireguard_admin,
            splash: SplashConfig {
                command: cfg.splash.command,
                port: cfg.splash.port,
                default_args: cfg.splash.default_args,
                env: cfg.splash.env,
                api_key,
                start_timeout_ms: (start_minutes * 60_000.0).round() as u64,
                shutdown_timeout_ms: (shutdown_secs * 1000.0).round() as u64,
                drain_wait_ms: (drain_secs * 1000.0).round() as u64,
                log_file,
                state_file,
                stats_file,
            },
            max_body_bytes,
            shutdown: ShutdownConfig { grace_ms },
            ddns,
            dependencies: DependenciesConfig::from_file(cfg.dependencies.as_ref()),
            catalog,
        };
        if migrate_legacy {
            // Persist only after every other configuration field has passed
            // validation. The catalog lock makes the check/write race-safe.
            config.catalog.ensure_persisted()?;
        }
        Ok(config)
    }

    pub fn resolve(&self, name: &str) -> Option<usize> {
        self.catalog.resolve(name)
    }

    /// Checked reference resolution: stable key, then name/alias, then exactly
    /// one active upstream id.  `Ok(None)` means not found; an ambiguous
    /// upstream id is returned as an error rather than being hidden by the
    /// legacy Option-based API.
    pub fn resolve_checked(&self, value: &str) -> Result<Option<usize>> {
        self.catalog.resolve_checked(value)
    }

    pub fn model(&self, slot: usize) -> Option<std::sync::Arc<Model>> {
        self.catalog.model(slot)
    }

    pub fn models(&self) -> Vec<std::sync::Arc<Model>> {
        self.catalog.models()
    }

    pub fn model_slots(&self) -> usize {
        self.catalog.slots_len()
    }

    pub fn model_by_key(&self, key: &str) -> Option<std::sync::Arc<Model>> {
        self.catalog.model_by_key(key)
    }

    pub fn default_model(&self) -> usize {
        self.catalog.default_slot()
    }

    pub fn default_model_name(&self) -> String {
        self.catalog
            .default_model()
            .map(|m| m.name.clone())
            .unwrap_or_default()
    }

    pub fn add_model(&self, input: NewModel) -> Result<std::sync::Arc<Model>> {
        self.catalog.add(input)
    }

    pub fn add_model_with_default(
        &self,
        input: NewModel,
        make_default: bool,
    ) -> Result<std::sync::Arc<Model>> {
        if make_default {
            self.catalog.add_with_default(input, true)
        } else {
            self.add_model(input)
        }
    }

    pub fn remove_model(
        &self,
        slot: usize,
        new_default: Option<usize>,
    ) -> Result<std::sync::Arc<Model>> {
        self.catalog.remove(slot, new_default)
    }

    pub fn set_default_model(&self, slot: usize) -> Result<std::sync::Arc<Model>> {
        self.catalog.set_default(slot)
    }

    pub fn rename_model(
        &self,
        slot: usize,
        name: Option<String>,
        aliases: Option<Vec<String>>,
    ) -> Result<std::sync::Arc<Model>> {
        self.catalog.rename(slot, name, aliases)
    }
}

fn validate_bind_host(host: &str) -> Result<()> {
    if host.trim().is_empty() {
        bail!("Bind host must be a non-empty string");
    }
    Ok(())
}

pub fn is_valid_splash_alias_name(s: &str) -> bool {
    if s.is_empty() || s != s.trim() {
        return false;
    }
    !s.chars()
        .any(|c| c.is_whitespace() || ":/?#[]@%&".contains(c))
}

/// Cross-process advisory lock for read-modify-write updates of a JSON file
/// (sibling `.<filename>.lock`). Released when the returned file handle is
/// dropped.
pub(crate) struct ConfigFileLock {
    _file: std::fs::File,
}

const CONFIG_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn lock_config_file(config_path: &Path) -> Result<ConfigFileLock> {
    lock_config_file_timeout(config_path, CONFIG_LOCK_TIMEOUT)
}

/// Acquires the advisory lock with a bounded wait.  A stale lock holder must
/// not be able to block model management forever; callers still get the
/// original I/O error for errors other than a would-block condition.
pub(crate) fn lock_config_file_timeout(
    config_path: &Path,
    timeout: Duration,
) -> Result<ConfigFileLock> {
    let parent = config_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = config_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "config.json".into());
    let lock_path = parent.join(format!(".{name}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open config lock {}", lock_path.display()))?;
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    let started = Instant::now();
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        let would_block = err.kind() == std::io::ErrorKind::WouldBlock
            || err.raw_os_error() == Some(libc::EWOULDBLOCK)
            || err.raw_os_error() == Some(libc::EAGAIN);
        if would_block {
            if started.elapsed() >= timeout {
                bail!(
                    "timed out after {:?} waiting for config lock {}",
                    timeout,
                    lock_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        return Err(err).with_context(|| format!("lock config {}", config_path.display()));
    }
    Ok(ConfigFileLock { _file: file })
}

pub(crate) fn read_config_json(config_path: &Path) -> Result<Value> {
    let raw = std::fs::read_to_string(config_path)
        .with_context(|| format!("read {}", config_path.display()))?;
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("parse {} as JSON", config_path.display()))?;
    if !value.is_object() {
        bail!("configuration root must be a JSON object");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Legacy migration now persists immediately. Give every test load its
    /// own state directory and reset managed files between fixture rewrites,
    /// so a previous fixture cannot mask a validation error in the next one.
    fn load_isolated(path: &Path, dir: &Path) -> Result<Config> {
        let raw = std::fs::read_to_string(path)?;
        let mut value: Value = serde_json::from_str(&raw)?;
        if value.get("splash").is_some_and(Value::is_object) {
            value["splash"]["stateFile"] = serde_json::json!(dir.join("state.json"));
        }
        std::fs::write(path, serde_json::to_vec(&value)?)?;
        for name in ["models.json", "wireguard-peers.json"] {
            let managed = dir.join(name);
            if managed.is_file() {
                std::fs::remove_file(managed)?;
            }
        }
        Config::load(path)
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size(&SizeSpec::Number(42)).unwrap(), 42);
        assert_eq!(
            parse_size(&SizeSpec::Text("128M".into())).unwrap(),
            128 * 1024 * 1024
        );
        assert_eq!(parse_size(&SizeSpec::Text("1.5K".into())).unwrap(), 1536);
        assert_eq!(
            parse_size(&SizeSpec::Text("2GiB".into())).unwrap(),
            2 * 1024 * 1024 * 1024
        );
        assert!(parse_size(&SizeSpec::Text("nope".into())).is_err());
    }

    #[test]
    fn cidr_contains() {
        let cidr = Cidr4::parse("10.77.0.0/24").unwrap();
        assert!(cidr.contains("10.77.0.1".parse().unwrap()));
        assert!(cidr.contains("10.77.0.255".parse().unwrap()));
        assert!(!cidr.contains("10.77.1.1".parse().unwrap()));
        assert!(!cidr.contains("::1".parse().unwrap()));
        assert!(Cidr4::parse("bad").is_err());
        assert!(Cidr4::parse("10.0.0.0/33").is_err());
    }

    #[test]
    fn validates_alias_names() {
        assert!(is_valid_splash_alias_name("Model-A"));
        assert!(is_valid_splash_alias_name("qwen3.8-27b"));
        assert!(!is_valid_splash_alias_name("A Alias"));
        assert!(!is_valid_splash_alias_name(" model"));
        assert!(!is_valid_splash_alias_name("a/b"));
        assert!(!is_valid_splash_alias_name(""));
    }

    #[test]
    fn validates_typed_generation_defaults_and_lora() {
        for temperature in [f64::NAN, f64::INFINITY, -0.1, 2.1] {
            let defaults = GenerationDefaults {
                temperature: Some(temperature),
                ..Default::default()
            };
            assert!(defaults.validate().is_err());
        }
        for top_p in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            let defaults = GenerationDefaults {
                top_p: Some(top_p),
                ..Default::default()
            };
            assert!(defaults.validate().is_err());
        }
        assert!(
            GenerationDefaults {
                temperature: Some(0.0),
                top_p: Some(1.0),
                top_k: Some(0),
            }
            .validate()
            .is_ok()
        );
        assert!(
            GenerationDefaults {
                temperature: Some(2.0),
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
        assert!(
            serde_json::from_str::<GenerationDefaults>(r#"{"topK":-1}"#).is_err(),
            "negative top_k must not be accepted"
        );
        assert!(
            serde_json::from_str::<GenerationDefaults>(r#"{"topK":1.5}"#).is_err(),
            "fractional top_k must not be accepted"
        );

        for path in [
            "",
            "../adapter",
            "safe/../../adapter",
            "..\\adapter",
            "https://example.com/adapter",
            "file:///tmp/adapter",
        ] {
            let lora = Lora {
                id: "adapter".into(),
                revision: None,
                path: Some(PathBuf::from(path)),
            };
            assert!(lora.validate().is_err(), "path {path:?} must be rejected");
        }
        assert!(
            Lora {
                id: "adapter".into(),
                revision: Some("v1".into()),
                path: Some(PathBuf::from("/tmp/adapter..v2")),
            }
            .validate()
            .is_ok()
        );
        for id in [" ", "../adapter", "https://example.com/adapter"] {
            assert!(
                Lora {
                    id: id.into(),
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn converts_only_known_legacy_lora_arguments() {
        let unknown = vec![
            "--temperature".into(),
            "0.5".into(),
            "--lora-other".into(),
            "adapter".into(),
        ];
        assert!(lora_from_legacy_args(&unknown).unwrap().is_none());

        let args = vec![
            "--lora".into(),
            "adapter".into(),
            "--lora-revision".into(),
            "v1".into(),
            "--lora-path=/tmp/adapter".into(),
            "--unknown".into(),
        ];
        let lora = lora_from_legacy_args(&args).unwrap().unwrap();
        assert_eq!(lora.id, "adapter");
        assert_eq!(lora.revision.as_deref(), Some("v1"));
        assert_eq!(lora.path, Some(PathBuf::from("/tmp/adapter")));

        let legacy = lora_from_legacy_args(&[
            "--lora".into(),
            "~/.local/share/splash-proxy/loras/german".into(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(legacy.id, "german");
        assert_eq!(
            legacy.path,
            Some(PathBuf::from("~/.local/share/splash-proxy/loras/german"))
        );
        assert!(lora_from_legacy_args(&["--lora".into()]).is_err());
    }

    #[test]
    fn loads_valid_config_and_rejects_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let valid = serde_json::json!({
            "splash": {"command": "splash", "port": 9001},
            "listen": {"port": 9000},
            "models": [
                {"name": "A", "id": "owner/A", "aliases": ["a"]},
                {"name": "B", "id": "owner/B"}
            ]
        });
        std::fs::write(&path, serde_json::to_vec(&valid).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.models().len(), 2);
        assert_eq!(cfg.default_model(), 0);
        assert_eq!(cfg.resolve("a"), Some(0));
        assert_eq!(cfg.resolve("B"), Some(1));
        assert_eq!(cfg.max_body_bytes, 128 * 1024 * 1024);
        assert_eq!(cfg.splash.state_file, dir.path().join("state.json"));
        assert_eq!(cfg.splash.stats_file, dir.path().join("stats.jsonl"));
        assert!(!cfg.splash.api_key.is_empty());
        let other = load_isolated(&path, dir.path()).unwrap();
        assert_ne!(
            cfg.splash.api_key, other.splash.api_key,
            "every load generates a fresh internal Splash API key"
        );

        let duplicate = serde_json::json!({
            "splash": {"port": 9001},
            "listen": {"port": 9000},
            "models": [
                {"name": "A", "id": "owner/A", "aliases": ["x"]},
                {"name": "B", "id": "owner/B", "aliases": ["x"]}
            ]
        });
        std::fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
        assert!(load_isolated(&path, dir.path()).is_err());

        let same_ports = serde_json::json!({
            "splash": {"port": 9000},
            "listen": {"port": 9000},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        std::fs::write(&path, serde_json::to_vec(&same_ports).unwrap()).unwrap();
        assert!(load_isolated(&path, dir.path()).is_err());
    }

    #[test]
    fn legacy_migration_is_persisted_during_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let value = serde_json::json!({
            "splash": {"command": "splash", "port": 9001,
                       "stateFile": dir.path().join("state.json")},
            "listen": {"port": 9000},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = Config::load(&path).unwrap();
        // stateFile's parent is the state directory, so the catalog is next
        // to state.json.
        let catalog_path = dir.path().join("models.json");
        assert!(catalog_path.is_file(), "expected {catalog_path:?}");
        assert_eq!(cfg.models().len(), 1);
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(catalog_path).unwrap()).unwrap();
        assert_eq!(persisted["models"][0]["id"], "owner/A");
    }

    #[test]
    fn rejects_unknown_configuration_keys() {
        // A misspelled key must fail loudly instead of being ignored:
        // silently dropping it is the most likely cause of a setting
        // that "does nothing".
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let base = serde_json::json!({
            "splash": {"port": 9001},
            "listen": {"port": 9000},
            "models": [{"name": "A", "id": "owner/A"}]
        });

        for (label, value) in [
            ("top level", {
                let mut v = base.clone();
                v["listenn"] = serde_json::json!({"port": 1});
                v
            }),
            ("listen", {
                let mut v = base.clone();
                v["listen"]["prot"] = serde_json::json!(1);
                v
            }),
            ("splash", {
                let mut v = base.clone();
                v["splash"]["prot"] = serde_json::json!(1);
                v
            }),
            ("splash apiKey", {
                let mut v = base.clone();
                v["splash"]["apiKey"] = serde_json::json!("internal-secret");
                v
            }),
            ("model", {
                let mut v = base.clone();
                v["models"][0]["aliass"] = serde_json::json!(["x"]);
                v
            }),
            ("dependencies.useBundled", {
                let mut v = base.clone();
                v["dependencies"] = serde_json::json!({"useBundled": true});
                v
            }),
            ("wireguardAdmin.wgCommand", {
                let mut v = base.clone();
                v["wireguardAdmin"] = serde_json::json!({"wgCommand": "/opt/bin/wg"});
                v
            }),
        ] {
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            let err = load_isolated(&path, dir.path())
                .expect_err("unknown key must be rejected")
                .to_string();
            assert!(
                err.contains("unknown field"),
                "{label}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn accepts_a_known_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let value = serde_json::json!({
            "splash": {"port": 9001, "command": "splash"},
            "listen": {"port": 9000},
            "wireguard": {"enabled": true, "bind": "0.0.0.0", "port": 8080,
                          "allowedCidrs": ["10.77.0.0/24"]},
            "ddns": {"enabled": false},
            "dependencies": {"splashDir": "~/tmp/splash"},
            "shutdown": {"graceSeconds": 5},
            "maxBodyBytes": "64M",
            "defaultModel": "A",
            "models": [{"name": "A", "id": "owner/A", "aliases": ["a"]}]
        });
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.dependencies.splash_dir, expand_home("~/tmp/splash"));
        assert_eq!(cfg.max_body_bytes, 64 * 1024 * 1024);
        assert_eq!(cfg.shutdown.grace_ms, 5000);
    }

    #[test]
    fn management_listener_is_opt_in_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut value = serde_json::json!({
            "splash": {"port": 9001, "stateFile": dir.path().join("state.json")},
            "listen": {"port": 9000},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.management.bind, None);

        value["management"] = serde_json::json!({"bind": "0.0.0.0", "port": 9002});
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.management.bind.as_deref(), Some("0.0.0.0"));
        assert_eq!(cfg.management.port, 9002);

        for invalid in [
            serde_json::json!({"port": 9002}),
            serde_json::json!({"bind": "0.0.0.0", "port": 0}),
            serde_json::json!({"bind": "0.0.0.0", "port": 9000}),
        ] {
            value["management"] = invalid;
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(load_isolated(&path, dir.path()).is_err());
        }
    }

    #[test]
    fn rejects_listen_host_because_the_local_listener_is_always_loopback() {
        for host in ["127.0.0.1", "0.0.0.0", "::", "localhost"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            let value = serde_json::json!({
                "splash": {"port": 9001},
                "listen": {"host": host, "port": 9000},
                "models": [{"name": "A", "id": "owner/A"}]
            });
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            let err = load_isolated(&path, dir.path())
                .expect_err("listen.host must be rejected")
                .to_string();
            assert!(
                err.contains("unknown field") && err.contains("host"),
                "unexpected error for host {host}: {err}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let value = serde_json::json!({
            "splash": {"port": 9001},
            "listen": {"port": 9000},
            "wireguard": {"enabled": false, "bind": "0.0.0.0", "port": 8080},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.listen.port, 9000);
        assert_eq!(cfg.wireguard.bind, "0.0.0.0");
    }

    #[test]
    fn loads_wireguard_tunnel_settings_and_validates_peers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let psk = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
        let base = |wireguard: serde_json::Value, admin: Option<serde_json::Value>| {
            let mut value = serde_json::json!({
                "splash": {"port": 9001},
                "listen": {"port": 9000},
                "models": [{"name": "A", "id": "owner/A"}],
                "wireguard": wireguard
            });
            if let Some(admin) = admin {
                value["wireguardAdmin"] = admin;
            }
            value
        };
        let valid_wg = serde_json::json!({
            "enabled": false,
            "interface": "utun7",
            "listenPort": 51820,
            "serverAddress": "10.77.0.1/24",
            "endpoint": "freeside.example.com",
            "presharedKey": false,
            "peers": [
                {"name": "iphone", "publicKey": key, "allowedIps": ["10.77.0.5/32"],
                 "presharedKey": psk, "createdAt": "2026-12-27T10:00:00Z", "note": "Example device"}
            ]
        });
        std::fs::write(
            &path,
            serde_json::to_vec(&base(
                valid_wg.clone(),
                Some(serde_json::json!({"enabled": true})),
            ))
            .unwrap(),
        )
        .unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.wireguard.interface, "utun7");
        assert_eq!(cfg.wireguard.listen_port, 51820);
        assert_eq!(cfg.wireguard.server_address, "10.77.0.1/24");
        assert_eq!(
            cfg.wireguard.endpoint.as_deref(),
            Some("freeside.example.com:51820")
        );
        assert!(!cfg.wireguard.preshared_key);
        assert_eq!(cfg.wireguard.peers.len(), 1);
        assert_eq!(cfg.wireguard.peers[0].name, "iphone");
        assert_eq!(cfg.wireguard.peers[0].allowed_ips, ["10.77.0.5/32"]);
        assert_eq!(cfg.wireguard.peers[0].preshared_key.as_deref(), Some(psk));
        assert_eq!(
            cfg.wireguard.peers[0].note.as_deref(),
            Some("Example device")
        );
        assert!(cfg.wireguard_admin.enabled);

        // Defaults: endpoint falls back to ddns.domain, admin follows wireguard.enabled.
        std::fs::write(
            &path,
            serde_json::to_vec(&base(serde_json::json!({"enabled": false}), None)).unwrap(),
        )
        .unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.wireguard.interface, "utun7");
        assert_eq!(cfg.wireguard.listen_port, 51820);
        assert_eq!(cfg.wireguard.server_address, "10.77.0.1/24");
        assert!(cfg.wireguard.preshared_key);
        assert!(cfg.wireguard.endpoint.is_none());
        assert!(!cfg.wireguard_admin.enabled);

        let mut with_ddns = base(serde_json::json!({"enabled": false}), None);
        with_ddns["ddns"] = serde_json::json!({
            "enabled": false,
            "updateUrl": "https://dns.example/update?ip={ip}",
            "domain": "host.example",
            "ipCheckUrl": "https://ip.example"
        });
        std::fs::write(&path, serde_json::to_vec(&with_ddns).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(
            cfg.wireguard.endpoint.as_deref(),
            Some("host.example:51820")
        );

        let bad_peers = [
            serde_json::json!([
                {"name": "a", "publicKey": key, "allowedIps": ["10.77.0.0/24"]}
            ]),
            serde_json::json!([
                {"name": "a", "publicKey": key, "allowedIps": ["10.78.0.5/32"]}
            ]),
            serde_json::json!([
                {"name": "a", "publicKey": key, "allowedIps": ["10.77.0.1/32"]}
            ]),
            serde_json::json!([
                {"name": "a", "allowedIps": ["10.77.0.5/32"]}
            ]),
            serde_json::json!([
                {"name": "a", "publicKey": "not-a-key", "allowedIps": ["10.77.0.5/32"]}
            ]),
            serde_json::json!([
                {"name": "a", "publicKey": key, "allowedIps": ["10.77.0.5/32"]},
                {"name": "a", "publicKey": psk, "allowedIps": ["10.77.0.6/32"]}
            ]),
            serde_json::json!([
                {"name": "a", "publicKey": key, "allowedIps": ["10.77.0.5/32"]},
                {"name": "b", "publicKey": psk, "allowedIps": ["10.77.0.5/32"]}
            ]),
            serde_json::json!([
                {"name": "bad name", "publicKey": key, "allowedIps": ["10.77.0.5/32"]}
            ]),
        ];
        for peers in bad_peers {
            let mut wg = valid_wg.clone();
            wg["peers"] = peers;
            std::fs::write(&path, serde_json::to_vec(&base(wg, None)).unwrap()).unwrap();
            assert!(load_isolated(&path, dir.path()).is_err());
        }

        for bad_wg in [
            serde_json::json!({"enabled": false, "listenPort": 0}),
            serde_json::json!({"enabled": false, "serverAddress": "10.77.0.1/31"}),
            serde_json::json!({"enabled": false, "serverAddress": "10.77.0.0/24"}),
            serde_json::json!({"enabled": false, "serverAddress": "10.77.0.1"}),
            serde_json::json!({"enabled": false, "interface": ""}),
            serde_json::json!({"enabled": false, "endpoint": "bad host:51820"}),
            serde_json::json!({"enabled": false, "endpoint": "host:0"}),
        ] {
            std::fs::write(&path, serde_json::to_vec(&base(bad_wg, None)).unwrap()).unwrap();
            assert!(load_isolated(&path, dir.path()).is_err());
        }
    }

    #[test]
    fn dependencies_default_to_the_standard_splash_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let value = serde_json::json!({
            "splash": {"port": 9001},
            "listen": {"port": 9000},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.dependencies.splash_dir, crate::runtime::default_base());
    }

    #[test]
    fn loads_ddns_config_and_rejects_invalid_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let base = |ddns: Option<serde_json::Value>| {
            let mut value = serde_json::json!({
                "splash": {"port": 9001},
                "listen": {"port": 9000},
                "models": [{"name": "A", "id": "owner/A"}]
            });
            if let Some(ddns) = ddns {
                value["ddns"] = ddns;
            }
            value
        };

        std::fs::write(&path, serde_json::to_vec(&base(None)).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert!(!cfg.ddns.enabled);
        assert_eq!(cfg.ddns.interval_seconds, 300.0);

        let valid = serde_json::json!({
            "enabled": true,
            "updateUrl": "https://dns.example/update?ip={ip}&domain={domain}&token={token}",
            "domain": "host.example",
            "token": "secret",
            "ipCheckUrl": "https://ip.example/ip",
            "intervalSeconds": 60
        });
        std::fs::write(&path, serde_json::to_vec(&base(Some(valid))).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert!(cfg.ddns.enabled);
        assert_eq!(cfg.ddns.domain, "host.example");
        assert_eq!(cfg.ddns.interval_seconds, 60.0);

        for bad in [
            serde_json::json!({"enabled": true, "updateUrl": "http://dns.example/update?ip={ip}", "domain": "host.example", "ipCheckUrl": "https://ip.example"}),
            serde_json::json!({"enabled": true, "updateUrl": "https://dns.example/update?token={token}", "domain": "host.example", "ipCheckUrl": "https://ip.example"}),
            serde_json::json!({"enabled": true, "updateUrl": "https://dns.example/update?ip={ip}", "domain": "host.example", "ipCheckUrl": "https://ip.example", "intervalSeconds": 0}),
        ] {
            std::fs::write(&path, serde_json::to_vec(&base(Some(bad))).unwrap()).unwrap();
            assert!(load_isolated(&path, dir.path()).is_err());
        }
    }

    #[test]
    fn loads_shutdown_grace_seconds_with_default_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let base = |shutdown: Option<serde_json::Value>| {
            let mut v = serde_json::json!({
                "splash": {"command": "splash", "port": 9001},
                "listen": {"port": 9000},
                "models": [{"name": "A", "id": "owner/A"}]
            });
            if let Some(shutdown) = shutdown {
                v["shutdown"] = shutdown;
            }
            v
        };

        std::fs::write(&path, serde_json::to_vec(&base(None)).unwrap()).unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.shutdown.grace_ms, 10_000);

        std::fs::write(
            &path,
            serde_json::to_vec(&base(Some(serde_json::json!({"graceSeconds": 0.25})))).unwrap(),
        )
        .unwrap();
        let cfg = load_isolated(&path, dir.path()).unwrap();
        assert_eq!(cfg.shutdown.grace_ms, 250);

        std::fs::write(
            &path,
            serde_json::to_vec(&base(Some(serde_json::json!({"graceSeconds": 0})))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            load_isolated(&path, dir.path()).unwrap().shutdown.grace_ms,
            0
        );

        for bad in [
            serde_json::json!({"graceSeconds": -1}),
            serde_json::json!({"graceSeconds": "ten"}),
        ] {
            std::fs::write(&path, serde_json::to_vec(&base(Some(bad))).unwrap()).unwrap();
            assert!(load_isolated(&path, dir.path()).is_err());
        }
    }

    #[test]
    fn distinguishes_missing_null_and_explicit_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let base = |splash: serde_json::Value| {
            serde_json::json!({
                "splash": splash,
                "listen": {"port": 9000},
                "models": [{"name": "A", "id": "owner/A"}]
            })
        };
        let load = |value: serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            load_isolated(&path, dir.path()).unwrap()
        };

        let missing = load(base(serde_json::json!({"command": "splash", "port": 9001})));
        assert_eq!(
            missing.splash.log_file,
            Some(expand_home("~/Library/Logs/Freeside/freeside.log"))
        );

        let disabled = load(base(serde_json::json!({
            "command": "splash", "port": 9001, "logFile": null
        })));
        assert_eq!(disabled.splash.log_file, None);

        let explicit = load(base(serde_json::json!({
            "command": "splash", "port": 9001, "logFile": "~/tmp/custom.log"
        })));
        assert_eq!(
            explicit.splash.log_file,
            Some(expand_home("~/tmp/custom.log"))
        );

        // Serialization round-trips the three states without conflating them.
        let file = SplashFile {
            command: "splash".into(),
            host: None,
            port: 9001,
            default_args: Vec::new(),
            start_timeout_minutes: None,
            shutdown_timeout_seconds: None,
            drain_wait_seconds: None,
            log_file: Some(None),
            state_file: None,
            env: HashMap::new(),
        };
        let json = serde_json::to_value(&file).unwrap();
        assert!(json.get("logFile").is_some_and(serde_json::Value::is_null));
        let reparsed: SplashFile = serde_json::from_value(json).unwrap();
        assert_eq!(reparsed.log_file, Some(None));
    }
}
