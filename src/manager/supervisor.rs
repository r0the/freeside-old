use super::Manager;
use super::state::{ModelHistoryEntry, ModelRef, ServeFailure, Serving, SplashLogLine};
use super::status::observe_splash_line;
use crate::config::is_valid_splash_alias_name;
use crate::logger::Logger;
use crate::splash_output::{self, OutputDiagnosticsHandle, line_indicates_missing_model};
use crate::stats::now_iso;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;

const SPLASH_LOG_MAX_LINES: usize = 100_000;

pub(super) enum StartFailure {
    Shutdown,
    Message(String),
}

/// Reconstructs an identity for a removed slot without resolving its display
/// name again. The tombstone is the historical source for key, name and id.
pub(super) fn removed_model_ref(cfg: &crate::config::Config, slot: usize) -> Option<ModelRef> {
    cfg.catalog
        .removed_info(slot)
        .map(|(key, name, upstream_id)| ModelRef {
            slot,
            key,
            name,
            upstream_id,
        })
}

fn is_lora_arg(arg: &str) -> bool {
    ["--lora", "--lora-id", "--lora-revision", "--lora-path"]
        .iter()
        .any(|flag| {
            arg == *flag
                || arg
                    .strip_prefix(*flag)
                    .is_some_and(|rest| rest.starts_with('='))
        })
}

/// Removes only known LoRA flags, including their values, while preserving
/// unknown legacy arguments verbatim. Typed LoRA configuration is authoritative
/// and therefore must not be appended alongside a legacy `--lora` flag.
fn without_lora_args(args: &[String]) -> Vec<String> {
    let mut result = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if is_lora_arg(arg) {
            let inline_value = arg.contains('=');
            let has_separate_value = args
                .get(index + 1)
                .is_some_and(|value| !value.starts_with("--"));
            index += if !inline_value && has_separate_value {
                2
            } else {
                1
            };
        } else {
            result.push(arg.clone());
            index += 1;
        }
    }
    result
}

/// Validates legacy process fields before a real Splash process is spawned.
/// The fake Splash test double is the only exception because its integration
/// tests intentionally use `--fake-*` switches and values.
pub(super) fn validate_model_process_fields(
    cfg: &crate::config::Config,
    model: &crate::config::Model,
) -> Result<(), String> {
    let fake_splash = cfg.splash.command.contains("fake_splash");
    if fake_splash {
        return Ok(());
    }
    if let Some(arg) = without_lora_args(&model.args).first() {
        return Err(format!(
            "legacy model argument '{arg}' is not allowlisted; use typed model parameters"
        ));
    }
    if !model.env.is_empty() {
        return Err(
            "legacy model env is not accepted; use server-side splash.env or secret references"
                .into(),
        );
    }
    Ok(())
}

/// Builds the common Splash model arguments. Existing default/model args are
/// retained, except that known LoRA flags are normalized when typed `lora` is
/// present. A local path uses `--lora-path`; remote adapters use `--lora-id`
/// and, when configured, `--lora-revision`.
pub(super) fn splash_model_args(
    default_args: &[String],
    model: &crate::config::Model,
) -> Vec<String> {
    let mut existing = Vec::with_capacity(default_args.len() + model.args.len());
    existing.extend(default_args.iter().cloned());
    existing.extend(model.args.iter().cloned());
    let Some(lora) = model.lora.as_ref() else {
        return existing;
    };

    let mut args = without_lora_args(&existing);
    if let Some(path) = lora.path.as_ref() {
        args.push("--lora-path".into());
        args.push(path.to_string_lossy().into_owned());
    } else {
        args.push("--lora-id".into());
        args.push(lora.id.clone());
        if let Some(revision) = lora.revision.as_ref() {
            args.push("--lora-revision".into());
            args.push(revision.clone());
        }
    }
    args
}

impl Manager {
    pub(super) async fn cleanup_stale(&self) {
        enum StaleCheck {
            Nothing,
            NotOurs {
                pid: i64,
            },
            Orphan {
                pid: i32,
                port: u16,
                pgid: Option<i32>,
            },
        }
        let sf = self.cfg.splash.state_file.clone();
        let port_number = self.cfg.splash.port;
        let check_path = sf.clone();
        let outcome = tokio::task::spawn_blocking(move || -> StaleCheck {
            let Ok(raw) = fs::read_to_string(&check_path) else {
                return StaleCheck::Nothing;
            };
            let Ok(info) = serde_json::from_str::<Value>(&raw) else {
                let _ = fs::remove_file(&check_path);
                return StaleCheck::Nothing;
            };
            let pid = info.get("pid").and_then(|v| v.as_i64()).unwrap_or(-1);
            if pid <= 1 || !is_alive(pid as i32) {
                let _ = fs::remove_file(&check_path);
                return StaleCheck::Nothing;
            }
            let cmd = process_command_line(pid as i32).unwrap_or_default();
            let port = port_number.to_string();
            let looks_ours = cmd.to_lowercase().contains("splash")
                && cmd.split_whitespace().any(|w| w == "serve")
                && (cmd.contains(&format!("--port {port}"))
                    || cmd.contains(&format!("--port={port}")));
            if !looks_ours {
                let _ = fs::remove_file(&check_path);
                return StaleCheck::NotOurs { pid };
            }
            let pgid = process_group_id(pid as i32);
            StaleCheck::Orphan {
                pid: pid as i32,
                port: port_number,
                pgid,
            }
        })
        .await
        .unwrap_or(StaleCheck::Nothing);
        match outcome {
            StaleCheck::Nothing => (),
            StaleCheck::NotOurs { pid } => {
                self.logger.warn(
                    "cleanup.orphan_skipped",
                    &format!("State file references PID {pid}, but it is not our Splash instance; leaving it untouched"),
                    Map::new(),
                );
            }
            StaleCheck::Orphan { pid, port, pgid } => {
                self.logger.warn(
                    "cleanup.orphan",
                    &format!(
                        "found orphaned Splash instance (PID {pid}, port {port}); terminating it"
                    ),
                    Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                );
                terminate_pid_tree(pid, pgid).await;
                let _ = tokio::fs::remove_file(&sf).await;
            }
        }
    }

    /// Terminates an old or foreign Splash instance that is listening on the
    /// configured Splash port. A previous Freeside process generates a new
    /// internal API key on every start, so a Splash instance left behind by an
    /// earlier process always rejects our key with `401 authentication_error`.
    /// Starting our own child against such an instance can never work, so the
    /// foreign instance is terminated and the port is freed instead.
    ///
    /// Processes that are not recognizable as Splash are never killed; the
    /// caller gets an error message instead.
    pub(super) async fn cleanup_foreign_splash(&self) -> Result<(), String> {
        let port = self.cfg.splash.port;
        let pids = listener_pids(port).await;
        if pids.is_empty() {
            return Ok(());
        }
        let own_serving = self.serving_pid.load(Ordering::Acquire);
        let own_prep = self.prep_pid.load(Ordering::Acquire);
        let child_pid = {
            let guard = self.child.lock().await;
            guard
                .as_ref()
                .and_then(|child| child.id())
                .map(|pid| pid as i32)
                .unwrap_or(0)
        };
        for pid in pids {
            // Our own child or preparation process is managed by the normal
            // lifecycle (stop_current/terminate_process_group).
            if pid == own_serving || pid == own_prep || pid == child_pid {
                continue;
            }
            let (command, pgid) = tokio::task::spawn_blocking(move || {
                (process_command_line(pid), process_group_id(pid))
            })
            .await
            .unwrap_or((None, None));
            if !looks_like_splash_command(command.as_deref().unwrap_or_default()) {
                let message = format!(
                    "Splash port {port} is already in use by PID {pid}, but that process is not a recognized Splash instance; it was left untouched"
                );
                self.logger.warn(
                    "cleanup.foreign_port_unrecognized",
                    &message,
                    Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                );
                return Err(message);
            }
            let probe = self.probe_splash_key(port).await;
            match probe {
                SplashKeyProbe::Mismatch => {
                    self.logger.warn(
                        "cleanup.splash_key_mismatch",
                        &format!(
                            "Splash on port {port} (PID {pid}) rejected Freeside's internal API key with 401 authentication_error; terminating the foreign instance"
                        ),
                        Logger::with_fields(vec![
                            ("pid", json!(pid)),
                            ("port", json!(port)),
                            ("keyMismatch", json!(true)),
                        ]),
                    );
                }
                SplashKeyProbe::Responded(status) => {
                    self.logger.warn(
                        "cleanup.foreign_splash",
                        &format!(
                            "found foreign Splash instance on port {port} (PID {pid}, /ready status {status}); terminating it"
                        ),
                        Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                    );
                }
                SplashKeyProbe::Unreachable => {
                    // The port may have been released between the listener
                    // check and the probe.
                    if listener_pids(port).await.is_empty() {
                        continue;
                    }
                    self.logger.warn(
                        "cleanup.foreign_splash",
                        &format!(
                            "found foreign Splash instance on port {port} (PID {pid}); terminating it"
                        ),
                        Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                    );
                }
            }
            let dead = terminate_pid_tree(pid, pgid).await;
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && !listener_pids(port).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !listener_pids(port).await.is_empty() {
                let message =
                    format!("could not free Splash port {port} after terminating PID {pid}");
                self.logger.error(
                    "cleanup.foreign_port_stuck",
                    &message,
                    Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                );
                return Err(message);
            }
            if !dead {
                self.logger.warn(
                    "cleanup.foreign_splash_still_alive",
                    &format!("PID {pid} is still alive after termination signals"),
                    Logger::with_fields(vec![("pid", json!(pid)), ("port", json!(port))]),
                );
            }
        }
        Ok(())
    }

    /// Probes `/ready` on the Splash port with Freeside's internal API key so a
    /// key mismatch of a foreign instance is distinguishable from a compatible
    /// one.
    async fn probe_splash_key(&self, port: u16) -> SplashKeyProbe {
        let url = format!("http://127.0.0.1:{port}/ready");
        let request = self
            .client
            .get(url)
            .timeout(Duration::from_millis(500))
            .bearer_auth(&self.cfg.splash.api_key);
        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                if status == 401 {
                    SplashKeyProbe::Mismatch
                } else {
                    SplashKeyProbe::Responded(status)
                }
            }
            Err(_) => SplashKeyProbe::Unreachable,
        }
    }

    pub(super) async fn stop_current(&self) {
        let child_opt = self.child.lock().await.take();
        self.serving_pid.store(0, Ordering::Release);
        {
            let mut inner = self.inner.lock().await;
            inner.begin_stopping();
        }
        let Some(mut child) = child_opt else {
            let mut inner = self.inner.lock().await;
            inner.mark_stopped();
            return;
        };
        let pid = child.id();
        if let Some(pid) = pid {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
        }
        let timeout = Duration::from_millis(self.cfg.splash.shutdown_timeout_ms);
        let exited = tokio::time::timeout(timeout, child.wait()).await.is_ok();
        if !exited {
            if let Some(pid) = pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        {
            let mut inner = self.inner.lock().await;
            inner.mark_stopped();
        }
        let _ = tokio::fs::remove_file(&self.cfg.splash.state_file).await;
        self.logger.info("model.stop", "Splash instance stopped");
    }

    pub(super) async fn start_model(
        self: &Arc<Self>,
        model_key: usize,
    ) -> Result<(), StartFailure> {
        if self.shutdown_phase().is_shutting_down() {
            return Err(StartFailure::Shutdown);
        }
        let Some(model) = self.cfg.model(model_key) else {
            return Err(StartFailure::Message(format!(
                "Model slot {model_key} is no longer configured"
            )));
        };
        let model_ref = ModelRef::from_model(&model);
        if let Err(message) = validate_model_process_fields(&self.cfg, &model) {
            return Err(StartFailure::Message(message));
        }
        let mut args: Vec<String> = vec![
            "serve".into(),
            "--offline".into(),
            "--model".into(),
            model.id.clone(),
            "--port".into(),
            self.cfg.splash.port.to_string(),
        ];
        // The stable catalog key is the single Splash-facing model name.
        // Client names/aliases are resolved and rewritten by Freeside.
        debug_assert!(is_valid_splash_alias_name(&model.key));
        args.push("--served-model-name".into());
        args.push(model.key.clone());
        args.extend(splash_model_args(&self.cfg.splash.default_args, &model));

        // A bundled Splash payload is started through its own interpreter
        // and needs its environment; a system installation is spawned
        // directly.
        let splash_command = super::resolved_splash_command(self.cfg.clone()).await;
        let mut cmd = super::splash_process_command(&self.cfg, splash_command.as_ref(), &args);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.envs(&self.cfg.splash.env);
        cmd.envs(&model.env);
        cmd.env("SPLASH_API_KEY", &self.cfg.splash.api_key);
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }

        let (instance_id, started, started_at) = {
            let mut inner = self.inner.lock().await;
            if inner.lifecycle.is_shutting_down() || self.shutdown_phase().is_shutting_down() {
                return Err(StartFailure::Shutdown);
            }
            inner.remember_model_ref(model_ref.clone());
            inner.begin_serving(model_key, &model.name, &model.id)
        };
        // A foreign Splash instance left behind by an earlier Freeside process
        // (or started manually) would reject Freeside's per-process internal
        // API key. Free the port before spawning our own child.
        if let Err(message) = self.cleanup_foreign_splash().await {
            if self.shutdown_phase().is_shutting_down() {
                return Err(StartFailure::Shutdown);
            }
            let elapsed = started.elapsed().as_millis() as u64;
            {
                let mut inner = self.inner.lock().await;
                inner.mark_start_failed(
                    model_key,
                    &model_ref.key,
                    &model_ref.name,
                    &model_ref.upstream_id,
                    &message,
                    elapsed,
                    &started_at,
                    false,
                );
            }
            self.log_start_failure(&model_ref, &message, elapsed, false);
            return Err(StartFailure::Message(message));
        }
        let spawned = tokio::task::spawn_blocking(move || cmd.spawn())
            .await
            .map_err(std::io::Error::other)
            .and_then(|result| result);
        let mut child_guard = self.child.lock().await;
        let mut inner = self.inner.lock().await;
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let msg = format!("Splash could not be started: {e}");
                let elapsed = started.elapsed().as_millis() as u64;
                let missing = inner.mark_start_failed(
                    model_key,
                    &model_ref.key,
                    &model_ref.name,
                    &model_ref.upstream_id,
                    &msg,
                    elapsed,
                    &started_at,
                    false,
                );
                drop(inner);
                drop(child_guard);
                self.log_start_failure(&model_ref, &msg, elapsed, missing);
                return Err(StartFailure::Message(msg));
            }
        };
        let pid = child.id();
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        inner.set_starting_pid(pid);
        if let Some(pid) = pid {
            self.serving_pid.store(pid as i32, Ordering::Release);
        }
        *child_guard = Some(child);
        let shutting_down =
            inner.lifecycle.is_shutting_down() || self.shutdown_phase().is_shutting_down();
        drop(inner);
        drop(child_guard);
        if let Some(pid) = pid {
            self.write_state_file(pid, &model.name, &model.id).await;
        }
        if shutting_down {
            return Err(self.abort_start_for_shutdown().await);
        }
        self.logger.event(
            "info",
            "model.start",
            &format!("Starting Splash for model {}", model.name),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                ("upstreamModel", json!(model.id)),
            ]),
        );
        let diagnostics =
            splash_output::new_diagnostics_handle(format!("start:{}", model.name), Instant::now());
        let record_dirs = super::splash_record_dirs(self.cfg.clone(), splash_command.clone()).await;
        if let Some(stdout) = stdout_pipe.take() {
            self.spawn_log_reader(stdout, false, diagnostics.clone());
        }
        if let Some(stderr) = stderr_pipe.take() {
            self.spawn_log_reader(stderr, true, diagnostics.clone());
        }

        let deadline = Instant::now() + Duration::from_millis(self.cfg.splash.start_timeout_ms);
        let mut shutdown_rx = self.subscribe_shutdown();
        let mut structured_missing = false;
        loop {
            if self.shutdown_phase().is_shutting_down() {
                return Err(self.abort_start_for_shutdown().await);
            }
            let serve_record = match pid {
                Some(pid) => {
                    splash_output::read_serve_record_in_dirs_async(
                        &record_dirs,
                        self.cfg.splash.port,
                        pid,
                    )
                    .await
                }
                None => None,
            };
            if let Some(record) = &serve_record {
                splash_output::record_structured_signal(&diagnostics);
                if record.is_missing_model() {
                    structured_missing = true;
                }
                let events = record.events(Some(&model.key));
                if !events.is_empty() {
                    let mut inner = self.inner.lock().await;
                    for event in &events {
                        super::status::apply_splash_event(&mut inner, event);
                    }
                }
            }
            // Check child process status
            {
                let mut guard = self.child.lock().await;
                if let Some(c) = guard.as_mut() {
                    match c.try_wait() {
                        Ok(Some(status)) => {
                            drop(guard);
                            // The server may write its final failure record just
                            // before exiting; re-read it now that the child is gone.
                            let exit_record = match pid {
                                Some(pid) => {
                                    splash_output::read_serve_record_in_dirs_async(
                                        &record_dirs,
                                        self.cfg.splash.port,
                                        pid,
                                    )
                                    .await
                                }
                                None => None,
                            };
                            if exit_record
                                .as_ref()
                                .is_some_and(|record| record.is_missing_model())
                            {
                                structured_missing = true;
                            }
                            // Give the stderr reader a moment to deliver the
                            // final error line before classifying the failure.
                            for _ in 0..10 {
                                let saw_missing = {
                                    let inner = self.inner.lock().await;
                                    structured_missing
                                        || inner
                                            .splash_log
                                            .lines
                                            .iter()
                                            .rev()
                                            .take(80)
                                            .any(|l| line_indicates_missing_model(&l.line))
                                };
                                if saw_missing {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(15)).await;
                            }
                            let tail = self.splash_log_tail(6).await;
                            let mut msg = if tail.is_empty() {
                                format!("Splash exited during startup ({status})")
                            } else {
                                format!(
                                    "Splash exited during startup ({status}) | last output: {tail}"
                                )
                            };
                            if let Some(failure) = exit_record
                                .as_ref()
                                .and_then(|record| record.failure_summary())
                            {
                                msg = format!("{msg} | serve record failure: {failure}");
                            }
                            self.stop_current().await;
                            self.mark_start_failed(
                                model_key,
                                &model_ref,
                                &msg,
                                started,
                                &started_at,
                                structured_missing,
                                &diagnostics,
                            )
                            .await;
                            return Err(StartFailure::Message(msg));
                        }
                        Ok(None) => {}
                        Err(e) => {
                            drop(guard);
                            let msg = format!("Could not read Splash process status: {e}");
                            self.stop_current().await;
                            self.mark_start_failed(
                                model_key,
                                &model_ref,
                                &msg,
                                started,
                                &started_at,
                                structured_missing,
                                &diagnostics,
                            )
                            .await;
                            return Err(StartFailure::Message(msg));
                        }
                    }
                } else {
                    drop(guard);
                    let msg = "Splash process is not running".to_string();
                    self.mark_start_failed(
                        model_key,
                        &model_ref,
                        &msg,
                        started,
                        &started_at,
                        structured_missing,
                        &diagnostics,
                    )
                    .await;
                    return Err(StartFailure::Message(msg));
                }
            }

            if self.shutdown_phase().is_shutting_down() {
                return Err(self.abort_start_for_shutdown().await);
            }
            let ready_ok = tokio::select! {
                ready = self.probe_ready_status(self.cfg.splash.port, 500) => ready,
                _ = crate::shutdown::wait_for_shutdown(&mut shutdown_rx) => {
                    return Err(self.abort_start_for_shutdown().await);
                }
            };
            if ready_ok {
                splash_output::record_structured_signal(&diagnostics);
                break;
            }
            if Instant::now() >= deadline {
                let tail = self.splash_log_tail(6).await;
                let base = format!(
                    "Splash did not become ready in time ({} min)",
                    self.cfg.splash.start_timeout_ms / 60_000
                );
                let mut msg = if tail.is_empty() {
                    base
                } else {
                    format!("{base} | last output: {tail}")
                };
                if let Some(failure) = serve_record
                    .as_ref()
                    .and_then(|record| record.failure_summary())
                {
                    msg = format!("{msg} | serve record failure: {failure}");
                }
                self.stop_current().await;
                self.mark_start_failed(
                    model_key,
                    &model_ref,
                    &msg,
                    started,
                    &started_at,
                    structured_missing,
                    &diagnostics,
                )
                .await;
                return Err(StartFailure::Message(msg));
            }
            self.check_output_progress(&diagnostics);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
                _ = crate::shutdown::wait_for_shutdown(&mut shutdown_rx) => {
                    return Err(self.abort_start_for_shutdown().await);
                }
            }
        }

        if self.shutdown_phase().is_shutting_down() {
            return Err(self.abort_start_for_shutdown().await);
        }
        let elapsed = started.elapsed().as_millis() as u64;
        let Some(pid) = pid else {
            let msg = "Splash process has no PID".to_string();
            self.stop_current().await;
            self.mark_start_failed(
                model_key,
                &model_ref,
                &msg,
                started,
                &started_at,
                structured_missing,
                &diagnostics,
            )
            .await;
            return Err(StartFailure::Message(msg));
        };
        {
            let mut inner = self.inner.lock().await;
            let Some(ready_at) = inner.mark_serving_ready(model_key) else {
                drop(inner);
                let msg = "Splash process could not transition to ready".to_string();
                self.stop_current().await;
                self.mark_start_failed(
                    model_key,
                    &model_ref,
                    &msg,
                    started,
                    &started_at,
                    structured_missing,
                    &diagnostics,
                )
                .await;
                return Err(StartFailure::Message(msg));
            };
            inner.model_history.push_back(ModelHistoryEntry {
                model_key,
                key: model.key.clone(),
                model_name: model.name.clone(),
                upstream_model: model.id.clone(),
                started_at: Some(started_at.clone()),
                ready_at: Some(ready_at),
                duration_ms: elapsed,
                outcome: "ready".into(),
                error: None,
            });
            while inner.model_history.len() > 20 {
                inner.model_history.pop_front();
            }
        }
        self.write_state_file_ready(pid, &model.name, &model.id)
            .await;
        self.logger.event(
            "info",
            "model.ready",
            &format!("Model {} ready after {} ms", model.name, elapsed),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                ("upstreamModel", json!(model.id)),
                ("durationMs", json!(elapsed)),
                ("pid", json!(pid)),
            ]),
        );
        self.spawn_child_monitor(instance_id);
        Ok(())
    }

    async fn abort_start_for_shutdown(&self) -> StartFailure {
        self.stop_current().await;
        self.logger.info(
            "model.start.cancelled",
            "Model start aborted because Freeside is shutting down",
        );
        StartFailure::Shutdown
    }

    fn spawn_child_monitor(self: &Arc<Self>, instance_id: u64) {
        let mgr = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let exited = {
                    let mut guard = mgr.child.lock().await;
                    let Some(child) = guard.as_mut() else {
                        return;
                    };
                    {
                        let inner = mgr.inner.lock().await;
                        if inner.serving.instance() != Some(instance_id)
                            || !inner.serving.is_ready()
                            || inner.lifecycle.is_shutting_down()
                        {
                            return;
                        }
                    }
                    let pid = child.id();
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let _ = guard.take();
                            Some((pid, status.to_string()))
                        }
                        Ok(None) => None,
                        Err(e) => {
                            let _ = guard.take();
                            Some((pid, format!("could not read process status: {e}")))
                        }
                    }
                };
                if let Some((pid, detail)) = exited {
                    mgr.handle_unexpected_child_exit(instance_id, pid, &detail)
                        .await;
                    return;
                }
            }
        });
    }

    async fn handle_unexpected_child_exit(&self, instance_id: u64, pid: Option<u32>, detail: &str) {
        let (model_key, model_name, upstream_model) = {
            let mut inner = self.inner.lock().await;
            if inner.lifecycle.is_shutting_down() {
                return;
            }
            let (current, started_at) = match &inner.serving {
                Serving::Ready {
                    model,
                    instance,
                    started_at,
                    ..
                } if *instance == instance_id => (*model, started_at.clone()),
                _ => return,
            };
            let msg = format!(
                "Splash{} was unexpectedly terminated ({detail})",
                pid.map(|p| format!(" (PID {p})")).unwrap_or_default()
            );
            inner.serving = Serving::Failed {
                failure: ServeFailure::Crash { message: msg },
                started_at,
            };
            inner.loading_progress = None;
            let snapshot = self
                .model_ref_for_slot(&inner, current)
                .or_else(|| {
                    inner
                        .model_history
                        .iter()
                        .rev()
                        .find(|entry| entry.model_key == current)
                        .map(|entry| ModelRef {
                            slot: current,
                            key: entry.key.clone(),
                            name: entry.model_name.clone(),
                            upstream_id: entry.upstream_model.clone(),
                        })
                })
                .or_else(|| removed_model_ref(&self.cfg, current));
            match snapshot {
                Some(model) => (model.key, model.name, model.upstream_id),
                None => (
                    current.to_string(),
                    inner
                        .splash_log
                        .model
                        .clone()
                        .unwrap_or_else(|| format!("model {current}")),
                    inner.splash_log.model_id.clone().unwrap_or_default(),
                ),
            }
        };
        let _ = tokio::fs::remove_file(&self.cfg.splash.state_file).await;
        self.logger.error(
            "model.crashed",
            &format!(
                "Splash{} for {} was unexpectedly terminated ({detail})",
                pid.map(|p| format!(" (PID {p})")).unwrap_or_default(),
                model_name
            ),
            Logger::with_fields(vec![
                ("model", json!(model_name)),
                ("modelKey", json!(model_key)),
                ("upstreamModel", json!(upstream_model)),
                ("pid", json!(pid)),
                ("detail", json!(detail)),
            ]),
        );
    }

    async fn mark_start_failed(
        &self,
        model_key: usize,
        model: &ModelRef,
        message: &str,
        started: Instant,
        started_at: &str,
        structured_missing: bool,
        diagnostics: &OutputDiagnosticsHandle,
    ) {
        self.finish_output_phase(diagnostics);
        let elapsed = started.elapsed().as_millis() as u64;
        let missing = {
            let mut inner = self.inner.lock().await;
            inner.mark_start_failed(
                model_key,
                &model.key,
                &model.name,
                &model.upstream_id,
                message,
                elapsed,
                started_at,
                structured_missing,
            )
        };
        self.log_start_failure(model, message, elapsed, missing);
    }

    fn log_start_failure(&self, model: &ModelRef, message: &str, elapsed: u64, missing: bool) {
        if missing {
            self.logger.event(
                "info",
                "model.local.missing",
                &format!(
                    "Model {} is not available locally (not downloaded); start the download on the status page",
                    model.name
                ),
                Logger::with_fields(vec![
                    ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                    ("upstreamModel", json!(model.upstream_id)),
                    ("durationMs", json!(elapsed)),
                ]),
            );
        } else {
            self.logger.error(
                "model.start_failed",
                &format!("Model start failed: {message}"),
                Logger::with_fields(vec![
                    ("model", json!(model.name)),
                    ("modelKey", json!(model.key)),
                    ("durationMs", json!(elapsed)),
                ]),
            );
        }
    }

    fn spawn_log_reader<R>(
        self: &Arc<Self>,
        stream: R,
        is_stderr: bool,
        diagnostics: OutputDiagnosticsHandle,
    ) where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let cleaned = crate::logger::strip_ansi(&line);
                if cleaned.trim().is_empty() {
                    continue;
                }
                let (_classification, warning) =
                    splash_output::observe_output(&diagnostics, &cleaned, Instant::now());
                mgr.log_output_warning(warning);
                let mut inner = mgr.inner.lock().await;
                inner.splash_log.seq += 1;
                let seq = inner.splash_log.seq;
                if inner.splash_log.lines.len() >= SPLASH_LOG_MAX_LINES {
                    inner.splash_log.lines.pop_front();
                    inner.splash_log.truncated = true;
                    inner.splash_log.dropped_lines += 1;
                }
                inner.splash_log.lines.push_back(SplashLogLine {
                    seq,
                    ts: now_iso(),
                    line: cleaned.clone(),
                });
                observe_splash_line(&mut inner, &cleaned);
                drop(inner);
                let msg = if is_stderr {
                    format!("[stderr] {cleaned}")
                } else {
                    cleaned
                };
                mgr.logger.event("info", "splash.output", &msg, Map::new());
            }
        });
    }

    async fn splash_log_tail(&self, max_lines: usize) -> String {
        let inner = self.inner.lock().await;
        let mut lines: Vec<String> = inner
            .splash_log
            .lines
            .iter()
            .rev()
            .take(max_lines)
            .map(|l| l.line.clone())
            .collect();
        lines.reverse();
        lines.join(" / ")
    }

    async fn write_state_file(&self, pid: u32, model_name: &str, model_id: &str) {
        let path = self.cfg.splash.state_file.clone();
        let value = json!({
            "pid": pid,
            "port": self.cfg.splash.port,
            "model": model_name,
            "upstreamModel": model_id,
            "phase": "starting",
            "startedAt": now_iso(),
        });
        let _ = tokio::task::spawn_blocking(move || write_state(&path, value)).await;
    }

    async fn write_state_file_ready(&self, pid: u32, model_name: &str, model_id: &str) {
        let path = self.cfg.splash.state_file.clone();
        let value = json!({
            "pid": pid,
            "port": self.cfg.splash.port,
            "model": model_name,
            "upstreamModel": model_id,
            "phase": "ready",
            "readyAt": now_iso(),
        });
        let _ = tokio::task::spawn_blocking(move || write_state(&path, value)).await;
    }
}

fn write_state(path: &Path, value: Value) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(&value).unwrap_or_default();
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn is_alive(pid: i32) -> bool {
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

fn process_command_line(pid: i32) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn process_group_id(pid: i32) -> Option<i32> {
    let out = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pgid="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// PIDs listening on the given TCP port, read via `lsof`. An empty list means
/// the port is free (or `lsof` is unavailable).
async fn listener_pids(port: u16) -> Vec<i32> {
    tokio::task::spawn_blocking(move || {
        let output = std::process::Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
            .output();
        match output {
            Ok(out) if out.status.success() => {
                parse_listener_pids(&String::from_utf8_lossy(&out.stdout))
            }
            _ => Vec::new(),
        }
    })
    .await
    .unwrap_or_default()
}

fn parse_listener_pids(output: &str) -> Vec<i32> {
    output
        .lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 1)
        .collect()
}

/// Conservative classification: only terminate processes that clearly belong
/// to a Splash server (bundled runtime path or `fake_splash` plus a serve
/// invocation). Anything else is left untouched.
fn looks_like_splash_command(command: &str) -> bool {
    let lower = command.to_lowercase();
    if !lower.contains("splash") {
        return false;
    }
    lower.contains("serve") || lower.contains("server.server")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplashKeyProbe {
    /// The instance answered `401` to Freeside's internal API key.
    Mismatch,
    /// The instance answered with another status code.
    Responded(u16),
    /// No HTTP response; the port may have been released in the meantime.
    Unreachable,
}

/// Terminates a foreign process (and its process group when it leads one) with
/// SIGTERM, escalating to SIGKILL. Returns whether the process is gone.
async fn terminate_pid_tree(pid: i32, pgid: Option<i32>) -> bool {
    let signal = |sig: i32| unsafe {
        if pgid == Some(pid) {
            libc::kill(-pid, sig);
        } else {
            libc::kill(pid, sig);
        }
    };
    signal(libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && is_alive(pid) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if is_alive(pid) {
        signal(libc::SIGKILL);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && is_alive(pid) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    !is_alive(pid)
}

pub(super) async fn terminate_process_group(child: &mut Child) {
    let pid = child.id();
    if let Some(pid) = pid {
        unsafe {
            // A preparation process paused at the start of model loading must
            // be resumed before SIGTERM can be handled.
            libc::kill(-(pid as i32), libc::SIGCONT);
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
    }
    let timeout = Duration::from_secs(5);
    if tokio::time::timeout(timeout, child.wait()).await.is_ok() {
        return;
    }
    if let Some(pid) = pid {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_command_classification_is_conservative() {
        assert!(looks_like_splash_command(
            "/opt/Freeside/runtime/splash/1.9.3/engine/splash serve-native /models/x auto --port 8001"
        ));
        assert!(looks_like_splash_command(
            "/opt/Freeside/runtime/splash/1.9.3/python/bin/python3 -u -P -m server.server /models/x"
        ));
        assert!(looks_like_splash_command(
            "/target/debug/fake_splash serve --offline --model unsloth/x --port 8001"
        ));
        assert!(!looks_like_splash_command("nginx: master process"));
        assert!(!looks_like_splash_command("python3 -m http.server 8001"));
        assert!(!looks_like_splash_command(""));
    }

    #[test]
    fn listener_pid_parsing_ignores_garbage() {
        assert_eq!(parse_listener_pids("3780\n3783\n"), vec![3780, 3783]);
        assert_eq!(parse_listener_pids(""), Vec::<i32>::new());
        assert_eq!(parse_listener_pids(" 42 \nnot-a-pid\n1\n"), vec![42]);
    }

    fn model_with_lora(
        args: Vec<String>,
        lora: Option<crate::config::Lora>,
    ) -> crate::config::Model {
        crate::config::Model {
            key: "model-key".into(),
            slot: 0,
            name: "Model".into(),
            id: "owner/model".into(),
            aliases: vec![],
            args,
            env: Default::default(),
            generation_defaults: None,
            lora,
            created: 0.0,
        }
    }

    #[test]
    fn typed_lora_args_replace_known_legacy_flags_without_losing_unknown_args() {
        let model = model_with_lora(
            vec![
                "--lora".into(),
                "old-adapter".into(),
                "--lora-revision=old".into(),
                "--unknown".into(),
                "keep".into(),
            ],
            Some(crate::config::Lora {
                id: "new-adapter".into(),
                revision: Some("v2".into()),
                path: None,
            }),
        );
        let args = splash_model_args(&["--default".into()], &model);
        assert_eq!(
            args,
            vec![
                "--default",
                "--unknown",
                "keep",
                "--lora-id",
                "new-adapter",
                "--lora-revision",
                "v2",
            ]
        );
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--lora" || arg.starts_with("--lora="))
        );
    }

    #[test]
    fn typed_lora_path_uses_path_flag_and_avoids_duplicate_canonical_args() {
        let model = model_with_lora(
            vec![
                "--lora-path=/old".into(),
                "--lora-id".into(),
                "old-adapter".into(),
                "--other".into(),
            ],
            Some(crate::config::Lora {
                id: "local-adapter".into(),
                revision: Some("ignored-for-path".into()),
                path: Some(std::path::PathBuf::from("/new")),
            }),
        );
        let args = splash_model_args(&[], &model);
        assert_eq!(args, vec!["--other", "--lora-path", "/new"]);
        assert_eq!(args.iter().filter(|arg| *arg == "--lora-path").count(), 1);
        assert!(!args.iter().any(|arg| arg == "--lora-id"));
    }

    #[test]
    fn legacy_args_are_unchanged_without_typed_lora() {
        let model = model_with_lora(
            vec!["--lora".into(), "legacy".into(), "--lora-other".into()],
            None,
        );
        assert_eq!(
            splash_model_args(&["--default".into()], &model),
            vec!["--default", "--lora", "legacy", "--lora-other"]
        );
    }

    #[test]
    fn write_state_creates_a_private_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        write_state(&path, json!({"pid": 123, "phase": "ready"})).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // An existing broad-permission file is replaced with mode 0600 too.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_state(&path, json!({"pid": 456, "phase": "ready"})).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
