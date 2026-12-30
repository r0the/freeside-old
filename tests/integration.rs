use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener as StdTcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// A minimal helper used only by integration tests. It never touches the
/// production socket or a real tunnel. Status requests deliberately fail so
/// the existing fake-`wg` status tests remain in control of their fixtures.
struct FakeHelper {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeHelper {
    fn start(directory: &Path) -> Self {
        let socket = directory.join("wg.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = match stream.try_clone() {
                            Ok(clone) => BufReader::new(clone),
                            Err(_) => continue,
                        };
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() {
                            continue;
                        }
                        let request: Value = match serde_json::from_str(&line) {
                            Ok(request) => request,
                            Err(_) => continue,
                        };
                        let response = match request.get("command").and_then(Value::as_str) {
                            Some("apply") => json!({
                                "ok": true,
                                "running": true,
                                "mode": "server",
                                "interface": request.get("interface").cloned().unwrap_or(Value::Null),
                            }),
                            Some("stop") => json!({"ok": true, "stopped": false}),
                            Some("status") | Some("client-status") => json!({
                                "ok": false,
                                "error": "status unavailable in isolated test helper",
                            }),
                            _ => json!({"ok": false, "error": "unknown test helper command"}),
                        };
                        let _ = writeln!(stream, "{response}");
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            socket,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for FakeHelper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

struct TestServer {
    child: Child,
    base: String,
    wg_base: Option<String>,
    management_base: Option<String>,
    event_log: Option<std::path::PathBuf>,
    _helper: FakeHelper,
    _dir: TempDir,
    client: reqwest::Client,
    management_token: String,
    foreign: Option<Child>,
}

fn free_port() -> u16 {
    let l = StdTcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn isolated_freeside_command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_freeside"));
    command.env(
        "FREESIDE_WIREGUARD_HELPER_SOCKET",
        dir.join("wireguard-helper.sock"),
    );
    command
}

struct Options {
    models: Value,
    max_body_bytes: Option<String>,
    default_model: Option<String>,
    wireguard: Option<Value>,
    wireguard_admin: Option<Value>,
    management: Option<Value>,
    drain_wait_seconds: Option<f64>,
    shutdown_grace_seconds: Option<f64>,
    default_args: Vec<String>,
    record_headers: bool,
    bundled_splash: bool,
    /// Start a foreign fake Splash with a different API key on the configured
    /// Splash port before Freeside starts. Freeside must terminate it.
    foreign_splash: bool,
    /// Overrides the automatically chosen Splash port.
    splash_port: Option<u16>,
    tools_dir: Option<std::path::PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            models: json!([
                {"name": "Model-A", "id": "owner/Model-A", "aliases": ["a", "A Alias"]},
                {"name": "Model-B", "id": "owner/Model-B", "aliases": ["b"]}
            ]),
            max_body_bytes: Some("1M".into()),
            default_model: Some("Model-A".into()),
            wireguard: None,
            wireguard_admin: None,
            management: None,
            drain_wait_seconds: Some(5.0),
            shutdown_grace_seconds: None,
            default_args: Vec::new(),
            record_headers: false,
            bundled_splash: false,
            foreign_splash: false,
            splash_port: None,
            tools_dir: None,
        }
    }
}

static START_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

impl TestServer {
    async fn start(opts: Options) -> Self {
        // Serialize port allocation and startup so parallel tests cannot pick
        // the same ephemeral ports between picking and binding them.
        let _start_guard = START_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let helper = FakeHelper::start(dir.path());
        let helper_socket = helper.socket.clone();
        let listen_port = free_port();
        let splash_port = opts.splash_port.unwrap_or_else(free_port);
        let wg_port = free_port();
        let management_port = free_port();
        let splash_command = if opts.bundled_splash {
            "freeside-missing-splash"
        } else {
            env!("CARGO_BIN_EXE_fake_splash")
        };
        let mut splash = json!({
            "command": splash_command,
            "port": splash_port,
            "logFile": dir.path().join("freeside.log").to_string_lossy(),
            "stateFile": dir.path().join("state.json").to_string_lossy(),
            "startTimeoutMinutes": 1,
            "shutdownTimeoutSeconds": 2,
            "drainWaitSeconds": opts.drain_wait_seconds.unwrap_or(5.0),
        });
        let event_log_path = opts
            .record_headers
            .then_some(dir.path().join("splash-events.jsonl"));
        let mut default_args = opts.default_args;
        if let Some(path) = &event_log_path {
            default_args.push("--fake-event-log".into());
            default_args.push(path.to_string_lossy().into_owned());
            default_args.push("--fake-record-headers".into());
        }
        if !default_args.is_empty() {
            splash["defaultArgs"] = json!(default_args);
        }
        let mut wireguard = opts.wireguard.unwrap_or_else(|| json!({"enabled": false}));
        if wireguard.get("enabled").and_then(|v| v.as_bool()) == Some(true) {
            wireguard["bind"] = json!("127.0.0.1");
            wireguard["port"] = json!(wg_port);
        }
        let mut cfg = json!({
            "listen": {"port": listen_port},
            "wireguard": wireguard,
            "splash": splash,
            "models": opts.models,
        });
        if let Some(mut management) = opts.management {
            if management.get("bind").is_some() && management.get("port").is_none() {
                management["port"] = json!(management_port);
            }
            cfg["management"] = management;
        }
        if let Some(admin) = opts.wireguard_admin {
            cfg["wireguardAdmin"] = admin;
        }
        if let Some(m) = &opts.max_body_bytes {
            cfg["maxBodyBytes"] = json!(m);
        }
        if let Some(d) = &opts.default_model {
            cfg["defaultModel"] = json!(d);
        }
        if let Some(grace) = opts.shutdown_grace_seconds {
            cfg["shutdown"] = json!({"graceSeconds": grace});
        }
        {
            // Splash is bundled-only: even tests run the fake Splash through
            // a bundled payload layout.
            let base = dir.path().join("runtime/splash");
            let root = base.join("1.9.2");
            std::fs::create_dir_all(root.join("install")).unwrap();
            std::fs::create_dir_all(root.join("engine")).unwrap();
            std::fs::create_dir_all(root.join("python/bin")).unwrap();
            std::fs::write(
                root.join("release.json"),
                r#"{"version":"1.9.2","commit":"test","clean":true}"#,
            )
            .unwrap();
            std::fs::write(root.join("install/launcher.py"), "pass\n").unwrap();
            std::fs::write(root.join("engine/splash"), "x\n").unwrap();
            std::os::unix::fs::symlink(
                env!("CARGO_BIN_EXE_fake_splash"),
                root.join("python/bin/python3"),
            )
            .unwrap();
            cfg["dependencies"] = json!({
                "splashDir": base.to_string_lossy(),
            });
        }
        let cfg_path = dir.path().join("config.json");
        std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        let runtime_dir = dir.path().join("splash-runtime");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        let mut foreign = None;
        if opts.foreign_splash {
            // A leftover Splash instance from an earlier Freeside process uses
            // a different internal API key. It must be replaced at startup.
            let mut command = Command::new(env!("CARGO_BIN_EXE_fake_splash"));
            command
                .args([
                    "serve",
                    "--model",
                    "owner/Model-A",
                    "--port",
                    &splash_port.to_string(),
                ])
                .env("SPLASH_API_KEY", "foreign-test-key")
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if std::net::TcpStream::connect(("127.0.0.1", splash_port)).is_ok() {
                    break;
                }
                if Instant::now() > deadline {
                    panic!("foreign splash did not start on port {splash_port}");
                }
                thread::sleep(Duration::from_millis(20));
            }
            foreign = Some(child);
        }
        let mut child_cmd = isolated_freeside_command(dir.path());
        child_cmd
            .arg("--config")
            .arg(&cfg_path)
            .arg("serve")
            .env("FREESIDE_SPLASH_RUNTIME_DIR", &runtime_dir)
            .env("FREESIDE_WIREGUARD_HELPER_SOCKET", &helper_socket);
        if let Some(tools) = &opts.tools_dir {
            child_cmd.env("FREESIDE_TOOLS_DIR", tools);
        }
        let child = child_cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let base = format!("http://127.0.0.1:{listen_port}");
        let wg_enabled = cfg["wireguard"]["enabled"].as_bool().unwrap_or(false);
        let wg_base = wg_enabled.then_some(format!("http://127.0.0.1:{wg_port}"));
        let management_enabled = cfg
            .get("management")
            .and_then(|value| value.get("bind"))
            .and_then(Value::as_str)
            .is_some();
        let management_base =
            management_enabled.then_some(format!("http://127.0.0.1:{management_port}"));
        let mut srv = Self {
            child,
            base,
            wg_base,
            management_base,
            event_log: event_log_path,
            _helper: helper,
            _dir: dir,
            client,
            management_token: String::new(),
            foreign,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(r) = srv.client.get(format!("{}/health", srv.base)).send().await
                && r.status().is_success()
            {
                break;
            }
            if Instant::now() > deadline {
                panic!("freeside did not start");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        srv.management_token = std::env::var("FREESIDE_MANAGEMENT_TOKEN")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| {
                std::fs::read_to_string(srv._dir.path().join("management-token"))
                    .ok()
                    .map(|value| value.trim().to_string())
            })
            .expect("management token was generated at server startup");
        srv
    }

    fn client(&self) -> &reqwest::Client {
        &self.client
    }

    fn admin(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.admin_on(&self.base, method, path)
    }

    fn admin_on(&self, base: &str, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{base}{path}"))
            .bearer_auth(&self.management_token)
    }

    fn recorded_requests(&self) -> Vec<Value> {
        let path = self.event_log.as_ref().expect("header recording disabled");
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["event"] == "request_headers")
            .collect()
    }

    fn recorded_request(&self, method: &str, path: &str) -> Value {
        self.recorded_requests()
            .into_iter()
            .find(|event| event["method"] == method && event["path"] == path)
            .unwrap_or_else(|| panic!("no recorded {method} {path} request"))
    }

    fn child_pid(&self) -> u32 {
        self.child.id()
    }

    fn state_file(&self) -> std::path::PathBuf {
        self._dir.path().join("state.json")
    }

    fn config_path(&self) -> std::path::PathBuf {
        self._dir.path().join("config.json")
    }

    fn signal_stop(&self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
    }

    async fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(_) => return None,
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn chat(&self, model: &str, extra: Value) -> reqwest::Response {
        let mut body = json!({
            "model": model,
            "messages": [{"role": "user", "content": "Hallo"}]
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        self.client
            .post(format!("{}/v1/chat/completions", self.base))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn switch(&self, model: &str) -> reqwest::Response {
        self.admin(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{model}/switch"),
        )
        .send()
        .await
        .unwrap()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(foreign) = self.foreign.as_mut()
            && matches!(foreign.try_wait(), Ok(None))
        {
            let _ = foreign.kill();
            let _ = foreign.wait();
        }
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = self.child.id() as i32;
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                _ => {
                    if Instant::now() > deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

fn process_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    unsafe {
        if libc::kill(pid, 0) == 0 {
            return true;
        }
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn spool_files_for_pid(pid: u32) -> Vec<std::path::PathBuf> {
    let prefix = format!("freeside-body-p{pid}-");
    std::fs::read_dir(std::env::temp_dir())
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

async fn wait_process_dead(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_alive(pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!process_alive(pid), "Splash process {pid} is still alive");
}

fn recorded_header_values(event: &Value, name: &str) -> Vec<String> {
    event["headers"][name]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn recorded_header_names(event: &Value) -> Vec<String> {
    let mut names: Vec<String> = event["headers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn models_aliases_and_model_rewriting() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv
        .client()
        .get(format!("{}/v1/models", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    let data = body["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["id"], "Model-A");
    assert_eq!(data[0]["aliases"][0], "a");
    assert_eq!(data[0]["state"], "not_loaded");
    let model_a_key = data[0]["modelKey"].as_str().unwrap().to_string();
    assert!(model_a_key.starts_with("model-a-"));

    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["model"], "a");
    assert_eq!(body["content"], "hello from owner/Model-A");
    assert_eq!(body["usage"]["prompt_tokens"], 100);
    assert_eq!(body["usage"]["completion_tokens"], 5);

    // Alias with a space: the request body is rewritten to the real ID,
    // and the response is rewritten back to the client name.
    let res = srv.chat("A Alias", json!({})).await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["model"], "A Alias");
    assert_eq!(body["servedModel"], model_a_key);

    let res = srv.chat("nope", json!({})).await;
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_found");

    let res = srv
        .client()
        .get(format!("{}/v1/does-not-exist", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "not_found");

    let res = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let status: Value = res.json().await.unwrap();
    assert_eq!(status["proxy"]["phase"], "ready");
    assert_eq!(status["proxy"]["currentModel"], "Model-A");
    assert_eq!(status["models"][0]["state"], "ready");
    assert_eq!(status["models"][0]["active"], true);
    assert_eq!(status["proxy"]["activeRequests"], 0);
}

#[tokio::test]
async fn switch_and_streaming() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);

    // Management routes reject requests without a Bearer token.
    let res = srv
        .client()
        .post(format!("{}/v1/admin/models/b/switch", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    let res = srv.switch("b").await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["model"], "Model-B");
    assert_eq!(body["previousModel"], "Model-A");

    // Switching to the already loaded model is a no-op.
    let res = srv.switch("b").await;
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["previousModel"], "Model-B");

    let res = srv.chat("Model-B", json!({"stream": true})).await;
    assert_eq!(res.status(), 200);
    assert!(
        res.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("text/event-stream")
    );
    let text = res.text().await.unwrap();
    assert!(text.contains("\"model\":\"Model-B\""));
    assert!(text.contains("data: [DONE]"));

    // Streaming with an alias: response model name is rewritten.
    let res = srv.chat("b", json!({"stream": true})).await;
    let text = res.text().await.unwrap();
    assert!(text.contains("\"model\":\"b\""));
    assert!(!text.contains("owner/Model-B"));

    tokio::time::sleep(Duration::from_millis(200)).await;
    let res = srv
        .client()
        .get(format!("{}/v1/proxy/stats?range=all", srv.base))
        .send()
        .await
        .unwrap();
    let stats: Value = res.json().await.unwrap();
    assert!(stats["session"]["totals"]["requests"].as_u64().unwrap() >= 3);
}

#[tokio::test]
async fn drain_waits_for_running_request() {
    let srv = TestServer::start(Options::default()).await;
    let base = srv.base.clone();
    let client = srv.client().clone();
    let slow = tokio::spawn(async move {
        let res = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&json!({
                "model": "a",
                "messages": [],
                "fakeDelayMs": 400
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        res.json::<Value>().await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    let res = srv.switch("b").await;
    assert_eq!(res.status(), 200);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200),
        "switch dauerte nur {elapsed:?}"
    );
    let slow_body = slow.await.unwrap();
    assert_eq!(slow_body["model"], "a");
    let res = srv
        .client()
        .get(format!("{}/ready", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ready: Value = res.json().await.unwrap();
    assert_eq!(ready["model"], "Model-B");
}

#[tokio::test]
async fn failed_start_returns_engine_failed_and_recovers() {
    let opts = Options {
        models: json!([
            {"name": "Bad", "id": "owner/Bad", "args": ["--fake-fail-serve-start"]},
            {"name": "Good", "id": "owner/Good"}
        ]),
        default_model: Some("Good".into()),
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    wait_for_availability(&srv, "Bad", "available").await;
    let res = srv.chat("Bad", json!({})).await;
    assert_eq!(res.status(), 503);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "engine_failed");

    let res = srv.chat("Good", json!({})).await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["content"], "hello from owner/Good");
}

#[tokio::test]
async fn failed_missing_model_is_cleared_and_no_model_request_uses_default() {
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(cache.path().join("owner_Model_A.ready"), b"ready\n").unwrap();
    let srv = TestServer::start(Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
        ],
        ..Options::default()
    })
    .await;

    let res = srv.chat("Model-B", json!({})).await;
    assert_eq!(res.status(), 409);

    let status: Value = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status["proxy"]["currentModel"].is_null());
    assert!(status["proxy"]["model"].is_null());
    let model_b = status["proxy"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "Model-B")
        .unwrap();
    assert_eq!(model_b["current"], false);
    assert_eq!(model_b["state"], "not_loaded");

    // A request without `model` falls back to the default model, not the
    // previously failed one.
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .json(&json!({"messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["content"], "hello from owner/Model-A");
}

#[tokio::test]
async fn crash_is_detected_and_next_request_restarts_model() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    let pid = body["pid"].as_i64().unwrap() as i32;

    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if status["proxy"]["phase"] == "failed" {
            assert!(status["proxy"]["currentModel"].is_null());
            assert!(
                status["proxy"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("unexpectedly")
            );
            break;
        }
        if Instant::now() > deadline {
            panic!("crash was not detected: {status}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_ne!(body["pid"].as_i64().unwrap() as i32, pid);
}

#[tokio::test]
async fn body_too_large() {
    let opts = Options {
        max_body_bytes: Some("64".into()),
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    let res = srv.chat("a", json!({"pad": "x".repeat(200)})).await;
    assert_eq!(res.status(), 413);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], "request_too_large");
}

#[tokio::test]
async fn wireguard_allowlist_denies_unlisted_sources() {
    let opts = Options {
        wireguard: Some(json!({
            "enabled": true,
            "allowedCidrs": ["10.77.0.0/24"]
        })),
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    let wg = srv.wg_base.clone().unwrap();
    let res = srv
        .client()
        .get(format!("{wg}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let res = srv
        .client()
        .get(format!("{}/health", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn wireguard_allowlist_allows_listed_source() {
    let opts = Options {
        wireguard: Some(json!({
            "enabled": true,
            "allowedCidrs": ["127.0.0.0/8"]
        })),
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    let wg = srv.wg_base.clone().unwrap();
    let res = srv
        .client()
        .get(format!("{wg}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = srv
        .client()
        .get(format!("{wg}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = srv
        .client()
        .post(format!("{wg}/v1/admin/models/Model-A/download"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let res = srv
        .admin_on(
            &wg,
            reqwest::Method::POST,
            "/v1/admin/models/Model-A/download",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 202);
    let res = srv
        .admin_on(
            &wg,
            reqwest::Method::DELETE,
            "/v1/admin/models/Model-A/download",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 202);
    let status: Value = srv
        .client()
        .get(format!("{wg}/status?format=json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["proxy"]["controlEnabled"], true);
}

#[tokio::test]
async fn status_html_and_icon() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv
        .client()
        .get(format!("{}/status", srv.base))
        .header("accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains("Freeside"));
    assert!(html.contains("id=\"version\""));
    assert!(html.contains("/v1/proxy/log?after="));
    assert!(html.contains("data.nextAfter"));
    assert!(html.contains("data.hasMore"));
    let status: Value = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["proxy"]["version"], env!("CARGO_PKG_VERSION"));
    let res = srv
        .client()
        .get(format!("{}/favicon.svg", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("<svg"));
}

#[tokio::test]
async fn status_omits_log_lines_and_log_endpoint_paginates() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);

    let status: Value = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status["splashLog"].get("lines").is_none());
    assert!(status["proxy"].get("recentOutput").is_none());
    let old_instance = status["splashLog"]["instanceId"].as_u64().unwrap();
    assert!(status["splashLog"]["seq"].is_u64());

    // A limit of one forces the client to follow nextAfter instead of
    // receiving the complete log in the status response.
    let mut after = 0;
    let mut received = 0;
    for _ in 0..100 {
        let page: Value = srv
            .client()
            .get(format!("{}/v1/proxy/log?after={after}&limit=1", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lines = page["lines"].as_array().unwrap();
        assert!(lines.len() <= 1);
        let previous = after;
        if let Some(line) = lines.first() {
            let seq = line["seq"].as_u64().unwrap();
            assert!(seq > previous, "log cursor must move forward");
            after = seq;
            received += 1;
        }
        let next = page["nextAfter"].as_u64().unwrap();
        assert!(next >= after);
        after = next;
        if page["hasMore"].as_bool() != Some(true) {
            break;
        }
        assert!(after > previous, "hasMore must have a forward cursor");
    }
    assert!(received >= 2, "fake Splash should emit multiple log lines");

    // A new Splash instance invalidates the old cursor. Clients must observe
    // the new instanceId and restart at zero rather than mixing log lines.
    let res = srv.switch("b").await;
    assert_eq!(res.status(), 200);
    let new_status: Value = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_instance = new_status["splashLog"]["instanceId"].as_u64().unwrap();
    assert_ne!(new_instance, old_instance);
    let page: Value = srv
        .client()
        .get(format!("{}/v1/proxy/log?after=0&limit=1", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["instanceId"].as_u64(), Some(new_instance));
}

#[tokio::test]
async fn dependencies_api_reports_splash_and_models() {
    let srv = TestServer::start(Options::default()).await;

    // The endpoint is read-only and available without an action header.
    let res = srv
        .client()
        .get(format!("{}/v1/proxy/deps", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let deps: Value = res.json().await.unwrap();
    // The test config points splash.command at fake_splash, which reports
    // a version on --version; either way the shape must be present.
    assert!(deps.get("splash").is_some(), "deps: {deps}");
    assert!(deps["models"].is_array(), "deps: {deps}");

    let status: Value = srv
        .client()
        .get(format!("{}/status?format=json", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status.get("dependencies").is_some(), "status: {status}");
    assert_eq!(
        status["dependencies"]["splash"]["source"],
        deps["splash"]["source"]
    );
    assert!(status["dependencies"]["splash"]["supported"].is_boolean());
}

fn isolated_helper_socket() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing-helper.sock");
    (dir, socket)
}

fn run_freeside(args: &[&str], stdin: Option<&str>) -> std::process::Output {
    let (_helper_dir, helper_socket) = isolated_helper_socket();
    let mut command = Command::new(env!("CARGO_BIN_EXE_freeside"));
    command
        .args(args)
        .env("FREESIDE_WIREGUARD_HELPER_SOCKET", helper_socket)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(input) = stdin {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

async fn wait_for_ddns(
    client: &reqwest::Client,
    base: &str,
    check: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let value: Value = client
            .get(format!("{base}/v1/proxy/ddns"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if check(&value) {
            return value;
        }
        if Instant::now() > deadline {
            panic!("DDNS configuration was not reloaded in time: {value}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn edit_config_file(
    path: &std::path::Path,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>),
) {
    let raw = std::fs::read_to_string(path).unwrap();
    let mut root: Value = serde_json::from_str(&raw).unwrap();
    edit(root.as_object_mut().unwrap());
    std::fs::write(path, serde_json::to_vec_pretty(&root).unwrap()).unwrap();
}

#[tokio::test]
async fn ddns_config_direct_edit_validates_and_reloads_via_sighup() {
    let srv = TestServer::start(Options::default()).await;

    let info: Value = srv
        .client()
        .get(format!("{}/v1/proxy/ddns", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["enabled"], false);
    assert_eq!(info["tokenSet"], false);
    assert_eq!(info["status"]["lastResult"], "disabled");

    // Host-level DDNS configuration is not writable through HTTP anymore.
    let payload = json!({
        "enabled": true,
        "updateUrl": "https://127.0.0.1:1/update?ip={ip}&domain={domain}&token={token}",
        "domain": "host.example",
        "ipCheckUrl": "https://127.0.0.1:1/ip",
        "intervalSeconds": 60,
        "token": "super-secret-token"
    });
    let post = srv
        .client()
        .post(format!("{}/v1/proxy/ddns", srv.base))
        .header("x-freeside-action", "ddns-config")
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), 404);

    let config_path = srv.config_path();
    let config_arg = config_path.to_string_lossy().to_string();

    // App-style direct edit: the server only loads config.json on start and
    // on SIGHUP, never by polling.
    edit_config_file(&config_path, |root| {
        root.insert(
            "ddns".into(),
            json!({
                "enabled": true,
                "updateUrl": "https://127.0.0.1:1/update?ip={ip}&domain={domain}&token={token}",
                "domain": "host.example",
                "ipCheckUrl": "https://127.0.0.1:1/ip",
                "intervalSeconds": 60,
                "token": "super-secret-token"
            }),
        );
    });

    let validated = run_freeside(&["--config", &config_arg, "config", "validate"], None);
    assert!(
        validated.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&validated.stderr)
    );
    assert!(String::from_utf8_lossy(&validated.stdout).contains("Configuration is valid"));

    // Without reload the running server keeps the old in-memory configuration.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let before: Value = srv
        .client()
        .get(format!("{}/v1/proxy/ddns", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["enabled"], false);

    let reloaded = run_freeside(&["--config", &config_arg, "config", "reload"], None);
    assert!(
        reloaded.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&reloaded.stderr)
    );
    assert!(String::from_utf8_lossy(&reloaded.stdout).contains("Reload signal sent"));

    let saved = wait_for_ddns(srv.client(), &srv.base, |v| {
        v["enabled"] == true && v["domain"] == "host.example"
    })
    .await;
    let saved_text = saved.to_string();
    assert!(!saved_text.contains("super-secret-token"));
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["intervalSeconds"], 60.0);
    assert_eq!(saved["tokenSet"], true);
    assert_eq!(saved["tokenSource"], "config");

    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(config["ddns"]["token"], "super-secret-token");
    assert!(config["models"].as_array().is_some_and(|m| !m.is_empty()));

    // Omitting the token keeps it; --disabled applies live on the next SIGHUP.
    edit_config_file(&config_path, |root| {
        let ddns = root.get_mut("ddns").unwrap().as_object_mut().unwrap();
        ddns.insert("enabled".into(), json!(false));
        ddns.insert("domain".into(), json!("other.example"));
        ddns.insert("intervalSeconds".into(), json!(120));
    });
    let reloaded = run_freeside(&["--config", &config_arg, "config", "reload"], None);
    assert!(reloaded.status.success());
    let updated = wait_for_ddns(srv.client(), &srv.base, |v| {
        v["enabled"] == false && v["domain"] == "other.example"
    })
    .await;
    assert_eq!(updated["intervalSeconds"], 120.0);
    assert_eq!(updated["tokenSet"], true);

    // Explicit token removal.
    edit_config_file(&config_path, |root| {
        root.get_mut("ddns")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("token");
    });
    let reloaded = run_freeside(&["--config", &config_arg, "config", "reload"], None);
    assert!(reloaded.status.success());
    let cleared = wait_for_ddns(srv.client(), &srv.base, |v| v["tokenSet"] == false).await;
    assert_eq!(cleared["tokenSource"], "none");

    // The local manual trigger still works and reports the disabled state.
    let disabled_update = srv
        .client()
        .post(format!("{}/v1/proxy/ddns/update", srv.base))
        .header("x-freeside-action", "ddns-update")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_update.status(), 409);
    assert_eq!(
        disabled_update.json::<Value>().await.unwrap()["error"]["code"],
        "ddns_disabled"
    );

    // Invalid config is rejected by validate/reload without touching the
    // running server or the stored file.
    let invalid_path = srv._dir.path().join("invalid-config.json");
    let mut invalid: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    invalid["ddns"]["enabled"] = json!(true);
    invalid["ddns"]["updateUrl"] = json!("http://127.0.0.1:1/update?ip={ip}");
    std::fs::write(&invalid_path, serde_json::to_vec_pretty(&invalid).unwrap()).unwrap();
    let invalid_arg = invalid_path.to_string_lossy().to_string();
    let validated = run_freeside(&["--config", &invalid_arg, "config", "validate"], None);
    assert!(!validated.status.success());
    assert!(
        String::from_utf8_lossy(&validated.stderr).contains("https://"),
        "stderr: {}",
        String::from_utf8_lossy(&validated.stderr)
    );
    let reload_invalid = run_freeside(&["--config", &invalid_arg, "config", "reload"], None);
    assert!(!reload_invalid.status.success());

    // Writing an invalid config in place and calling reload leaves the running
    // server on its previous configuration.
    let previous = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, serde_json::to_vec_pretty(&invalid).unwrap()).unwrap();
    let reload_invalid = run_freeside(&["--config", &config_arg, "config", "reload"], None);
    assert!(!reload_invalid.status.success());
    let still: Value = srv
        .client()
        .get(format!("{}/v1/proxy/ddns", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["domain"], "other.example");
    std::fs::write(&config_path, previous).unwrap();
}

#[tokio::test]
async fn ddns_control_endpoints_are_local_listener_only() {
    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": true,
            "allowedCidrs": ["127.0.0.0/8"],
            "peers": []
        })),
        ..Default::default()
    })
    .await;
    let wg = srv.wg_base.clone().unwrap();
    for (path, action) in [
        ("/v1/proxy/ddns/check", "ddns-check"),
        ("/v1/proxy/ddns/update", "ddns-update"),
    ] {
        let remote = srv
            .client()
            .post(format!("{wg}{path}"))
            .header("x-freeside-action", action)
            .json(&json!({"force": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(remote.status(), 403);
        let body: Value = remote.json().await.unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("local listener")
        );
    }
}

fn assert_generated_bearer(value: &str) {
    let token = value
        .strip_prefix("Bearer ")
        .unwrap_or_else(|| panic!("expected a Bearer token, got {value:?}"));
    assert!(
        !token.is_empty(),
        "generated Splash API key must not be empty"
    );
    assert_ne!(
        token, "client-key",
        "client credentials must not reach Splash"
    );
}

#[tokio::test]
async fn client_auth_headers_are_stripped_and_internal_key_is_used() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .header("authorization", "Bearer client-key")
        .header("x-api-key", "client-x-key")
        .json(&json!({"model": "a", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_generated_bearer(body["receivedAuth"].as_str().unwrap());
    assert!(body["receivedApiKey"].is_null());
}

#[tokio::test]
async fn allowlisted_headers_only_reach_splash() {
    let opts = Options {
        record_headers: true,
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    let body = r#"{"model":"a","messages":[]}"#;
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .header("content-type", "application/json")
        .header("content-encoding", "identity")
        .header("authorization", "Bearer client-key")
        .header("x-api-key", "client-x-key")
        .header("origin", "http://127.0.0.1:8000")
        .header("cookie", "session=secret")
        .header("referer", "http://127.0.0.1:8000/status")
        .header("user-agent", "header-test-client")
        .header("accept", "application/json")
        .header("accept-encoding", "gzip")
        .header("x-forwarded-for", "203.0.113.9")
        .header("x-forwarded-host", "example.com")
        .header("forwarded", "for=203.0.113.9")
        .header("openai-organization", "org-test")
        .header("anthropic-version", "2023-06-01")
        .header("x-request-id", "req-test")
        .header("x-custom-header", "drop-me")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.headers().get("set-cookie").is_none());

    let event = srv.recorded_request("POST", "/v1/chat/completions");
    assert_eq!(
        recorded_header_names(&event),
        vec![
            "accept",
            "authorization",
            "content-encoding",
            "content-length",
            "content-type",
            "host",
        ]
    );
    // reqwest adds its own default Accept; the client's "application/json" is
    // not forwarded.
    assert_eq!(recorded_header_values(&event, "accept"), vec!["*/*"]);
    assert_eq!(
        recorded_header_values(&event, "content-type"),
        vec!["application/json"]
    );
    assert_eq!(
        recorded_header_values(&event, "content-encoding"),
        vec!["identity"]
    );
    let authorization = recorded_header_values(&event, "authorization");
    assert_eq!(authorization.len(), 1);
    assert_generated_bearer(&authorization[0]);
    assert_eq!(
        recorded_header_values(&event, "content-length"),
        vec![event["bodyLen"].as_u64().unwrap().to_string()]
    );
    let host = recorded_header_values(&event, "host");
    assert_eq!(host.len(), 1);
    assert!(host[0].starts_with("127.0.0.1:"), "host={host:?}");
}

#[tokio::test]
async fn duplicate_content_headers_and_client_auth_are_dropped() {
    let opts = Options {
        record_headers: true,
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    let body = r#"{"model":"a","messages":[]}"#;
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .header("content-type", "application/json")
        .header("content-type", "text/plain")
        .header("content-encoding", "identity")
        .header("content-encoding", "gzip")
        .header("authorization", "Bearer client-key")
        .header("x-api-key", "client-x-key")
        .header("origin", "http://127.0.0.1:8000")
        .header("cookie", "session=secret")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let event = srv.recorded_request("POST", "/v1/chat/completions");
    assert_eq!(
        recorded_header_names(&event),
        vec!["accept", "authorization", "content-length", "host"]
    );
    let authorization = recorded_header_values(&event, "authorization");
    assert_eq!(authorization.len(), 1);
    assert_generated_bearer(&authorization[0]);
    assert_eq!(
        recorded_header_values(&event, "content-length"),
        vec![event["bodyLen"].as_u64().unwrap().to_string()]
    );
}

#[tokio::test]
async fn spooled_rewritten_request_forwards_exact_content_length() {
    let srv = TestServer::start(Options {
        max_body_bytes: Some("4M".into()),
        record_headers: true,
        ..Default::default()
    })
    .await;
    let body = serde_json::to_string(&json!({
        "model": "A Alias",
        "messages": [{"role": "user", "content": "p".repeat(600 * 1024)}],
        "fakeEcho": "spool-header-ok"
    }))
    .unwrap();
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .header("content-type", "application/json")
        .header("cookie", "session=secret")
        .header("x-forwarded-for", "203.0.113.9")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let value: Value = res.json().await.unwrap();
    let key = value["servedModel"].as_str().unwrap();
    assert!(
        key.starts_with("model-a-"),
        "servedModel should be the stable key: {key}"
    );
    assert_eq!(value["echo"], "spool-header-ok");

    let event = srv.recorded_request("POST", "/v1/chat/completions");
    assert_eq!(
        recorded_header_names(&event),
        vec![
            "accept",
            "authorization",
            "content-length",
            "content-type",
            "host"
        ]
    );
    let forwarded_len = event["bodyLen"].as_u64().unwrap();
    assert_ne!(forwarded_len as usize, body.len());
    assert_eq!(
        recorded_header_values(&event, "content-length"),
        vec![forwarded_len.to_string()]
    );
    assert_eq!(
        recorded_header_values(&event, "content-type"),
        vec!["application/json"]
    );
}

#[tokio::test]
async fn invalid_spooled_json_rewrite_uses_actual_content_length() {
    let srv = TestServer::start(Options {
        max_body_bytes: Some("4M".into()),
        record_headers: true,
        ..Default::default()
    })
    .await;
    let body = format!(
        "{{\"model\":\"A Alias\",\"pad\":\"{}\",}}",
        "p".repeat(600 * 1024)
    );
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .header("content-type", "application/json")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let event = srv.recorded_request("POST", "/v1/chat/completions");
    let forwarded_len = event["bodyLen"].as_u64().unwrap();
    assert_ne!(forwarded_len as usize, body.len());
    assert_eq!(
        recorded_header_values(&event, "content-length"),
        vec![forwarded_len.to_string()]
    );
}

#[tokio::test]
async fn forwarded_response_routes_use_same_header_allowlist() {
    let opts = Options {
        record_headers: true,
        ..Default::default()
    };
    let srv = TestServer::start(opts).await;
    for method in ["GET", "DELETE"] {
        let res = srv
            .client()
            .request(
                reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{}/v1/responses/resp_test", srv.base),
            )
            .header("authorization", "Bearer client-key")
            .header("x-api-key", "client-x-key")
            .header("origin", "http://127.0.0.1:8000")
            .header("cookie", "session=secret")
            .header("x-forwarded-for", "203.0.113.9")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);

        let event = srv.recorded_request(method, "/v1/responses/resp_test");
        assert_eq!(
            recorded_header_names(&event),
            vec!["accept", "authorization", "content-length", "host"]
        );
        let authorization = recorded_header_values(&event, "authorization");
        assert_eq!(authorization.len(), 1);
        assert_generated_bearer(&authorization[0]);
        assert_eq!(recorded_header_values(&event, "content-length"), vec!["0"]);
    }
}

#[tokio::test]
async fn missing_model_returns_fast_and_download_button_prepares_it() {
    let cache = tempfile::tempdir().unwrap();
    let opts = Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "1200".into(),
        ],
        ..Options::default()
    };
    let server = TestServer::start(opts).await;

    // Without a Bearer token, the management route is unauthorized.
    let forbidden = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 401);

    // The first request probes offline, discovers the missing model, and
    // fails instead of waiting for a Splash download.
    let started = Instant::now();
    let response = server
        .chat(
            "Model-A",
            json!({"messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
    assert_eq!(response.status(), 409);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "missing model request should fail fast"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_available");
    let status: Value = server
        .client()
        .get(format!("{}/status?format=json", server.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status["proxy"]["error"].is_null());
    let model = status["proxy"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "Model-A")
        .unwrap();
    assert_eq!(model["availability"]["state"], "missing");
    assert_eq!(model["state"], "not_loaded");
    let starts = status["proxy"]["stats"]["modelStarts"].as_array().unwrap();
    assert_eq!(starts.last().unwrap()["outcome"], "not_available");
    let log = std::fs::read_to_string(server._dir.path().join("freeside.log")).unwrap();
    assert!(log.contains("model.local.missing"));
    assert!(
        !log.lines()
            .any(|line| line.contains("model.start_failed") && line.contains("Model-A"))
    );

    // Start the background preparation from the status page action.
    let started_download = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(started_download.status(), 202);

    // A second click is rejected while the process is running.
    let duplicate = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409);

    let status: Value = server
        .client()
        .get(format!("{}/status?format=json", server.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let model = status["proxy"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "Model-A")
        .unwrap();
    assert_eq!(model["availability"]["state"], "downloading");
    assert_eq!(status["proxy"]["controlEnabled"], true);
    assert!(status["proxy"]["error"].is_null());

    // The running preparation can be cancelled.
    let cancelled = server
        .client()
        .delete(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), 202);
    // Cancelling an already cancelling download is idempotent.
    let cancelled_again = server
        .client()
        .delete(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled_again.status(), 202);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Model-A")
            .unwrap();
        if model["availability"]["state"] == "missing" {
            break;
        }
        if Instant::now() > deadline {
            panic!("download was not cancelled: {model}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let restarted = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(restarted.status(), 202);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Model-A")
            .unwrap();
        if model["availability"]["state"] == "available" {
            break;
        }
        if Instant::now() > deadline {
            panic!("model was not marked available: {model}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let response = server
        .chat(
            "Model-A",
            json!({"messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
    assert_eq!(response.status(), 200);
}

async fn wait_for_availability(server: &TestServer, model_name: &str, state: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == model_name)
            .unwrap();
        if model["availability"]["state"] == state {
            return;
        }
        if Instant::now() > deadline {
            panic!("model {model_name} did not reach {state}: {model}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn json_event_lines_drive_download_and_availability() {
    let cache = tempfile::tempdir().unwrap();
    let opts = Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "600".into(),
            "--fake-json-events".into(),
        ],
        ..Default::default()
    };
    let server = TestServer::start(opts).await;
    let response = server.chat("Model-A", json!({})).await;
    assert_eq!(response.status(), 409);
    wait_for_availability(&server, "Model-A", "missing").await;

    let started = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), 202);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["name"] == "Model-A")
            .unwrap();
        if model["availability"]["state"] == "downloading"
            && !model["availability"]["download"]["repo"].is_null()
        {
            assert_eq!(model["availability"]["download"]["repo"], "owner/Model-A");
            break;
        }
        assert!(Instant::now() < deadline, "download repo was not reported");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    wait_for_availability(&server, "Model-A", "available").await;
}

#[tokio::test]
async fn serve_record_drives_missing_detection_and_download_without_log_markers() {
    let cache = tempfile::tempdir().unwrap();
    let opts = Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "400".into(),
            "--fake-serve-record".into(),
            "--fake-serve-record-only".into(),
        ],
        ..Default::default()
    };
    let server = TestServer::start(opts).await;
    let response = server.chat("Model-A", json!({})).await;
    assert_eq!(response.status(), 409);
    wait_for_availability(&server, "Model-A", "missing").await;

    let started = server
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", server.base))
        .bearer_auth(&server.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), 202);
    wait_for_availability(&server, "Model-A", "available").await;
}

#[tokio::test]
async fn stale_serve_record_is_ignored_and_log_fallback_starts_model() {
    let opts = Options {
        default_args: vec![
            "--fake-serve-record".into(),
            "--fake-serve-record-stale-pid".into(),
        ],
        ..Default::default()
    };
    let server = TestServer::start(opts).await;
    let response = server.chat("Model-A", json!({})).await;
    assert_eq!(response.status(), 200);
    wait_for_availability(&server, "Model-A", "available").await;
}

#[tokio::test]
async fn unrecognized_splash_output_logs_diagnostic_without_breaking_state() {
    let opts = Options {
        default_args: vec!["--fake-unrecognized-startup".into()],
        ..Default::default()
    };
    let server = TestServer::start(opts).await;
    let response = server.chat("Model-A", json!({})).await;
    assert_eq!(response.status(), 200);
    wait_for_availability(&server, "Model-A", "available").await;

    let log_path = server._dir.path().join("freeside.log");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        if log.contains("splash.output.unrecognized") {
            assert!(log.contains("start:Model-A"));
            break;
        }
        if Instant::now() > deadline {
            panic!("unrecognized Splash output diagnostic was not logged");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let status: Value = server
        .client()
        .get(format!("{}/status?format=json", server.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status["proxy"]["error"].is_null());
}

#[tokio::test]
async fn startup_checks_all_models_without_downloading() {
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(cache.path().join("owner_Model_A.ready"), b"ready\n").unwrap();
    let opts = Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "10000".into(),
        ],
        ..Options::default()
    };
    let server = TestServer::start(opts).await;
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let models = status["proxy"]["models"].as_array().unwrap();
        let state = |name: &str| {
            models.iter().find(|m| m["name"] == name).unwrap()["availability"]["state"]
                .as_str()
                .unwrap()
                .to_string()
        };
        if state("Model-A") == "available" && state("Model-B") == "missing" {
            assert!(status["proxy"]["downloads"].as_array().unwrap().is_empty());
            break;
        }
        if Instant::now() > deadline {
            panic!("startup check did not finish: {models:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn startup_check_uses_bundled_payload_when_command_is_not_in_path() {
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(cache.path().join("owner_Model_A.ready"), b"ready\n").unwrap();
    let server = TestServer::start(Options {
        bundled_splash: true,
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "10000".into(),
            "--fake-require-bundled-env".into(),
        ],
        ..Options::default()
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let models = status["proxy"]["models"].as_array().unwrap();
        let state = |name: &str| {
            models.iter().find(|m| m["name"] == name).unwrap()["availability"]["state"]
                .as_str()
                .unwrap()
                .to_string()
        };
        if state("Model-A") == "available" && state("Model-B") == "missing" {
            break;
        }
        if Instant::now() > deadline {
            panic!("startup check did not use the bundled Splash payload: {models:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn startup_checks_complete_despite_serving_request() {
    let cache = tempfile::tempdir().unwrap();
    std::fs::write(cache.path().join("owner_Model_A.ready"), b"ready\n").unwrap();
    let opts = Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "10000".into(),
            // Keep the serving instance non-idle while the startup checks run.
            "--fake-start-delay-ms".into(),
            "1000".into(),
        ],
        ..Options::default()
    };
    let server = TestServer::start(opts).await;
    // Start Model-A before the startup check loop gets going.
    let res = server.switch("Model-A").await;
    assert_eq!(res.status(), 200);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status: Value = server
            .client()
            .get(format!("{}/status?format=json", server.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let models = status["proxy"]["models"].as_array().unwrap();
        let state = |name: &str| {
            models.iter().find(|m| m["name"] == name).unwrap()["availability"]["state"]
                .as_str()
                .unwrap()
                .to_string()
        };
        if state("Model-A") == "available" && state("Model-B") == "missing" {
            assert!(status["proxy"]["downloads"].as_array().unwrap().is_empty());
            break;
        }
        if Instant::now() > deadline {
            panic!("startup check did not finish despite serving: {models:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn startup_check_failure_sets_error_state() {
    // Splash exits with a non-missing error during the offline check.
    let srv = TestServer::start(Options {
        models: json!([
            {"name": "Bad", "id": "owner/Bad", "args": ["--fake-fail-start"]}
        ]),
        default_model: Some("Bad".into()),
        ..Default::default()
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let model = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Bad")
            .unwrap();
        if model["availability"]["state"] == "failed" {
            assert!(
                model["availability"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("intentional startup failure")
            );
            break;
        }
        if Instant::now() > deadline {
            panic!("startup check did not report failure: {model:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn large_request_body_is_spooled_streamed_and_rewritten() {
    let srv = TestServer::start(Options {
        max_body_bytes: Some("4M".into()),
        ..Default::default()
    })
    .await;
    let pid = srv.child_pid();
    let content = "p".repeat(600 * 1024);
    let body = json!({
        "model": "A Alias",
        "messages": [{"role": "user", "content": content}],
        "pad": "q".repeat(300 * 1024),
        "fakeEcho": "spool-ok"
    });
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let value: Value = res.json().await.unwrap();
    assert_eq!(value["echo"], "spool-ok");
    assert!(
        value["servedModel"]
            .as_str()
            .is_some_and(|k| k.starts_with("model-a-")),
        "servedModel should be the stable key: {}",
        value["servedModel"]
    );
    assert_eq!(value["model"], "A Alias");
    assert_eq!(value["usage"]["prompt_tokens"], 100);
    assert!(
        spool_files_for_pid(pid).is_empty(),
        "request spool file was not cleaned up"
    );
}

#[tokio::test]
async fn large_body_over_limit_returns_413_and_cleans_spool() {
    let srv = TestServer::start(Options {
        max_body_bytes: Some("300K".into()),
        ..Default::default()
    })
    .await;
    let pid = srv.child_pid();
    let body = json!({
        "model": "a",
        "messages": [{"role": "user", "content": "x".repeat(400 * 1024)}]
    });
    let res = srv
        .client()
        .post(format!("{}/v1/chat/completions", srv.base))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 413);
    let value: Value = res.json().await.unwrap();
    assert_eq!(value["error"]["code"], "request_too_large");
    assert!(spool_files_for_pid(pid).is_empty());
}

#[tokio::test]
async fn large_response_is_streamed_with_rewrite_and_metrics() {
    let srv = TestServer::start(Options::default()).await;
    let res = srv
        .chat(
            "A Alias",
            json!({
                "fakeResponsePadBytes": 1_500_000,
                "fakeInputTokens": 12,
                "fakeOutputTokens": 3,
                "fakeCachedTokens": 2
            }),
        )
        .await;
    assert_eq!(res.status(), 200);
    assert!(
        res.headers().get("content-length").is_none(),
        "transformed response should be chunked without Content-Length"
    );
    let value: Value = res.json().await.unwrap();
    assert_eq!(value["model"], "A Alias");
    assert_eq!(value["pad"].as_str().unwrap().len(), 1_500_000);
    assert_eq!(value["usage"]["prompt_tokens"], 12);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let session = &status["proxy"]["stats"]["session"]["totals"];
        if session["requests"].as_u64().unwrap_or(0) >= 1 {
            assert_eq!(session["tokensIn"], 12.0);
            assert_eq!(session["tokensOut"], 3.0);
            let last = &status["proxy"]["stats"]["lastGeneration"];
            assert_eq!(last["tokensIn"], 12.0);
            assert_eq!(last["tokensOut"], 3.0);
            assert_eq!(last["cachedTokens"], 2.0);
            break;
        }
        if Instant::now() > deadline {
            panic!("metrics were not recorded: {status}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn shutdown_is_bounded_with_stalled_sse_and_cleans_up() {
    let mut srv = TestServer::start(Options {
        shutdown_grace_seconds: Some(0.2),
        ..Default::default()
    })
    .await;
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let first_body: Value = res.json().await.unwrap();
    let splash_pid = first_body["pid"].as_i64().unwrap() as i32;
    assert!(srv.state_file().exists());

    let res = srv
        .chat(
            "a",
            json!({"messages": [{"role": "user", "content": "x".repeat(64 * 1024)}], "stream": true, "fakeStreamStallMs": 10000}),
    )
    .await;
    assert_eq!(res.status(), 200);
    let mut stream = res.bytes_stream();
    use futures_util::StreamExt;
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!first.is_empty());

    let started = Instant::now();
    srv.signal_stop();
    let status = tokio::time::timeout(
        Duration::from_secs(6),
        srv.wait_exit(Duration::from_secs(6)),
    )
    .await
    .expect("freeside did not exit in time")
    .expect("missing exit status");
    assert!(status.success(), "unexpected exit status: {status}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took too long: {:?}",
        started.elapsed()
    );
    drop(stream);
    assert!(!srv.state_file().exists(), "state file must be removed");
    wait_process_dead(splash_pid).await;
}

#[tokio::test]
async fn shutdown_cancels_slow_start_and_queued_requests() {
    let opts = Options {
        models: json!([
            {"name": "Model-A", "id": "owner/Model-A", "aliases": ["a", "A Alias"]},
            {"name": "Model-B", "id": "owner/Model-B", "aliases": ["b"], "args": ["--fake-slow-start-ms", "60000"]}
        ]),
        shutdown_grace_seconds: Some(0.2),
        ..Default::default()
    };
    let mut srv = TestServer::start(opts).await;
    let base = srv.base.clone();
    let client = srv.client().clone();
    let first_request = tokio::spawn(async move {
        client
            .post(format!("{base}/v1/chat/completions"))
            .json(&json!({"model": "b", "messages": []}))
            .send()
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while !srv.state_file().exists() {
        if Instant::now() > deadline {
            panic!("slow model start did not begin");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state: Value = serde_json::from_slice(&std::fs::read(srv.state_file()).unwrap()).unwrap();
    let splash_pid = state["pid"].as_i64().unwrap() as i32;
    let base = srv.base.clone();
    let client = srv.client().clone();
    let second_request = tokio::spawn(async move {
        client
            .post(format!("{base}/v1/chat/completions"))
            .json(&json!({"model": "b", "messages": []}))
            .send()
            .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    srv.signal_stop();
    let first = tokio::time::timeout(Duration::from_secs(3), first_request)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.status(), 503);
    let value: Value = first.json().await.unwrap();
    assert_eq!(value["error"]["code"], "shutting_down");
    let second = tokio::time::timeout(Duration::from_secs(3), second_request)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(second.status(), 503);
    let value: Value = second.json().await.unwrap();
    assert_eq!(value["error"]["code"], "shutting_down");

    let status = tokio::time::timeout(
        Duration::from_secs(6),
        srv.wait_exit(Duration::from_secs(6)),
    )
    .await
    .expect("freeside did not exit in time")
    .expect("missing exit status");
    assert!(status.success(), "unexpected exit status: {status}");
    assert!(!srv.state_file().exists(), "state file must be removed");
    assert!(
        !process_alive(splash_pid),
        "slow-start Splash child still alive"
    );
}

#[tokio::test]
async fn startup_replaces_foreign_splash_with_mismatched_key() {
    let mut srv = TestServer::start(Options {
        foreign_splash: true,
        ..Default::default()
    })
    .await;
    let foreign_pid = srv.foreign.as_ref().unwrap().id() as i32;
    // Freeside must have terminated the foreign instance during startup.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let exited = srv.foreign.as_mut().unwrap().try_wait().unwrap().is_some();
        if exited {
            break;
        }
        if Instant::now() > deadline {
            panic!("foreign splash {foreign_pid} was not terminated at startup");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!process_alive(foreign_pid));

    // The server starts its own Splash instance with its own key.
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let log = std::fs::read_to_string(srv._dir.path().join("freeside.log")).unwrap();
    assert!(
        log.contains("cleanup.splash_key_mismatch"),
        "expected a key-mismatch log event, got: {log}"
    );
}

#[tokio::test]
async fn startup_leaves_unrecognized_port_owner_untouched() {
    let port = free_port();
    // A non-Splash process owns the configured Splash port. Freeside must not
    // kill it and must report a clear error instead of starting against it.
    let _listener = StdTcpListener::bind(("127.0.0.1", port)).unwrap();
    let srv = TestServer::start(Options {
        splash_port: Some(port),
        ..Default::default()
    })
    .await;
    let res = srv.chat("a", json!({})).await;
    assert_ne!(res.status(), 200);
    let log = std::fs::read_to_string(srv._dir.path().join("freeside.log")).unwrap();
    assert!(
        log.contains("cleanup.foreign_port_unrecognized"),
        "expected an unrecognized-port-owner log event, got: {log}"
    );
    // The foreign listener is still bound.
    assert!(StdTcpListener::bind(("127.0.0.1", port)).is_err());
}

#[tokio::test]
async fn normal_shutdown_removes_state_file_and_stops_splash() {
    let mut srv = TestServer::start(Options {
        shutdown_grace_seconds: Some(1.0),
        ..Default::default()
    })
    .await;
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let value: Value = res.json().await.unwrap();
    let splash_pid = value["pid"].as_i64().unwrap() as i32;
    assert!(srv.state_file().exists());

    let started = Instant::now();
    srv.signal_stop();
    let status = tokio::time::timeout(
        Duration::from_secs(5),
        srv.wait_exit(Duration::from_secs(5)),
    )
    .await
    .expect("freeside did not exit in time")
    .expect("missing exit status");
    assert!(status.success(), "unexpected exit status: {status}");
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(!srv.state_file().exists());
    wait_process_dead(splash_pid).await;
}

#[tokio::test]
async fn idle_shutdown_is_bounded_and_removes_state() {
    let mut srv = TestServer::start(Options {
        shutdown_grace_seconds: Some(0.5),
        ..Default::default()
    })
    .await;
    let started = Instant::now();
    srv.signal_stop();
    let status = tokio::time::timeout(
        Duration::from_secs(5),
        srv.wait_exit(Duration::from_secs(5)),
    )
    .await
    .expect("freeside did not exit in time")
    .expect("missing exit status");
    assert!(status.success(), "unexpected exit status: {status}");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!srv.state_file().exists());
}

#[tokio::test]
async fn second_instance_on_the_same_config_exits_without_touching_the_running_core() {
    let srv = TestServer::start(Options::default()).await;
    let (_helper_dir, helper_socket) = isolated_helper_socket();
    let output = Command::new(env!("CARGO_BIN_EXE_freeside"))
        .arg("--config")
        .arg(srv.config_path())
        .arg("serve")
        .env("FREESIDE_WIREGUARD_HELPER_SOCKET", helper_socket)
        .output()
        .expect("second freeside instance should run and exit");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("another Freeside instance is already running"),
        "unexpected stderr: {stderr}"
    );

    // The running instance is still healthy and serving.
    let health = srv
        .client()
        .get(format!("{}/health", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    let body: Value = health.json().await.unwrap();
    assert_eq!(body["proxy"], "freeside");
}

#[tokio::test]
async fn wireguard_peer_api_creates_rotates_shows_qr_and_removes_peers() {
    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": false,
            "endpoint": "freeside.example.com:51820",
            "listenPort": 51820,
            "serverAddress": "10.77.0.1/24",
            "presharedKey": true,
            "peers": []
        })),
        ..Default::default()
    })
    .await;

    let empty: Value = srv
        .client()
        .get(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["peers"].as_array().unwrap().len(), 0);
    assert_eq!(empty["endpoint"], "freeside.example.com:51820");

    let create_body = json!({"name": "iphone", "note": "Beispielgerät"});
    let missing_action = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .json(&create_body)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_action.status(), 403);
    let wrong_action = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "switch")
        .json(&create_body)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_action.status(), 403);

    let created = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&create_body)
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created: Value = created.json().await.unwrap();
    assert_eq!(created["peer"]["name"], "iphone");
    assert_eq!(created["peer"]["allowedIps"][0], "10.77.0.2/32");
    assert_eq!(created["peer"]["presharedKeySet"], true);
    assert_eq!(created["peer"]["hasStoredPrivateKey"], true);
    assert_eq!(created["peer"]["note"], "Beispielgerät");
    assert_eq!(created["profile"]["format"], "freeside-tunnel");
    assert_eq!(created["profile"]["version"], 1);
    assert_eq!(
        created["profile"]["server"]["endpoint"],
        "freeside.example.com:51820"
    );
    assert_eq!(
        created["profile"]["server"]["allowedIps"][0],
        "10.77.0.0/24"
    );
    assert_eq!(created["profile"]["peer"]["address"], "10.77.0.2/32");
    assert_eq!(created["profile"]["peer"]["mtu"], 1420);
    assert_eq!(created["profile"]["peer"]["keepalive"], 25);
    assert_eq!(
        created["profile"]["api"]["baseUrl"],
        "http://10.77.0.1:8080/v1"
    );
    let private_key = created["profile"]["peer"]["privateKey"]
        .as_str()
        .unwrap()
        .to_string();
    let public_key = created["peer"]["publicKey"].as_str().unwrap().to_string();
    let conf = created["conf"].as_str().unwrap().to_string();
    assert!(conf.contains("[Interface]"));
    assert!(conf.contains(&format!("PrivateKey = {private_key}")));
    assert!(conf.contains("[Peer]"));
    assert!(conf.contains(&format!(
        "PublicKey = {}",
        created["profile"]["server"]["publicKey"].as_str().unwrap()
    )));

    // The server-managed peer file keeps public/PSK data, never the private
    // key; config.json stays untouched by the server.
    let config_text = std::fs::read_to_string(srv.config_path()).unwrap();
    assert!(!config_text.contains(&public_key));
    assert!(!config_text.contains(&private_key));
    let peers_path = srv._dir.path().join("wireguard-peers.json");
    let peers_text = std::fs::read_to_string(&peers_path).unwrap();
    assert!(peers_text.contains(&public_key));
    assert!(!peers_text.contains(&private_key));
    let peers: Value = serde_json::from_str(&peers_text).unwrap();
    assert_eq!(peers["peers"][0]["name"], "iphone");
    assert!(peers["peers"][0].get("privateKey").is_none());
    assert!(peers["peers"][0].get("presharedKey").is_some());
    assert_eq!(
        std::fs::metadata(&peers_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let state_path = srv._dir.path().join("wireguard.json");
    assert!(std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777 == 0o600);
    assert!(
        std::fs::read_to_string(&state_path)
            .unwrap()
            .contains(&private_key)
    );

    let duplicate = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&create_body)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409);
    assert_eq!(
        duplicate.json::<Value>().await.unwrap()["error"]["code"],
        "peer_conflict"
    );

    let list = srv
        .client()
        .get(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 200);
    let list_text = list.text().await.unwrap();
    assert!(!list_text.contains(&private_key));
    assert!(!list_text.contains("\"presharedKey\""));
    let list: Value = serde_json::from_str(&list_text).unwrap();
    assert_eq!(list["peers"][0]["name"], "iphone");

    let qr_without_action = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers/iphone/qr", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(qr_without_action.status(), 403);
    let qr = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers/iphone/qr", srv.base))
        .header("x-freeside-action", "wireguard-peer-qr")
        .send()
        .await
        .unwrap();
    assert_eq!(qr.status(), 200);
    assert_eq!(qr.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(qr.headers().get("cache-control").unwrap(), "no-store");
    let png = qr.bytes().await.unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.len() > 500);

    let profile_without_action = srv
        .client()
        .post(format!(
            "{}/v1/proxy/wireguard/peers/iphone/profile",
            srv.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(profile_without_action.status(), 403);
    let profile = srv
        .client()
        .post(format!(
            "{}/v1/proxy/wireguard/peers/iphone/profile",
            srv.base
        ))
        .header("x-freeside-action", "wireguard-peer-profile")
        .send()
        .await
        .unwrap();
    assert_eq!(profile.status(), 200);
    let profile: Value = profile.json().await.unwrap();
    assert_eq!(profile["format"], "freeside-tunnel");
    assert_eq!(profile["peer"]["privateKey"], private_key);
    assert_eq!(profile["peer"]["address"], "10.77.0.2/32");

    let rotated = srv
        .client()
        .post(format!(
            "{}/v1/proxy/wireguard/peers/iphone/rotate",
            srv.base
        ))
        .header("x-freeside-action", "wireguard-peer-rotate")
        .send()
        .await
        .unwrap();
    assert_eq!(rotated.status(), 200);
    let rotated: Value = rotated.json().await.unwrap();
    assert_ne!(rotated["peer"]["publicKey"], public_key);
    assert_ne!(rotated["profile"]["peer"]["privateKey"], private_key);
    assert!(rotated["conf"].as_str().unwrap().contains("PrivateKey = "));
    let peers: Value =
        serde_json::from_str(&std::fs::read_to_string(&peers_path).unwrap()).unwrap();
    assert_eq!(peers["peers"][0]["publicKey"], rotated["peer"]["publicKey"]);

    let delete_without_action = srv
        .client()
        .delete(format!("{}/v1/proxy/wireguard/peers/iphone", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(delete_without_action.status(), 403);
    let deleted = srv
        .client()
        .delete(format!("{}/v1/proxy/wireguard/peers/iphone", srv.base))
        .header("x-freeside-action", "wireguard-peer-delete")
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);
    assert_eq!(deleted.json::<Value>().await.unwrap()["removed"], "iphone");
    let peers: Value =
        serde_json::from_str(&std::fs::read_to_string(&peers_path).unwrap()).unwrap();
    assert!(peers["peers"].as_array().unwrap().is_empty());
    let missing = srv
        .client()
        .delete(format!("{}/v1/proxy/wireguard/peers/iphone", srv.base))
        .header("x-freeside-action", "wireguard-peer-delete")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    assert_eq!(
        missing.json::<Value>().await.unwrap()["error"]["code"],
        "peer_not_found"
    );
}

#[tokio::test]
async fn wireguard_enrolment_is_never_exposed_on_the_wireguard_listener() {
    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": true,
            "allowedCidrs": ["127.0.0.0/8"],
            "endpoint": "freeside.example.com:51820",
            "peers": []
        })),
        ..Default::default()
    })
    .await;
    let wg = srv.wg_base.clone().unwrap();
    let list = srv
        .client()
        .get(format!("{wg}/v1/proxy/wireguard/peers"))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 200);
    let create = srv
        .client()
        .post(format!("{wg}/v1/proxy/wireguard/peers"))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&json!({"name": "iphone"}))
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), 403);
    assert!(
        create.json::<Value>().await.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("local listener")
    );

    // Local listener can still create; QR/rotate are local-only too.
    let local = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&json!({"name": "iphone"}))
        .send()
        .await
        .unwrap();
    assert_eq!(local.status(), 201);
    let remote_qr = srv
        .client()
        .post(format!("{wg}/v1/proxy/wireguard/peers/iphone/qr"))
        .header("x-freeside-action", "wireguard-peer-qr")
        .send()
        .await
        .unwrap();
    assert_eq!(remote_qr.status(), 403);
    let remote_rotate = srv
        .client()
        .post(format!("{wg}/v1/proxy/wireguard/peers/iphone/rotate"))
        .header("x-freeside-action", "wireguard-peer-rotate")
        .send()
        .await
        .unwrap();
    assert_eq!(remote_rotate.status(), 403);
    let remote_delete = srv
        .client()
        .delete(format!("{wg}/v1/proxy/wireguard/peers/iphone"))
        .header("x-freeside-action", "wireguard-peer-delete")
        .send()
        .await
        .unwrap();
    assert_eq!(remote_delete.status(), 403);
}

#[tokio::test]
async fn wireguard_config_direct_edit_validates_with_managed_peers() {
    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": false,
            "endpoint": "old.example.com:51820",
            "peers": []
        })),
        ..Default::default()
    })
    .await;
    let created = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&json!({"name": "iphone"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let peers_path = srv._dir.path().join("wireguard-peers.json");
    assert!(peers_path.is_file());

    let config: Value = srv
        .client()
        .get(format!("{}/v1/proxy/wireguard/config", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["serverAddress"], "10.77.0.1/24");

    // Host-level WireGuard settings are not writable through HTTP anymore.
    let update = json!({
        "enabled": false,
        "bind": "0.0.0.0",
        "port": 8099,
        "allowedCidrs": ["10.77.0.0/24"],
        "interface": "utun8",
        "listenPort": 51999,
        "serverAddress": "10.77.0.1/24",
        "endpoint": "new.example.com",
        "presharedKey": false,
        "wireguardAdminEnabled": true
    });
    for headers in [None, Some(("x-freeside-action", "wireguard-config"))] {
        let mut req = srv
            .client()
            .post(format!("{}/v1/proxy/wireguard/config", srv.base))
            .json(&update);
        if let Some((name, value)) = headers {
            req = req.header(name, value);
        }
        let response = req.send().await.unwrap();
        assert_eq!(response.status(), 404);
    }

    let config_path = srv.config_path();
    let config_arg = config_path.to_string_lossy().to_string();
    edit_config_file(&config_path, |root| {
        let wg = root.get_mut("wireguard").unwrap().as_object_mut().unwrap();
        wg.insert("enabled".into(), json!(false));
        wg.insert("bind".into(), json!("0.0.0.0"));
        wg.insert("port".into(), json!(8099));
        wg.insert("allowedCidrs".into(), json!(["10.77.0.0/24"]));
        wg.insert("interface".into(), json!("utun8"));
        wg.insert("listenPort".into(), json!(51999));
        wg.insert("serverAddress".into(), json!("10.77.0.1/24"));
        wg.insert("endpoint".into(), json!("new.example.com"));
        wg.insert("presharedKey".into(), json!(false));
        root.insert("wireguardAdmin".into(), json!({"enabled": true}));
    });

    let validated = run_freeside(&["--config", &config_arg, "config", "validate"], None);
    assert!(
        validated.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&validated.stderr)
    );

    let saved: Value = srv
        .client()
        .get(format!("{}/v1/proxy/wireguard/config", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["interface"], "utun8");
    assert_eq!(saved["listenPort"], 51999);
    assert_eq!(saved["allowedCidrs"][0], "10.77.0.0/24");
    assert_eq!(saved["effectiveEndpoint"], "new.example.com:51999");
    assert_eq!(saved["presharedKey"], false);
    assert_eq!(saved["wireguardAdminEnabled"], true);

    // config.json keeps the model config and was not rewritten with peers.
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(config["wireguard"]["peers"], json!([]));
    assert!(config["models"].as_array().is_some_and(|m| !m.is_empty()));

    // Changing the tunnel subnet would invalidate the managed peer; config
    // validation checks config.json together with wireguard-peers.json.
    edit_config_file(&config_path, |root| {
        root.get_mut("wireguard")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("serverAddress".into(), json!("10.88.0.1/24"));
    });
    let invalid = run_freeside(&["--config", &config_arg, "config", "validate"], None);
    assert!(!invalid.status.success());
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        stderr.contains("wireguard-peers.json"),
        "unexpected stderr: {stderr}"
    );
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(config["wireguard"]["serverAddress"], "10.88.0.1/24");
    // Peers remain intact in their managed file.
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&peers_path).unwrap()).unwrap()["peers"]
            [0]["name"],
        "iphone"
    );
}

#[tokio::test]
async fn legacy_config_peers_are_migrated_to_the_managed_peer_file() {
    // Generate a valid public key via a first temporary server.
    let seed = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": false,
            "endpoint": "freeside.example.com:51820",
            "peers": []
        })),
        ..Default::default()
    })
    .await;
    let created: Value = seed
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", seed.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&json!({"name": "legacy"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let public_key = created["peer"]["publicKey"].as_str().unwrap().to_string();

    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": false,
            "endpoint": "freeside.example.com:51820",
            "peers": [{
                "name": "legacy",
                "publicKey": public_key,
                "allowedIps": ["10.77.0.5/32"],
                "note": "from config.json"
            }]
        })),
        ..Default::default()
    })
    .await;
    let peers_path = srv._dir.path().join("wireguard-peers.json");
    assert!(peers_path.is_file());
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&peers_path).unwrap()).unwrap();
    assert_eq!(stored["peers"][0]["name"], "legacy");
    assert_eq!(
        std::fs::metadata(&peers_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let list: Value = srv
        .client()
        .get(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["peers"][0]["name"], "legacy");
    // config.json still contains the legacy entry (server never writes it),
    // but the managed file is authoritative and reload/validate use it.
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(srv.config_path()).unwrap()).unwrap();
    assert_eq!(config["wireguard"]["peers"][0]["name"], "legacy");
}

#[tokio::test]
async fn wireguard_status_and_doctor_read_only_probe() {
    let tools = tempfile::tempdir().unwrap();
    let dump_path = tools.path().join("dump.txt");
    std::fs::write(&dump_path, "").unwrap();
    let wg_script = tools.path().join("wg");
    std::fs::write(
        &wg_script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'wireguard-tools v1.0.20210914'; exit 0; fi\ncat '{}'\n",
            dump_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wg_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wireguard_go = tools.path().join("wireguard-go");
    std::fs::write(&wireguard_go, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&wireguard_go, std::fs::Permissions::from_mode(0o755)).unwrap();

    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": false,
            "endpoint": "freeside.example.com:51820",
            "peers": []
        })),
        wireguard_admin: Some(json!({
            "enabled": true
        })),
        tools_dir: Some(tools.path().to_path_buf()),
        ..Default::default()
    })
    .await;

    let initial: Value = srv
        .client()
        .get(format!("{}/wireguard/status", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["status"], "ok");
    assert_eq!(initial["available"], true);
    assert_eq!(initial["running"], false);
    assert_eq!(initial["interface"], "utun7");
    assert_eq!(initial["listenPort"], 51820);

    let created = srv
        .client()
        .post(format!("{}/v1/proxy/wireguard/peers", srv.base))
        .header("x-freeside-action", "wireguard-peer-create")
        .json(&json!({"name": "iphone"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let public_key = created["peer"]["publicKey"].as_str().unwrap();
    let secret_private = "wg-server-private-must-not-leak";
    let secret_psk = "wg-preshared-must-not-leak";
    std::fs::write(
        &dump_path,
        format!(
            "utun7\t{secret_private}\tserver-public-key\t51820\toff\n\
             utun7\t{public_key}\t{secret_psk}\t203.0.113.9:51820\t10.77.0.2/32\t1700000100\t4096\t8192\t25\n"
        ),
    )
    .unwrap();
    let status = srv
        .client()
        .get(format!("{}/wireguard/status", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);
    let status_text = status.text().await.unwrap();
    assert!(!status_text.contains(secret_private));
    assert!(!status_text.contains(secret_psk));
    assert!(!status_text.contains("privateKey"));
    let status: Value = serde_json::from_str(&status_text).unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["interfaces"][0]["name"], "utun7");
    assert_eq!(status["peers"][0]["name"], "iphone");
    assert_eq!(
        status["peers"][0]["runtime"]["endpoint"],
        "203.0.113.9:51820"
    );
    assert_eq!(status["peers"][0]["runtime"]["latestHandshake"], 1700000100);
    assert_eq!(status["peers"][0]["runtime"]["transferRx"], 4096);
    assert_eq!(status["peers"][0]["runtime"]["transferTx"], 8192);
    assert_eq!(status["peers"][0]["runtime"]["presharedKeySet"], true);

    // doctor probes wg and wireguard-go; Splash is intentionally missing here,
    // so only inspect the WireGuard checks (the command may exit non-zero).
    let config_path = tools.path().join("doctor-config.json");
    let free = free_port();
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&json!({
            "listen": {"port": free},
            "splash": {
                "command": "missing-splash",
                "port": 1,
                "logFile": null,
                "stateFile": tools.path().join("state.json")
            },
            "models": [{"name": "A", "id": "owner/A"}],
            "wireguard": {"enabled": false, "endpoint": "freeside.example.com:51820"},
            "wireguardAdmin": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();
    let (_helper_dir, helper_socket) = isolated_helper_socket();
    let output = Command::new(env!("CARGO_BIN_EXE_freeside"))
        .arg("--config")
        .arg(&config_path)
        .args(["doctor", "--format", "json"])
        .env("FREESIDE_TOOLS_DIR", tools.path())
        .env("FREESIDE_WIREGUARD_HELPER_SOCKET", helper_socket)
        .output()
        .unwrap();
    let doctor: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON output");
    let checks = doctor["checks"].as_array().unwrap();
    let check = |name: &str| {
        checks
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("missing check {name}: {checks:?}"))
    };
    assert_eq!(check("wireguard-wg")["ok"], true);
    assert!(
        check("wireguard-wg")["detail"]
            .as_str()
            .unwrap()
            .contains("wireguard-tools")
    );
    assert_eq!(check("wireguard-go")["ok"], true);
    assert!(
        check("wireguard-helper")["detail"]
            .as_str()
            .unwrap()
            .contains("WireGuard helper")
    );
    assert_eq!(doctor["wireguardAdmin"]["enabled"], true);
    assert!(
        checks.iter().all(|c| c["name"] != "splash-api-key"),
        "removed splash-api-key check must not appear: {checks:?}"
    );
    assert!(doctor["splash"].get("apiKeySet").is_none());
}

#[tokio::test]
async fn doctor_does_not_create_log_directory_when_log_file_is_null() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&json!({
            "listen": {"port": free_port()},
            "splash": {
                "command": "missing-splash",
                "port": 1,
                "logFile": null,
                "stateFile": dir.path().join("state.json")
            },
            "models": [{"name": "A", "id": "owner/A"}],
            "wireguard": {"enabled": false}
        }))
        .unwrap(),
    )
    .unwrap();
    let (_helper_dir, helper_socket) = isolated_helper_socket();
    let output = Command::new(env!("CARGO_BIN_EXE_freeside"))
        .arg("--config")
        .arg(&config_path)
        .args(["doctor", "--format", "json"])
        .env("HOME", home.path())
        .env("FREESIDE_WIREGUARD_HELPER_SOCKET", helper_socket)
        .output()
        .unwrap();
    let doctor: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON output");
    let checks = doctor["checks"].as_array().unwrap();
    assert!(
        checks.iter().all(|c| c["name"] != "log-directory"),
        "log directory check must not appear when logging is disabled: {checks:?}"
    );
    let log_dir = home.path().join("Library/Logs/Freeside");
    assert!(!log_dir.exists(), "log directory must not be created");
    assert!(
        !log_dir.join("freeside.log").exists(),
        "log file must not be created"
    );
}

#[tokio::test]
async fn doctor_recommends_valid_deps_install_command_when_splash_missing() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&json!({
            "listen": {"port": free_port()},
            "splash": {
                "command": "missing-splash",
                "port": 1,
                "logFile": null,
                "stateFile": dir.path().join("state.json")
            },
            "dependencies": {
                "splashDir": dir.path().join("missing-splash-payloads")
            },
            "models": [{"name": "A", "id": "owner/A"}],
            "wireguard": {"enabled": false}
        }))
        .unwrap(),
    )
    .unwrap();
    let (_helper_dir, helper_socket) = isolated_helper_socket();
    let output = Command::new(env!("CARGO_BIN_EXE_freeside"))
        .arg("--config")
        .arg(&config_path)
        .args(["doctor", "--format", "json"])
        .env("HOME", home.path())
        .env("FREESIDE_WIREGUARD_HELPER_SOCKET", helper_socket)
        .output()
        .unwrap();
    let doctor: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON output");
    let checks = doctor["checks"].as_array().unwrap();
    let splash_version = checks
        .iter()
        .find(|c| c["name"] == "splash-version")
        .expect("splash-version check");
    let detail = splash_version["detail"].as_str().unwrap();
    assert!(
        detail.contains("`freeside deps install`"),
        "unexpected doctor detail: {detail}"
    );
    assert!(
        !detail.contains("deps install splash"),
        "doctor must not recommend an archive named splash: {detail}"
    );
}

#[tokio::test]
async fn model_catalog_add_rename_remove_and_weights_confirmation() {
    let srv = TestServer::start(Options::default()).await;

    // models.json is created from the legacy config on first start.
    let catalog_path = srv._dir.path().join("models.json");
    assert!(catalog_path.is_file(), "models.json should be created");
    let cfg_raw: Value =
        serde_json::from_slice(&std::fs::read(srv.config_path()).unwrap()).unwrap();
    assert!(
        cfg_raw.get("models").is_some(),
        "legacy config is left untouched for the operator"
    );

    let catalog: Value = srv
        .client()
        .get(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let models = catalog["models"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    let key_a = models[0]["key"].as_str().unwrap().to_string();
    assert!(key_a.starts_with("model-a-"));

    // Add a new model.
    let added: Value = srv
        .client()
        .post(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({
            "id": "owner/Model-C",
            "name": "Model-C",
            "aliases": ["c"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key_c = added["key"].as_str().unwrap().to_string();
    assert!(key_c.starts_with("model-c-"));
    assert!(key_c != key_a);

    // Rename keeps the stable key.
    let renamed: Value = srv
        .client()
        .patch(format!("{}/v1/admin/models/{key_c}", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({"name": "Model-C Renamed"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed["name"], "Model-C Renamed");
    assert_eq!(renamed["key"], key_c);
    let models: Value = srv
        .client()
        .get(format!("{}/v1/models", srv.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "Model-C Renamed" && m["modelKey"] == key_c)
    );

    // Wait for the background availability check of the new model to finish
    // before removing it (preparation jobs block removal).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let state = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Model-C Renamed")
            .and_then(|m| m["availability"]["state"].as_str())
            .unwrap_or("missing");
        if matches!(state, "available" | "missing" | "failed") {
            break;
        }
        if Instant::now() > deadline {
            panic!("availability check did not finish: {state}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Removing the default model requires an explicit new default.
    let res = srv
        .client()
        .delete(format!("{}/v1/admin/models/{key_a}", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 409);

    // Removing a non-default model keeps the weights and leaves a tombstone.
    let res = srv
        .client()
        .delete(format!("{}/v1/admin/models/{key_c}", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let catalog: Value = srv
        .client()
        .get(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(catalog["models"].as_array().unwrap().len(), 2);
    assert!(
        catalog["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["key"] == key_c)
    );

    // Deleting weights requires the explicit key confirmation.
    let res = srv
        .client()
        .delete(format!("{}/v1/admin/models/{key_c}/weights", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({"confirm": "wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);

    // The model must be removed first; delete-weights for an active model is
    // rejected (it is not a removed catalog slot).
    let res = srv
        .client()
        .delete(format!("{}/v1/admin/models/{key_a}/weights", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({"confirm": key_a}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 409);

    // Logs carry the stable modelKey.
    let res = srv.chat("a", json!({})).await;
    assert_eq!(res.status(), 200);
    let log = std::fs::read_to_string(srv._dir.path().join("freeside.log")).unwrap();
    let start = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["event"] == "model.start")
        .expect("model.start log");
    assert_eq!(start["modelKey"], key_a);
}

#[tokio::test]
async fn management_api_requires_bearer_and_removes_legacy_routes() {
    let srv = TestServer::start(Options::default()).await;

    let missing = srv
        .client()
        .get(format!("{}/v1/admin/models", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    let wrong = srv
        .client()
        .get(format!("{}/v1/admin/models", srv.base))
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let valid = srv
        .admin(reqwest::Method::GET, "/v1/admin/models")
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), 200);
    let catalog: Value = valid.json().await.unwrap();
    let key = catalog["models"][1]["key"].as_str().unwrap();
    let single = srv
        .admin(reqwest::Method::GET, &format!("/v1/admin/models/{key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(single.status(), 200);
    let default = srv
        .admin(
            reqwest::Method::PUT,
            &format!("/v1/admin/models/{key}/default"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(default.status(), 200);

    for (method, path) in [
        (reqwest::Method::GET, "/v1/proxy/models"),
        (reqwest::Method::POST, "/v1/proxy/download"),
        (reqwest::Method::POST, "/v1/proxy/switch"),
    ] {
        let response = srv
            .client()
            .request(method, format!("{}{path}", srv.base))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            404,
            "legacy route {path} must be removed"
        );
    }
    // The OpenAI-compatible inference catalog remains public and unchanged.
    let inference = srv
        .client()
        .get(format!("{}/v1/models", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(inference.status(), 200);

    let log = std::fs::read_to_string(srv._dir.path().join("freeside.log")).unwrap();
    assert!(
        !log.contains(&srv.management_token),
        "token must not be logged"
    );
}

#[tokio::test]
async fn wireguard_management_mutation_uses_bearer_auth() {
    let srv = TestServer::start(Options {
        wireguard: Some(json!({
            "enabled": true,
            "allowedCidrs": ["127.0.0.0/8"]
        })),
        ..Default::default()
    })
    .await;
    let wg = srv.wg_base.clone().unwrap();

    let missing = srv
        .client()
        .get(format!("{wg}/v1/admin/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    let catalog = srv
        .admin_on(&wg, reqwest::Method::GET, "/v1/admin/models")
        .send()
        .await
        .unwrap();
    assert_eq!(catalog.status(), 200);

    let added = srv
        .admin_on(&wg, reqwest::Method::POST, "/v1/admin/models")
        .json(&json!({"id": "owner/Remote-C", "name": "Remote-C"}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 201);
}

#[tokio::test]
async fn management_listener_does_not_expose_inference() {
    let srv = TestServer::start(Options {
        management: Some(json!({"bind": "127.0.0.1"})),
        ..Default::default()
    })
    .await;
    let management = srv.management_base.clone().unwrap();

    let catalog = srv
        .admin_on(&management, reqwest::Method::GET, "/v1/admin/models")
        .send()
        .await
        .unwrap();
    assert_eq!(catalog.status(), 200);
    let missing = srv
        .client()
        .get(format!("{management}/v1/admin/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);

    for path in ["/health", "/v1/models", "/status"] {
        let response = srv
            .client()
            .get(format!("{management}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404, "management listener exposed {path}");
    }
    let local_inference = srv
        .client()
        .get(format!("{}/v1/models", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(local_inference.status(), 200);
}

#[tokio::test]
async fn cli_models_list_uses_authenticated_management_api() {
    let srv = TestServer::start(Options::default()).await;
    let output = Command::new(env!("CARGO_BIN_EXE_freeside"))
        .arg("--config")
        .arg(srv.config_path())
        .args(["models", "list"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "CLI models list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Model-A"),
        "unexpected CLI output: {stdout}"
    );
}

#[tokio::test]
async fn model_presets_and_typed_add_validation() {
    let srv = TestServer::start(Options::default()).await;
    let presets = srv
        .client()
        .get(format!("{}/v1/admin/models/presets", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(presets.status(), 200);
    let presets: Value = presets.json().await.unwrap();
    assert!(presets["models"].as_array().unwrap().len() >= 2);
    let preset_id = presets["models"][0]["id"].as_str().unwrap();

    let added = srv
        .client()
        .post(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({"preset": preset_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 201);
    let added: Value = added.json().await.unwrap();
    assert_eq!(added["id"], preset_id);

    for body in [
        json!({"id": "owner/Legacy", "args": ["--unknown"]}),
        json!({"id": "owner/Legacy", "env": {"TOKEN": "secret"}}),
        json!({"id": "owner/Unknown", "unknown": true}),
        json!({"id": "owner/Invalid", "generationDefaults": {"temperature": 3.0}}),
    ] {
        let response = srv
            .client()
            .post(format!("{}/v1/admin/models", srv.base))
            .bearer_auth(&srv.management_token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "body {body} was accepted");
    }
}

#[tokio::test]
async fn lora_availability_and_existing_adapter_download() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = dir.path().join("adapter.safetensors");
    std::fs::write(&adapter, b"adapter").unwrap();
    let srv = TestServer::start(Options::default()).await;
    let added = srv
        .client()
        .post(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({
            "id": "owner/WithLora",
            "name": "WithLora",
            "lora": {"id": "owner/adapter", "path": adapter}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 201);
    let added: Value = added.json().await.unwrap();
    let key = added["key"].as_str().unwrap();

    let availability = srv
        .client()
        .get(format!("{}/v1/admin/models/{key}/lora", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(availability.status(), 200);
    let availability: Value = availability.json().await.unwrap();
    assert_eq!(availability["available"], true);

    let download = srv
        .client()
        .post(format!("{}/v1/admin/models/{key}/lora/download", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 202);
    let download: Value = download.json().await.unwrap();
    assert_eq!(download["available"], true);
}

#[tokio::test]
async fn add_model_during_prep_gets_deferred_check() {
    let cache = tempfile::tempdir().unwrap();
    let srv = TestServer::start(Options {
        default_args: vec![
            "--fake-cache-dir".into(),
            cache.path().to_string_lossy().into_owned(),
            "--fake-download-delay-ms".into(),
            "500".into(),
        ],
        ..Default::default()
    })
    .await;
    wait_for_availability(&srv, "Model-A", "missing").await;
    let started = srv
        .client()
        .post(format!("{}/v1/admin/models/Model-A/download", srv.base))
        .bearer_auth(&srv.management_token)
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), 202);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let state = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["name"] == "Model-A")
            .unwrap()["availability"]["state"]
            .as_str()
            .unwrap();
        if state == "downloading" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "model A did not start downloading"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let added = srv
        .client()
        .post(format!("{}/v1/admin/models", srv.base))
        .bearer_auth(&srv.management_token)
        .json(&json!({"id": "owner/Model-C", "name": "Model-C"}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), 201);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status: Value = srv
            .client()
            .get(format!("{}/status?format=json", srv.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let state = status["proxy"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["name"] == "Model-C")
            .unwrap()["availability"]["state"]
            .as_str()
            .unwrap();
        if matches!(state, "available" | "missing" | "failed") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deferred check for Model-C did not finish: {state}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
