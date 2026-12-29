//! WireGuard-compatible tunnel profile and peer management.
//!
//! Freeside is the single source of truth for tunnel configuration. This
//! module defines the canonical `freeside-tunnel` v1 profile, generates
//! X25519 keys, renders `.conf`/QR exports, and manages the peers stored in
//! the server-managed `wireguard-peers.json` file.
//!
//! The core never implements a tunnel: it only generates profiles and
//! read-only status (see [`crate::wireguard_admin`]). Private keys never
//! appear in `config.json` or `wireguard-peers.json`, logs, peer listings or
//! the status endpoint; the server's private key and the peers' private keys
//! live in a `0600` `wireguard.json` state file next to the other state files.
//! Legacy `wireguard.peers[]` entries in `config.json` are migrated once into
//! `wireguard-peers.json` and ignored afterwards. A peer's own private key is
//! only returned by the enrolment/rotation/QR responses.
//!
//! See `docs/tunnel-profile.md` and ADR 0002.

use crate::config::{Config, WireguardConfig, WireguardPeer};
use crate::logger::Logger;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, STANDARD_NO_PAD as B64_NO_PAD};
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use x25519_dalek::{PublicKey, StaticSecret};

pub const PROFILE_FORMAT: &str = "freeside-tunnel";
pub const PROFILE_VERSION: u32 = 1;
/// Server-managed peer metadata file next to the other state files.
pub const PEERS_FILE: &str = "wireguard-peers.json";
pub const DEFAULT_MTU: u16 = 1420;
pub const DEFAULT_KEEPALIVE: u16 = 25;

/// Canonical tunnel profile (`freeside-tunnel` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelProfile {
    pub format: String,
    pub version: u32,
    pub server: TunnelServer,
    pub peer: TunnelPeer,
    pub api: TunnelApi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelServer {
    /// Base64 of the server's X25519 public key.
    pub public_key: String,
    /// `host:port` of the server's WireGuard UDP endpoint.
    pub endpoint: String,
    /// Optional base64 preshared key for this peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preshared_key: Option<String>,
    /// Networks routed through the tunnel.
    pub allowed_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelPeer {
    /// Base64 of the peer's freshly generated X25519 private key.
    pub private_key: String,
    /// The peer's single tunnel address, e.g. `10.77.0.5/32`.
    pub address: String,
    #[serde(default)]
    pub dns: Option<String>,
    pub mtu: u16,
    /// PersistentKeepalive in seconds.
    pub keepalive: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelApi {
    pub base_url: String,
    pub status_url: String,
}

impl TunnelProfile {
    pub fn validate(&self) -> Result<()> {
        if self.format != PROFILE_FORMAT {
            bail!(
                "unsupported tunnel profile format '{}' (expected '{PROFILE_FORMAT}')",
                self.format
            );
        }
        if self.version != PROFILE_VERSION {
            bail!(
                "unsupported tunnel profile version {} (expected {PROFILE_VERSION})",
                self.version
            );
        }
        decode_key(&self.server.public_key, "server.publicKey")?;
        validate_endpoint(&self.server.endpoint)?;
        if let Some(psk) = &self.server.preshared_key {
            decode_key(psk, "server.presharedKey")?;
        }
        if self.server.allowed_ips.is_empty() {
            bail!("server.allowedIps must not be empty");
        }
        for cidr in &self.server.allowed_ips {
            crate::config::Cidr4::parse(cidr)
                .with_context(|| format!("invalid server.allowedIps entry '{cidr}'"))?;
        }
        decode_key(&self.peer.private_key, "peer.privateKey")?;
        parse_peer_address(&self.peer.address)?;
        if self.peer.mtu < 576 {
            bail!("peer.mtu must be at least 576");
        }
        if !self.api.base_url.starts_with("http://") && !self.api.base_url.starts_with("https://") {
            bail!("api.baseUrl must be an http:// or https:// URL");
        }
        if !self.api.status_url.starts_with("http://")
            && !self.api.status_url.starts_with("https://")
        {
            bail!("api.statusUrl must be an http:// or https:// URL");
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn from_json(data: &str) -> Result<Self> {
        let profile: Self = serde_json::from_str(data)
            .context("tunnel profile is not valid freeside-tunnel JSON")?;
        profile.validate()?;
        Ok(profile)
    }

    #[allow(dead_code)]
    pub fn to_json_pretty(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Standard WireGuard client configuration for external apps.
    pub fn to_wireguard_conf(&self) -> String {
        let mut out = String::new();
        out.push_str("[Interface]\n");
        out.push_str(&format!("PrivateKey = {}\n", self.peer.private_key));
        out.push_str(&format!("Address = {}\n", self.peer.address));
        if let Some(dns) = self
            .peer
            .dns
            .as_deref()
            .map(str::trim)
            .filter(|dns| !dns.is_empty())
        {
            out.push_str(&format!("DNS = {dns}\n"));
        }
        out.push_str(&format!("MTU = {}\n", self.peer.mtu));
        out.push_str("\n[Peer]\n");
        out.push_str(&format!("PublicKey = {}\n", self.server.public_key));
        if let Some(psk) = &self.server.preshared_key {
            out.push_str(&format!("PresharedKey = {psk}\n"));
        }
        out.push_str(&format!("Endpoint = {}\n", self.server.endpoint));
        out.push_str(&format!(
            "AllowedIPs = {}\n",
            self.server.allowed_ips.join(", ")
        ));
        out.push_str(&format!("PersistentKeepalive = {}\n", self.peer.keepalive));
        out
    }

    /// `NETunnelProviderProtocol.providerConfiguration` for own
    /// macOS/iOS Network Extension clients (WireGuardKit reads
    /// `WgQuickConfig`).
    #[allow(dead_code)]
    pub fn to_provider_configuration(&self) -> Value {
        json!({
            "WgQuickConfig": self.to_wireguard_conf(),
            "freesideTunnel": self,
        })
    }

    /// The QR payload is the standard `.conf` text so the official
    /// WireGuard apps can import it directly.
    pub fn qr_payload(&self) -> String {
        self.to_wireguard_conf()
    }

    pub fn to_qr_png(&self) -> Result<Vec<u8>> {
        qr_png(&self.qr_payload())
    }
}

/// Renders arbitrary text as a PNG QR code (black on white).
pub fn qr_png(data: &str) -> Result<Vec<u8>> {
    let code = QrCode::new(data.as_bytes()).context("could not encode QR code")?;
    let image: image::ImageBuffer<image::Luma<u8>, Vec<u8>> = code
        .render::<image::Luma<u8>>()
        .min_dimensions(512, 512)
        .quiet_zone(true)
        .build();
    let mut out = Vec::new();
    image::DynamicImage::ImageLuma8(image)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .context("could not encode QR code PNG")?;
    Ok(out)
}

/// Renders a QR code for terminals using the unicode half-block renderer.
pub fn qr_terminal(data: &str) -> Result<String> {
    let code = QrCode::new(data.as_bytes()).context("could not encode QR code")?;
    Ok(code
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPair {
    pub private_key: String,
    pub public_key: String,
}

/// Generates an X25519 key pair (WireGuard-style clamped private key).
pub fn generate_keypair() -> KeyPair {
    let secret = StaticSecret::random();
    let mut bytes = secret.to_bytes();
    clamp_private_key(&mut bytes);
    let public = PublicKey::from(&StaticSecret::from(bytes));
    KeyPair {
        private_key: B64.encode(bytes),
        public_key: B64.encode(public.to_bytes()),
    }
}

/// Generates a random 32-byte preshared key.
pub fn generate_preshared_key() -> String {
    // The CSPRNG is the same one used for X25519 secrets.
    let secret = StaticSecret::random();
    B64.encode(secret.to_bytes())
}

fn clamp_private_key(key: &mut [u8; 32]) {
    key[0] &= 248;
    key[31] &= 127;
    key[31] |= 64;
}

/// Derives the public key from a base64 private key.
pub fn public_key_from_private(private_key: &str) -> Result<String> {
    let bytes = decode_key(private_key, "private key")?;
    let public = PublicKey::from(&StaticSecret::from(bytes));
    Ok(B64.encode(public.to_bytes()))
}

/// Decodes a base64 key and verifies it is exactly 32 bytes.
pub fn decode_key(value: &str, label: &str) -> Result<[u8; 32]> {
    let trimmed = value.trim();
    let bytes = B64
        .decode(trimmed)
        .or_else(|_| B64_NO_PAD.decode(trimmed))
        .with_context(|| format!("{label} is not valid base64"))?;
    let mut key = [0u8; 32];
    if bytes.len() != 32 {
        bail!("{label} must be 32 bytes (got {})", bytes.len());
    }
    key.copy_from_slice(&bytes);
    Ok(key)
}

pub fn is_valid_peer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name == name.trim()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parses a server IPv4 CIDR such as `10.77.0.1/24`.
pub fn parse_ipv4_cidr(value: &str) -> Result<(Ipv4Addr, u8)> {
    let (ip_s, prefix_s) = value
        .trim()
        .split_once('/')
        .ok_or_else(|| anyhow!("CIDR requires '/' (example: 10.77.0.1/24)"))?;
    let ip: Ipv4Addr = ip_s
        .trim()
        .parse()
        .with_context(|| format!("invalid IPv4 address in CIDR: {value}"))?;
    let prefix: u8 = prefix_s
        .trim()
        .parse()
        .with_context(|| format!("invalid prefix in CIDR: {value}"))?;
    if prefix > 32 {
        bail!("prefix must be between 0 and 32: {value}");
    }
    Ok((ip, prefix))
}

fn parse_peer_address(value: &str) -> Result<Ipv4Addr> {
    let trimmed = value.trim();
    let (ip_s, prefix_s) = trimmed.split_once('/').ok_or_else(|| {
        anyhow!("peer address must be a single IPv4 address in CIDR notation (/32)")
    })?;
    if prefix_s.trim() != "32" {
        bail!("peer allowedIps must use /32 (one peer address, never the subnet): {value}");
    }
    ip_s.trim()
        .parse()
        .with_context(|| format!("invalid IPv4 address in peer address: {value}"))
}

/// The network CIDR of the server address, e.g. `10.77.0.1/24` -> `10.77.0.0/24`.
pub fn server_network_cidr(server_address: &str) -> Result<String> {
    let (ip, prefix) = parse_ipv4_cidr(server_address)?;
    if !(1..=30).contains(&prefix) {
        bail!("serverAddress prefix must be between /1 and /30: {server_address}");
    }
    let bits = u32::from(ip);
    let mask = u32::MAX << (32 - prefix);
    let network = Ipv4Addr::from(bits & mask);
    Ok(format!("{network}/{prefix}"))
}

pub fn network_bounds(server_address: &str) -> Result<(u32, u32, u32)> {
    let (ip, prefix) = parse_ipv4_cidr(server_address)?;
    if !(1..=30).contains(&prefix) {
        bail!("serverAddress prefix must be between /1 and /30: {server_address}");
    }
    let mask = u32::MAX << (32 - prefix);
    let server = u32::from(ip);
    let network = server & mask;
    let broadcast = network | !mask;
    Ok((server, network, broadcast))
}

fn allocate_peer_ip(server_address: &str, used: &[String]) -> Result<String, PeerError> {
    let (server, network, broadcast) =
        network_bounds(server_address).map_err(|err| PeerError::Invalid(err.to_string()))?;
    let mut taken = HashSet::new();
    for cidr in used {
        if let Ok(ip) = parse_peer_address(cidr) {
            taken.insert(u32::from(ip));
        }
    }
    taken.insert(server);
    for candidate in (network + 1)..broadcast {
        if !taken.contains(&candidate) {
            return Ok(format!("{}/32", Ipv4Addr::from(candidate)));
        }
    }
    Err(PeerError::Conflict(
        "no free address left in the WireGuard subnet".into(),
    ))
}

fn validate_endpoint(value: &str) -> Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        bail!("endpoint must be a non-empty host:port without whitespace");
    }
    let (host, port) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("endpoint must be in host:port form"))?;
    if host.trim_matches(['[', ']']).is_empty() {
        bail!("endpoint has no host");
    }
    let port: u16 = port
        .parse()
        .with_context(|| format!("endpoint port is invalid: {value}"))?;
    if port == 0 {
        bail!("endpoint port must be between 1 and 65535");
    }
    Ok(())
}

/// Normalizes an endpoint, appending the listen port when no port is given.
pub fn normalize_endpoint(value: &str, listen_port: u16) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        bail!("endpoint must be a non-empty host[:port] without whitespace");
    }
    let endpoint = if trimmed.contains(':') {
        trimmed.to_string()
    } else {
        format!("{trimmed}:{listen_port}")
    };
    validate_endpoint(&endpoint)?;
    Ok(endpoint)
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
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

/// Writes a file containing secrets with mode `0600`, creating parents.
pub fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(content)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TunnelState {
    #[serde(default)]
    server_private_key: Option<String>,
    #[serde(default)]
    peers: HashMap<String, PeerSecret>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeerSecret {
    private_key: String,
}

/// A peer summary without secrets.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerPublic {
    pub name: String,
    pub public_key: String,
    pub allowed_ips: Vec<String>,
    pub preshared_key_set: bool,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub has_stored_private_key: bool,
}

/// Result of creating or rotating a peer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerEnrollment {
    pub peer: PeerPublic,
    pub profile: TunnelProfile,
    pub conf: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerError {
    NotFound(String),
    Invalid(String),
    Conflict(String),
    MissingEndpoint,
    MissingPrivateKey(String),
    Internal(String),
}

impl PeerError {
    pub fn status(&self) -> u16 {
        match self {
            PeerError::NotFound(_) => 404,
            PeerError::Invalid(_) => 400,
            PeerError::Conflict(_) => 409,
            PeerError::MissingEndpoint => 409,
            PeerError::MissingPrivateKey(_) => 409,
            PeerError::Internal(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            PeerError::NotFound(_) => "peer_not_found",
            PeerError::Invalid(_) => "invalid_request_error",
            PeerError::Conflict(_) => "peer_conflict",
            PeerError::MissingEndpoint => "endpoint_not_configured",
            PeerError::MissingPrivateKey(_) => "peer_key_unavailable",
            PeerError::Internal(_) => "internal_error",
        }
    }
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeerError::NotFound(name) => write!(f, "WireGuard peer '{name}' not found"),
            PeerError::Invalid(msg) => write!(f, "{msg}"),
            PeerError::Conflict(msg) => write!(f, "{msg}"),
            PeerError::MissingEndpoint => write!(
                f,
                "wireguard.endpoint (or ddns.domain) must be configured before creating a profile"
            ),
            PeerError::MissingPrivateKey(name) => write!(
                f,
                "the private key for peer '{name}' is not stored by Freeside (peer was configured manually); rotate the peer to generate a new key"
            ),
            PeerError::Internal(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PeerError {}

struct Inner {
    config: WireguardConfig,
    state: TunnelState,
}

/// Peer and key management for the configured WireGuard tunnel.
#[derive(Clone)]
pub struct WireguardService {
    inner: Arc<RwLock<Inner>>,
    peers_path: PathBuf,
    state_path: PathBuf,
    logger: Logger,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    helper_interface: Arc<std::sync::Mutex<Option<String>>>,
    helper_error: Arc<std::sync::Mutex<Option<String>>>,
}

impl WireguardService {
    pub fn new(config: &WireguardConfig, logger: Logger) -> Result<Arc<Self>> {
        let peers_path = config.state_dir.join(PEERS_FILE);
        let peers = load_managed_peers(config, &peers_path, &logger)?;
        let mut effective = config.clone();
        effective.peers = peers;
        let state_path = config.state_dir.join("wireguard.json");
        let state = load_state(&state_path, &logger);
        Ok(Arc::new(Self {
            inner: Arc::new(RwLock::new(Inner {
                config: effective,
                state,
            })),
            peers_path,
            state_path,
            logger,
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            helper_interface: Arc::new(std::sync::Mutex::new(None)),
            helper_error: Arc::new(std::sync::Mutex::new(None)),
        }))
    }

    pub fn from_config(cfg: &Config, logger: Logger) -> Result<Arc<Self>> {
        Self::new(&cfg.wireguard, logger)
    }

    /// Peer list without private keys or preshared-key material.
    pub fn peers_json(&self) -> Value {
        let inner = self.inner.read().unwrap();
        let peers: Vec<PeerPublic> = inner
            .config
            .peers
            .iter()
            .map(|peer| PeerPublic {
                name: peer.name.clone(),
                public_key: peer.public_key.clone(),
                allowed_ips: peer.allowed_ips.clone(),
                preshared_key_set: peer.preshared_key.is_some(),
                created_at: peer.created_at.clone(),
                note: peer.note.clone(),
                has_stored_private_key: inner.state.peers.contains_key(&peer.name),
            })
            .collect();
        json!({
            "endpoint": inner.config.endpoint,
            "peers": peers,
        })
    }

    #[cfg(test)]
    pub fn peer_names(&self) -> Vec<String> {
        self.inner
            .read()
            .unwrap()
            .config
            .peers
            .iter()
            .map(|p| p.name.clone())
            .collect()
    }

    fn peer_public(&self, inner: &Inner, peer: &WireguardPeer) -> PeerPublic {
        PeerPublic {
            name: peer.name.clone(),
            public_key: peer.public_key.clone(),
            allowed_ips: peer.allowed_ips.clone(),
            preshared_key_set: peer.preshared_key.is_some(),
            created_at: peer.created_at.clone(),
            note: peer.note.clone(),
            has_stored_private_key: inner.state.peers.contains_key(&peer.name),
        }
    }

    fn ensure_server_key(&self, inner: &mut Inner) -> Result<String, PeerError> {
        if let Some(private) = &inner.state.server_private_key {
            return public_key_from_private(private).map_err(|err| {
                PeerError::Internal(format!("stored server key is invalid: {err}"))
            });
        }
        let pair = generate_keypair();
        let mut new_state = inner.state.clone();
        new_state.server_private_key = Some(pair.private_key);
        write_json_atomic(&self.state_path, &new_state)
            .map_err(|err| PeerError::Internal(format!("could not store tunnel state: {err}")))?;
        inner.state = new_state;
        Ok(pair.public_key)
    }

    fn profile_for(
        &self,
        inner: &Inner,
        peer: &WireguardPeer,
        private_key: &str,
    ) -> Result<TunnelProfile, PeerError> {
        let endpoint = inner
            .config
            .endpoint
            .clone()
            .ok_or(PeerError::MissingEndpoint)?;
        let server_public_key = inner
            .state
            .server_private_key
            .as_deref()
            .ok_or_else(|| PeerError::Internal("server key missing".into()))
            .and_then(|private| {
                public_key_from_private(private).map_err(|err| PeerError::Internal(err.to_string()))
            })?;
        let (server_ip, _) = parse_ipv4_cidr(&inner.config.server_address)
            .map_err(|err| PeerError::Invalid(err.to_string()))?;
        let address = peer
            .allowed_ips
            .first()
            .cloned()
            .ok_or_else(|| PeerError::Invalid("peer has no allowedIps".into()))?;
        let allowed = server_network_cidr(&inner.config.server_address)
            .map_err(|err| PeerError::Invalid(err.to_string()))?;
        let api_host = server_ip;
        let listener_port = inner.config.port;
        let profile = TunnelProfile {
            format: PROFILE_FORMAT.into(),
            version: PROFILE_VERSION,
            server: TunnelServer {
                public_key: server_public_key,
                endpoint,
                preshared_key: peer.preshared_key.clone(),
                allowed_ips: vec![allowed],
            },
            peer: TunnelPeer {
                private_key: private_key.to_string(),
                address,
                dns: None,
                mtu: DEFAULT_MTU,
                keepalive: DEFAULT_KEEPALIVE,
            },
            api: TunnelApi {
                base_url: format!("http://{api_host}:{listener_port}/v1"),
                status_url: format!("http://{api_host}:{listener_port}/status"),
            },
        };
        profile
            .validate()
            .map_err(|err| PeerError::Internal(format!("generated profile is invalid: {err}")))?;
        Ok(profile)
    }

    pub async fn create_peer(
        self: &Arc<Self>,
        name: &str,
        note: Option<&str>,
        preshared_key: Option<bool>,
    ) -> Result<PeerEnrollment, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        let note = note.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            service.create_peer_blocking(&name, note.as_deref(), preshared_key)
        })
        .await
        .map_err(|err| PeerError::Internal(format!("peer creation task failed: {err}")))?
    }

    fn create_peer_blocking(
        &self,
        name: &str,
        note: Option<&str>,
        preshared_key: Option<bool>,
    ) -> Result<PeerEnrollment, PeerError> {
        let name = name.trim();
        if !is_valid_peer_name(name) {
            return Err(PeerError::Invalid(
                "peer name must be 1-64 characters: letters, digits, '-', '_' or '.'".into(),
            ));
        }
        let mut inner = self.inner.write().unwrap();
        if inner.config.peers.iter().any(|p| p.name == name) {
            return Err(PeerError::Conflict(format!(
                "WireGuard peer '{name}' already exists"
            )));
        }
        if inner.config.endpoint.is_none() {
            return Err(PeerError::MissingEndpoint);
        }
        let used: Vec<String> = inner
            .config
            .peers
            .iter()
            .flat_map(|p| p.allowed_ips.iter().cloned())
            .collect();
        let address = allocate_peer_ip(&inner.config.server_address, &used)?;
        let keys = generate_keypair();
        let use_psk = preshared_key.unwrap_or(inner.config.preshared_key);
        let peer = WireguardPeer {
            name: name.to_string(),
            public_key: keys.public_key,
            allowed_ips: vec![address],
            preshared_key: use_psk.then(generate_preshared_key),
            created_at: now_iso(),
            note: note
                .map(str::trim)
                .filter(|note| !note.is_empty())
                .map(str::to_string),
        };
        self.ensure_server_key(&mut inner)?;
        let old_state = inner.state.clone();
        let mut new_state = inner.state.clone();
        new_state.peers.insert(
            peer.name.clone(),
            PeerSecret {
                private_key: keys.private_key.clone(),
            },
        );
        write_json_atomic(&self.state_path, &new_state)
            .map_err(|err| PeerError::Internal(format!("could not store tunnel state: {err}")))?;
        let mut new_peers = inner.config.peers.clone();
        new_peers.push(peer.clone());
        if let Err(err) = persist_peers_file(&self.peers_path, &new_peers) {
            let _ = write_json_atomic(&self.state_path, &old_state);
            return Err(PeerError::Internal(format!(
                "could not update peer store: {err}"
            )));
        }
        inner.config.peers = new_peers;
        inner.state = new_state;
        let profile = self.profile_for(&inner, &peer, &keys.private_key)?;
        let conf = profile.to_wireguard_conf();
        let public = self.peer_public(&inner, &peer);
        self.logger.info(
            "wireguard.peer_created",
            &format!(
                "WireGuard peer '{}' created ({})",
                public.name, public.allowed_ips[0]
            ),
        );
        Ok(PeerEnrollment {
            peer: public,
            profile,
            conf,
        })
    }

    pub async fn rotate_peer(self: &Arc<Self>, name: &str) -> Result<PeerEnrollment, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || service.rotate_peer_blocking(&name))
            .await
            .map_err(|err| PeerError::Internal(format!("peer rotation task failed: {err}")))?
    }

    fn rotate_peer_blocking(&self, name: &str) -> Result<PeerEnrollment, PeerError> {
        let name = name.trim();
        let mut inner = self.inner.write().unwrap();
        let index = inner
            .config
            .peers
            .iter()
            .position(|p| p.name == name)
            .ok_or_else(|| PeerError::NotFound(name.to_string()))?;
        if inner.config.endpoint.is_none() {
            return Err(PeerError::MissingEndpoint);
        }
        let old_peer = inner.config.peers[index].clone();
        let keys = generate_keypair();
        let use_psk = inner.config.preshared_key || old_peer.preshared_key.is_some();
        let mut peer = old_peer;
        peer.public_key = keys.public_key;
        peer.preshared_key = use_psk.then(generate_preshared_key);
        self.ensure_server_key(&mut inner)?;
        let old_state = inner.state.clone();
        let mut new_state = inner.state.clone();
        new_state.peers.insert(
            peer.name.clone(),
            PeerSecret {
                private_key: keys.private_key.clone(),
            },
        );
        write_json_atomic(&self.state_path, &new_state)
            .map_err(|err| PeerError::Internal(format!("could not store tunnel state: {err}")))?;
        let mut new_peers = inner.config.peers.clone();
        new_peers[index] = peer.clone();
        if let Err(err) = persist_peers_file(&self.peers_path, &new_peers) {
            let _ = write_json_atomic(&self.state_path, &old_state);
            return Err(PeerError::Internal(format!(
                "could not update peer store: {err}"
            )));
        }
        inner.config.peers = new_peers;
        inner.state = new_state;
        let profile = self.profile_for(&inner, &peer, &keys.private_key)?;
        let conf = profile.to_wireguard_conf();
        let public = self.peer_public(&inner, &peer);
        self.logger.info(
            "wireguard.peer_rotated",
            &format!("WireGuard peer '{}' rotated", public.name),
        );
        Ok(PeerEnrollment {
            peer: public,
            profile,
            conf,
        })
    }

    pub async fn remove_peer(self: &Arc<Self>, name: &str) -> Result<(), PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || service.remove_peer_blocking(&name))
            .await
            .map_err(|err| PeerError::Internal(format!("peer removal task failed: {err}")))?
    }

    fn remove_peer_blocking(&self, name: &str) -> Result<(), PeerError> {
        let name = name.trim();
        let mut inner = self.inner.write().unwrap();
        let index = inner
            .config
            .peers
            .iter()
            .position(|p| p.name == name)
            .ok_or_else(|| PeerError::NotFound(name.to_string()))?;
        let old_peers = inner.config.peers.clone();
        let old_state = inner.state.clone();
        let mut new_peers = old_peers.clone();
        new_peers.remove(index);
        let mut new_state = old_state.clone();
        new_state.peers.remove(name);
        persist_peers_file(&self.peers_path, &new_peers)
            .map_err(|err| PeerError::Internal(format!("could not update peer store: {err}")))?;
        if let Err(err) = write_json_atomic(&self.state_path, &new_state) {
            let _ = persist_peers_file(&self.peers_path, &old_peers);
            return Err(PeerError::Internal(format!(
                "could not store tunnel state: {err}"
            )));
        }
        inner.config.peers = new_peers;
        inner.state = new_state;
        self.logger.info(
            "wireguard.peer_removed",
            &format!("WireGuard peer '{name}' removed"),
        );
        Ok(())
    }

    fn profile_with_private_blocking(
        &self,
        name: &str,
    ) -> Result<(TunnelProfile, PeerPublic), PeerError> {
        let mut inner = self.inner.write().unwrap();
        let peer = inner
            .config
            .peers
            .iter()
            .find(|p| p.name == name.trim())
            .cloned()
            .ok_or_else(|| PeerError::NotFound(name.trim().to_string()))?;
        let private_key = inner
            .state
            .peers
            .get(&peer.name)
            .map(|secret| secret.private_key.clone())
            .ok_or_else(|| PeerError::MissingPrivateKey(peer.name.clone()))?;
        self.ensure_server_key(&mut inner)?;
        let profile = self.profile_for(&inner, &peer, &private_key)?;
        let public = self.peer_public(&inner, &peer);
        Ok((profile, public))
    }

    pub async fn peer_conf(self: &Arc<Self>, name: &str) -> Result<String, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            service
                .profile_with_private_blocking(&name)
                .map(|(profile, _)| profile.to_wireguard_conf())
        })
        .await
        .map_err(|err| PeerError::Internal(format!("peer configuration task failed: {err}")))?
    }

    /// Canonical `freeside-tunnel` v1 profile for a peer, including its
    /// private key. Only for explicit local-listener export.
    pub async fn peer_profile(self: &Arc<Self>, name: &str) -> Result<TunnelProfile, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            service
                .profile_with_private_blocking(&name)
                .map(|(profile, _)| profile)
        })
        .await
        .map_err(|err| PeerError::Internal(format!("peer profile task failed: {err}")))?
    }

    pub async fn peer_qr_png(self: &Arc<Self>, name: &str) -> Result<Vec<u8>, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || {
            let (profile, _) = service.profile_with_private_blocking(&name)?;
            profile
                .to_qr_png()
                .map_err(|err| PeerError::Internal(err.to_string()))
        })
        .await
        .map_err(|err| PeerError::Internal(format!("peer QR task failed: {err}")))?
    }

    /// Server `wg setconf` configuration including all configured peers.
    pub async fn server_config(self: &Arc<Self>) -> Result<String, PeerError> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        tokio::task::spawn_blocking(move || service.server_config_blocking())
            .await
            .map_err(|err| PeerError::Internal(format!("server config task failed: {err}")))?
    }

    fn server_config_blocking(&self) -> Result<String, PeerError> {
        let mut inner = self.inner.write().unwrap();
        self.ensure_server_key(&mut inner)?;
        let private_key = inner
            .state
            .server_private_key
            .clone()
            .ok_or_else(|| PeerError::Internal("server key missing".into()))?;
        let mut out = String::new();
        out.push_str("[Interface]\n");
        out.push_str(&format!("PrivateKey = {private_key}\n"));
        out.push_str(&format!("ListenPort = {}\n", inner.config.listen_port));
        for peer in &inner.config.peers {
            out.push_str("\n[Peer]\n");
            out.push_str(&format!("# {}\n", peer.name));
            out.push_str(&format!("PublicKey = {}\n", peer.public_key));
            if let Some(psk) = &peer.preshared_key {
                out.push_str(&format!("PresharedKey = {psk}\n"));
            }
            out.push_str(&format!("AllowedIPs = {}\n", peer.allowed_ips.join(", ")));
        }
        Ok(out)
    }

    /// Reloads operator WireGuard settings, managed peers and key state from
    /// disk (used by SIGHUP reload and after CLI peer changes).
    pub async fn reload_from_config(
        self: &Arc<Self>,
        config: &WireguardConfig,
    ) -> Result<(), String> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let config = config.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<()> {
            let peers = load_managed_peers(&config, &service.peers_path, &service.logger)?;
            let state = load_state(&service.state_path, &service.logger);
            let mut effective = config;
            effective.peers = peers;
            let mut inner = service.inner.write().unwrap();
            inner.config = effective;
            inner.state = state;
            Ok(())
        })
        .await
        .map_err(|err| format!("WireGuard reload task failed: {err}"))?;
        result.map_err(|err| format!("{err:#}"))
    }

    /// Last error reported while applying the tunnel through the helper.
    pub fn helper_error(&self) -> Option<String> {
        self.helper_error.lock().unwrap().clone()
    }

    fn set_helper_error(&self, error: Option<String>) {
        *self.helper_error.lock().unwrap() = error;
    }

    fn helper_unavailable(err: &anyhow::Error) -> bool {
        err.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::NotConnected
                )
            })
        })
    }

    /// Applies the current server configuration to the privileged tunnel
    /// helper. When remote access is disabled the helper is asked to stop
    /// the tunnel. A missing helper is treated as already stopped, but a
    /// real stop failure is returned instead of being hidden.
    ///
    /// A failed apply is returned without stopping an existing tunnel. Stopping
    /// is only an explicit consequence of disabled configuration or an explicit
    /// helper command; a synchronization error must not destroy a live tunnel.
    pub async fn sync_helper(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.write_lock.lock().await;
        let service = self.clone();
        let result = tokio::task::spawn_blocking(move || service.sync_helper_blocking())
            .await
            .map_err(|err| format!("WireGuard helper sync task failed: {err}"))?;
        if let Err(ref err) = result {
            self.set_helper_error(Some(err.clone()));
        }
        result
    }

    fn sync_helper_blocking(&self) -> Result<(), String> {
        let (enabled, interface, address) = {
            let inner = self.inner.read().unwrap();
            (
                inner.config.enabled,
                inner.config.interface.clone(),
                inner.config.server_address.clone(),
            )
        };
        if !enabled {
            *self.helper_interface.lock().unwrap() = None;
            return match crate::wireguard_helper::stop_tunnel() {
                Ok(_) => {
                    self.set_helper_error(None);
                    Ok(())
                }
                Err(err) if Self::helper_unavailable(&err) => {
                    // No running helper means there is no tunnel left to stop.
                    self.set_helper_error(None);
                    Ok(())
                }
                Err(err) => {
                    let message = format!("{err:#}");
                    self.set_helper_error(Some(message.clone()));
                    Err(message)
                }
            };
        }
        let conf = self
            .server_config_blocking()
            .map_err(|err| format!("could not generate WireGuard server config: {err}"))?;
        let listen_port = self.inner.read().unwrap().config.listen_port;
        let active_interface = {
            let guard = self.helper_interface.lock().unwrap();
            guard
                .clone()
                .unwrap_or_else(|| crate::wireguard_helper::choose_free_interface(&interface))
        };
        let result =
            crate::wireguard_helper::apply_tunnel(&active_interface, &address, listen_port, &conf)
                .map(|_| {
                    *self.helper_interface.lock().unwrap() = Some(active_interface);
                })
                .map_err(|err| format!("{err}"));
        match &result {
            Ok(()) => self.set_helper_error(None),
            Err(err) => self.set_helper_error(Some(err.clone())),
        }
        result
    }
}

fn load_state(path: &Path, logger: &Logger) -> TunnelState {
    let Ok(raw) = fs::read_to_string(path) else {
        return TunnelState::default();
    };
    match serde_json::from_str(&raw) {
        Ok(state) => state,
        Err(_) => {
            logger.warn(
                "wireguard.state_invalid",
                "WireGuard state file is not readable; starting with fresh keys",
                Map::new(),
            );
            TunnelState::default()
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PeersFile {
    #[serde(default)]
    peers: Vec<crate::config::WireguardPeerFile>,
}

fn peer_values(peers: &[WireguardPeer]) -> Vec<Value> {
    peers
        .iter()
        .map(|peer| {
            let mut obj = Map::new();
            obj.insert("name".into(), json!(peer.name));
            obj.insert("publicKey".into(), json!(peer.public_key));
            obj.insert("allowedIps".into(), json!(peer.allowed_ips));
            if let Some(psk) = &peer.preshared_key {
                obj.insert("presharedKey".into(), json!(psk));
            }
            obj.insert("createdAt".into(), json!(peer.created_at));
            if let Some(note) = &peer.note {
                obj.insert("note".into(), json!(note));
            }
            Value::Object(obj)
        })
        .collect()
}

fn write_peers_file(path: &Path, peers: &[WireguardPeer]) -> std::io::Result<()> {
    let _lock = crate::config::lock_config_file(path)
        .map_err(|err| std::io::Error::other(format!("{err:#}")))?;
    let value = json!({ "peers": peer_values(peers) });
    write_json_atomic(path, &value)
}

fn persist_peers_file(path: &Path, peers: &[WireguardPeer]) -> std::io::Result<()> {
    write_peers_file(path, peers)
}

fn load_managed_peers(
    config: &WireguardConfig,
    peers_path: &Path,
    logger: &Logger,
) -> Result<Vec<WireguardPeer>> {
    if peers_path.is_file() {
        let raw = fs::read_to_string(peers_path)
            .with_context(|| format!("read {}", peers_path.display()))?;
        let file: PeersFile = serde_json::from_str(&raw)
            .with_context(|| format!("parse {}", peers_path.display()))?;
        return parse_configured_peers(&file.peers, &config.server_address)
            .map_err(|err| anyhow!("{PEERS_FILE}: {err}"));
    }
    if config.peers.is_empty() {
        return Ok(Vec::new());
    }
    write_peers_file(peers_path, &config.peers).with_context(|| {
        format!(
            "migrate legacy peer configuration to {}",
            peers_path.display()
        )
    })?;
    logger.info(
        "wireguard.peers_migrated",
        &format!(
            "Migrated {} WireGuard peer(s) from config.json to {}",
            config.peers.len(),
            peers_path.display()
        ),
    );
    Ok(config.peers.clone())
}

/// Validates the managed peer file (if present) together with the operator
/// WireGuard settings. Used by `freeside config validate`.
pub fn validate_managed_peers(config: &WireguardConfig) -> Result<()> {
    let path = config.state_dir.join(PEERS_FILE);
    if !path.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let file: PeersFile =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    parse_configured_peers(&file.peers, &config.server_address)
        .map(|_| ())
        .map_err(|err| anyhow!("{PEERS_FILE}: {err}"))
}

/// Number of configured peers across the managed file and legacy fallback.
pub fn peer_count(config: &WireguardConfig) -> usize {
    let path = config.state_dir.join(PEERS_FILE);
    if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(file) = serde_json::from_str::<PeersFile>(&raw)
    {
        return file.peers.len();
    }
    config.peers.len()
}

/// Parses peer entries from config or the managed peer file and validates them.
pub(crate) fn parse_configured_peers(
    peers: &[crate::config::WireguardPeerFile],
    server_address: &str,
) -> Result<Vec<WireguardPeer>> {
    let (server_ip, prefix) = parse_ipv4_cidr(server_address)?;
    if !(1..=30).contains(&prefix) {
        bail!("wireguard.serverAddress prefix must be between /1 and /30");
    }
    let bits = u32::from(server_ip);
    let mask = u32::MAX << (32 - prefix);
    let network = bits & mask;
    let broadcast = network | !mask;
    if bits == network || bits == broadcast {
        bail!("wireguard.serverAddress must be a usable host address, not the network/broadcast");
    }
    let mut names = HashSet::new();
    let mut public_keys = HashSet::new();
    let mut addresses = HashSet::new();
    let mut out = Vec::with_capacity(peers.len());
    for (i, peer) in peers.iter().enumerate() {
        let name = peer.name.trim().to_string();
        if !is_valid_peer_name(&name) {
            bail!(
                "wireguard.peers[{i}].name must be 1-64 characters: letters, digits, '-', '_' or '.'"
            );
        }
        if !names.insert(name.clone()) {
            bail!("wireguard.peers[{i}].name '{name}' is used more than once");
        }
        let public_key = peer
            .public_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| anyhow!("wireguard.peers[{i}].publicKey is required"))?
            .to_string();
        decode_key(&public_key, &format!("wireguard.peers[{i}].publicKey"))?;
        if !public_keys.insert(public_key.clone()) {
            bail!("wireguard.peers[{i}].publicKey is used more than once");
        }
        if peer.allowed_ips.len() != 1 {
            bail!(
                "wireguard.peers[{i}].allowedIps must contain exactly the single peer address (e.g. 10.77.0.5/32), never the subnet"
            );
        }
        let allowed_ip = peer.allowed_ips[0].trim().to_string();
        let ip = parse_peer_address(&allowed_ip)
            .with_context(|| format!("wireguard.peers[{i}].allowedIps[0]"))?;
        let ip_bits = u32::from(ip);
        if ip_bits <= network || ip_bits >= broadcast {
            bail!(
                "wireguard.peers[{i}].allowedIps[0] '{allowed_ip}' is outside the wireguard.serverAddress subnet"
            );
        }
        if ip_bits == bits {
            bail!(
                "wireguard.peers[{i}].allowedIps[0] '{allowed_ip}' conflicts with wireguard.serverAddress"
            );
        }
        if !addresses.insert(ip_bits) {
            bail!("wireguard.peers[{i}].allowedIps[0] '{allowed_ip}' is used by another peer");
        }
        let preshared_key = match peer.preshared_key.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(psk) => {
                decode_key(psk, &format!("wireguard.peers[{i}].presharedKey"))?;
                Some(psk.to_string())
            }
        };
        let created_at = peer
            .created_at
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let note = peer
            .note
            .as_deref()
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(str::to_string);
        out.push(WireguardPeer {
            name,
            public_key,
            allowed_ips: vec![allowed_ip],
            preshared_key,
            created_at,
            note,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, WireguardPeerFile};
    use std::os::unix::fs::PermissionsExt;

    fn test_config(dir: &Path) -> Config {
        let path = dir.join("config.json");
        let value = json!({
            "splash": {"port": 9001, "logFile": null, "stateFile": dir.join("state.json")},
            "listen": {"port": 9000},
            "wireguard": {
                "enabled": false,
                "endpoint": "freeside.example.com:51820",
                "listenPort": 51820,
                "serverAddress": "10.77.0.1/24",
                "presharedKey": true,
                "peers": []
            },
            "models": [{"name": "A", "id": "owner/A"}]
        });
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        Config::load(&path).unwrap()
    }

    #[test]
    fn helper_unavailable_distinguishes_socket_errors_from_command_errors() {
        let err = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "socket unavailable",
        ))
        .context("connect helper");
        assert!(WireguardService::helper_unavailable(&err));
        let err = anyhow!("unauthorized client");
        assert!(!WireguardService::helper_unavailable(&err));
    }

    #[test]
    fn generates_valid_x25519_keypairs_and_psk() {
        let pair = generate_keypair();
        assert_eq!(
            public_key_from_private(&pair.private_key).unwrap(),
            pair.public_key
        );
        let bytes = decode_key(&pair.private_key, "private").unwrap();
        assert_eq!(bytes[0] & 7, 0);
        assert_eq!(bytes[31] & 128, 0);
        assert_eq!(bytes[31] & 64, 64);
        assert_eq!(
            decode_key(&generate_preshared_key(), "psk").unwrap().len(),
            32
        );
        assert!(decode_key("not-base64!", "key").is_err());
        assert!(decode_key(&B64.encode([1u8; 31]), "key").is_err());
    }

    #[test]
    fn profile_round_trips_and_validates_format() {
        let pair = generate_keypair();
        let server = generate_keypair();
        let profile = TunnelProfile {
            format: PROFILE_FORMAT.into(),
            version: PROFILE_VERSION,
            server: TunnelServer {
                public_key: server.public_key,
                endpoint: "freeside.example.com:51820".into(),
                preshared_key: Some(generate_preshared_key()),
                allowed_ips: vec!["10.77.0.0/24".into()],
            },
            peer: TunnelPeer {
                private_key: pair.private_key.clone(),
                address: "10.77.0.5/32".into(),
                dns: None,
                mtu: DEFAULT_MTU,
                keepalive: DEFAULT_KEEPALIVE,
            },
            api: TunnelApi {
                base_url: "http://10.77.0.1:8080/v1".into(),
                status_url: "http://10.77.0.1:8080/status".into(),
            },
        };
        profile.validate().unwrap();
        let json = profile.to_json_pretty().unwrap();
        assert_eq!(TunnelProfile::from_json(&json).unwrap(), profile);

        let mut wrong_format = profile.clone();
        wrong_format.format = "wireguard".into();
        assert!(wrong_format.validate().is_err());
        let mut wrong_version = profile.clone();
        wrong_version.version = 2;
        assert!(wrong_version.validate().is_err());

        let conf = profile.to_wireguard_conf();
        assert!(conf.contains("[Interface]\nPrivateKey = "));
        assert!(conf.contains("Address = 10.77.0.5/32\nMTU = 1420"));
        assert!(conf.contains("[Peer]\nPublicKey = "));
        assert!(conf.contains("Endpoint = freeside.example.com:51820"));
        assert!(conf.contains("AllowedIPs = 10.77.0.0/24"));
        assert!(conf.contains("PersistentKeepalive = 25"));
        assert!(conf.contains("PresharedKey = "));
        assert!(conf.trim_end().ends_with("PersistentKeepalive = 25"));
        let provider = profile.to_provider_configuration();
        assert_eq!(provider["WgQuickConfig"], conf);
        assert_eq!(profile.qr_payload(), conf);
    }

    #[test]
    fn qr_code_is_png_or_terminal_text() {
        let png = qr_png("freeside-tunnel test").unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() > 100);
        let terminal = qr_terminal("freeside-tunnel test").unwrap();
        assert!(terminal.contains('\u{2588}') || terminal.contains('\u{2584}'));
    }

    #[test]
    fn validates_peer_names_endpoints_and_addresses() {
        assert!(is_valid_peer_name("iphone-anna"));
        assert!(is_valid_peer_name("mac.studio"));
        assert!(!is_valid_peer_name(""));
        assert!(!is_valid_peer_name("has space"));
        assert!(!is_valid_peer_name("a/b"));
        assert_eq!(
            normalize_endpoint("example.com", 51820).unwrap(),
            "example.com:51820"
        );
        assert!(normalize_endpoint("example.com:0", 51820).is_err());
        assert!(normalize_endpoint("a b:1", 51820).is_err());
        assert_eq!(server_network_cidr("10.77.0.1/24").unwrap(), "10.77.0.0/24");
        assert_eq!(
            allocate_peer_ip("10.77.0.1/24", &["10.77.0.2/32".into()]).unwrap(),
            "10.77.0.3/32"
        );
    }

    #[test]
    fn rejects_subnet_allowed_ips_and_duplicates_in_config() {
        let key = generate_keypair().public_key;
        let file = |name: &str, public_key: Option<String>, allowed: Vec<&str>| WireguardPeerFile {
            name: name.into(),
            public_key,
            allowed_ips: allowed.into_iter().map(str::to_string).collect(),
            preshared_key: None,
            created_at: None,
            note: None,
        };
        let ok = parse_configured_peers(
            &[file("iphone", Some(key.clone()), vec!["10.77.0.5/32"])],
            "10.77.0.1/24",
        )
        .unwrap();
        assert_eq!(ok[0].allowed_ips, ["10.77.0.5/32"]);
        assert!(
            parse_configured_peers(
                &[file("iphone", Some(key.clone()), vec!["10.77.0.0/24"])],
                "10.77.0.1/24"
            )
            .is_err()
        );
        assert!(
            parse_configured_peers(
                &[
                    file("a", Some(key.clone()), vec!["10.77.0.5/32"]),
                    file(
                        "a",
                        Some(generate_keypair().public_key),
                        vec!["10.77.0.6/32"]
                    ),
                ],
                "10.77.0.1/24"
            )
            .is_err()
        );
        assert!(
            parse_configured_peers(
                &[
                    file("a", Some(key.clone()), vec!["10.77.0.5/32"]),
                    file(
                        "b",
                        Some(generate_keypair().public_key),
                        vec!["10.77.0.5/32"]
                    ),
                ],
                "10.77.0.1/24"
            )
            .is_err()
        );
        assert!(
            parse_configured_peers(&[file("a", None, vec!["10.77.0.5/32"])], "10.77.0.1/24")
                .is_err()
        );
    }

    #[tokio::test]
    async fn manages_peer_lifecycle_without_leaking_private_keys_in_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        let service = WireguardService::from_config(&cfg, Logger::new(None)).unwrap();
        assert!(service.peers_json()["peers"].as_array().unwrap().is_empty());

        let enrollment = service
            .create_peer("iphone", Some("Beispielgerät"), None)
            .await
            .unwrap();
        assert_eq!(enrollment.peer.name, "iphone");
        assert_eq!(enrollment.peer.allowed_ips, ["10.77.0.2/32"]);
        assert!(enrollment.peer.preshared_key_set);
        assert_eq!(enrollment.profile.format, PROFILE_FORMAT);
        assert_eq!(
            enrollment.profile.server.endpoint,
            "freeside.example.com:51820"
        );
        assert_eq!(enrollment.profile.peer.address, "10.77.0.2/32");
        assert!(enrollment.conf.contains("PrivateKey = "));
        assert_eq!(enrollment.profile.qr_payload(), enrollment.conf);

        let peers_path = dir.path().join(PEERS_FILE);
        let stored: Value =
            serde_json::from_str(&fs::read_to_string(&peers_path).unwrap()).unwrap();
        let peer_json = &stored["peers"][0];
        assert_eq!(peer_json["name"], "iphone");
        assert!(peer_json.get("privateKey").is_none());
        assert!(peer_json.get("publicKey").is_some());
        assert!(peer_json.get("presharedKey").is_some());
        assert_eq!(peer_json["note"], "Beispielgerät");
        let peers_text = fs::read_to_string(&peers_path).unwrap();
        assert!(!peers_text.contains(&enrollment.profile.peer.private_key));
        let config_text = fs::read_to_string(dir.path().join("config.json")).unwrap();
        assert!(!config_text.contains(&enrollment.profile.peer.private_key));
        assert!(!config_text.contains(&enrollment.peer.public_key));
        let peers_meta = fs::metadata(&peers_path).unwrap();
        assert_eq!(peers_meta.permissions().mode() & 0o777, 0o600);

        let state_path = dir.path().join("wireguard.json");
        let state_meta = fs::metadata(&state_path).unwrap();
        assert_eq!(state_meta.permissions().mode() & 0o777, 0o600);
        assert!(
            fs::read_to_string(&state_path)
                .unwrap()
                .contains(&enrollment.profile.peer.private_key)
        );

        let list_text = service.peers_json().to_string();
        assert!(!list_text.contains(&enrollment.profile.peer.private_key));
        assert!(!list_text.contains("\"privateKey\""));
        assert!(!list_text.contains("\"presharedKey\""));
        assert_eq!(service.peers_json()["peers"][0]["presharedKeySet"], true);

        let png = service.peer_qr_png("iphone").await.unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(
            service
                .peer_conf("iphone")
                .await
                .unwrap()
                .contains("[Interface]")
        );
        let exported = service.peer_profile("iphone").await.unwrap();
        assert_eq!(exported.format, PROFILE_FORMAT);
        assert_eq!(exported.peer.address, "10.77.0.2/32");
        assert_eq!(
            exported.peer.private_key,
            enrollment.profile.peer.private_key
        );
        assert_eq!(
            serde_json::from_str::<TunnelProfile>(&exported.to_json_pretty().unwrap()).unwrap(),
            exported
        );

        // Duplicate names are rejected, the next free address is allocated.
        assert!(matches!(
            service.create_peer("iphone", None, None).await,
            Err(PeerError::Conflict(_))
        ));
        let second = service
            .create_peer("ipad", None, Some(false))
            .await
            .unwrap();
        assert_eq!(second.peer.allowed_ips, ["10.77.0.3/32"]);
        assert!(!second.peer.preshared_key_set);
        assert!(!second.conf.contains("PresharedKey"));

        let old_private = enrollment.profile.peer.private_key.clone();
        let old_public = enrollment.peer.public_key.clone();
        let rotated = service.rotate_peer("iphone").await.unwrap();
        assert_ne!(rotated.profile.peer.private_key, old_private);
        assert_ne!(rotated.peer.public_key, old_public);
        assert_eq!(rotated.peer.allowed_ips, ["10.77.0.2/32"]);
        assert_eq!(rotated.profile.peer.address, "10.77.0.2/32");

        let server_conf = service.server_config().await.unwrap();
        assert!(server_conf.contains("[Interface]"));
        assert!(server_conf.contains("ListenPort = 51820"));
        assert!(server_conf.contains(&rotated.peer.public_key));
        assert!(server_conf.contains("AllowedIPs = 10.77.0.2/32"));
        assert!(server_conf.contains("AllowedIPs = 10.77.0.3/32"));
        assert!(!server_conf.contains(&old_public));

        service.remove_peer("iphone").await.unwrap();
        assert_eq!(service.peer_names(), vec!["ipad"]);
        assert!(matches!(
            service.rotate_peer("iphone").await,
            Err(PeerError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn requires_an_endpoint_and_reports_missing_private_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let value = json!({
            "splash": {"port": 9001, "logFile": null, "stateFile": dir.path().join("state.json")},
            "listen": {"port": 9000},
            "wireguard": {"enabled": false, "peers": []},
            "models": [{"name": "A", "id": "owner/A"}]
        });
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        let cfg = Config::load(&path).unwrap();
        let service = WireguardService::from_config(&cfg, Logger::new(None)).unwrap();
        assert!(matches!(
            service.create_peer("phone", None, None).await,
            Err(PeerError::MissingEndpoint)
        ));

        // A manually configured peer has no stored private key.
        let manual_key = generate_keypair().public_key;
        let value = json!({
            "splash": {"port": 9001, "logFile": null, "stateFile": dir.path().join("state.json")},
            "listen": {"port": 9000},
            "wireguard": {
                "enabled": false,
                "endpoint": "freeside.example.com:51820",
                "peers": [{
                    "name": "manual",
                    "publicKey": manual_key,
                    "allowedIps": ["10.77.0.9/32"]
                }]
            },
            "models": [{"name": "A", "id": "owner/A"}]
        });
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        let cfg = Config::load(&path).unwrap();
        let service = WireguardService::from_config(&cfg, Logger::new(None)).unwrap();
        assert!(matches!(
            service.peer_qr_png("manual").await,
            Err(PeerError::MissingPrivateKey(_))
        ));
        let rotated = service.rotate_peer("manual").await.unwrap();
        assert_ne!(rotated.peer.public_key, manual_key);
        assert!(service.peer_qr_png("manual").await.is_ok());
    }
}
