use super::Manager;
use super::prep::run_prep_process;
use super::state::{DownloadProgress, Local, PrepJob, PrepMode, PrepStage, RouterState};
use crate::error::ApiError;
use crate::logger::Logger;
use crate::shutdown::wait_for_shutdown;
use crate::splash_output::{
    self, OutputDiagnosticsHandle, OutputWarning, SplashEvent, SplashLine, StructuredStatus,
};
use crate::stats::now_iso;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

fn model_name(cfg: &crate::config::Config, slot: usize) -> String {
    cfg.model(slot)
        .map(|model| model.name.clone())
        .or_else(|| cfg.catalog.removed_info(slot).map(|(_, name, _)| name))
        .unwrap_or_else(|| "unknown model".into())
}

fn model_catalog_key(cfg: &crate::config::Config, slot: usize) -> String {
    cfg.model(slot)
        .map(|model| model.key.clone())
        .or_else(|| cfg.catalog.removed_info(slot).map(|(key, _, _)| key))
        .unwrap_or_default()
}

fn model_upstream(cfg: &crate::config::Config, slot: usize) -> String {
    cfg.model(slot)
        .map(|model| model.id.clone())
        .or_else(|| cfg.catalog.removed_info(slot).map(|(_, _, id)| id))
        .unwrap_or_default()
}

impl Manager {
    pub async fn model_unavailable_error(&self, model_key: usize) -> Option<ApiError> {
        let Some(model) = self.cfg.model(model_key) else {
            return Some(ApiError::new(
                404,
                "model_not_found",
                "model is not configured",
            ));
        };
        let inner = self.inner.lock().await;
        let slot = inner.models.get(model_key)?;
        let name = model.name.clone();
        let detail = if let Some(job) = inner.prep.as_ref().filter(|j| j.model == model_key) {
            match job.stage {
                PrepStage::Checking => "Its local availability is being checked.".to_string(),
                PrepStage::Downloading => {
                    let pct = job
                        .progress
                        .as_ref()
                        .and_then(|p| p.percent)
                        .map(|p| format!(" ({p:.0}%)"))
                        .unwrap_or_default();
                    format!("It is being downloaded{pct}. Check the Freeside status page.")
                }
                PrepStage::Finalizing => {
                    "The download is complete and the model is being finalized.".to_string()
                }
                PrepStage::Cancelling => "The download is being cancelled.".to_string(),
            }
        } else {
            match &slot.local {
                Local::Unknown { .. } | Local::Available => return None,
                Local::Missing => {
                    "It is not available locally. Start the download on the Freeside status page."
                        .to_string()
                }
                Local::Failed { error } => {
                    format!(
                        "The last local preparation failed: {error}. Retry it on the Freeside status page."
                    )
                }
            }
        };
        // 409 is intentional: a 5xx response makes common OpenAI clients retry
        // automatically, which looks like a hanging request to the user.
        Some(ApiError::new(
            409,
            "model_not_available",
            format!("Model {name} is not available. {detail}"),
        ))
    }

    pub async fn start_download(self: &Arc<Self>, model_key: usize) -> Result<Value, ApiError> {
        if self.cfg.model(model_key).is_none() {
            return Err(ApiError::new(
                404,
                "model_not_found",
                "model is not configured",
            ));
        }
        let mut handle_slot = self.prep_handle.lock().await;
        let (rx, availability) = {
            let mut guard = self.inner.lock().await;
            let inner = &mut *guard;
            if inner.lifecycle.is_shutting_down() {
                return Err(ApiError::new(
                    503,
                    "shutting_down",
                    "freeside is shutting down",
                ));
            }
            if let Some(job) = inner.prep.as_ref() {
                return Err(ApiError::new(
                    409,
                    "download_in_progress",
                    format!(
                        "A download for {} is already in progress",
                        model_name(&self.cfg, job.model)
                    ),
                ));
            }
            let Some(slot) = inner.models.get(model_key) else {
                return Err(ApiError::new(500, "internal_error", "unknown model"));
            };
            if matches!(slot.local, Local::Available) {
                return Err(ApiError::new(
                    409,
                    "already_available",
                    format!(
                        "{} is already available locally",
                        model_name(&self.cfg, model_key)
                    ),
                ));
            }
            // Manual preparation goes straight to downloading; the offline
            // availability check only runs at startup (CheckOnly).
            let (tx, rx) = oneshot::channel();
            let (stage, progress) = (PrepStage::Downloading, Some(DownloadProgress::initial()));
            inner.prep = Some(PrepJob {
                model: model_key,
                stage,
                progress,
                loading_started: false,
                cancel: Some(tx),
            });
            if let Some(slot) = inner.models.get_mut(model_key) {
                slot.updated_at = now_iso();
            }
            // A previous offline start failure is no longer the current
            // proxy error once the user starts the download.
            if matches!(inner.serving, super::state::Serving::Failed { .. }) {
                inner.serving = super::state::Serving::Idle;
            }
            let availability = inner.model_availability_json(model_key);
            (rx, availability)
        };
        self.logger.event(
            "info",
            "model.download.start",
            &format!(
                "Starting background preparation for {}",
                model_name(&self.cfg, model_key)
            ),
            Logger::with_fields(vec![
                ("model", json!(model_name(&self.cfg, model_key))),
                ("modelKey", json!(model_catalog_key(&self.cfg, model_key))),
                ("upstreamModel", json!(model_upstream(&self.cfg, model_key))),
            ]),
        );
        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            run_prep_process(mgr, model_key, rx, PrepMode::Download).await;
        });
        *handle_slot = Some(handle);
        drop(handle_slot);
        Ok(json!({
            "object": "proxy.download",
            "model": model_name(&self.cfg, model_key),
            "availability": availability,
        }))
    }

    pub(super) async fn start_check_only(self: &Arc<Self>, model_key: usize) -> bool {
        let Some(model) = self.cfg.model(model_key) else {
            self.pending_checks.lock().unwrap().remove(&model_key);
            return false;
        };
        let mut handle_slot = self.prep_handle.lock().await;
        let rx = {
            let mut guard = self.inner.lock().await;
            let inner = &mut *guard;
            if inner.prep.is_some() {
                drop(guard);
                self.pending_checks.lock().unwrap().insert(model_key);
                return false;
            }
            if inner.lifecycle.is_shutting_down() {
                self.pending_checks.lock().unwrap().remove(&model_key);
                return false;
            }
            let Some(slot) = inner.models.get_mut(model_key) else {
                self.pending_checks.lock().unwrap().remove(&model_key);
                return false;
            };
            if !matches!(slot.local, Local::Unknown { .. }) {
                self.pending_checks.lock().unwrap().remove(&model_key);
                return false;
            }
            slot.local = Local::Unknown { last_error: None };
            slot.updated_at = now_iso();
            let (tx, rx) = oneshot::channel();
            inner.prep = Some(PrepJob {
                model: model_key,
                stage: PrepStage::Checking,
                progress: None,
                loading_started: false,
                cancel: Some(tx),
            });
            rx
        };
        self.logger.event(
            "info",
            "model.local.check",
            &format!(
                "Checking whether {} is available locally at startup",
                model.name
            ),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            run_prep_process(mgr, model_key, rx, PrepMode::CheckOnly).await;
        });
        *handle_slot = Some(handle);
        true
    }

    pub(super) async fn startup_check_loop(self: Arc<Self>) {
        let mut shutdown_rx = self.subscribe_shutdown();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            _ = wait_for_shutdown(&mut shutdown_rx) => return,
        }
        for model_key in 0..self.cfg.model_slots() {
            loop {
                if self.shutdown_phase().is_shutting_down() {
                    return;
                }
                if self.cfg.model(model_key).is_none() {
                    break;
                }
                {
                    let inner = self.inner.lock().await;
                    if inner.lifecycle.is_shutting_down() {
                        return;
                    }
                    if inner.availability_state(model_key) != "unknown" {
                        break;
                    }
                }
                if self.start_check_only(model_key).await {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                    _ = wait_for_shutdown(&mut shutdown_rx) => return,
                }
            }
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    _ = wait_for_shutdown(&mut shutdown_rx) => return,
                }
                let checking = {
                    let inner = self.inner.lock().await;
                    inner.availability_state(model_key) == "checking"
                };
                if !checking {
                    break;
                }
            }
        }
    }

    pub async fn cancel_download(&self, model_key: usize) -> Result<Value, ApiError> {
        if self.cfg.model(model_key).is_none() {
            return Err(ApiError::new(
                404,
                "model_not_found",
                "model is not configured",
            ));
        }
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        let Some(job) = inner.prep.as_mut() else {
            return Ok(json!({
                "object": "proxy.download.cancel",
                "model": model_name(&self.cfg, model_key),
                "status": "not_running",
            }));
        };
        if job.model != model_key {
            return Err(ApiError::new(
                409,
                "different_download",
                format!(
                    "A download for {} is currently running",
                    model_name(&self.cfg, job.model)
                ),
            ));
        }
        let previous_stage = match job.stage {
            PrepStage::Cancelling => {
                return Ok(json!({
                    "object": "proxy.download.cancel",
                    "model": model_name(&self.cfg, model_key),
                    "status": "cancelling",
                }));
            }
            PrepStage::Checking | PrepStage::Downloading => job.stage,
            PrepStage::Finalizing => {
                return Err(ApiError::new(
                    409,
                    "not_cancellable",
                    "The download can no longer be cancelled",
                ));
            }
        };
        job.stage = PrepStage::Cancelling;
        let cancel = job.cancel.take();
        if let Some(slot) = inner.models.get_mut(model_key) {
            slot.updated_at = now_iso();
        }
        let Some(tx) = cancel else {
            if let Some(job) = inner.prep.as_mut()
                && job.model == model_key
            {
                job.stage = previous_stage;
            }
            if let Some(slot) = inner.models.get_mut(model_key) {
                slot.updated_at = now_iso();
            }
            return Err(ApiError::new(
                409,
                "not_cancellable",
                "The download is already being cancelled",
            ));
        };
        let _ = tx.send(());
        drop(guard);
        self.logger.event(
            "info",
            "model.download.cancel",
            &format!(
                "Cancelling preparation for {}",
                model_name(&self.cfg, model_key)
            ),
            Logger::with_fields(vec![
                ("model", json!(model_name(&self.cfg, model_key))),
                ("modelKey", json!(model_catalog_key(&self.cfg, model_key))),
            ]),
        );
        Ok(json!({
            "object": "proxy.download.cancel",
            "model": model_name(&self.cfg, model_key),
            "status": "cancelling",
        }))
    }

    /// Beendet den globalen Preparation-Job für `model_key` (falls vorhanden),
    /// setzt optional das lokale Ergebnis und räumt den Task-Handle auf.
    pub(super) async fn finish_prep_job(&self, model_key: usize, local: Option<Local>) {
        let mut handle_slot = self.prep_handle.lock().await;
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        if inner.prep.as_ref().map(|j| j.model) == Some(model_key) {
            inner.prep = None;
        }
        if let Some(local) = local {
            inner.set_local(model_key, local);
        }
        if inner.prep.is_none() {
            *handle_slot = None;
            self.check_wake.notify_one();
        }
    }

    /// Starts deferred checks serially after the current preparation job ends.
    pub(super) async fn deferred_check_loop(self: Arc<Self>) {
        let mut shutdown_rx = self.subscribe_shutdown();
        loop {
            tokio::select! {
                _ = self.check_wake.notified() => {}
                _ = wait_for_shutdown(&mut shutdown_rx) => return,
            }
            let next = {
                let inner = self.inner.lock().await;
                let mut pending = self.pending_checks.lock().unwrap();
                pending.retain(|slot| {
                    self.cfg.model(*slot).is_some_and(|_| {
                        matches!(
                            inner.models.get(*slot).map(|slot| &slot.local),
                            Some(Local::Unknown { .. })
                        )
                    })
                });
                pending.first().copied()
            };
            if let Some(next) = next {
                self.pending_checks.lock().unwrap().remove(&next);
                self.start_check_only(next).await;
            }
        }
    }

    pub(super) async fn mark_available_after_check(&self, model_key: usize) -> bool {
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        let matches_check = inner
            .prep
            .as_ref()
            .is_some_and(|j| j.model == model_key && j.stage == PrepStage::Checking);
        if !matches_check {
            return false;
        }
        inner.prep = None;
        inner.set_local(model_key, Local::Available);
        true
    }

    pub(super) async fn begin_finalizing(&self, model_key: usize) -> bool {
        let mut guard = self.inner.lock().await;
        if guard.lifecycle.is_shutting_down() {
            return false;
        }
        let RouterState { prep, models, .. } = &mut *guard;
        let Some(job) = prep.as_mut() else {
            return false;
        };
        if job.model != model_key
            || !matches!(job.stage, PrepStage::Checking | PrepStage::Downloading)
        {
            return false;
        }
        job.stage = PrepStage::Finalizing;
        if let Some(slot) = models.get_mut(model_key) {
            slot.updated_at = now_iso();
        }
        true
    }

    pub(super) async fn observe_download_line(
        &self,
        model_key: usize,
        line: &str,
        diagnostics: &OutputDiagnosticsHandle,
    ) {
        let (classification, warning) =
            splash_output::observe_output(diagnostics, line, Instant::now());
        self.log_output_warning(warning);
        let SplashLine::Event(event) = classification else {
            return;
        };
        self.apply_prep_event(model_key, &event).await;
    }

    pub(super) async fn apply_prep_event(&self, model_key: usize, event: &SplashEvent) {
        match event {
            SplashEvent::Loading { .. } | SplashEvent::WarmingUp { .. } | SplashEvent::Ready => {
                let mut guard = self.inner.lock().await;
                let RouterState { prep, models, .. } = &mut *guard;
                let Some(job) = prep.as_mut().filter(|j| j.model == model_key) else {
                    return;
                };
                if !matches!(
                    job.stage,
                    PrepStage::Checking | PrepStage::Downloading | PrepStage::Finalizing
                ) {
                    return;
                }
                job.loading_started = true;
                if let Some(slot) = models.get_mut(model_key) {
                    slot.updated_at = now_iso();
                }
            }
            SplashEvent::DownloadProgress {
                repo,
                done_bytes,
                total_bytes,
                percent,
            } => {
                let done_bytes = *done_bytes;
                let total_bytes = *total_bytes;
                let percent = *percent;
                let mut guard = self.inner.lock().await;
                let inner = &mut *guard;
                let (parsed_percent, updated_at) = {
                    let RouterState { prep, models, .. } = inner;
                    let Some(job) = prep.as_mut().filter(|j| j.model == model_key) else {
                        return;
                    };
                    if !matches!(
                        job.stage,
                        PrepStage::Checking | PrepStage::Downloading | PrepStage::Finalizing
                    ) {
                        return;
                    }
                    let now = Instant::now();
                    let prev = job.progress.get_or_insert_with(DownloadProgress::initial);
                    let elapsed = now.duration_since(prev.updated_instant).as_secs_f64();
                    let repo_changed = prev.repo.as_deref() != Some(repo.as_str());
                    if repo_changed {
                        prev.bytes_per_second = None;
                        prev.eta_seconds = None;
                    }
                    let delta = if repo_changed {
                        0.0
                    } else {
                        done_bytes - prev.done_bytes
                    };
                    if delta > 0.0 && elapsed >= 0.05 {
                        let rate = delta / elapsed;
                        prev.bytes_per_second = Some(rate);
                        prev.eta_seconds = (total_bytes > done_bytes && rate > 0.0)
                            .then_some((total_bytes - done_bytes) / rate);
                    }
                    prev.repo = Some(repo.clone());
                    prev.done_bytes = done_bytes;
                    prev.total_bytes = Some(total_bytes);
                    prev.percent = Some(percent.unwrap_or_else(|| {
                        if total_bytes > 0.0 {
                            (done_bytes / total_bytes * 100.0).clamp(0.0, 100.0)
                        } else {
                            0.0
                        }
                    }));
                    prev.updated_at = now_iso();
                    prev.updated_instant = now;
                    if let Some(slot) = models.get_mut(model_key) {
                        slot.updated_at = now_iso();
                    }
                    (prev.percent, prev.updated_at.clone())
                };
                // Keep the legacy top-level download list in sync as well.
                inner.downloads.insert(
                    repo.clone(),
                    json!({
                        "repo": repo,
                        "state": if parsed_percent.unwrap_or(0.0) >= 100.0 { "done" } else { "downloading" },
                        "doneBytes": done_bytes.round(),
                        "totalBytes": total_bytes.round(),
                        "percent": parsed_percent,
                        "updatedAt": updated_at,
                    }),
                );
            }
            SplashEvent::MissingModel => {}
        }
    }

    pub(super) fn log_output_warning(&self, warning: Option<OutputWarning>) {
        if let Some(warning) = warning {
            self.logger
                .warn(warning.event, &warning.message, warning.fields);
        }
    }

    pub(super) fn check_output_progress(&self, diagnostics: &OutputDiagnosticsHandle) {
        let warning = splash_output::check_no_markers(
            diagnostics,
            Instant::now(),
            splash_output::NO_MARKER_GRACE,
        );
        self.log_output_warning(warning);
    }

    pub(super) fn finish_output_phase(&self, diagnostics: &OutputDiagnosticsHandle) {
        let warning = splash_output::finish_output_phase(diagnostics, Instant::now());
        self.log_output_warning(warning);
    }

    pub(super) async fn probe_ready_status(&self, port: u16, timeout_ms: u64) -> bool {
        let url = format!("http://127.0.0.1:{port}/ready");
        let Ok(resp) = self
            .client
            .get(url)
            .timeout(Duration::from_millis(timeout_ms))
            .bearer_auth(&self.cfg.splash.api_key)
            .send()
            .await
        else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        match resp.json::<Value>().await {
            Ok(value) => splash_output::parse_ready_response(&value).unwrap_or(true),
            Err(_) => true,
        }
    }

    pub(super) async fn probe_structured_status(
        &self,
        port: u16,
        timeout_ms: u64,
    ) -> Option<StructuredStatus> {
        let url = format!("http://127.0.0.1:{port}/status");
        let resp = self
            .client
            .get(url)
            .timeout(Duration::from_millis(timeout_ms))
            .bearer_auth(&self.cfg.splash.api_key)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let value: Value = resp.json().await.ok()?;
        splash_output::parse_status_response(&value)
    }

    pub(super) async fn stop_serving_for_download(&self) {
        if self.active_count.load(Ordering::Acquire) > 0 {
            let drain = Duration::from_millis(self.cfg.splash.drain_wait_ms);
            if !drain.is_zero() {
                let deadline = Instant::now() + drain;
                let mut shutdown_rx = self.subscribe_shutdown();
                loop {
                    if self.shutdown_phase().is_shutting_down() {
                        break;
                    }
                    if self.active_count.load(Ordering::Acquire) == 0 {
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait = (deadline - now).min(Duration::from_millis(50));
                    tokio::select! {
                        _ = self.lease_notify.notified() => {}
                        _ = tokio::time::sleep(wait) => {}
                        _ = wait_for_shutdown(&mut shutdown_rx) => break,
                    }
                }
            }
        }
        if self.child.lock().await.is_some() {
            self.stop_current().await;
        }
    }
}
