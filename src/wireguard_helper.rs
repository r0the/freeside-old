//! Privileged WireGuard tunnel helper and its local client.
//!
//! The helper is a small root LaunchDaemon that owns the userspace tunnel:
//! it starts the bundled `wireguard-go`, applies the generated server
//! configuration with the bundled `wg`, configures the interface address and
//! route, and exposes a narrow authenticated local socket. It never runs a
//! shell and never accepts arbitrary command paths.

use crate::wireguard_admin::{WgDump, parse_dump};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const HELPER_LABEL: &str = "dev.freeside.wireguard-helper";
pub const HELPER_SOCKET: &str = "/var/run/freeside-wireguard.sock";
pub const HELPER_BIN: &str = "/Library/PrivilegedHelperTools/dev.freeside.wireguard-helper";
pub const ROOT_TOOLS_DIR: &str = "/Library/PrivilegedHelperTools/freeside-tools";
const PLIST_PATH: &str = "/Library/LaunchDaemons/dev.freeside.wireguard-helper.plist";
const WIREGUARD_RUN_DIR: &str = "/var/run/wireguard";
const DESIRED_STATE_PATH: &str = "/Library/Application Support/Freeside/wireguard-helper.json";

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

pub fn helper_installed() -> bool {
    is_executable(Path::new(HELPER_BIN)) && Path::new(PLIST_PATH).is_file()
}

/// Installation and runtime state of the privileged helper for `doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperHealth {
    pub binary_present: bool,
    pub plist_present: bool,
    pub missing_tools: Vec<&'static str>,
    pub loaded: bool,
}

impl HelperHealth {
    pub fn installed(&self) -> bool {
        self.binary_present && self.plist_present
    }

    pub fn complete(&self) -> bool {
        self.installed() && self.missing_tools.is_empty()
    }
}

pub fn helper_health() -> HelperHealth {
    helper_health_at(
        Path::new(HELPER_BIN),
        Path::new(PLIST_PATH),
        Path::new(ROOT_TOOLS_DIR),
        launchctl_helper_loaded(),
    )
}

fn helper_health_at(
    helper_bin: &Path,
    plist: &Path,
    tools_dir: &Path,
    loaded: bool,
) -> HelperHealth {
    let missing_tools = ["wg", "wireguard-go"]
        .into_iter()
        .filter(|tool| !is_executable(&tools_dir.join(tool)))
        .collect();
    HelperHealth {
        binary_present: is_executable(helper_bin),
        plist_present: plist.is_file(),
        missing_tools,
        loaded,
    }
}

fn socket_path() -> PathBuf {
    PathBuf::from(HELPER_SOCKET)
}

fn send_command(command: Value) -> Result<Value> {
    use std::os::unix::net::UnixStream;
    let mut stream =
        UnixStream::connect(socket_path()).context("WireGuard helper is not running")?;
    let timeout = Some(Duration::from_secs(4));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    let line = serde_json::to_string(&command)?;
    writeln!(stream, "{line}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;
    if response.is_empty() {
        bail!("WireGuard helper closed the connection");
    }
    let value: Value = serde_json::from_str(&response).context("invalid helper response")?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        bail!(
            "{}",
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("WireGuard helper rejected the request")
        );
    }
    Ok(value)
}

/// Chooses a free `utunN` interface. The configured name is tried first.
/// Old helpers require an explicit free name; new helpers still allocate
/// automatically, but an explicit valid free name is harmless.
pub fn choose_free_interface(preferred: &str) -> String {
    fn exists(name: &str) -> bool {
        let Ok(c) = std::ffi::CString::new(name) else {
            return true;
        };
        unsafe { libc::if_nametoindex(c.as_ptr()) != 0 }
    }
    fn valid(name: &str) -> bool {
        name.strip_prefix("utun")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    }
    if valid(preferred) && !exists(preferred) {
        return preferred.to_string();
    }
    let start = preferred
        .strip_prefix("utun")
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(0);
    for n in start..512 {
        let candidate = format!("utun{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    preferred.to_string()
}

pub fn apply_tunnel(
    interface: &str,
    address: &str,
    listen_port: u16,
    config: &str,
) -> Result<Value> {
    send_command(json!({
        "command": "apply",
        "interface": interface,
        "address": address,
        "listenPort": listen_port,
        "config": config,
    }))
}

pub fn stop_tunnel() -> Result<Value> {
    send_command(json!({"command": "stop", "mode": "server"}))
}

pub fn helper_status(interface: &str) -> Result<Value> {
    send_command(json!({"command": "status", "interface": interface, "mode": "server"}))
}

pub fn helper_overall_status() -> Result<Value> {
    send_command(json!({"command": "status"}))
}

pub fn client_apply(request: &ClientTunnelRequest) -> Result<Value> {
    send_command(json!({"command": "client-apply", "request": request}))
}

pub fn client_stop(id: &str) -> Result<Value> {
    send_command(json!({"command": "stop", "mode": "client", "id": id}))
}

pub fn client_status(id: &str) -> Result<Value> {
    send_command(json!({"command": "client-status", "id": id}))
}

fn osascript_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn elevate(args: &[String]) -> Result<()> {
    let exe = std::env::current_exe().context("determine own binary path")?;
    let mut command = osascript_quote(&exe.to_string_lossy());
    for arg in args {
        command.push(' ');
        command.push_str(&osascript_quote(arg));
    }
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        command.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let output = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .output()
        .context("start macOS authorization dialog")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("{}", stderr.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    Ok(())
}

fn launchctl_helper_loaded() -> bool {
    Command::new("/bin/launchctl")
        .args(["print", &format!("system/{HELPER_LABEL}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn bootout_helper_and_wait() {
    for _ in 0..3 {
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &format!("system/{HELPER_LABEL}")])
            .output();
        for _ in 0..30 {
            if !launchctl_helper_loaded() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn bootstrap_helper() -> Result<()> {
    let mut last_error = String::new();
    for attempt in 0..8 {
        let out = Command::new("/bin/launchctl")
            .args(["bootstrap", "system", PLIST_PATH])
            .output()
            .context("bootstrap WireGuard helper")?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // launchd occasionally reports EIO during bootstrapping even though
        // the job was loaded (usually after replacing an already loaded job).
        // The socket wait in install_helper verifies that the new helper runs.
        if launchctl_helper_loaded() {
            return Ok(());
        }
        last_error = if stderr.is_empty() {
            format!("exit status {}", out.status)
        } else {
            stderr
        };
        std::thread::sleep(Duration::from_millis(200 * (attempt + 1) as u64));
    }
    bail!("launchctl bootstrap failed: {last_error}");
}

pub fn install_helper(client_uid: Option<u32>, elevated: bool) -> Result<()> {
    let is_root = unsafe { libc::geteuid() == 0 };
    let uid = client_uid.unwrap_or_else(|| unsafe { libc::getuid() });
    if !is_root || !elevated {
        let args = vec![
            "wireguard-helper".to_string(),
            "install".to_string(),
            "--elevated".to_string(),
            "--client-uid".to_string(),
            uid.to_string(),
        ];
        return elevate(&args);
    }
    let tools_src = crate::wireguard_admin::bundled_tools_dir()
        .context("bundled WireGuard tools not found next to freeside")?;
    for tool in ["wireguard-go", "wg"] {
        let path = tools_src.join(tool);
        if !path.is_file() {
            bail!("bundled tool missing: {}", path.display());
        }
    }
    let exe = std::env::current_exe().context("determine own binary path")?;
    // Wait for launchd to finish unloading the old job before replacing the
    // binary and bootstrapping the new one; bootstrapping too early returns
    // EIO (5: Input/output error) on macOS.
    bootout_helper_and_wait();
    // Stop a tunnel process left behind by an older helper/daemon before
    // replacing the helper; the restarted Freeside server applies it again.
    let _ = Command::new("/usr/bin/pkill")
        .args([
            "-f",
            "^/Library/PrivilegedHelperTools/freeside-tools/wireguard-go ",
        ])
        .output();
    std::thread::sleep(Duration::from_millis(300));
    let _ = fs::remove_file(HELPER_SOCKET);
    fs::create_dir_all("/Library/PrivilegedHelperTools")?;
    let helper_dir = Path::new(ROOT_TOOLS_DIR);
    if helper_dir.exists() {
        fs::remove_dir_all(helper_dir)?;
    }
    fs::create_dir_all(helper_dir)?;
    for tool in ["wireguard-go", "wg"] {
        let dest = helper_dir.join(tool);
        fs::copy(tools_src.join(tool), &dest)
            .with_context(|| format!("copy bundled tool {tool}"))?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
    }
    let helper_bin = Path::new(HELPER_BIN);
    if helper_bin.exists() {
        fs::remove_file(helper_bin)?;
    }
    fs::copy(&exe, helper_bin).context("install WireGuard helper binary")?;
    fs::set_permissions(helper_bin, fs::Permissions::from_mode(0o755))?;

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>wireguard-helper</string>
    <string>run</string>
    <string>--socket</string>
    <string>{socket}</string>
    <string>--allowed-uid</string>
    <string>{uid}</string>
    <string>--tools-dir</string>
    <string>{tools}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>StandardOutPath</key><string>/var/log/freeside-wireguard-helper.log</string>
  <key>StandardErrorPath</key><string>/var/log/freeside-wireguard-helper.log</string>
</dict>
</plist>
"#,
        label = HELPER_LABEL,
        bin = xml_escape(HELPER_BIN),
        socket = xml_escape(HELPER_SOCKET),
        uid = uid,
        tools = xml_escape(ROOT_TOOLS_DIR),
    );
    fs::write(PLIST_PATH, plist).context("write helper LaunchDaemon")?;
    fs::set_permissions(PLIST_PATH, fs::Permissions::from_mode(0o644))?;
    bootstrap_helper()?;
    let mut socket_ready = false;
    for _ in 0..100 {
        if Path::new(HELPER_SOCKET).exists() {
            socket_ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !socket_ready {
        bail!("WireGuard helper did not create {HELPER_SOCKET}");
    }
    println!("WireGuard helper installed and started.");
    println!("Helper binary: {HELPER_BIN}");
    println!("Bundled tools: {ROOT_TOOLS_DIR}");
    Ok(())
}

pub fn uninstall_helper(elevated: bool) -> Result<()> {
    let is_root = unsafe { libc::geteuid() == 0 };
    if !is_root || !elevated {
        return elevate(&[
            "wireguard-helper".to_string(),
            "uninstall".to_string(),
            "--elevated".to_string(),
        ]);
    }
    bootout_helper_and_wait();
    let _ = Command::new("/usr/bin/pkill")
        .args([
            "-f",
            "^/Library/PrivilegedHelperTools/freeside-tools/wireguard-go ",
        ])
        .output();
    let _ = fs::remove_file(PLIST_PATH);
    let _ = fs::remove_file(HELPER_BIN);
    let _ = fs::remove_dir_all(ROOT_TOOLS_DIR);
    let _ = fs::remove_file(HELPER_SOCKET);
    let _ = fs::remove_file(DESIRED_STATE_PATH);
    println!("WireGuard helper removed.");
    Ok(())
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn run_helper(socket: PathBuf, allowed_uid: u32, tools_dir: PathBuf) -> Result<()> {
    let _ = fs::create_dir_all(WIREGUARD_RUN_DIR);
    let _ = fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket)
        .with_context(|| format!("bind helper socket {}", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o666))?;
    let state = Arc::new(Mutex::new(HelperState::new(tools_dir)));
    restore_desired_state(&state);
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(_) => continue,
        };
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 };
        if !ok || uid != allowed_uid {
            let _ = writeln!(
                stream,
                "{}",
                json!({"ok":false,"error":"unauthorized client"})
            );
            continue;
        }
        let state = state.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(clone) => clone,
                Err(_) => return,
            });
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let response = match serde_json::from_str::<Value>(&line) {
                Ok(value) => match handle_command(&state, &value) {
                    Ok(value) => value,
                    Err(err) => json!({"ok": false, "error": format!("{err:#}")}),
                },
                Err(_) => json!({"ok": false, "error": "invalid JSON command"}),
            };
            let _ = writeln!(stream, "{response}");
        });
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TunnelMode {
    Server,
    Client,
}

impl TunnelMode {
    fn as_str(self) -> &'static str {
        match self {
            TunnelMode::Server => "server",
            TunnelMode::Client => "client",
        }
    }
}

/// Structured request for a client tunnel (`mode = client`). The helper
/// validates every field and renders the WireGuard configuration itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientTunnelRequest {
    pub id: String,
    pub address: String,
    pub mtu: u16,
    pub private_key: String,
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preshared_key: Option<String>,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    pub keepalive: u16,
}

impl ClientTunnelRequest {
    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            bail!("invalid client tunnel id");
        }
        parse_client_address(&self.address)?;
        if self.mtu < 576 {
            bail!("client MTU must be at least 576");
        }
        crate::tunnel::decode_key(&self.private_key, "privateKey")?;
        crate::tunnel::decode_key(&self.public_key, "publicKey")?;
        if let Some(psk) = &self.preshared_key {
            crate::tunnel::decode_key(psk, "presharedKey")?;
        }
        validate_endpoint(&self.endpoint)?;
        if self.allowed_ips.is_empty() {
            bail!("allowedIps must not be empty");
        }
        for cidr in &self.allowed_ips {
            crate::config::Cidr4::parse(cidr)?;
        }
        Ok(())
    }

    fn routes(&self) -> Result<Vec<String>> {
        self.allowed_ips
            .iter()
            .map(|cidr| {
                let parsed = crate::config::Cidr4::parse(cidr)?;
                Ok(format!(
                    "{}/{}",
                    Ipv4Addr::from(parsed.network),
                    parsed.prefix
                ))
            })
            .collect()
    }

    fn render_config(&self) -> String {
        let mut out = String::new();
        out.push_str("[Interface]\n");
        out.push_str(&format!("PrivateKey = {}\n", self.private_key));
        out.push_str("\n[Peer]\n");
        out.push_str(&format!("PublicKey = {}\n", self.public_key));
        if let Some(psk) = &self.preshared_key {
            out.push_str(&format!("PresharedKey = {psk}\n"));
        }
        out.push_str(&format!("Endpoint = {}\n", self.endpoint));
        out.push_str(&format!("AllowedIPs = {}\n", self.allowed_ips.join(", ")));
        out.push_str(&format!("PersistentKeepalive = {}\n", self.keepalive));
        out
    }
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

fn parse_client_address(address: &str) -> Result<Ipv4Addr> {
    let (ip_s, prefix_s) = address
        .trim()
        .split_once('/')
        .ok_or_else(|| anyhow!("address must be an IPv4 CIDR"))?;
    let ip: Ipv4Addr = ip_s.parse().context("invalid IPv4 address")?;
    let prefix: u8 = prefix_s.parse().context("invalid prefix")?;
    if prefix != 32 {
        bail!("client address must use /32");
    }
    Ok(ip)
}

struct HelperState {
    tools_dir: PathBuf,
    active: Option<ActiveTunnel>,
}

struct ActiveTunnel {
    mode: TunnelMode,
    client_id: Option<String>,
    interface: String,
    address: String,
    mtu: Option<u16>,
    routes: Vec<String>,
    child: Child,
}

struct ApplySpec {
    mode: TunnelMode,
    client_id: Option<String>,
    address: String,
    mtu: Option<u16>,
    routes: Vec<String>,
    config: String,
}

impl HelperState {
    fn new(tools_dir: PathBuf) -> Self {
        Self {
            tools_dir,
            active: None,
        }
    }

    fn stop_active(&mut self) {
        if let Some(mut active) = self.active.take() {
            let _ = active.child.kill();
            let _ = active.child.wait();
            for route in &active.routes {
                let _ = Command::new("/sbin/route")
                    .args([
                        "delete",
                        "-inet",
                        route,
                        "-interface",
                        &active.interface,
                    ])
                    .output();
            }
        }
    }
}

enum DesiredState {
    Server {
        interface: String,
        address: String,
        listen_port: u16,
        config: String,
    },
    Client(ClientTunnelRequest),
}

fn persist_desired_state(desired: &DesiredState) -> Result<()> {
    let path = Path::new(DESIRED_STATE_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let value = match desired {
        DesiredState::Server {
            interface,
            address,
            listen_port,
            config,
        } => json!({
            "mode": "server",
            "interface": interface,
            "address": address,
            "listenPort": listen_port,
            "config": config,
        }),
        DesiredState::Client(request) => json!({
            "mode": "client",
            "request": request,
        }),
    };
    let temp_path = path.with_extension("json.tmp");
    fs::write(&temp_path, serde_json::to_vec_pretty(&value)?)?;
    fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))?;
    fs::rename(&temp_path, path)?;
    Ok(())
}

fn read_desired_state() -> Option<DesiredState> {
    let raw = fs::read_to_string(DESIRED_STATE_PATH).ok()?;
    let value = serde_json::from_str::<Value>(&raw).ok()?;
    match value.get("mode").and_then(Value::as_str).unwrap_or("server") {
        "server" => {
            let interface = value.get("interface").and_then(Value::as_str)?;
            let address = value.get("address").and_then(Value::as_str)?;
            let listen_port = value.get("listenPort").and_then(Value::as_u64)?;
            let config = value.get("config").and_then(Value::as_str)?;
            validate_apply(interface, address, listen_port, config).ok()?;
            Some(DesiredState::Server {
                interface: interface.to_string(),
                address: address.to_string(),
                listen_port: listen_port as u16,
                config: config.to_string(),
            })
        }
        "client" => {
            let request = value.get("request")?.clone();
            let request: ClientTunnelRequest = serde_json::from_value(request).ok()?;
            request.validate().ok()?;
            Some(DesiredState::Client(request))
        }
        _ => None,
    }
}

fn restore_desired_state(state: &Arc<Mutex<HelperState>>) {
    let Some(desired) = read_desired_state() else {
        return;
    };
    let mut guard = state.lock().unwrap();
    match desired {
        DesiredState::Server {
            interface,
            address,
            listen_port,
            config,
        } => {
            let _ = guard.apply_server(interface, address, listen_port, config);
        }
        DesiredState::Client(request) => {
            let _ = guard.apply_client(&request);
        }
    }
}

fn clear_desired_matching(matches: impl Fn(&DesiredState) -> bool) {
    if let Some(desired) = read_desired_state()
        && matches(&desired)
    {
        let _ = fs::remove_file(DESIRED_STATE_PATH);
    }
}

fn handle_command(state: &Arc<Mutex<HelperState>>, value: &Value) -> Result<Value> {
    let command = value
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("command is required"))?;
    match command {
        "stop" => {
            let requested_mode = value.get("mode").and_then(Value::as_str);
            let requested_id = value.get("id").and_then(Value::as_str);
            let mut guard = state.lock().unwrap();
            match requested_mode {
                None => {
                    guard.stop_active();
                    let _ = fs::remove_file(DESIRED_STATE_PATH);
                    Ok(json!({"ok": true, "running": false}))
                }
                Some("server") => {
                    let was_server = guard
                        .active
                        .as_ref()
                        .map(|active| active.mode == TunnelMode::Server)
                        .unwrap_or(false);
                    if was_server {
                        guard.stop_active();
                    }
                    if guard.active.is_none() {
                        clear_desired_matching(|desired| matches!(desired, DesiredState::Server { .. }));
                    }
                    Ok(json!({"ok": true, "stopped": was_server}))
                }
                Some("client") => {
                    let was_match = guard
                        .active
                        .as_ref()
                        .map(|active| {
                            active.mode == TunnelMode::Client
                                && requested_id.is_none_or(|id| {
                                    active.client_id.as_deref() == Some(id)
                                })
                        })
                        .unwrap_or(false);
                    if was_match {
                        guard.stop_active();
                    }
                    if guard.active.is_none() {
                        clear_desired_matching(|desired| match desired {
                            DesiredState::Client(request) => requested_id
                                .is_none_or(|id| request.id == id),
                            _ => false,
                        });
                    }
                    Ok(json!({"ok": true, "stopped": was_match}))
                }
                Some(other) => bail!("unknown tunnel mode '{other}'"),
            }
        }
        "apply" => {
            let interface = required_string(value, "interface")?;
            let address = required_string(value, "address")?;
            let listen_port = value
                .get("listenPort")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("listenPort is required"))?;
            let config = required_string(value, "config")?;
            validate_apply(interface, address, listen_port, config)?;
            let mut guard = state.lock().unwrap();
            if guard
                .active
                .as_ref()
                .is_some_and(|active| active.mode == TunnelMode::Client)
            {
                bail!("WireGuard helper is in client mode; stop the client tunnel first");
            }
            guard.apply_server(
                interface.to_string(),
                address.to_string(),
                listen_port as u16,
                config.to_string(),
            )?;
            persist_desired_state(&DesiredState::Server {
                interface: interface.to_string(),
                address: address.to_string(),
                listen_port: listen_port as u16,
                config: config.to_string(),
            })?;
            Ok(json!({"ok": true, "running": true, "mode": "server", "interface": interface}))
        }
        "client-apply" => {
            let request_value = value
                .get("request")
                .cloned()
                .ok_or_else(|| anyhow!("request is required"))?;
            let request: ClientTunnelRequest = serde_json::from_value(request_value)
                .context("invalid client tunnel request")?;
            request.validate()?;
            let mut guard = state.lock().unwrap();
            if guard
                .active
                .as_ref()
                .is_some_and(|active| active.mode == TunnelMode::Server)
            {
                bail!("WireGuard helper is in server mode; disable Remote-Zugang first");
            }
            guard.apply_client(&request)?;
            persist_desired_state(&DesiredState::Client(request.clone()))?;
            Ok(json!({
                "ok": true,
                "running": true,
                "mode": "client",
                "id": request.id,
            }))
        }
        "status" => handle_status(state, value, false),
        "client-status" => handle_status(state, value, true),
        _ => bail!("unknown helper command"),
    }
}

fn handle_status(
    state: &Arc<Mutex<HelperState>>,
    value: &Value,
    client_only: bool,
) -> Result<Value> {
    let requested_interface = value
        .get("interface")
        .and_then(Value::as_str)
        .unwrap_or("utun7");
    let requested_mode = if client_only {
        Some("client")
    } else {
        value.get("mode").and_then(Value::as_str)
    };
    let requested_id = value.get("id").and_then(Value::as_str);
    let (tools_dir, running, active_interface, active_mode, active_id) = {
        let mut guard = state.lock().unwrap();
        let tools_dir = guard.tools_dir.clone();
        let alive = match guard.active.as_mut() {
            Some(active) => active.child.try_wait().ok().flatten().is_none(),
            None => false,
        };
        let active = guard.active.as_ref();
        let mode = active.map(|active| active.mode);
        let id = active.and_then(|active| active.client_id.clone());
        let interface = active
            .map(|active| active.interface.clone())
            .unwrap_or_else(|| requested_interface.to_string());
        let matches = alive
            && match requested_mode {
                Some("server") => mode == Some(TunnelMode::Server),
                Some("client") => {
                    mode == Some(TunnelMode::Client)
                        && requested_id.is_none_or(|id| {
                            id == active.and_then(|a| a.client_id.as_deref()).unwrap_or("")
                        })
                }
                _ => true,
            };
        (tools_dir, matches, interface, mode, id)
    };
    let dump = if running {
        run_wg_dump(&tools_dir).ok()
    } else {
        None
    };
    Ok(json!({
        "ok": true,
        "running": running && dump.is_some(),
        "mode": active_mode.map(TunnelMode::as_str).unwrap_or("none"),
        "clientId": active_id,
        "interface": active_interface,
        "dump": dump,
        "status": if running && dump.is_none() { "unavailable" } else if running { "ok" } else { "stopped" },
    }))
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("{field} is required"))
}

fn validate_apply(interface: &str, address: &str, listen_port: u64, config: &str) -> Result<()> {
    if interface.is_empty()
        || interface.len() > 32
        || !interface
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!("invalid interface name");
    }
    parse_address(address)?;
    if listen_port == 0 || listen_port > 65535 {
        bail!("invalid listen port");
    }
    if config.len() > 4 * 1024 * 1024 {
        bail!("configuration is too large");
    }
    for (index, line) in config.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if !matches!(line, "[Interface]" | "[Peer]") {
                bail!("unexpected section on line {}", index + 1);
            }
            continue;
        }
        let key = line
            .split_once('=')
            .map(|(k, _)| k.trim())
            .ok_or_else(|| anyhow!("invalid configuration line {}", index + 1))?;
        if !matches!(
            key,
            "PrivateKey" | "ListenPort" | "PublicKey" | "PresharedKey" | "AllowedIPs"
        ) {
            bail!("configuration key '{key}' is not allowed");
        }
    }
    if !config.contains("[Interface]") || !config.contains("ListenPort") {
        bail!("configuration has no Interface section");
    }
    Ok(())
}

fn parse_address(address: &str) -> Result<(Ipv4Addr, u8)> {
    let (ip, prefix) = address
        .trim()
        .split_once('/')
        .ok_or_else(|| anyhow!("address must be an IPv4 CIDR"))?;
    let ip: Ipv4Addr = ip.parse().context("invalid IPv4 address")?;
    let prefix: u8 = prefix.parse().context("invalid prefix")?;
    if !(1..=30).contains(&prefix) {
        bail!("prefix must be between 1 and 30");
    }
    let mask = u32::MAX << (32 - prefix);
    let network = u32::from(ip) & mask;
    let broadcast = network | !mask;
    if u32::from(ip) == network || u32::from(ip) == broadcast {
        bail!("address must be a usable host address");
    }
    Ok((ip, prefix))
}

fn route_network(address: &str) -> String {
    let (ip, prefix) = parse_address(address).unwrap_or((Ipv4Addr::new(10, 77, 0, 1), 24));
    let mask = u32::MAX << (32 - prefix);
    format!("{}/{}", Ipv4Addr::from(u32::from(ip) & mask), prefix)
}

impl HelperState {
    fn apply_server(
        &mut self,
        _preferred_interface: String,
        address: String,
        _listen_port: u16,
        config: String,
    ) -> Result<()> {
        let routes = vec![route_network(&address)];
        let spec = ApplySpec {
            mode: TunnelMode::Server,
            client_id: None,
            address,
            mtu: None,
            routes,
            config,
        };
        self.apply_spec(spec)
    }

    fn apply_client(&mut self, request: &ClientTunnelRequest) -> Result<()> {
        let routes = request.routes()?;
        let spec = ApplySpec {
            mode: TunnelMode::Client,
            client_id: Some(request.id.clone()),
            address: request.address.clone(),
            mtu: Some(request.mtu),
            routes,
            config: request.render_config(),
        };
        self.apply_spec(spec)
    }

    fn apply_spec(&mut self, spec: ApplySpec) -> Result<()> {
        let alive = self
            .active
            .as_mut()
            .map(|active| active.child.try_wait().ok().flatten().is_none())
            .unwrap_or(false);
        let same_tunnel = self
            .active
            .as_ref()
            .map(|active| {
                active.mode == spec.mode
                    && active.client_id == spec.client_id
                    && active.address == spec.address
                    && active.mtu == spec.mtu
                    && active.routes == spec.routes
            })
            .unwrap_or(false);
        if alive && same_tunnel {
            let (iface, tools) = {
                let active = self.active.as_ref().unwrap();
                (active.interface.clone(), self.tools_dir.clone())
            };
            return setconf(&tools, &iface, &spec.config);
        }
        self.stop_active();
        let wireguard_go = self.tools_dir.join("wireguard-go");
        let wg = self.tools_dir.join("wg");
        if !wireguard_go.is_file() || !wg.is_file() {
            bail!("bundled WireGuard tools are missing");
        }
        // macOS allocates a free utunN when wireguard-go is asked for "utun".
        // A fixed name such as utun7 frequently collides with VPN/Apple
        // interfaces already present on the machine.
        let name_file = Path::new(WIREGUARD_RUN_DIR).join("freeside-wg.name");
        let _ = fs::remove_file(&name_file);
        let child = Command::new(&wireguard_go)
            .arg("utun")
            .env("WG_TUN_NAME_FILE", &name_file)
            .env("WG_PROCESS_FOREGROUND", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start bundled wireguard-go")?;
        let mut active = ActiveTunnel {
            mode: spec.mode,
            client_id: spec.client_id.clone(),
            interface: String::new(),
            address: spec.address.clone(),
            mtu: spec.mtu,
            routes: spec.routes.clone(),
            child,
        };
        let setup = (|| -> Result<()> {
            for _ in 0..60 {
                if let Ok(name) = fs::read_to_string(&name_file) {
                    let name = name.trim().to_string();
                    if !name.is_empty() {
                        active.interface = name;
                        break;
                    }
                }
                if active.child.try_wait()?.is_some() {
                    bail!("wireguard-go exited before creating a tunnel interface");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if active.interface.is_empty() {
                bail!("wireguard-go did not report a tunnel interface name");
            }
            let _ = fs::remove_file(&name_file);
            let interface = active.interface.as_str();
            let sock = Path::new(WIREGUARD_RUN_DIR).join(format!("{interface}.sock"));
            for _ in 0..40 {
                if sock.exists() {
                    break;
                }
                if active.child.try_wait()?.is_some() {
                    bail!("wireguard-go exited before creating {interface}");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !sock.exists() {
                bail!("wireguard-go did not create {interface}");
            }
            let ip = match spec.mode {
                TunnelMode::Server => parse_address(&spec.address)?.0,
                TunnelMode::Client => parse_client_address(&spec.address)?,
            };
            let output = Command::new("/sbin/ifconfig")
                .args([
                    interface,
                    "inet",
                    &spec.address,
                    &ip.to_string(),
                    "alias",
                    "up",
                ])
                .output()
                .context("run ifconfig")?;
            if !output.status.success() {
                bail!(
                    "ifconfig failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            if let Some(mtu) = spec.mtu {
                let output = Command::new("/sbin/ifconfig")
                    .args([interface, "mtu", &mtu.to_string()])
                    .output()
                    .context("set interface MTU")?;
                if !output.status.success() {
                    bail!(
                        "ifconfig mtu failed: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
            }
            for route in &spec.routes {
                let output = Command::new("/sbin/route")
                    .args(["add", "-inet", route, "-interface", interface])
                    .output()
                    .context("run route add")?;
                if !output.status.success() {
                    bail!(
                        "route {route} could not be added (already in use?): {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
            }
            setconf(&self.tools_dir, interface, &spec.config)?;
            Ok(())
        })();
        if let Err(err) = setup {
            let _ = active.child.kill();
            let _ = active.child.wait();
            if !active.interface.is_empty() {
                for route in &active.routes {
                    let _ = Command::new("/sbin/route")
                        .args([
                            "delete",
                            "-inet",
                            route,
                            "-interface",
                            &active.interface,
                        ])
                        .output();
                }
            }
            let _ = fs::remove_file(&name_file);
            return Err(err);
        }
        self.active = Some(active);
        Ok(())
    }
}

fn setconf(tools_dir: &Path, interface: &str, config: &str) -> Result<()> {
    let wg = tools_dir.join("wg");
    let mut child = Command::new(&wg)
        .args(["setconf", interface, "/dev/stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("run bundled wg setconf for {interface}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "wg setconf failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn run_wg_dump(tools_dir: &Path) -> Result<WgDump> {
    let wg = tools_dir.join("wg");
    let output = Command::new(&wg)
        .args(["show", "all", "dump"])
        .output()
        .context("run bundled wg show")?;
    if !output.status.success() {
        bail!(
            "wg show failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_dump(&String::from_utf8_lossy(&output.stdout)).map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_only_narrow_wireguard_configs() {
        let good = "[Interface]\nPrivateKey = abc\nListenPort = 51820\n\n[Peer]\nPublicKey = def\nAllowedIPs = 10.77.0.2/32\n";
        assert!(validate_apply("utun7", "10.77.0.1/24", 51820, good).is_ok());
        assert!(validate_apply("bad name", "10.77.0.1/24", 51820, good).is_err());
        assert!(validate_apply("utun7", "10.77.0.0/24", 51820, good).is_err());
        assert!(
            validate_apply(
                "utun7",
                "10.77.0.1/24",
                51820,
                "[Interface]\nPostUp = touch /tmp/x\n"
            )
            .is_err()
        );
    }

    #[test]
    fn computes_route_network_from_cidr() {
        assert_eq!(route_network("10.77.0.1/24"), "10.77.0.0/24");
        assert_eq!(route_network("10.88.4.1/22"), "10.88.4.0/22");
    }

    #[test]
    fn validates_and_renders_client_tunnel_requests() {
        let keys = crate::tunnel::generate_keypair();
        let server = crate::tunnel::generate_keypair();
        let psk = crate::tunnel::generate_preshared_key();
        let request = ClientTunnelRequest {
            id: "5d2c4c2e-8f8f-4f3e-9d59-31a1f6f6f6f6".into(),
            address: "10.77.0.5/32".into(),
            mtu: 1420,
            private_key: keys.private_key,
            public_key: server.public_key,
            preshared_key: Some(psk),
            endpoint: "freeside.example.com:51820".into(),
            allowed_ips: vec!["10.77.0.0/24".into()],
            keepalive: 25,
        };
        request.validate().unwrap();
        assert_eq!(request.routes().unwrap(), vec!["10.77.0.0/24"]);
        let config = request.render_config();
        assert!(config.contains("[Interface]\nPrivateKey = "));
        assert!(config.contains("[Peer]\nPublicKey = "));
        assert!(config.contains("Endpoint = freeside.example.com:51820"));
        assert!(config.contains("AllowedIPs = 10.77.0.0/24"));
        assert!(config.contains("PersistentKeepalive = 25"));

        let mut bad = request.clone();
        bad.id = "bad id".into();
        assert!(bad.validate().is_err());
        let mut bad = request.clone();
        bad.address = "10.77.0.5/24".into();
        assert!(bad.validate().is_err());
        let mut bad = request.clone();
        bad.endpoint = "freeside.example.com:51820\nPostUp = x".into();
        assert!(bad.validate().is_err());
        let mut bad = request.clone();
        bad.public_key = "not-a-key".into();
        assert!(bad.validate().is_err());
        let mut bad = request.clone();
        bad.allowed_ips = vec!["10.77.0.0/33".into()];
        assert!(bad.validate().is_err());
        assert!(parse_client_address("10.77.0.5/32").is_ok());
    }

    #[test]
    fn inspects_helper_installation_tools_and_launchd_state() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("helper");
        let plist = dir.path().join("helper.plist");
        let tools = dir.path().join("tools");
        fs::create_dir_all(&tools).unwrap();

        let missing = helper_health_at(&helper, &plist, &tools, false);
        assert!(!missing.installed());
        assert!(!missing.complete());
        assert_eq!(missing.missing_tools, vec!["wg", "wireguard-go"]);
        assert!(!missing.loaded);

        fs::write(&helper, "bin").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&plist, "plist").unwrap();
        fs::write(tools.join("wg"), "wg").unwrap();
        fs::set_permissions(tools.join("wg"), fs::Permissions::from_mode(0o755)).unwrap();
        let partial = helper_health_at(&helper, &plist, &tools, true);
        assert!(partial.installed());
        assert!(!partial.complete());
        assert_eq!(partial.missing_tools, vec!["wireguard-go"]);
        assert!(partial.loaded);

        fs::write(tools.join("wireguard-go"), "wg-go").unwrap();
        fs::set_permissions(
            tools.join("wireguard-go"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let complete = helper_health_at(&helper, &plist, &tools, true);
        assert!(complete.installed());
        assert!(complete.complete());
        assert!(complete.missing_tools.is_empty());
    }
}
