use super::Manager;
use super::state::{Local, ModelRef, PrepMode};
use super::supervisor::{
    removed_model_ref, splash_model_args, terminate_process_group, validate_model_process_fields,
};
use crate::logger::Logger;
use crate::shutdown::wait_for_shutdown;
use crate::splash_output::{
    self, OutputDiagnosticsHandle, StructuredStatus, line_indicates_missing_model,
};
use serde_json::json;
use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{Mutex, oneshot};

fn free_local_port() -> Option<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok().map(|a| a.port())
}

fn spawn_prep_process(
    mgr: &Arc<Manager>,
    model_key: usize,
    port: u16,
    offline: bool,
    splash_command: Option<&crate::runtime::SplashCommand>,
) -> std::io::Result<Child> {
    let Some(model) = mgr.cfg.model(model_key) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("model slot {model_key} is no longer configured"),
        ));
    };
    validate_model_process_fields(&mgr.cfg, &model)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
    let mut args: Vec<String> = vec!["serve".into()];
    if offline {
        args.push("--offline".into());
    }
    args.extend([
        "--model".into(),
        model.id.clone(),
        "--port".into(),
        port.to_string(),
        "--host".into(),
        "127.0.0.1".into(),
        "--no-webui".into(),
    ]);
    args.extend(
        splash_model_args(&mgr.cfg.splash.default_args, &model)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?,
    );

    let mut cmd = super::splash_process_command(&mgr.cfg, splash_command, &args);
    cmd.kill_on_drop(true);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.envs(&mgr.cfg.splash.env);
    cmd.envs(&model.env);
    cmd.env("SPLASH_API_KEY", &mgr.cfg.splash.api_key);
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    cmd.spawn()
}

async fn spawn_prep_process_async(
    mgr: &Arc<Manager>,
    model_key: usize,
    port: u16,
    offline: bool,
    splash_command: Option<crate::runtime::SplashCommand>,
) -> std::io::Result<Child> {
    let mgr = mgr.clone();
    tokio::task::spawn_blocking(move || {
        spawn_prep_process(&mgr, model_key, port, offline, splash_command.as_ref())
    })
    .await
    .map_err(std::io::Error::other)?
}

fn attach_prep_readers(
    mgr: &Arc<Manager>,
    child: &mut Child,
    model: &ModelRef,
    recent: &Arc<Mutex<VecDeque<String>>>,
    diagnostics: &OutputDiagnosticsHandle,
) {
    let model_key = model.slot;
    if let Some(stdout) = child.stdout.take() {
        let mgr2 = mgr.clone();
        let recent2 = recent.clone();
        let diagnostics2 = diagnostics.clone();
        let stdout_model = model.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let cleaned = crate::logger::strip_ansi(&line);
                if cleaned.trim().is_empty() {
                    continue;
                }
                {
                    let mut r = recent2.lock().await;
                    if r.len() >= 20 {
                        r.pop_front();
                    }
                    r.push_back(cleaned.clone());
                }
                mgr2.observe_download_line(model_key, &cleaned, &diagnostics2)
                    .await;
                let fields = Logger::with_fields(vec![
                    ("model", json!(stdout_model.name.clone())),
                    ("modelKey", json!(stdout_model.key.clone())),
                ]);
                mgr2.logger
                    .event("info", "model.download.output", &cleaned, fields);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let mgr2 = mgr.clone();
        let recent2 = recent.clone();
        let diagnostics2 = diagnostics.clone();
        let stderr_model = model.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let cleaned = crate::logger::strip_ansi(&line);
                if cleaned.trim().is_empty() {
                    continue;
                }
                {
                    let mut r = recent2.lock().await;
                    if r.len() >= 20 {
                        r.pop_front();
                    }
                    r.push_back(cleaned.clone());
                }
                mgr2.observe_download_line(model_key, &cleaned, &diagnostics2)
                    .await;
                let fields = Logger::with_fields(vec![
                    ("model", json!(stderr_model.name.clone())),
                    ("modelKey", json!(stderr_model.key.clone())),
                ]);
                mgr2.logger
                    .event("info", "model.download.stderr", &cleaned, fields);
            }
        });
    }
}

async fn apply_structured_status(
    mgr: &Manager,
    model_key: usize,
    status: &StructuredStatus,
    diagnostics: &OutputDiagnosticsHandle,
) -> bool {
    if status.has_signal() {
        splash_output::record_structured_signal(diagnostics);
    }
    for event in &status.events {
        mgr.apply_prep_event(model_key, event).await;
    }
    status.ready == Some(true)
}

fn serve_record_missing_exit_message(record: &splash_output::ServeRecord) -> String {
    match record.failure_summary() {
        Some(failure) => format!("Splash reported the model as missing locally: {failure}"),
        None => "Splash reported the model as missing locally".into(),
    }
}

pub(super) async fn run_prep_process(
    mgr: Arc<Manager>,
    model_key: usize,
    mut cancel_rx: oneshot::Receiver<()>,
    mode: PrepMode,
) {
    let check_first = matches!(mode, PrepMode::CheckOnly);
    let Some(model) = mgr.cfg.model(model_key) else {
        let error = format!("Model slot {model_key} is no longer configured");
        let fields = removed_model_ref(&mgr.cfg, model_key)
            .map(|model| {
                Logger::with_fields(vec![
                    ("model", json!(model.name)),
                    ("modelKey", json!(model.key)),
                    ("upstreamModel", json!(model.upstream_id)),
                ])
            })
            .unwrap_or_else(|| Logger::with_fields(vec![("modelKey", json!(model_key))]));
        let event = if check_first {
            "model.local.check_failed"
        } else {
            "model.download.failed"
        };
        mgr.logger.error(event, &error, fields);
        mgr.finish_prep_job(model_key, Some(Local::Failed { error }))
            .await;
        return;
    };
    let model_ref = ModelRef::from_model(&model);
    let mut shutdown_rx = mgr.subscribe_shutdown();
    let Some(prep_port) = tokio::task::spawn_blocking(free_local_port)
        .await
        .ok()
        .flatten()
    else {
        let error = "could not allocate an internal port";
        mgr.logger.error(
            "model.local.check_failed",
            &format!("Local check for {} failed: {error}", model.name),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                ("upstreamModel", json!(model.id)),
                ("error", json!(error)),
            ]),
        );
        mgr.finish_prep_job(
            model_key,
            Some(Local::Failed {
                error: error.into(),
            }),
        )
        .await;
        return;
    };
    let diagnostics =
        splash_output::new_diagnostics_handle(format!("prep:{}", model.name), Instant::now());
    let resolved_splash = super::resolved_splash_command(mgr.cfg.clone()).await;
    let record_dirs = super::splash_record_dirs(mgr.cfg.clone(), resolved_splash.clone()).await;

    if check_first {
        if cancel_rx.try_recv().is_ok() || mgr.shutdown_phase().is_shutting_down() {
            mgr.finish_prep_job(model_key, None).await;
            return;
        }
        {
            let inner = mgr.inner.lock().await;
            if inner.lifecycle.is_shutting_down() || mgr.shutdown_phase().is_shutting_down() {
                drop(inner);
                mgr.finish_prep_job(model_key, None).await;
                return;
            }
        }
        let mut child = match spawn_prep_process_async(
            &mgr,
            model_key,
            prep_port,
            true,
            resolved_splash.clone(),
        )
        .await
        {
            Ok(child) => child,
            Err(e) => {
                let msg = format!("Local availability check could not be started: {e}");
                mgr.logger.error(
                    "model.local.check_failed",
                    &format!("Local check for {} failed: {msg}", model.name),
                    Logger::with_fields(vec![
                        ("model", json!(model.name)),
                        ("modelKey", json!(model.key)),
                        ("upstreamModel", json!(model.id)),
                        ("error", json!(msg)),
                    ]),
                );
                mgr.finish_prep_job(model_key, Some(Local::Failed { error: msg }))
                    .await;
                return;
            }
        };
        {
            let inner = mgr.inner.lock().await;
            if inner.lifecycle.is_shutting_down() || mgr.shutdown_phase().is_shutting_down() {
                drop(inner);
                terminate_process_group(&mut child).await;
                mgr.finish_prep_job(model_key, None).await;
                return;
            }
        }
        let prep_pid = child.id();
        if let Some(pid) = prep_pid {
            mgr.prep_pid.store(pid as i32, Ordering::Release);
        }
        mgr.logger.event(
            "info",
            "model.local.check",
            &format!("Checking whether {} is available locally", model.name),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
        splash_output::begin_output_phase(&diagnostics, "check", Instant::now());
        let recent: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        attach_prep_readers(&mgr, &mut child, &model_ref, &recent, &diagnostics);
        let mut found = false;
        let mut cancelled = false;
        let mut structured_missing = false;
        loop {
            if mgr.shutdown_phase().is_shutting_down() || cancel_rx.try_recv().is_ok() {
                cancelled = true;
                break;
            }
            let maybe_record = match prep_pid {
                Some(pid) => {
                    splash_output::read_serve_record_in_dirs_async(&record_dirs, prep_port, pid)
                        .await
                }
                None => None,
            };
            if let Some(record) = maybe_record {
                splash_output::record_structured_signal(&diagnostics);
                if record.is_missing_model() {
                    structured_missing = true;
                    break;
                }
                for event in record.events(Some(&model.key)) {
                    mgr.apply_prep_event(model_key, &event).await;
                }
                if record.is_ready() {
                    found = true;
                    break;
                }
            }
            let loading = {
                let inner = mgr.inner.lock().await;
                inner.prep_loading_started(model_key)
            };
            if loading {
                found = true;
                break;
            }
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {}
                Err(_) => break,
            }
            let ready_ok = tokio::select! {
                ready = mgr.probe_ready_status(prep_port, 100) => ready,
                _ = &mut cancel_rx => {
                    cancelled = true;
                    false
                }
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    cancelled = true;
                    false
                }
            };
            if cancelled {
                break;
            }
            if ready_ok {
                splash_output::record_structured_signal(&diagnostics);
                found = true;
                break;
            }
            let status = tokio::select! {
                status = mgr.probe_structured_status(prep_port, 100) => status,
                _ = &mut cancel_rx => {
                    cancelled = true;
                    None
                }
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    cancelled = true;
                    None
                }
            };
            if cancelled {
                break;
            }
            if let Some(status) = status {
                let ready = apply_structured_status(&mgr, model_key, &status, &diagnostics).await;
                if status.missing_model {
                    structured_missing = true;
                    break;
                }
                if ready {
                    found = true;
                    break;
                }
            }
            mgr.check_output_progress(&diagnostics);
            tokio::select! {
                _ = &mut cancel_rx => {
                    cancelled = true;
                    break;
                }
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    cancelled = true;
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
        terminate_process_group(&mut child).await;
        mgr.prep_pid.store(0, Ordering::Release);
        if !cancelled {
            mgr.finish_output_phase(&diagnostics);
        }
        if found
            && (cancel_rx.try_recv().is_ok()
                || mgr.shutdown_phase().is_shutting_down()
                || !mgr.mark_available_after_check(model_key).await)
        {
            found = false;
            cancelled = true;
        }
        if found {
            mgr.finish_prep_job(model_key, None).await;
            mgr.logger.event(
                "info",
                "model.local.available",
                &format!(
                    "Model {} is available locally; no download is needed",
                    model.name
                ),
                Logger::with_fields(vec![
                    ("model", json!(model.name)),
                    ("modelKey", json!(model.key)),
                ]),
            );
            return;
        }
        if cancelled {
            let local = if mgr.is_shutting_down().await {
                None
            } else {
                Some(Local::Unknown { last_error: None })
            };
            mgr.finish_prep_job(model_key, local).await;
            return;
        }
        let record_missing = match prep_pid {
            Some(pid) => {
                splash_output::read_serve_record_in_dirs_async(&record_dirs, prep_port, pid)
                    .await
                    .is_some_and(|record| record.is_missing_model())
            }
            None => false,
        };
        let missing = structured_missing || record_missing || {
            let r = recent.lock().await;
            r.iter().any(|l| line_indicates_missing_model(l))
        };
        if !missing {
            let detail = {
                let r = recent.lock().await;
                if r.is_empty() {
                    "local availability check failed".to_string()
                } else {
                    r.iter().cloned().collect::<Vec<_>>().join(" | ")
                }
            };
            mgr.logger.error(
                "model.local.check_failed",
                &format!("Local check for {} failed: {detail}", model.name),
                Logger::with_fields(vec![
                    ("model", json!(model.name)),
                    ("modelKey", json!(model.key)),
                    ("upstreamModel", json!(model.id)),
                    ("error", json!(detail)),
                ]),
            );
            // A failed check is an explicit error state, not "unknown":
            // requests are rejected with the recorded cause until the
            // preparation is retried on the status page.
            mgr.finish_prep_job(model_key, Some(Local::Failed { error: detail }))
                .await;
            return;
        }
        mgr.logger.event(
            "info",
            "model.local.missing",
            &format!(
                "Model {} is not available locally (not downloaded)",
                model.name
            ),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
        mgr.finish_prep_job(model_key, Some(Local::Missing)).await;
        return;
    }

    if cancel_rx.try_recv().is_ok() || mgr.shutdown_phase().is_shutting_down() {
        let local = if mgr.is_shutting_down().await {
            None
        } else {
            Some(Local::Unknown { last_error: None })
        };
        mgr.finish_prep_job(model_key, local).await;
        return;
    }
    {
        let inner = mgr.inner.lock().await;
        if inner.lifecycle.is_shutting_down() || mgr.shutdown_phase().is_shutting_down() {
            drop(inner);
            mgr.finish_prep_job(model_key, None).await;
            return;
        }
    }
    let mut child =
        match spawn_prep_process_async(&mgr, model_key, prep_port, false, resolved_splash.clone())
            .await
        {
            Ok(child) => child,
            Err(e) => {
                let msg = format!("Download process could not be started: {e}");
                mgr.logger.error(
                    "model.download.failed",
                    &msg,
                    Logger::with_fields(vec![
                        ("model", json!(model.name)),
                        ("modelKey", json!(model.key)),
                        ("upstreamModel", json!(model.id)),
                    ]),
                );
                mgr.finish_prep_job(model_key, Some(Local::Failed { error: msg }))
                    .await;
                return;
            }
        };
    {
        let inner = mgr.inner.lock().await;
        if inner.lifecycle.is_shutting_down() || mgr.shutdown_phase().is_shutting_down() {
            drop(inner);
            terminate_process_group(&mut child).await;
            mgr.finish_prep_job(model_key, None).await;
            return;
        }
    }
    let prep_pid = child.id();
    if let Some(pid) = prep_pid {
        mgr.prep_pid.store(pid as i32, Ordering::Release);
    }
    mgr.logger.event(
        "info",
        "model.download.process",
        &format!("Preparing {} in background", model.name),
        Logger::with_fields(vec![
            ("model", json!(model.name)),
            ("modelKey", json!(model.key)),
            ("upstreamModel", json!(model.id)),
            ("pid", json!(prep_pid)),
            ("port", json!(prep_port)),
        ]),
    );

    splash_output::begin_output_phase(&diagnostics, "download", Instant::now());
    let recent: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    attach_prep_readers(&mgr, &mut child, &model_ref, &recent, &diagnostics);

    let mut guard: Option<tokio::sync::OwnedMutexGuard<()>> = None;
    let mut success = false;
    let mut cancelled = false;
    let mut exit_message: Option<String> = None;
    let mut structured_missing = false;

    loop {
        if mgr.shutdown_phase().is_shutting_down() || cancel_rx.try_recv().is_ok() {
            cancelled = true;
            break;
        }
        let maybe_record = match prep_pid {
            Some(pid) => {
                splash_output::read_serve_record_in_dirs_async(&record_dirs, prep_port, pid).await
            }
            None => None,
        };
        if let Some(record) = maybe_record {
            splash_output::record_structured_signal(&diagnostics);
            if record.is_missing_model() {
                structured_missing = true;
                exit_message = Some(serve_record_missing_exit_message(&record));
                break;
            }
            for event in record.events(Some(&model.key)) {
                mgr.apply_prep_event(model_key, &event).await;
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !success && !cancelled {
                    exit_message = Some(format!("preparation process exited ({status})"));
                }
                break;
            }
            Ok(None) => {}
            Err(e) => {
                exit_message = Some(format!("could not read preparation process status: {e}"));
                break;
            }
        }

        if guard.is_none() {
            let loading_started = {
                let inner = mgr.inner.lock().await;
                inner.prep_loading_started(model_key)
            };
            if loading_started {
                // Splash prints "Loading" before it starts loading weights.
                // Pause it until the previously serving instance has been
                // drained and stopped so two models never load concurrently.
                if let Some(pid) = prep_pid {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGSTOP);
                    }
                }
                let op_guard = tokio::select! {
                    guard = mgr.operation_lock.clone().lock_owned() => guard,
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        break;
                    }
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        cancelled = true;
                        break;
                    }
                };
                if cancel_rx.try_recv().is_ok()
                    || mgr.shutdown_phase().is_shutting_down()
                    || !mgr.begin_finalizing(model_key).await
                {
                    cancelled = true;
                    break;
                }
                mgr.stop_serving_for_download().await;
                if cancel_rx.try_recv().is_ok() || mgr.shutdown_phase().is_shutting_down() {
                    cancelled = true;
                    break;
                }
                guard = Some(op_guard);
                if let Some(pid) = prep_pid {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGCONT);
                    }
                }
            } else {
                let status = tokio::select! {
                    status = mgr.probe_structured_status(prep_port, 100) => status,
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        None
                    }
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        cancelled = true;
                        None
                    }
                };
                if cancelled {
                    break;
                }
                if let Some(status) = status {
                    let ready =
                        apply_structured_status(&mgr, model_key, &status, &diagnostics).await;
                    if status.missing_model {
                        structured_missing = true;
                        exit_message = Some("Splash reported the model as missing locally".into());
                        break;
                    }
                    if ready {
                        // The Ready event already marks loading_started; loop
                        // back into the finalization branch before accepting.
                        continue;
                    }
                }
                mgr.check_output_progress(&diagnostics);
                tokio::select! {
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        break;
                    }
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        cancelled = true;
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(75)) => {}
                }
                continue;
            }
        }

        let mut ready_ok = tokio::select! {
            ready = mgr.probe_ready_status(prep_port, 400) => ready,
            _ = &mut cancel_rx => {
                cancelled = true;
                false
            }
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                cancelled = true;
                false
            }
        };
        if cancelled {
            break;
        }
        if !ready_ok {
            let status = tokio::select! {
                status = mgr.probe_structured_status(prep_port, 150) => status,
                _ = &mut cancel_rx => {
                    cancelled = true;
                    None
                }
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    cancelled = true;
                    None
                }
            };
            if cancelled {
                break;
            }
            if let Some(status) = status {
                let status_ready =
                    apply_structured_status(&mgr, model_key, &status, &diagnostics).await;
                if status.missing_model {
                    structured_missing = true;
                    exit_message = Some("Splash reported the model as missing locally".into());
                    break;
                }
                if status_ready {
                    ready_ok = true;
                }
            }
        }
        if ready_ok {
            splash_output::record_structured_signal(&diagnostics);
            if guard.is_none() {
                let op_guard = tokio::select! {
                    guard = mgr.operation_lock.clone().lock_owned() => guard,
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        break;
                    }
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        cancelled = true;
                        break;
                    }
                };
                if cancel_rx.try_recv().is_ok()
                    || mgr.shutdown_phase().is_shutting_down()
                    || !mgr.begin_finalizing(model_key).await
                {
                    cancelled = true;
                    break;
                }
                mgr.stop_serving_for_download().await;
                guard = Some(op_guard);
            }
            success = true;
            break;
        }

        mgr.check_output_progress(&diagnostics);
        tokio::select! {
            _ = &mut cancel_rx => {
                cancelled = true;
                break;
            }
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                cancelled = true;
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(150)) => {}
        }
    }

    if success || cancelled || exit_message.is_some() {
        terminate_process_group(&mut child).await;
        mgr.prep_pid.store(0, Ordering::Release);
    }
    if !cancelled {
        mgr.finish_output_phase(&diagnostics);
    }
    drop(guard);

    if success {
        mgr.finish_prep_job(model_key, Some(Local::Available)).await;
        mgr.logger.event(
            "info",
            "model.download.done",
            &format!("{} is now available locally", model.name),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
    } else if cancelled {
        let local = if mgr.is_shutting_down().await {
            None
        } else {
            Some(Local::Missing)
        };
        mgr.finish_prep_job(model_key, local).await;
    } else {
        let record_failure = match prep_pid {
            Some(pid) => {
                splash_output::read_serve_record_in_dirs_async(&record_dirs, prep_port, pid)
                    .await
                    .and_then(|record| record.failure_summary())
            }
            None => None,
        };
        let detail = if structured_missing {
            exit_message.unwrap_or_else(|| "Splash reported the model as missing locally".into())
        } else {
            let recent_detail = {
                let r = recent.lock().await;
                let lines: Vec<&str> = r.iter().map(|s| s.as_str()).collect();
                if lines.is_empty() {
                    exit_message.unwrap_or_else(|| "unknown preparation error".into())
                } else {
                    lines.join(" | ")
                }
            };
            if let Some(failure) = record_failure {
                format!("{recent_detail} | serve record failure: {failure}")
            } else {
                recent_detail
            }
        };
        mgr.logger.error(
            "model.download.failed",
            &format!("Preparation of {} failed: {detail}", model.name),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
        mgr.finish_prep_job(model_key, Some(Local::Failed { error: detail }))
            .await;
    }
}
