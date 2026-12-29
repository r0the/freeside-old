//! Read-only WireGuard status via `wg show all dump`.
//!
//! This module never configures a tunnel and never invokes `sudo`. It parses
//! the tab-separated dump format, strips every secret field (private keys and
//! preshared keys are never stored in the parsed structures), and returns a
//! JSON-friendly status. When `wg` or the interface is unavailable the status
//! degrades gracefully with an error message instead of failing the request.
//!
//! See ADR 0002.

use crate::config::{WireguardAdminConfig, WireguardConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Sanitized `wg show all dump` output. Contains no private or preshared keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WgDump {
    pub interfaces: Vec<WgInterface>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WgInterface {
    pub name: String,
    pub public_key: String,
    pub listen_port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fwmark: Option<String>,
    pub peers: Vec<WgPeer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WgPeer {
    pub public_key: String,
    pub preshared_key_set: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub allowed_ips: Vec<String>,
    /// Unix timestamp of the latest handshake; `0` means never.
    pub latest_handshake: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_handshake_at: Option<String>,
    pub transfer_rx: u64,
    pub transfer_tx: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistent_keepalive: Option<u16>,
}

/// Parses `wg show all dump`.
///
/// Interface lines have five tab-separated fields (interface, private key,
/// public key, listen port, fwmark); peer lines have nine (interface, public
/// key, preshared key, endpoint, allowed IPs, latest handshake, transfer RX,
/// transfer TX, persistent keepalive). Secret fields are ignored on purpose.
pub fn parse_dump(input: &str) -> Result<WgDump, String> {
    let mut interfaces: Vec<WgInterface> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for (line_no, raw_line) in input.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.len() {
            5 => {
                let name = fields[0].trim();
                if name.is_empty() {
                    return Err(format!(
                        "wg dump line {} has an empty interface name",
                        line_no + 1
                    ));
                }
                if index_by_name.contains_key(name) {
                    return Err(format!(
                        "wg dump line {} repeats interface '{name}'",
                        line_no + 1
                    ));
                }
                let listen_port: u16 = fields[3].trim().parse().map_err(|_| {
                    format!("wg dump line {} has an invalid listen port", line_no + 1)
                })?;
                let fwmark = match fields[4].trim() {
                    "" | "off" => None,
                    value => Some(value.to_string()),
                };
                index_by_name.insert(name.to_string(), interfaces.len());
                interfaces.push(WgInterface {
                    name: name.to_string(),
                    public_key: fields[2].trim().to_string(),
                    listen_port,
                    fwmark,
                    peers: Vec::new(),
                });
            }
            9 => {
                let iface = fields[0].trim();
                let Some(&index) = index_by_name.get(iface) else {
                    return Err(format!(
                        "wg dump line {} references unknown interface '{iface}'",
                        line_no + 1
                    ));
                };
                let psk = fields[2].trim();
                let endpoint = match fields[3].trim() {
                    "" | "(none)" => None,
                    value => Some(value.to_string()),
                };
                let allowed_ips: Vec<String> = fields[4]
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect();
                let latest_handshake: u64 = fields[5].trim().parse().map_err(|_| {
                    format!("wg dump line {} has an invalid handshake time", line_no + 1)
                })?;
                let transfer_rx: u64 = fields[6].trim().parse().map_err(|_| {
                    format!(
                        "wg dump line {} has an invalid receive counter",
                        line_no + 1
                    )
                })?;
                let transfer_tx: u64 = fields[7].trim().parse().map_err(|_| {
                    format!(
                        "wg dump line {} has an invalid transmit counter",
                        line_no + 1
                    )
                })?;
                let persistent_keepalive: Option<u16> = match fields[8].trim().parse::<u16>().ok() {
                    Some(0) | None => None,
                    Some(value) => Some(value),
                };
                let latest_handshake_at = if latest_handshake == 0 {
                    None
                } else {
                    chrono::DateTime::from_timestamp(latest_handshake as i64, 0)
                        .map(|ts| ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                };
                interfaces[index].peers.push(WgPeer {
                    public_key: fields[1].trim().to_string(),
                    preshared_key_set: !psk.is_empty() && psk != "(none)",
                    endpoint,
                    allowed_ips,
                    latest_handshake,
                    latest_handshake_at,
                    transfer_rx,
                    transfer_tx,
                    persistent_keepalive,
                });
            }
            count => {
                return Err(format!(
                    "wg dump line {} has an unexpected field count ({count})",
                    line_no + 1
                ));
            }
        }
    }
    Ok(WgDump { interfaces })
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Directory of the bundled WireGuard tools distributed with Freeside.
///
/// There is intentionally no PATH or system-package fallback. In the macOS
/// app the tools live next to `freeside` (`Resources/tools`); in CLI
/// releases they are a sibling `tools` directory.
pub fn bundled_tools_dir() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("FREESIDE_TOOLS_DIR") {
        let path = PathBuf::from(value);
        if path.is_dir() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("tools"),
        dir.parent()
            .map(|parent| parent.join("Resources").join("tools"))?,
    ]
    .into_iter()
    .find(|candidate| candidate.is_dir())
}

pub fn resolve_bundled_tool(name: &str) -> Option<PathBuf> {
    let path = bundled_tools_dir()?.join(name);
    is_executable(&path).then_some(path)
}

/// Only the bundled `wg` is used.
pub fn resolve_wg() -> Option<PathBuf> {
    resolve_bundled_tool("wg")
}

pub fn resolve_wireguard_go() -> Option<PathBuf> {
    resolve_bundled_tool("wireguard-go")
}

fn run_wg_dump_blocking() -> Result<WgDump, String> {
    let binary = resolve_bundled_tool("wg").ok_or_else(|| {
        "bundled wg tool not found (expected in the tools directory next to freeside)".to_string()
    })?;
    let mut command = Command::new(&binary);
    command.args(["show", "all", "dump"]);
    let output = command
        .output()
        .map_err(|err| format!("could not run {}: {err}", binary.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(if message.is_empty() {
            format!("wg show all dump failed (exit status {})", output.status)
        } else {
            format!("wg show all dump failed: {message}")
        });
    }
    parse_dump(&String::from_utf8_lossy(&output.stdout))
}

/// Runs `wg show all dump` using the bundled tool outside the async runtime.
pub async fn run_wg_dump() -> Result<WgDump, String> {
    tokio::task::spawn_blocking(run_wg_dump_blocking)
        .await
        .map_err(|err| format!("wg status task failed: {err}"))?
}

/// Probes the bundled `wg` binary for `doctor`.
pub fn probe_wg() -> Result<String, String> {
    let binary = resolve_bundled_tool("wg").ok_or_else(|| {
        "bundled wg tool not found; Freeside must be started from its app or release bundle"
            .to_string()
    })?;
    let mut command = Command::new(&binary);
    command.arg("--version");
    let output = command
        .output()
        .map_err(|err| format!("could not run {}: {err}", binary.display()))?;
    if !output.status.success() {
        return Err(format!("{} --version failed", binary.display()));
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("wg")
        .to_string();
    Ok(format!("wg: {version} ({})", binary.display()))
}

fn peer_runtime<'a>(dump: &'a WgDump, public_key: &str) -> Option<(&'a WgInterface, &'a WgPeer)> {
    dump.interfaces.iter().find_map(|iface| {
        iface
            .peers
            .iter()
            .find(|peer| peer.public_key == public_key)
            .map(|peer| (iface, peer))
    })
}

/// The JSON status served by `GET /wireguard/status`.
///
/// `configured_peers` is the sanitized `peers` array from
/// [`crate::tunnel::WireguardService::peers_json`]. Live peers from `wg` are
/// matched by public key; no private or preshared key ever appears here.
pub async fn status_json(
    admin: &WireguardAdminConfig,
    wireguard: &WireguardConfig,
    configured_peers: Value,
) -> Value {
    let command = resolve_wg()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "wg".to_string());
    let configured_array = configured_peers
        .as_array()
        .cloned()
        .or_else(|| {
            configured_peers
                .get("peers")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default();

    if !admin.enabled {
        let peers: Vec<Value> = configured_array
            .into_iter()
            .map(|mut peer| {
                if let Some(obj) = peer.as_object_mut() {
                    obj.insert("runtime".into(), Value::Null);
                }
                peer
            })
            .collect();
        return json!({
            "status": "disabled",
            "enabled": false,
            "available": false,
            "command": command,
            "interface": wireguard.interface,
            "listenPort": wireguard.listen_port,
            "serverAddress": wireguard.server_address,
            "endpoint": wireguard.endpoint,
            "running": false,
            "interfaces": [],
            "peers": peers,
            "error": null,
        });
    }

    let interface = wireguard.interface.clone();
    let helper =
        tokio::task::spawn_blocking(move || crate::wireguard_helper::helper_status(&interface))
            .await
            .ok()
            .and_then(Result::ok);
    let helper_interface = helper
        .as_ref()
        .and_then(|v| v.get("interface"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let helper_running = helper
        .as_ref()
        .and_then(|v| v.get("running"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let display_interface = helper_interface
        .clone()
        .unwrap_or_else(|| wireguard.interface.clone());
    let dump_result = if let Some(value) = helper {
        match value.get("dump").cloned().filter(|v| !v.is_null()) {
            Some(dump) => serde_json::from_value::<WgDump>(dump)
                .map_err(|err| format!("invalid helper status: {err}")),
            None => Ok(WgDump::default()),
        }
    } else {
        run_wg_dump().await
    };
    match dump_result {
        Ok(dump) => {
            let running = if helper_interface.is_some() {
                helper_running
            } else {
                dump.interfaces
                    .iter()
                    .any(|iface| iface.name == wireguard.interface)
            };
            let peers: Vec<Value> = configured_array
                .into_iter()
                .map(|mut peer| {
                    let public_key = peer
                        .get("publicKey")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let runtime =
                        if let Some((iface, runtime_peer)) = peer_runtime(&dump, &public_key) {
                            json!({
                                "interface": iface.name,
                                "endpoint": runtime_peer.endpoint,
                                "allowedIps": runtime_peer.allowed_ips,
                                "presharedKeySet": runtime_peer.preshared_key_set,
                                "latestHandshake": runtime_peer.latest_handshake,
                                "latestHandshakeAt": runtime_peer.latest_handshake_at,
                                "transferRx": runtime_peer.transfer_rx,
                                "transferTx": runtime_peer.transfer_tx,
                                "persistentKeepalive": runtime_peer.persistent_keepalive,
                            })
                        } else {
                            Value::Null
                        };
                    if let Some(obj) = peer.as_object_mut() {
                        obj.insert("runtime".into(), runtime);
                    }
                    peer
                })
                .collect();
            json!({
                "status": "ok",
                "enabled": true,
                "available": true,
                "command": command,
                "interface": display_interface,
                "listenPort": wireguard.listen_port,
                "serverAddress": wireguard.server_address,
                "endpoint": wireguard.endpoint,
                "running": running,
                "interfaces": dump.interfaces,
                "peers": peers,
                "error": null,
            })
        }
        Err(error) => {
            let peers: Vec<Value> = configured_array
                .into_iter()
                .map(|mut peer| {
                    if let Some(obj) = peer.as_object_mut() {
                        obj.insert("runtime".into(), Value::Null);
                    }
                    peer
                })
                .collect();
            json!({
                "status": "unavailable",
                "enabled": true,
                "available": false,
                "command": command,
                "interface": wireguard.interface,
                "listenPort": wireguard.listen_port,
                "serverAddress": wireguard.server_address,
                "endpoint": wireguard.endpoint,
                "running": false,
                "interfaces": [],
                "peers": peers,
                "error": error,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const PRIVATE_KEY: &str = "private-key-must-never-appear";
    const PRESHARED_KEY: &str = "preshared-key-must-never-appear";

    fn sample_dump() -> String {
        format!(
            "utun7\t{PRIVATE_KEY}\tserver-public-key\t51820\toff\n\
             utun7\tpeer-public-key\t{PRESHARED_KEY}\t203.0.113.5:51820\t10.77.0.5/32\t1700000000\t1024\t2048\t25\n\
             utun7\tpeer-two\t(none)\t(none)\t10.77.0.6/32\t0\t0\t0\t0\n"
        )
    }

    #[test]
    fn parses_wg_dump_without_retaining_secrets() {
        let dump = parse_dump(&sample_dump()).unwrap();
        assert_eq!(dump.interfaces.len(), 1);
        let iface = &dump.interfaces[0];
        assert_eq!(iface.name, "utun7");
        assert_eq!(iface.public_key, "server-public-key");
        assert_eq!(iface.listen_port, 51820);
        assert_eq!(iface.fwmark, None);
        assert_eq!(iface.peers.len(), 2);
        let peer = &iface.peers[0];
        assert_eq!(peer.public_key, "peer-public-key");
        assert!(peer.preshared_key_set);
        assert_eq!(peer.endpoint.as_deref(), Some("203.0.113.5:51820"));
        assert_eq!(peer.allowed_ips, ["10.77.0.5/32"]);
        assert_eq!(peer.latest_handshake, 1700000000);
        assert_eq!(
            peer.latest_handshake_at.as_deref(),
            Some("2023-11-14T22:13:20Z")
        );
        assert_eq!(peer.transfer_rx, 1024);
        assert_eq!(peer.transfer_tx, 2048);
        assert_eq!(peer.persistent_keepalive, Some(25));
        let second = &iface.peers[1];
        assert!(!second.preshared_key_set);
        assert_eq!(second.endpoint, None);
        assert_eq!(second.latest_handshake_at, None);
        assert_eq!(second.persistent_keepalive, None);

        let json = serde_json::to_string(&dump).unwrap();
        assert!(!json.contains(PRIVATE_KEY));
        assert!(!json.contains(PRESHARED_KEY));
        assert!(!json.contains("\"privateKey\""));
        assert!(!json.contains("\"presharedKey\""));
    }

    #[test]
    fn rejects_malformed_wg_dump_lines_without_echoing_them() {
        let err = parse_dump("utun7\tsecret\tKEY\n").unwrap_err();
        assert!(err.contains("field count"));
        assert!(!err.contains("secret"));
        let err = parse_dump("utun7\tpeer\t(none)\t(none)\t10.0.0.2/32\t0\t0\t0\t0\n").unwrap_err();
        assert!(err.contains("unknown interface"));
        assert!(parse_dump("").unwrap().interfaces.is_empty());
    }

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Keeps both tool and helper lookups inside the test directory and restores
    /// the process environment afterwards. In particular, status tests must
    /// never contact the real privileged helper socket.
    struct TestEnvGuard {
        tools_dir: Option<std::ffi::OsString>,
        helper_socket: Option<std::ffi::OsString>,
    }

    impl TestEnvGuard {
        fn new(dir: &Path) -> Self {
            let tools_dir = std::env::var_os("FREESIDE_TOOLS_DIR");
            let helper_socket = std::env::var_os(crate::wireguard_helper::HELPER_SOCKET_ENV);
            unsafe {
                std::env::set_var("FREESIDE_TOOLS_DIR", dir);
                std::env::set_var(
                    crate::wireguard_helper::HELPER_SOCKET_ENV,
                    dir.join("missing-helper.sock"),
                );
            }
            Self {
                tools_dir,
                helper_socket,
            }
        }
    }

    fn restore_env(name: &str, value: Option<std::ffi::OsString>) {
        unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            restore_env("FREESIDE_TOOLS_DIR", self.tools_dir.take());
            restore_env(
                crate::wireguard_helper::HELPER_SOCKET_ENV,
                self.helper_socket.take(),
            );
        }
    }

    fn fake_wg(dir: &Path, dump: &str) -> PathBuf {
        let dump_path = dir.join("dump.txt");
        std::fs::write(&dump_path, dump).unwrap();
        let path = dir.join("wg");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'wireguard-tools v1.0.20210914'; exit 0; fi\ncat '{}'\n",
                dump_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn status_reads_dump_and_merges_configured_peers() {
        let _env = ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let _env_guard = TestEnvGuard::new(dir.path());
        let dump = sample_dump();
        let script = fake_wg(dir.path(), &dump);
        let admin = WireguardAdminConfig { enabled: true };
        let wg_cfg = WireguardConfig {
            enabled: true,
            bind: "0.0.0.0".into(),
            port: 8080,
            allowed: vec![],
            interface: "utun7".into(),
            listen_port: 51820,
            server_address: "10.77.0.1/24".into(),
            endpoint: Some("freeside.example.com:51820".into()),
            preshared_key: true,
            peers: vec![],
            state_dir: dir.path().to_path_buf(),
        };
        let configured = json!({
            "peers": [{
                "name": "iphone",
                "publicKey": "peer-public-key",
                "allowedIps": ["10.77.0.5/32"],
                "presharedKeySet": true,
                "createdAt": "2026-01-01T00:00:00Z",
                "hasStoredPrivateKey": true
            }]
        });
        let status = status_json(&admin, &wg_cfg, configured).await;
        assert_eq!(status["status"], "ok");
        assert_eq!(status["available"], true);
        assert_eq!(status["running"], true);
        assert_eq!(status["interface"], "utun7");
        assert_eq!(status["peers"][0]["name"], "iphone");
        assert_eq!(
            status["peers"][0]["runtime"]["endpoint"],
            "203.0.113.5:51820"
        );
        assert_eq!(status["peers"][0]["runtime"]["latestHandshake"], 1700000000);
        assert_eq!(status["peers"][0]["runtime"]["transferRx"], 1024);
        assert_eq!(status["peers"][0]["runtime"]["transferTx"], 2048);
        let text = status.to_string();
        assert!(!text.contains(PRIVATE_KEY));
        assert!(!text.contains(PRESHARED_KEY));
        assert_eq!(
            probe_wg().unwrap(),
            format!("wg: wireguard-tools v1.0.20210914 ({})", script.display())
        );
    }

    #[tokio::test]
    async fn status_degrades_gracefully_when_wg_is_unavailable() {
        let _env = ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let _env_guard = TestEnvGuard::new(dir.path());
        let admin = WireguardAdminConfig { enabled: true };
        let wg_cfg = WireguardConfig {
            enabled: true,
            bind: "0.0.0.0".into(),
            port: 8080,
            allowed: vec![],
            interface: "utun7".into(),
            listen_port: 51820,
            server_address: "10.77.0.1/24".into(),
            endpoint: None,
            preshared_key: true,
            peers: vec![],
            state_dir: dir.path().to_path_buf(),
        };
        let status = status_json(&admin, &wg_cfg, json!([])).await;
        assert_eq!(status["status"], "unavailable");
        assert_eq!(status["available"], false);
        assert!(status["error"].as_str().unwrap().contains("not found"));

        let disabled = WireguardAdminConfig { enabled: false };
        let status = status_json(&disabled, &wg_cfg, json!([])).await;
        assert_eq!(status["status"], "disabled");
        assert_eq!(status["available"], false);
        assert!(status["error"].is_null());
    }
}
