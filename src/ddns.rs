use crate::logger::Logger;
use crate::shutdown::{ShutdownPhase, wait_for_shutdown};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::watch;

const DEFAULT_INTERVAL_SECONDS: f64 = 300.0;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IP_RESPONSE_BYTES: usize = 256;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DdnsFile {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub update_url: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub ip_check_url: Option<String>,
    #[serde(default)]
    pub interval_seconds: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    Config,
    Env,
    None,
}

impl TokenSource {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenSource::Config => "config",
            TokenSource::Env => "env",
            TokenSource::None => "none",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DdnsConfig {
    pub enabled: bool,
    pub update_url: String,
    pub domain: String,
    pub token: Option<String>,
    pub token_source: TokenSource,
    pub ip_check_url: String,
    pub interval_seconds: f64,
    pub state_file: PathBuf,
}

impl DdnsConfig {
    pub fn disabled(state_file: PathBuf) -> Self {
        Self {
            enabled: false,
            update_url: String::new(),
            domain: String::new(),
            token: None,
            token_source: TokenSource::None,
            ip_check_url: String::new(),
            interval_seconds: DEFAULT_INTERVAL_SECONDS,
            state_file,
        }
    }

    pub fn from_file(file: &DdnsFile, state_file: PathBuf) -> Result<Self> {
        let env_token = std::env::var("FREESIDE_DDNS_TOKEN").ok();
        Self::from_file_with_env(file, state_file, env_token)
    }

    pub fn from_file_with_env(
        file: &DdnsFile,
        state_file: PathBuf,
        env_token: Option<String>,
    ) -> Result<Self> {
        let update_url = file
            .update_url
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let domain = file.domain.clone().unwrap_or_default().trim().to_string();
        let ip_check_url = file
            .ip_check_url
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let interval_seconds = file.interval_seconds.unwrap_or(DEFAULT_INTERVAL_SECONDS);
        if !interval_seconds.is_finite() || interval_seconds <= 0.0 {
            bail!("ddns.intervalSeconds must be a positive number");
        }

        let (token, token_source) = match file.token.as_deref().filter(|token| !token.is_empty()) {
            Some(token) => (Some(token.to_string()), TokenSource::Config),
            None => match env_token
                .map(|token| token.trim().to_string())
                .filter(|token| !token.is_empty())
            {
                Some(token) => (Some(token), TokenSource::Env),
                None => (None, TokenSource::None),
            },
        };

        if !update_url.is_empty() {
            validate_https_url("ddns.updateUrl", &update_url)?;
        }
        if !ip_check_url.is_empty() {
            validate_https_url("ddns.ipCheckUrl", &ip_check_url)?;
        }
        if file.enabled {
            if update_url.is_empty() {
                bail!("ddns.updateUrl must not be empty when ddns is enabled");
            }
            if domain.is_empty() {
                bail!("ddns.domain must not be empty when ddns is enabled");
            }
            if domain.chars().any(char::is_whitespace) {
                bail!("ddns.domain must not contain whitespace");
            }
            if ip_check_url.is_empty() {
                bail!("ddns.ipCheckUrl must not be empty when ddns is enabled");
            }
            if update_url.contains("{token}") && token.is_none() {
                bail!(
                    "ddns.token is required when updateUrl uses {{token}} (or set FREESIDE_DDNS_TOKEN)"
                );
            }
        }

        Ok(Self {
            enabled: file.enabled,
            update_url,
            domain,
            token,
            token_source,
            ip_check_url,
            interval_seconds,
            state_file,
        })
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs_f64(self.interval_seconds)
    }

    fn signature(&self) -> String {
        let mut hasher = DefaultHasher::new();
        self.update_url.hash(&mut hasher);
        self.domain.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

fn validate_https_url(label: &str, value: &str) -> Result<()> {
    if value.chars().any(char::is_whitespace) {
        bail!("{label} must not contain whitespace");
    }
    let probe = value
        .replace("{ip}", "203.0.113.1")
        .replace("{domain}", "example.com")
        .replace("{token}", "token");
    let url =
        reqwest::Url::parse(&probe).map_err(|_| anyhow!("{label} must be a valid https URL"))?;
    if url.scheme() != "https" {
        bail!("{label} must use https://");
    }
    if url.host_str().is_none() {
        bail!("{label} must contain a host");
    }
    Ok(())
}

/// Percent-encodes a URL component using RFC 3986 unreserved characters.
pub fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// Expands `{ip}`, `{domain}` and `{token}` in an update URL template.
pub fn expand_update_url(
    template: &str,
    ip: &str,
    domain: &str,
    token: Option<&str>,
) -> Result<String, DdnsError> {
    let mut out = template.to_string();
    if out.contains("{token}") {
        let token = token
            .filter(|value| !value.is_empty())
            .ok_or(DdnsError::MissingToken)?;
        out = out.replace("{token}", &encode_component(token));
    }
    out = out.replace("{ip}", &encode_component(ip));
    out = out.replace("{domain}", &encode_component(domain));
    Ok(out)
}

/// An update is only sent when the detected IP changed (unless forced).
pub fn should_update(last_reported: Option<&str>, current_ip: &str, force: bool) -> bool {
    force || last_reported != Some(current_ip)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DdnsError {
    Disabled,
    MissingToken,
    IpCheck(String),
    Update(String),
    UpdateHttp(u16),
    Config(String),
}

impl DdnsError {
    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for DdnsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DdnsError::Disabled => write!(f, "DDNS is disabled"),
            DdnsError::MissingToken => write!(f, "DDNS token is not configured"),
            DdnsError::IpCheck(msg) => write!(f, "{msg}"),
            DdnsError::Update(msg) => write!(f, "{msg}"),
            DdnsError::UpdateHttp(status) => write!(f, "DDNS update returned HTTP {status}"),
            DdnsError::Config(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DdnsError {}

pub async fn detect_ip_with<F, Fut>(ip_check_url: &str, fetch: F) -> Result<String, DdnsError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Fetched, DdnsError>>,
{
    let url = ip_check_url.trim();
    if url.is_empty() {
        return Err(DdnsError::Config(
            "ddns.ipCheckUrl is not configured".into(),
        ));
    }
    let response = fetch(url.to_string()).await?;
    if !(200..300).contains(&response.status) {
        return Err(DdnsError::IpCheck(format!(
            "IP check returned HTTP {}",
            response.status
        )));
    }
    if response.body.len() > MAX_IP_RESPONSE_BYTES {
        return Err(DdnsError::IpCheck("IP check response is too large".into()));
    }
    let text = response.body.trim();
    let ip: IpAddr = text
        .parse()
        .map_err(|_| DdnsError::IpCheck("IP check response is not a valid IP address".into()))?;
    Ok(ip.to_string())
}

pub async fn update_with_fetch<F, Fut>(
    template: &str,
    ip: &str,
    domain: &str,
    token: Option<&str>,
    fetch: F,
) -> Result<u16, DdnsError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<u16, DdnsError>>,
{
    let url = expand_update_url(template, ip, domain, token)?;
    fetch(url).await
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DdnsStateFile {
    #[serde(default)]
    last_ip: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct DdnsStatus {
    current_ip: Option<String>,
    last_check_at: Option<String>,
    last_update_at: Option<String>,
    last_result: Option<String>,
    last_http_status: Option<u16>,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DdnsOutcome {
    pub current_ip: String,
    pub updated: bool,
    pub http_status: Option<u16>,
}

struct DdnsInner {
    config: DdnsConfig,
    status: DdnsStatus,
    last_reported_ip: Option<String>,
    signature: String,
}

pub struct DdnsService {
    inner: RwLock<DdnsInner>,
    config_path: PathBuf,
    client: reqwest::Client,
    logger: Logger,
    run_lock: tokio::sync::Mutex<()>,
    write_lock: tokio::sync::Mutex<()>,
    wake: Notify,
}

impl DdnsService {
    pub fn new(config: DdnsConfig, config_path: PathBuf, logger: Logger) -> Arc<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .user_agent(format!("freeside/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("ddns http client");
        let signature = config.signature();
        let state = load_state_file(&config.state_file, &logger);
        let last_reported_ip = if config.enabled {
            state
                .last_ip
                .filter(|ip| ip.parse::<IpAddr>().is_ok())
                .filter(|_| state.signature.as_deref() == Some(signature.as_str()))
        } else {
            None
        };
        let status = DdnsStatus {
            current_ip: None,
            last_check_at: None,
            last_update_at: None,
            last_result: Some(if config.enabled { "idle" } else { "disabled" }.into()),
            last_http_status: None,
            last_error: None,
        };
        Arc::new(Self {
            inner: RwLock::new(DdnsInner {
                config,
                status,
                last_reported_ip,
                signature,
            }),
            config_path,
            client,
            logger,
            run_lock: tokio::sync::Mutex::new(()),
            write_lock: tokio::sync::Mutex::new(()),
            wake: Notify::new(),
        })
    }

    pub fn config_json(&self) -> Value {
        let inner = self.inner.read().unwrap();
        let cfg = &inner.config;
        json!({
            "enabled": cfg.enabled,
            "updateUrl": cfg.update_url,
            "domain": cfg.domain,
            "ipCheckUrl": cfg.ip_check_url,
            "intervalSeconds": cfg.interval_seconds,
            "tokenSet": cfg.token.is_some(),
            "tokenSource": cfg.token_source.as_str(),
            "stateFile": cfg.state_file,
            "status": self.status_json_locked(&inner),
        })
    }

    pub fn status_json(&self) -> Value {
        let inner = self.inner.read().unwrap();
        self.status_json_locked(&inner)
    }

    fn status_json_locked(&self, inner: &DdnsInner) -> Value {
        let cfg = &inner.config;
        let st = &inner.status;
        json!({
            "enabled": cfg.enabled,
            "intervalSeconds": cfg.interval_seconds,
            "currentIp": st.current_ip,
            "lastReportedIp": inner.last_reported_ip,
            "lastCheckAt": st.last_check_at,
            "lastUpdateAt": st.last_update_at,
            "lastResult": st.last_result,
            "lastHttpStatus": st.last_http_status,
            "lastError": st.last_error,
        })
    }

    pub fn interval(&self) -> Duration {
        self.inner.read().unwrap().config.interval()
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.read().unwrap().config.enabled
    }

    pub async fn check_only(&self) -> Result<String, DdnsError> {
        let _guard = self.run_lock.lock().await;
        let ip_check_url = self.inner.read().unwrap().config.ip_check_url.clone();
        let client = self.client.clone();
        let result = detect_ip_with(&ip_check_url, |url| async move {
            http_ip_check(&client, &url).await
        })
        .await;
        match result {
            Ok(ip) => {
                let mut inner = self.inner.write().unwrap();
                inner.status.current_ip = Some(ip.clone());
                inner.status.last_check_at = Some(now_iso());
                Ok(ip)
            }
            Err(err) => {
                self.logger.warn(
                    "ddns.check_failed",
                    &format!("DDNS IP check failed: {err}"),
                    Map::new(),
                );
                Err(err)
            }
        }
    }

    pub async fn run_once(&self, force: bool) -> Result<DdnsOutcome, DdnsError> {
        let _guard = self.run_lock.lock().await;
        let cfg = self.inner.read().unwrap().config.clone();
        if !cfg.enabled {
            let mut inner = self.inner.write().unwrap();
            inner.status.last_result = Some("disabled".into());
            return Err(DdnsError::Disabled);
        }
        let client = self.client.clone();
        let detected = detect_ip_with(&cfg.ip_check_url, |url| {
            let client = client.clone();
            async move { http_ip_check(&client, &url).await }
        })
        .await;
        let ip = match detected {
            Ok(ip) => ip,
            Err(err) => {
                let mut inner = self.inner.write().unwrap();
                inner.status.last_check_at = Some(now_iso());
                inner.status.last_result = Some("error".into());
                inner.status.last_error = Some(err.message());
                inner.status.last_http_status = None;
                drop(inner);
                self.logger.warn(
                    "ddns.check_failed",
                    &format!("DDNS IP check failed: {err}"),
                    Map::new(),
                );
                return Err(err);
            }
        };
        {
            let mut inner = self.inner.write().unwrap();
            inner.status.current_ip = Some(ip.clone());
            inner.status.last_check_at = Some(now_iso());
        }
        let last_reported = self.inner.read().unwrap().last_reported_ip.clone();
        if !should_update(last_reported.as_deref(), &ip, force) {
            let mut inner = self.inner.write().unwrap();
            inner.status.last_result = Some("unchanged".into());
            inner.status.last_error = None;
            return Ok(DdnsOutcome {
                current_ip: ip,
                updated: false,
                http_status: None,
            });
        }

        self.logger.info(
            "ddns.update",
            &format!("Updating DDNS address for {}", cfg.domain),
        );
        let client = self.client.clone();
        let status_result = update_with_fetch(
            &cfg.update_url,
            &ip,
            &cfg.domain,
            cfg.token.as_deref(),
            |url| {
                let client = client.clone();
                async move { http_update(&client, &url).await }
            },
        )
        .await;

        match status_result {
            Ok(status) => {
                let success = (200..300).contains(&status);
                if success {
                    let (state, state_file) = {
                        let mut inner = self.inner.write().unwrap();
                        inner.last_reported_ip = Some(ip.clone());
                        inner.signature = cfg.signature();
                        inner.status.last_result = Some("updated".into());
                        inner.status.last_update_at = Some(now_iso());
                        inner.status.last_http_status = Some(status);
                        inner.status.last_error = None;
                        let state = DdnsStateFile {
                            last_ip: inner.last_reported_ip.clone(),
                            signature: Some(inner.signature.clone()),
                        };
                        (state, inner.config.state_file.clone())
                    };
                    match tokio::task::spawn_blocking(move || {
                        write_json_atomic(&state_file, &state)
                    })
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => self.logger.warn(
                            "ddns.state_failed",
                            &format!("Could not persist DDNS state: {err}"),
                            Map::new(),
                        ),
                        Err(err) => self.logger.warn(
                            "ddns.state_failed",
                            &format!("Could not persist DDNS state task: {err}"),
                            Map::new(),
                        ),
                    }
                    self.logger.event(
                        "info",
                        "ddns.updated",
                        &format!("DDNS updated for {}", cfg.domain),
                        Logger::with_fields(vec![
                            ("domain", json!(cfg.domain)),
                            ("ip", json!(ip)),
                            ("statusCode", json!(status)),
                        ]),
                    );
                    Ok(DdnsOutcome {
                        current_ip: ip,
                        updated: true,
                        http_status: Some(status),
                    })
                } else {
                    let err = DdnsError::UpdateHttp(status);
                    let mut inner = self.inner.write().unwrap();
                    inner.status.last_result = Some("error".into());
                    inner.status.last_http_status = Some(status);
                    inner.status.last_error = Some(err.message());
                    drop(inner);
                    self.logger.warn(
                        "ddns.update_failed",
                        &format!("DDNS update failed for {}", cfg.domain),
                        Logger::with_fields(vec![
                            ("domain", json!(cfg.domain)),
                            ("statusCode", json!(status)),
                        ]),
                    );
                    Err(err)
                }
            }
            Err(err) => {
                let mut inner = self.inner.write().unwrap();
                inner.status.last_result = Some("error".into());
                inner.status.last_http_status = None;
                inner.status.last_error = Some(err.message());
                drop(inner);
                self.logger.warn(
                    "ddns.update_failed",
                    &format!("DDNS update failed for {}: {err}", cfg.domain),
                    Logger::with_fields(vec![("domain", json!(cfg.domain))]),
                );
                Err(err)
            }
        }
    }

    pub async fn update_config_payload(&self, payload: &Value) -> Result<()> {
        let _write_guard = self.write_lock.lock().await;
        let (current, state_file) = {
            let inner = self.inner.read().unwrap();
            (inner.config.clone(), inner.config.state_file.clone())
        };
        let obj = payload
            .as_object()
            .ok_or_else(|| anyhow!("request body must be a JSON object"))?;

        let enabled = payload_bool(obj, "enabled", current.enabled)?;
        let update_url = payload_string(obj, "updateUrl", &current.update_url)?;
        let domain = payload_string(obj, "domain", &current.domain)?;
        let ip_check_url = payload_string(obj, "ipCheckUrl", &current.ip_check_url)?;
        let interval_seconds = payload_number(obj, "intervalSeconds", current.interval_seconds)?;

        let raw = tokio::fs::read_to_string(&self.config_path)
            .await
            .map_err(|err| {
                anyhow!(
                    "Configuration not readable ({}): {err}",
                    self.config_path.display()
                )
            })?;
        let mut root: Value = serde_json::from_str(&raw).map_err(|_| {
            anyhow!(
                "Configuration is not valid JSON ({})",
                self.config_path.display()
            )
        })?;
        let root_obj = root
            .as_object_mut()
            .ok_or_else(|| anyhow!("Configuration root must be a JSON object"))?;
        let mut ddns_obj = root_obj
            .get("ddns")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let clear_token = match obj.get("clearToken") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => bail!("ddns.clearToken must be a boolean"),
        };
        if clear_token {
            ddns_obj.remove("token");
        } else if let Some(token_value) = obj.get("token") {
            match token_value {
                Value::String(token) if !token.is_empty() => {
                    ddns_obj.insert("token".into(), Value::String(token.clone()));
                }
                Value::String(_) | Value::Null => {
                    ddns_obj.remove("token");
                }
                _ => bail!("ddns.token must be a string or null"),
            }
        }

        ddns_obj.insert("enabled".into(), json!(enabled));
        ddns_obj.insert("updateUrl".into(), json!(update_url));
        ddns_obj.insert("domain".into(), json!(domain));
        ddns_obj.insert("ipCheckUrl".into(), json!(ip_check_url));
        ddns_obj.insert("intervalSeconds".into(), json!(interval_seconds));

        let ddns_file: DdnsFile = serde_json::from_value(Value::Object(ddns_obj.clone()))
            .map_err(|err| anyhow!("Invalid ddns configuration: {err}"))?;
        let new_config = DdnsConfig::from_file(&ddns_file, state_file.clone())?;

        root_obj.insert("ddns".into(), Value::Object(ddns_obj));
        let config_path = self.config_path.clone();
        tokio::task::spawn_blocking(move || write_json_atomic(&config_path, &root))
            .await
            .map_err(|err| anyhow!("Configuration save task failed: {err}"))?
            .map_err(|err| anyhow!("Could not save configuration: {err}"))?;
        self.apply_config(new_config).await;
        Ok(())
    }

    async fn apply_config(&self, new_config: DdnsConfig) {
        let new_signature = new_config.signature();
        let state_file = new_config.state_file.clone();
        let state_to_write = {
            let mut inner = self.inner.write().unwrap();
            let signature_changed = inner.signature != new_signature;
            let state = if signature_changed {
                inner.last_reported_ip = None;
                Some(DdnsStateFile {
                    last_ip: None,
                    signature: Some(new_signature.clone()),
                })
            } else {
                None
            };
            inner.config = new_config;
            inner.signature = new_signature;
            inner.status.last_error = None;
            inner.status.last_http_status = None;
            inner.status.last_result = Some(
                if inner.config.enabled {
                    "idle"
                } else {
                    "disabled"
                }
                .into(),
            );
            state
        };
        if let Some(state) = state_to_write {
            match tokio::task::spawn_blocking(move || write_json_atomic(&state_file, &state)).await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => self.logger.warn(
                    "ddns.state_failed",
                    &format!("Could not persist DDNS state: {err}"),
                    Map::new(),
                ),
                Err(err) => self.logger.warn(
                    "ddns.state_failed",
                    &format!("Could not persist DDNS state task: {err}"),
                    Map::new(),
                ),
            }
        }
        self.wake.notify_one();
    }

    pub fn spawn(self: &Arc<Self>, shutdown: watch::Receiver<ShutdownPhase>) {
        let service = self.clone();
        tokio::spawn(async move {
            let mut shutdown = shutdown;
            loop {
                let enabled = service.is_enabled();
                if enabled {
                    let _ = service.run_once(false).await;
                }
                let notified = service.wake.notified();
                if !enabled {
                    tokio::select! {
                        _ = notified => continue,
                        _ = wait_for_shutdown(&mut shutdown) => return,
                    }
                }
                let interval = service.interval();
                tokio::select! {
                    _ = tokio::time::sleep(interval) => continue,
                    _ = notified => continue,
                    _ = wait_for_shutdown(&mut shutdown) => return,
                }
            }
        });
    }
}

async fn http_ip_check(client: &reqwest::Client, url: &str) -> Result<Fetched, DdnsError> {
    let response = client.get(url).send().await.map_err(|err| {
        DdnsError::IpCheck(if err.is_timeout() {
            "IP check request timed out".into()
        } else {
            "IP check request failed".into()
        })
    })?;
    let status = response.status().as_u16();
    let body = if (200..300).contains(&status) {
        if response.content_length().unwrap_or(0) > MAX_IP_RESPONSE_BYTES as u64 {
            return Err(DdnsError::IpCheck("IP check response is too large".into()));
        }
        let bytes = response.bytes().await.map_err(|err| {
            DdnsError::IpCheck(if err.is_timeout() {
                "IP check response timed out".into()
            } else {
                "IP check response failed".into()
            })
        })?;
        if bytes.len() > MAX_IP_RESPONSE_BYTES {
            return Err(DdnsError::IpCheck("IP check response is too large".into()));
        }
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::new()
    };
    Ok(Fetched { status, body })
}

async fn http_update(client: &reqwest::Client, url: &str) -> Result<u16, DdnsError> {
    let response = client.get(url).send().await.map_err(|err| {
        DdnsError::Update(if err.is_timeout() {
            "DDNS update request timed out".into()
        } else {
            "DDNS update request failed".into()
        })
    })?;
    Ok(response.status().as_u16())
}

fn load_state_file(path: &Path, logger: &Logger) -> DdnsStateFile {
    let Ok(raw) = fs::read_to_string(path) else {
        return DdnsStateFile::default();
    };
    match serde_json::from_str(&raw) {
        Ok(state) => state,
        Err(_) => {
            logger.warn(
                "ddns.state_invalid",
                "DDNS state file is not readable; starting fresh",
                Map::new(),
            );
            DdnsStateFile::default()
        }
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(&bytes)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn payload_bool(obj: &Map<String, Value>, key: &str, fallback: bool) -> Result<bool> {
    match obj.get(key) {
        None => Ok(fallback),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("ddns.{key} must be a boolean"),
    }
}

fn payload_string(obj: &Map<String, Value>, key: &str, fallback: &str) -> Result<String> {
    match obj.get(key) {
        None => Ok(fallback.to_string()),
        Some(Value::String(value)) => Ok(value.trim().to_string()),
        Some(_) => bail!("ddns.{key} must be a string"),
    }
}

fn payload_number(obj: &Map<String, Value>, key: &str, fallback: f64) -> Result<f64> {
    match obj.get(key) {
        None => Ok(fallback),
        Some(Value::Number(value)) => value
            .as_f64()
            .ok_or_else(|| anyhow!("ddns.{key} must be a number")),
        Some(_) => bail!("ddns.{key} must be a number"),
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn config(update_url: &str, domain: &str, token: Option<&str>, ip_url: &str) -> DdnsConfig {
        DdnsConfig {
            enabled: true,
            update_url: update_url.into(),
            domain: domain.into(),
            token: token.map(str::to_string),
            token_source: if token.is_some() {
                TokenSource::Config
            } else {
                TokenSource::None
            },
            ip_check_url: ip_url.into(),
            interval_seconds: 300.0,
            state_file: PathBuf::from("ddns.json"),
        }
    }

    #[test]
    fn encodes_placeholders_without_leaking_raw_values() {
        let url = expand_update_url(
            "https://dns.example/update?host={domain}&ip={ip}&token={token}",
            "203.0.113.7",
            "host.example",
            Some("se cret/+=&"),
        )
        .unwrap();
        assert_eq!(
            url,
            "https://dns.example/update?host=host.example&ip=203.0.113.7&token=se%20cret%2F%2B%3D%26"
        );
        let url = expand_update_url(
            "https://dns.example/update?host={domain}&ip={ip}",
            "2001:db8::1",
            "host.example",
            None,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://dns.example/update?host=host.example&ip=2001%3Adb8%3A%3A1"
        );
        assert_eq!(
            expand_update_url(
                "https://dns.example/update?token={token}",
                "203.0.113.7",
                "host.example",
                None,
            ),
            Err(DdnsError::MissingToken)
        );
    }

    #[test]
    fn detects_only_changed_ip_unless_forced() {
        assert!(should_update(None, "203.0.113.7", false));
        assert!(!should_update(Some("203.0.113.7"), "203.0.113.7", false));
        assert!(should_update(Some("203.0.113.7"), "203.0.113.7", true));
        assert!(should_update(Some("203.0.113.7"), "203.0.113.8", false));
    }

    #[tokio::test]
    async fn detects_ip_behind_injectable_fetch() {
        let ip = detect_ip_with("https://ip.example", |url| async move {
            assert_eq!(url, "https://ip.example");
            Ok(Fetched {
                status: 200,
                body: " 198.51.100.4\n".into(),
            })
        })
        .await
        .unwrap();
        assert_eq!(ip, "198.51.100.4");

        let err = detect_ip_with("https://ip.example", |_| async {
            Ok(Fetched {
                status: 503,
                body: String::new(),
            })
        })
        .await
        .unwrap_err();
        assert_eq!(err, DdnsError::IpCheck("IP check returned HTTP 503".into()));

        let err = detect_ip_with("https://ip.example", |_| async {
            Ok(Fetched {
                status: 200,
                body: "not-an-ip".into(),
            })
        })
        .await
        .unwrap_err();
        assert!(matches!(err, DdnsError::IpCheck(_)));
    }

    #[tokio::test]
    async fn updates_behind_injectable_fetch_and_reports_status() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_url = seen.clone();
        let status = update_with_fetch(
            "https://dns.example/update?ip={ip}&domain={domain}&token={token}",
            "198.51.100.4",
            "host.example",
            Some("tok en"),
            move |url| {
                seen_url.lock().unwrap().push(url);
                async { Ok(200) }
            },
        )
        .await
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["https://dns.example/update?ip=198.51.100.4&domain=host.example&token=tok%20en"]
        );
        let status = update_with_fetch(
            "https://dns.example/update?ip={ip}",
            "198.51.100.4",
            "host.example",
            None,
            |_| async { Ok(401) },
        )
        .await
        .unwrap();
        assert_eq!(status, 401);
    }

    #[test]
    fn validates_enabled_config_and_https_urls() {
        let base = DdnsFile {
            enabled: true,
            update_url: Some("https://dns.example/update?ip={ip}&domain={domain}".into()),
            domain: Some("host.example".into()),
            token: None,
            ip_check_url: Some("https://ip.example".into()),
            interval_seconds: None,
        };
        let cfg = DdnsConfig::from_file_with_env(&base, PathBuf::from("ddns.json"), None).unwrap();
        assert_eq!(cfg.interval_seconds, 300.0);
        assert_eq!(cfg.token_source, TokenSource::None);

        let mut http = base.clone();
        http.update_url = Some("http://dns.example/update?ip={ip}".into());
        assert!(DdnsConfig::from_file_with_env(&http, PathBuf::from("ddns.json"), None).is_err());

        let mut needs_token = base.clone();
        needs_token.update_url = Some("https://dns.example/update?token={token}".into());
        assert!(
            DdnsConfig::from_file_with_env(&needs_token, PathBuf::from("ddns.json"), None).is_err()
        );
        let from_env = DdnsConfig::from_file_with_env(
            &needs_token,
            PathBuf::from("ddns.json"),
            Some("env".into()),
        )
        .unwrap();
        assert_eq!(from_env.token_source, TokenSource::Env);
        assert_eq!(from_env.token.as_deref(), Some("env"));

        let mut with_config_token = needs_token.clone();
        with_config_token.token = Some("configured".into());
        let from_config = DdnsConfig::from_file_with_env(
            &with_config_token,
            PathBuf::from("ddns.json"),
            Some("env".into()),
        )
        .unwrap();
        assert_eq!(from_config.token_source, TokenSource::Config);
        assert_eq!(from_config.token.as_deref(), Some("configured"));

        let disabled = DdnsFile {
            enabled: false,
            ..DdnsFile::default()
        };
        assert!(
            !DdnsConfig::from_file_with_env(&disabled, PathBuf::from("ddns.json"), None)
                .unwrap()
                .enabled
        );
        let bad_interval = DdnsFile {
            enabled: false,
            interval_seconds: Some(0.0),
            ..DdnsFile::default()
        };
        assert!(
            DdnsConfig::from_file_with_env(&bad_interval, PathBuf::from("ddns.json"), None)
                .is_err()
        );
    }

    #[test]
    fn service_persists_last_ip_and_change_detection_state() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.json");
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&json!({
                "splash": {"port": 8001},
                "models": [{"id": "owner/M"}]
            }))
            .unwrap(),
        )
        .unwrap();
        let state_file = dir.path().join("ddns.json");
        let cfg = DdnsConfig {
            state_file: state_file.clone(),
            ..config(
                "https://dns.example/update?ip={ip}&domain={domain}",
                "host.example",
                None,
                "https://ip.example",
            )
        };
        let state = DdnsStateFile {
            last_ip: Some("198.51.100.4".into()),
            signature: Some(cfg.signature()),
        };
        write_json_atomic(&state_file, &state).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&state_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let reloaded = DdnsService::new(cfg.clone(), config_path.clone(), Logger::new(None));
        let json = reloaded.status_json();
        assert_eq!(json["lastReportedIp"], "198.51.100.4");
        let mut other = cfg;
        other.domain = "other.example".into();
        let mismatched = DdnsService::new(other, config_path, Logger::new(None));
        assert_eq!(mismatched.status_json()["lastReportedIp"], Value::Null);
    }
}
