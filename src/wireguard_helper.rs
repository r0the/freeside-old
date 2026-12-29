//! Privileged WireGuard tunnel helper and its local client.
//!
//! The helper is a small root LaunchDaemon that owns the userspace tunnel:
//! it starts the bundled `wireguard-go`, applies the generated server
//! configuration with the bundled `wg`, configures the interface address and
//! route, and exposes a narrow authenticated local socket. It never runs a
//! shell and never accepts arbitrary command paths.

use crate::config::Cidr4;
use crate::wireguard_admin::{WgDump, parse_dump};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const HELPER_LABEL: &str = "dev.freeside.wireguard-helper";
pub const HELPER_SOCKET: &str = "/var/run/freeside-wireguard.sock";
/// Client-side socket override, primarily for isolated tests and helper instances.
/// The production default remains `HELPER_SOCKET`.
pub const HELPER_SOCKET_ENV: &str = "FREESIDE_WIREGUARD_HELPER_SOCKET";
pub const HELPER_BIN: &str = "/Library/PrivilegedHelperTools/dev.freeside.wireguard-helper";
pub const ROOT_TOOLS_DIR: &str = "/Library/PrivilegedHelperTools/freeside-tools";
const PLIST_PATH: &str = "/Library/LaunchDaemons/dev.freeside.wireguard-helper.plist";
const WIREGUARD_RUN_DIR: &str = "/var/run/wireguard";
const DESIRED_STATE_PATH: &str = "/Library/Application Support/Freeside/wireguard-helper.json";

fn sanitized_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    command
}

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

fn socket_path_from_override(override_path: Option<std::ffi::OsString>) -> PathBuf {
    override_path
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(HELPER_SOCKET))
}

fn socket_path() -> PathBuf {
    socket_path_from_override(std::env::var_os(HELPER_SOCKET_ENV))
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

/// Privileged installation uses root ownership as its trust anchor. This
/// keeps the currently unsigned app distribution usable from /Applications,
/// while refusing user-owned development, download and home-directory paths.
fn ensure_trusted_path(path: &Path, executable: bool) -> Result<PathBuf> {
    let original = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect privileged source {}", path.display()))?;
    if original.file_type().is_symlink() {
        bail!(
            "privileged source must not be a symlink: {}",
            path.display()
        );
    }
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("could not resolve privileged source {}", path.display()))?;
    let metadata = fs::symlink_metadata(&canonical)?;
    if executable {
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            bail!(
                "privileged source is not an executable file: {}",
                canonical.display()
            );
        }
    } else if !metadata.is_dir() {
        bail!(
            "privileged source is not a directory: {}",
            canonical.display()
        );
    }
    if metadata.uid() != 0 {
        bail!(
            "privileged source is not root-owned: {}",
            canonical.display()
        );
    }
    if metadata.permissions().mode() & 0o022 != 0 {
        bail!(
            "privileged source is group/other writable: {}",
            canonical.display()
        );
    }
    let mut ancestor = canonical.parent();
    while let Some(directory) = ancestor {
        let metadata = fs::symlink_metadata(directory)?;
        if metadata.uid() != 0 || metadata.permissions().mode() & 0o022 != 0 {
            bail!(
                "privileged source has an unsafe parent directory: {}",
                directory.display()
            );
        }
        ancestor = directory.parent();
    }
    Ok(canonical)
}

fn ensure_trusted_file(path: &Path) -> Result<PathBuf> {
    ensure_trusted_path(path, true)
}

fn ensure_trusted_dir(path: &Path) -> Result<PathBuf> {
    ensure_trusted_path(path, false)
}

fn trusted_installer_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("determine own binary path")?;
    ensure_trusted_file(&exe)
}

fn trusted_tools_dir(exe: &Path) -> Result<PathBuf> {
    let exe = ensure_trusted_file(exe)?;
    let directory = exe.parent().context("executable has no parent directory")?;
    let mut candidates = vec![directory.join("tools")];
    if let Some(parent) = directory.parent() {
        candidates.push(parent.join("Resources").join("tools"));
    }
    candidates.push(PathBuf::from(
        "/Applications/Freeside.app/Contents/Resources/tools",
    ));
    for candidate in candidates {
        if candidate.is_dir() {
            return ensure_trusted_dir(&candidate);
        }
    }
    bail!("no trusted bundled WireGuard tools directory found")
}

fn osascript_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn elevate(args: &[String]) -> Result<()> {
    let exe = trusted_installer_exe()?;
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
    let exe = trusted_installer_exe()?;
    let tools_src = trusted_tools_dir(&exe)?;
    for tool in ["wireguard-go", "wg"] {
        ensure_trusted_file(&tools_src.join(tool))?;
    }
    // Wait for launchd to finish unloading the old job before replacing the
    // binary and bootstrapping the new one; bootstrapping too early returns
    // EIO (5: Input/output error) on macOS.
    bootout_helper_and_wait();
    // Stop a tunnel process left behind by an older helper/daemon before
    // replacing the helper; the restarted Freeside server applies it again.
    let _ = Command::new("/usr/bin/pkill")
        .args([
            "-u",
            "root",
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
            "-u",
            "root",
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

fn monitor_helper(state: Arc<Mutex<HelperState>>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        std::thread::sleep(backoff);
        let result = {
            let mut guard = state.lock().unwrap();
            guard.restart_dead_active()
        };
        match result {
            Ok(true) => backoff = Duration::from_secs(1),
            Ok(false) => backoff = Duration::from_secs(2),
            Err(err) => {
                eprintln!("wireguard.helper_restart_failed: {err:#}");
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

pub fn run_helper(socket: PathBuf, allowed_uid: u32, tools_dir: PathBuf) -> Result<()> {
    let _ = fs::create_dir_all(WIREGUARD_RUN_DIR);
    let _ = fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket)
        .with_context(|| format!("bind helper socket {}", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o666))?;
    let state = Arc::new(Mutex::new(HelperState::new(tools_dir)));
    restore_desired_state(&state);
    let monitor_state = state.clone();
    std::thread::spawn(move || monitor_helper(monitor_state));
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
        if self.allowed_ips.len() > 16 {
            bail!("allowedIps contains too many routes");
        }
        self.routes()?;
        Ok(())
    }

    fn routes(&self) -> Result<Vec<String>> {
        let peer_ip = parse_client_address(&self.address)?;
        let mut routes: Vec<crate::config::Cidr4> = Vec::new();
        for cidr in &self.allowed_ips {
            let route = crate::config::Cidr4::parse(cidr)?;
            validate_route_for_add(&route)?;
            if routes
                .iter()
                .any(|existing| cidr_overlaps(existing, &route))
            {
                bail!("allowedIps contains duplicate or overlapping routes");
            }
            routes.push(route);
        }
        if !routes.iter().any(|route| cidr_contains_ip(route, peer_ip)) {
            bail!("client address must be inside at least one allowedIps route");
        }
        Ok(routes
            .into_iter()
            .map(|route| format!("{}/{}", Ipv4Addr::from(route.network), route.prefix))
            .collect())
    }

    fn render_config(&self) -> Result<String> {
        let allowed_ips = self.routes()?;
        let mut out = String::new();
        out.push_str("[Interface]\n");
        out.push_str(&format!("PrivateKey = {}\n", self.private_key));
        out.push_str("\n[Peer]\n");
        out.push_str(&format!("PublicKey = {}\n", self.public_key));
        if let Some(psk) = &self.preshared_key {
            out.push_str(&format!("PresharedKey = {psk}\n"));
        }
        out.push_str(&format!("Endpoint = {}\n", self.endpoint));
        out.push_str(&format!("AllowedIPs = {}\n", allowed_ips.join(", ")));
        out.push_str(&format!("PersistentKeepalive = {}\n", self.keepalive));
        Ok(out)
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

enum RouteLookup {
    Missing,
    Owner(String),
    Unknown,
}

fn parse_route_interface(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("interface:")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn lookup_route(route: &str) -> Result<RouteLookup> {
    let output = sanitized_command(Path::new("/sbin/route"))
        .args(["-n", "get", route])
        .output()
        .context("could not look up route owner")?;
    if !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr).to_lowercase();
        if diagnostic.contains("not in table")
            || diagnostic.contains("no such")
            || diagnostic.contains("not found")
            || diagnostic.contains("unknown")
        {
            return Ok(RouteLookup::Missing);
        }
        return Ok(RouteLookup::Unknown);
    }
    Ok(
        parse_route_interface(&String::from_utf8_lossy(&output.stdout))
            .map(RouteLookup::Owner)
            .unwrap_or(RouteLookup::Unknown),
    )
}

fn is_utun_interface(name: &str) -> bool {
    name.strip_prefix("utun")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

fn is_uapi_socket(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_socket())
        .unwrap_or(false)
}

fn interface_exists(name: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else {
        return false;
    };
    unsafe { libc::if_nametoindex(name.as_ptr()) != 0 }
}

fn cidr_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

fn cidr_contains_ip(route: &Cidr4, ip: Ipv4Addr) -> bool {
    (u32::from(ip) & cidr_mask(route.prefix)) == route.network
}

fn cidr_overlaps(left: &Cidr4, right: &Cidr4) -> bool {
    let prefix = left.prefix.min(right.prefix);
    let mask = cidr_mask(prefix);
    (left.network & mask) == (right.network & mask)
}

/// Client routes must be small, explicitly tunnel-like networks. In
/// particular, never turn an imported profile into a default route or a route
/// for loopback, link-local, multicast or other special address ranges. /16
/// and longer keep customary tunnel subnets such as /22 and /24 working while
/// rejecting broad routes. Operator-owned server routes retain their existing
/// /1-/30 configuration policy; their cleanup is still ownership-checked.
fn validate_route_for_add(route: &Cidr4) -> Result<()> {
    if route.prefix < 16 {
        bail!("route prefix must be between /16 and /32");
    }
    let special_networks = [
        Cidr4 {
            network: u32::from(Ipv4Addr::new(0, 0, 0, 0)),
            prefix: 8,
        },
        Cidr4 {
            network: u32::from(Ipv4Addr::new(127, 0, 0, 0)),
            prefix: 8,
        },
        Cidr4 {
            network: u32::from(Ipv4Addr::new(169, 254, 0, 0)),
            prefix: 16,
        },
        Cidr4 {
            network: u32::from(Ipv4Addr::new(224, 0, 0, 0)),
            prefix: 4,
        },
        Cidr4 {
            network: u32::from(Ipv4Addr::new(240, 0, 0, 0)),
            prefix: 4,
        },
        Cidr4 {
            network: u32::from(Ipv4Addr::new(255, 255, 255, 255)),
            prefix: 32,
        },
    ];
    if special_networks
        .iter()
        .any(|special| cidr_overlaps(route, special))
    {
        bail!("route uses a special or non-routable address range");
    }
    Ok(())
}

struct HelperState {
    tools_dir: PathBuf,
    active: Option<ActiveTunnel>,
    /// Desired configuration is retained even when setup failed before an
    /// ActiveTunnel could be installed. The supervisor can then retry it.
    desired_spec: Option<ApplySpec>,
    /// Explicit stops suppress automatic restart.
    auto_restart: bool,
}

struct ActiveTunnel {
    mode: TunnelMode,
    client_id: Option<String>,
    interface: String,
    address: String,
    mtu: Option<u16>,
    /// Desired routes, used to decide whether an apply can reuse the tunnel.
    routes: Vec<String>,
    /// Only routes whose `route add` completed successfully. Cleanup must
    /// never iterate over this desired list.
    added_routes: Vec<String>,
    /// Last complete apply, retained for supervised restarts.
    spec: ApplySpec,
    child: Child,
}

#[derive(Clone)]
struct ApplySpec {
    mode: TunnelMode,
    client_id: Option<String>,
    address: String,
    mtu: Option<u16>,
    routes: Vec<String>,
    config: String,
}

impl ApplySpec {
    fn server(address: String, config: String) -> Result<Self> {
        Ok(Self {
            mode: TunnelMode::Server,
            client_id: None,
            routes: vec![route_network(&address)?],
            address,
            mtu: None,
            config,
        })
    }

    fn client(request: &ClientTunnelRequest) -> Result<Self> {
        Ok(Self {
            mode: TunnelMode::Client,
            client_id: Some(request.id.clone()),
            address: request.address.clone(),
            mtu: Some(request.mtu),
            routes: request.routes()?,
            config: request.render_config()?,
        })
    }
}

impl ActiveTunnel {
    fn needs_restart(&mut self) -> Result<bool> {
        if self
            .child
            .try_wait()
            .context("could not inspect wireguard-go process")?
            .is_some()
        {
            return Ok(true);
        }
        if self.interface.is_empty()
            || !is_utun_interface(&self.interface)
            || !interface_exists(&self.interface)
        {
            return Ok(true);
        }
        let socket = Path::new(WIREGUARD_RUN_DIR).join(format!("{}.sock", self.interface));
        Ok(!is_uapi_socket(&socket))
    }

    fn terminate_child(&mut self) -> Result<()> {
        if self
            .child
            .try_wait()
            .context("could not inspect wireguard-go process")?
            .is_some()
        {
            return Ok(());
        }
        if let Err(err) = self.child.kill() {
            // The process may have exited between try_wait and kill.
            if self
                .child
                .try_wait()
                .context("could not inspect wireguard-go process")?
                .is_some()
            {
                return Ok(());
            }
            return Err(anyhow!(err)).context("could not kill wireguard-go");
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self
                .child
                .try_wait()
                .context("could not inspect wireguard-go process")?
                .is_some()
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("wireguard-go did not exit after kill");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn delete_added_routes(&mut self) -> Result<()> {
        let mut remaining = Vec::new();
        let mut errors = Vec::new();
        for route in self.added_routes.drain(..) {
            match lookup_route(&route) {
                Ok(RouteLookup::Missing) => continue,
                Ok(RouteLookup::Owner(owner)) if owner != self.interface => {
                    // The route is no longer owned by this tunnel. Never delete
                    // a route belonging to another interface.
                    eprintln!("wireguard.route_cleanup_skipped_foreign_route: {route} ({owner})");
                    continue;
                }
                Ok(RouteLookup::Owner(_)) => {}
                Ok(RouteLookup::Unknown) => {
                    remaining.push(route.clone());
                    errors.push(format!("route {route} owner could not be verified"));
                    continue;
                }
                Err(err) => {
                    remaining.push(route.clone());
                    errors.push(format!("route {route} lookup failed: {err}"));
                    continue;
                }
            }
            match sanitized_command(Path::new("/sbin/route"))
                .args(["delete", "-inet", &route, "-interface", &self.interface])
                .output()
            {
                Ok(output) if output.status.success() => {}
                Ok(output) => {
                    remaining.push(route.clone());
                    errors.push(format!(
                        "route {route} could not be deleted: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
                Err(err) => {
                    remaining.push(route.clone());
                    errors.push(format!("route {route} cleanup failed: {err}"));
                }
            }
        }
        self.added_routes = remaining;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }

    fn remove_stale_interface_socket(&self) -> Result<()> {
        if self.interface.is_empty()
            || !is_utun_interface(&self.interface)
            || interface_exists(&self.interface)
        {
            return Ok(());
        }
        let socket = Path::new(WIREGUARD_RUN_DIR).join(format!("{}.sock", self.interface));
        match fs::remove_file(socket) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("could not remove stale WireGuard UAPI socket"),
        }
    }

    fn cleanup(&mut self) -> Result<()> {
        self.terminate_child()?;
        self.delete_added_routes()?;
        self.remove_stale_interface_socket()
    }
}

impl HelperState {
    fn new(tools_dir: PathBuf) -> Self {
        Self {
            tools_dir,
            active: None,
            desired_spec: None,
            auto_restart: false,
        }
    }

    fn stop_active(&mut self) -> Result<()> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        active.cleanup()?;
        self.active.take();
        Ok(())
    }

    /// Restarts when the child exited or its interface/UAPI socket disappeared.
    /// The complete last apply is retained so interface, routes and WireGuard
    /// config are rebuilt together instead of leaving a socket without a live
    /// tunnel.
    fn restart_dead_active(&mut self) -> Result<bool> {
        if !self.auto_restart {
            return Ok(false);
        }
        let Some(spec) = self.desired_spec.clone() else {
            return Ok(false);
        };
        let needs_restart = match self.active.as_mut() {
            Some(active) => active.needs_restart()?,
            None => true,
        };
        if !needs_restart {
            return Ok(false);
        }
        if self.active.is_some() {
            self.stop_active()?;
        }
        self.apply_spec(spec)?;
        Ok(true)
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

impl DesiredState {
    fn spec(&self) -> Result<ApplySpec> {
        match self {
            DesiredState::Server {
                address, config, ..
            } => ApplySpec::server(address.clone(), config.clone()),
            DesiredState::Client(request) => ApplySpec::client(request),
        }
    }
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
    match value
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("server")
    {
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
    guard.desired_spec = None;
    guard.auto_restart = false;
    let spec = match desired.spec() {
        Ok(spec) => spec,
        Err(err) => {
            eprintln!("wireguard.helper_restore_failed: {err:#}");
            return;
        }
    };
    guard.desired_spec = Some(spec.clone());
    guard.auto_restart = true;
    if let Err(err) = guard.apply_spec(spec) {
        eprintln!("wireguard.helper_restore_failed: {err:#}");
    }
}

fn remove_desired_state() -> Result<()> {
    match fs::remove_file(DESIRED_STATE_PATH) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).context("could not remove WireGuard desired state"),
    }
}

fn clear_desired_matching(matches: impl Fn(&DesiredState) -> bool) -> Result<()> {
    if let Some(desired) = read_desired_state()
        && matches(&desired)
    {
        remove_desired_state()?;
    }
    Ok(())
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
            // A failed stop must not be undone by the process supervisor.
            guard.desired_spec = None;
            guard.auto_restart = false;
            match requested_mode {
                None => {
                    let clear_result = remove_desired_state();
                    let stop_result = guard.stop_active();
                    clear_result.and(stop_result)?;
                    Ok(json!({"ok": true, "running": false}))
                }
                Some("server") => {
                    let was_server = guard
                        .active
                        .as_ref()
                        .map(|active| active.mode == TunnelMode::Server)
                        .unwrap_or(false);
                    let clear_result = clear_desired_matching(|desired| {
                        matches!(desired, DesiredState::Server { .. })
                    });
                    let stop_result = if was_server {
                        guard.stop_active()
                    } else {
                        Ok(())
                    };
                    clear_result.and(stop_result)?;
                    Ok(json!({"ok": true, "stopped": was_server}))
                }
                Some("client") => {
                    let was_match = guard
                        .active
                        .as_ref()
                        .map(|active| {
                            active.mode == TunnelMode::Client
                                && requested_id
                                    .is_none_or(|id| active.client_id.as_deref() == Some(id))
                        })
                        .unwrap_or(false);
                    let clear_result = clear_desired_matching(|desired| match desired {
                        DesiredState::Client(request) => {
                            requested_id.is_none_or(|id| request.id == id)
                        }
                        _ => false,
                    });
                    let stop_result = if was_match {
                        guard.stop_active()
                    } else {
                        Ok(())
                    };
                    clear_result.and(stop_result)?;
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
            guard.desired_spec = None;
            guard.auto_restart = false;
            guard.apply_server(
                interface.to_string(),
                address.to_string(),
                listen_port as u16,
                config.to_string(),
            )?;
            if let Err(err) = persist_desired_state(&DesiredState::Server {
                interface: interface.to_string(),
                address: address.to_string(),
                listen_port: listen_port as u16,
                config: config.to_string(),
            }) {
                return match guard.stop_active() {
                    Ok(()) => Err(err),
                    Err(stop_err) => Err(err.context(format!(
                        "could not persist desired state; stopping new tunnel also failed: {stop_err}"
                    ))),
                };
            }
            let desired_spec = guard.active.as_ref().map(|active| active.spec.clone());
            guard.desired_spec = desired_spec;
            guard.auto_restart = guard.desired_spec.is_some();
            Ok(json!({"ok": true, "running": true, "mode": "server", "interface": interface}))
        }
        "client-apply" => {
            let request_value = value
                .get("request")
                .cloned()
                .ok_or_else(|| anyhow!("request is required"))?;
            let request: ClientTunnelRequest =
                serde_json::from_value(request_value).context("invalid client tunnel request")?;
            request.validate()?;
            let mut guard = state.lock().unwrap();
            if guard
                .active
                .as_ref()
                .is_some_and(|active| active.mode == TunnelMode::Server)
            {
                bail!("WireGuard helper is in server mode; disable Remote-Zugang first");
            }
            guard.desired_spec = None;
            guard.auto_restart = false;
            guard.apply_client(&request)?;
            if let Err(err) = persist_desired_state(&DesiredState::Client(request.clone())) {
                return match guard.stop_active() {
                    Ok(()) => Err(err),
                    Err(stop_err) => Err(err.context(format!(
                        "could not persist desired state; stopping new tunnel also failed: {stop_err}"
                    ))),
                };
            }
            let desired_spec = guard.active.as_ref().map(|active| active.spec.clone());
            guard.desired_spec = desired_spec;
            guard.auto_restart = guard.desired_spec.is_some();
            Ok(json!({
                "ok": true,
                "running": true,
                "mode": "client",
                "clientId": request.id,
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

fn route_network(address: &str) -> Result<String> {
    let (ip, prefix) = parse_address(address)?;
    let route = Cidr4 {
        network: u32::from(ip) & cidr_mask(prefix),
        prefix,
    };
    Ok(format!(
        "{}/{}",
        Ipv4Addr::from(route.network),
        route.prefix
    ))
}

impl HelperState {
    fn apply_server(
        &mut self,
        _preferred_interface: String,
        address: String,
        _listen_port: u16,
        config: String,
    ) -> Result<()> {
        self.apply_spec(ApplySpec::server(address, config)?)
    }

    fn apply_client(&mut self, request: &ClientTunnelRequest) -> Result<()> {
        self.apply_spec(ApplySpec::client(request)?)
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
        self.stop_active()?;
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
        let child = sanitized_command(&wireguard_go)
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
            added_routes: Vec::new(),
            spec: spec.clone(),
            child,
        };
        let setup = (|| -> Result<()> {
            for _ in 0..60 {
                if let Ok(name) = fs::read_to_string(&name_file) {
                    let name = name.trim().to_string();
                    if !name.is_empty() {
                        if !is_utun_interface(&name) {
                            bail!("wireguard-go reported an invalid interface name");
                        }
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
                if is_uapi_socket(&sock) {
                    break;
                }
                if active.child.try_wait()?.is_some() {
                    bail!("wireguard-go exited before creating {interface}");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !is_uapi_socket(&sock) {
                bail!("wireguard-go did not create {interface}");
            }
            let ip = match spec.mode {
                TunnelMode::Server => parse_address(&spec.address)?.0,
                TunnelMode::Client => parse_client_address(&spec.address)?,
            };
            let output = sanitized_command(Path::new("/sbin/ifconfig"))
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
                let output = sanitized_command(Path::new("/sbin/ifconfig"))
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
                if spec.mode == TunnelMode::Client {
                    let parsed = Cidr4::parse(route)?;
                    validate_route_for_add(&parsed)?;
                }
                let output = sanitized_command(Path::new("/sbin/route"))
                    .args(["add", "-inet", route, "-interface", interface])
                    .output()
                    .context("run route add")?;
                if !output.status.success() {
                    bail!(
                        "route {route} could not be added (already in use?): {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                }
                active.added_routes.push(route.clone());
            }
            setconf(&self.tools_dir, interface, &spec.config)?;
            Ok(())
        })();
        if let Err(err) = setup {
            let cleanup_result = active.cleanup();
            let _ = fs::remove_file(&name_file);
            return match cleanup_result {
                Ok(()) => Err(err),
                Err(cleanup_err) => {
                    // Keep the partial state so a later stop/supervision pass
                    // can retry the remaining cleanup instead of losing it.
                    self.active = Some(active);
                    Err(err.context(format!(
                        "tunnel cleanup failed; partial tunnel retained for retry: {cleanup_err}"
                    )))
                }
            };
        }
        self.active = Some(active);
        Ok(())
    }
}

fn setconf(tools_dir: &Path, interface: &str, config: &str) -> Result<()> {
    let wg = tools_dir.join("wg");
    let mut child = sanitized_command(&wg)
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
    let output = sanitized_command(&wg)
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
    fn socket_override_selects_an_isolated_path() {
        let isolated = std::ffi::OsString::from("isolated-helper.sock");
        assert_eq!(
            socket_path_from_override(Some(isolated)),
            PathBuf::from("isolated-helper.sock")
        );
        assert_eq!(
            socket_path_from_override(None),
            PathBuf::from(HELPER_SOCKET)
        );
        assert_eq!(
            socket_path_from_override(Some(std::ffi::OsString::new())),
            PathBuf::from(HELPER_SOCKET)
        );
    }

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
        assert_eq!(route_network("10.77.0.1/24").unwrap(), "10.77.0.0/24");
        assert_eq!(route_network("10.88.4.1/22").unwrap(), "10.88.4.0/22");
        assert_eq!(route_network("10.77.0.1/8").unwrap(), "10.0.0.0/8");
    }

    #[test]
    fn rejects_unsafe_client_routes_and_overlaps() {
        let keys = crate::tunnel::generate_keypair();
        let server = crate::tunnel::generate_keypair();
        let request = ClientTunnelRequest {
            id: "client".into(),
            address: "10.77.0.5/32".into(),
            mtu: 1420,
            private_key: keys.private_key,
            public_key: server.public_key,
            preshared_key: None,
            endpoint: "freeside.example.com:51820".into(),
            allowed_ips: vec!["10.77.0.0/24".into()],
            keepalive: 25,
        };
        for unsafe_route in [
            "0.0.0.0/0",
            "10.77.0.0/8",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "224.0.0.0/4",
        ] {
            let mut invalid = request.clone();
            invalid.allowed_ips = vec![unsafe_route.into()];
            assert!(invalid.validate().is_err(), "accepted {unsafe_route}");
        }
        let mut outside = request.clone();
        outside.allowed_ips = vec!["10.88.0.0/24".into()];
        assert!(outside.validate().is_err());
        let mut overlapping = request.clone();
        overlapping.allowed_ips = vec!["10.77.0.0/24".into(), "10.77.0.0/25".into()];
        assert!(overlapping.validate().is_err());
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
        let config = request.render_config().unwrap();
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
    fn supervisor_retains_desired_spec_and_honors_explicit_stop() {
        let spec = ApplySpec {
            mode: TunnelMode::Server,
            client_id: None,
            address: "10.77.0.1/24".into(),
            mtu: None,
            routes: vec!["10.77.0.0/24".into()],
            config: "[Interface]\nListenPort = 51820\n".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut state = HelperState::new(dir.path().join("missing-tools"));
        state.desired_spec = Some(spec);
        state.auto_restart = true;
        // The missing tools make apply fail before any process is spawned;
        // the desired spec must remain available for a later retry.
        assert!(state.restart_dead_active().is_err());
        assert!(state.desired_spec.is_some());
        assert!(state.auto_restart);

        state.auto_restart = false;
        assert!(!state.restart_dead_active().unwrap());
    }

    #[test]
    fn uapi_socket_check_rejects_regular_files_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("test.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(is_uapi_socket(&socket));
        let regular = dir.path().join("regular");
        fs::write(&regular, "not a socket").unwrap();
        assert!(!is_uapi_socket(&regular));
        let link = dir.path().join("link.sock");
        std::os::unix::fs::symlink(&socket, &link).unwrap();
        assert!(!is_uapi_socket(&link));
    }

    #[test]
    fn privileged_sources_reject_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "binary").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ensure_trusted_file(&link).is_err());
    }

    #[test]
    fn validates_interface_names_and_route_owner_output() {
        assert!(is_utun_interface("utun13"));
        assert!(!is_utun_interface("utun"));
        assert!(!is_utun_interface("utun13.sock"));
        assert!(!is_utun_interface("../utun13"));
        assert_eq!(
            parse_route_interface("route: \ninterface: utun13\n"),
            Some("utun13".into())
        );
        assert_eq!(parse_route_interface("route: no interface"), None);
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
