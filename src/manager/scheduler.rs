use super::Manager;
use super::state::ModelRef;
use crate::error::ApiError;
use crate::logger::Logger;
use crate::shutdown::{shutting_down_error, wait_for_shutdown};
use serde_json::{Map, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueKind {
    Request,
    Switch,
}

fn model_not_found_error() -> ApiError {
    ApiError::new(404, "model_not_found", "model is not configured")
}

#[derive(Clone, Copy)]
enum PreviousSource {
    Current,
    Switch,
}

pub(super) struct QueueEntry {
    /// Slot is kept for compatibility with catalog management code. The
    /// snapshot is authoritative for status and grant identity.
    pub(super) model: usize,
    pub(super) model_ref: ModelRef,
    pub(super) kind: QueueKind,
    pub(super) created_at: Instant,
    pub(super) tx: oneshot::Sender<Result<Grant, ApiError>>,
}

pub struct Grant {
    /// Actual ready model identity, bound to `instance_id`.
    pub model: ModelRef,
    pub previous_model: Option<ModelRef>,
    pub instance_id: u64,
    pub lease: Option<Lease>,
}

pub struct Lease {
    manager: Arc<Manager>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.manager.active_count.fetch_sub(1, Ordering::AcqRel);
        self.manager.lease_notify.notify_waiters();
    }
}

impl Manager {
    pub async fn acquire(
        self: &Arc<Self>,
        model: usize,
        kind: QueueKind,
    ) -> Result<Grant, ApiError> {
        let mut shutdown_rx = self.subscribe_shutdown();
        if self.cfg.model(model).is_none() {
            return Err(model_not_found_error());
        }
        let rx = {
            let mut inner = self.inner.lock().await;
            if inner.lifecycle.is_shutting_down() {
                return Err(shutting_down_error());
            }
            // Re-check after taking the state lock: catalog removal and queue
            // insertion must not race into a grant for a removed model.
            let Some(model_ref) = self
                .cfg
                .model(model)
                .map(|model| ModelRef::from_model(&model))
            else {
                return Err(model_not_found_error());
            };
            inner.next_queue_id += 1;
            let (tx, rx) = oneshot::channel();
            // Keep inner locked across the queue push so begin/force_shutdown
            // (which holds inner while draining) cannot interleave: no entry
            // can be added after shutdown starts.
            let mut q = self.queue.lock().await;
            q.push_back(QueueEntry {
                model,
                model_ref,
                kind,
                created_at: Instant::now(),
                tx,
            });
            drop(q);
            drop(inner);
            self.wake.notify_one();
            rx
        };
        let result = tokio::select! {
            res = rx => match res {
                Ok(res) => res,
                Err(_) => Err(shutting_down_error()),
            },
            _ = wait_for_shutdown(&mut shutdown_rx) => Err(shutting_down_error()),
        };
        match result {
            Ok(grant) => {
                if self.shutdown_phase().is_shutting_down() {
                    drop(grant);
                    return Err(shutting_down_error());
                }
                Ok(grant)
            }
            Err(err) => Err(err),
        }
    }

    async fn drain_queue_with_error(&self, err: ApiError) {
        let drained: Vec<QueueEntry> = {
            let mut q = self.queue.lock().await;
            q.drain(..).collect()
        };
        for entry in drained {
            let _ = entry.tx.send(Err(err.clone()));
        }
    }

    pub(super) async fn scheduler_loop(self: Arc<Self>) {
        let mut shutdown_rx = self.subscribe_shutdown();
        loop {
            if self.shutdown_phase().is_shutting_down() {
                self.drain_queue_with_error(shutting_down_error()).await;
                return;
            }
            let front_model = loop {
                if self.shutdown_phase().is_shutting_down() {
                    self.drain_queue_with_error(shutting_down_error()).await;
                    return;
                }
                {
                    let mut q = self.queue.lock().await;
                    while let Some(f) = q.front() {
                        if f.tx.is_closed() {
                            q.pop_front();
                        } else {
                            break;
                        }
                    }
                    if let Some(f) = q.front() {
                        break f.model;
                    }
                }
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        self.drain_queue_with_error(shutting_down_error()).await;
                        return;
                    }
                }
            };

            if self.cfg.model(front_model).is_none() {
                // The model was removed from the catalog while queued.
                let mut failed = Vec::new();
                {
                    let mut q = self.queue.lock().await;
                    let mut keep = VecDeque::new();
                    while let Some(e) = q.pop_front() {
                        if e.model == front_model {
                            failed.push(e);
                        } else {
                            keep.push_back(e);
                        }
                    }
                    *q = keep;
                }
                for e in failed {
                    let _ = e.tx.send(Err(model_not_found_error()));
                }
                continue;
            }

            let current_ready = {
                let inner = self.inner.lock().await;
                self.ready_identity_from_state(&inner)
            };
            let ready_for_front = current_ready.as_ref().is_some_and(|identity| {
                identity.model.slot == front_model
                    && self
                        .cfg
                        .model(front_model)
                        .is_some_and(|model| model.key == identity.model.key)
            });

            if ready_for_front {
                self.grant_ready_entries(front_model, PreviousSource::Current)
                    .await;
                continue;
            }

            // Model switch required. `switch_to` captures the previous model
            // after taking the operation lock, rather than at enqueue time.
            match self.switch_to(front_model).await {
                Ok(_) => {
                    self.grant_ready_entries(front_model, PreviousSource::Switch)
                        .await;
                }
                Err(err) => {
                    if self.shutdown_phase().is_shutting_down() {
                        self.drain_queue_with_error(shutting_down_error()).await;
                        return;
                    }
                    // Fail waiting entries for this model, but leave entries
                    // for other models queued.
                    let mut failed = Vec::new();
                    {
                        let mut q = self.queue.lock().await;
                        let mut keep = VecDeque::new();
                        while let Some(e) = q.pop_front() {
                            if e.model == front_model {
                                failed.push(e);
                            } else {
                                keep.push_back(e);
                            }
                        }
                        *q = keep;
                    }
                    for e in failed {
                        let _ = e.tx.send(Err(err.clone()));
                    }
                    self.wake.notify_one();
                }
            }
        }
    }

    /// Grant consecutive entries for an already ready model. State and queue
    /// locks are taken in the same inner -> queue order as acquire/status, and
    /// the ready identity is re-read for every grant.
    async fn grant_ready_entries(
        self: &Arc<Self>,
        front_model: usize,
        previous_source: PreviousSource,
    ) {
        loop {
            if self.shutdown_phase().is_shutting_down() {
                return;
            }
            let (entry, identity, lease, previous) = {
                let inner = self.inner.lock().await;
                if inner.lifecycle.is_shutting_down() {
                    return;
                }
                let Some(identity) = self.ready_identity_from_state(&inner) else {
                    return;
                };
                if identity.model.slot != front_model {
                    return;
                }
                let previous = match previous_source {
                    PreviousSource::Current => Some(identity.model.clone()),
                    PreviousSource::Switch => inner.last_model.clone(),
                };
                // A removed or replaced catalog entry must never be granted
                // using an old snapshot. Stable keys, not display names, are
                // the identity check across renames.
                let Some(current) = self.cfg.model(front_model) else {
                    return;
                };
                if current.key != identity.model.key {
                    return;
                }
                let mut q = self.queue.lock().await;
                while let Some(f) = q.front() {
                    if f.tx.is_closed() {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                let entry = match q.front() {
                    Some(f) if f.model == front_model => q.pop_front(),
                    _ => None,
                };
                let Some(entry) = entry else { return };
                let lease = if entry.kind == QueueKind::Request {
                    self.active_count.fetch_add(1, Ordering::AcqRel);
                    Some(Lease {
                        manager: self.clone(),
                    })
                } else {
                    None
                };
                (entry, identity, lease, previous)
            };

            if entry.model_ref.key != identity.model.key {
                let _ = entry.tx.send(Err(model_not_found_error()));
                continue;
            }
            let _ = entry.tx.send(Ok(Grant {
                model: identity.model.clone(),
                previous_model: previous,
                instance_id: identity.instance_id,
                lease,
            }));
        }
    }

    pub(super) async fn is_shutting_down(&self) -> bool {
        self.inner.lock().await.lifecycle.is_shutting_down()
    }

    async fn switch_to(self: &Arc<Self>, target: usize) -> Result<(), ApiError> {
        let mut shutdown_rx = self.subscribe_shutdown();
        if self.cfg.model(target).is_none() {
            return Err(model_not_found_error());
        }
        loop {
            if self.shutdown_phase().is_shutting_down() {
                return Err(shutting_down_error());
            }
            let checking = {
                let inner = self.inner.lock().await;
                inner.is_checking(target)
            };
            if !checking {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = wait_for_shutdown(&mut shutdown_rx) => return Err(shutting_down_error()),
            }
        }
        let _operation = tokio::select! {
            guard = self.operation_lock.clone().lock_owned() => guard,
            _ = wait_for_shutdown(&mut shutdown_rx) => return Err(shutting_down_error()),
        };
        if self.shutdown_phase().is_shutting_down() {
            return Err(shutting_down_error());
        }
        // Catalog removal also takes operation_lock. Re-check after acquiring
        // it so a queued target cannot disappear between the first check and
        // the actual switch.
        let Some(target_model) = self.cfg.model(target) else {
            return Err(model_not_found_error());
        };
        let target_ref = ModelRef::from_model(&target_model);
        if let Some(err) = self.model_unavailable_error(target).await {
            return Err(err);
        }
        let previous = {
            let mut inner = self.inner.lock().await;
            if inner.lifecycle.is_shutting_down() || self.shutdown_phase().is_shutting_down() {
                return Err(shutting_down_error());
            }
            inner.remember_model_ref(target_ref.clone());
            inner.pending_switch = Some(target);
            inner
                .serving
                .current_model()
                .and_then(|slot| self.model_ref_for_slot(&inner, slot))
        };
        let switch_started = Instant::now();
        let active_at_start = self.active_count.load(Ordering::Acquire);
        let previous_name = previous
            .as_ref()
            .map(|model| model.name.clone())
            .unwrap_or_else(|| "-".into());
        self.logger.event(
            "info",
            "model.switch",
            &format!("Model switch {} -> {}", previous_name, target_ref.name),
            Logger::with_fields(vec![
                ("model", json!(target_ref.name.clone())),
                ("modelKey", json!(target_ref.key.clone())),
            ]),
        );

        let outcome: Result<(), ApiError> = async {
            if previous.is_some() && self.active_count.load(Ordering::Acquire) > 0 {
                let drain = Duration::from_millis(self.cfg.splash.drain_wait_ms);
                if !drain.is_zero() {
                    let deadline = Instant::now() + drain;
                    loop {
                        if self.shutdown_phase().is_shutting_down() {
                            return Err(shutting_down_error());
                        }
                        if self.active_count.load(Ordering::Acquire) == 0 {
                            break;
                        }
                        let now = Instant::now();
                        if now >= deadline {
                            self.logger.warn(
                                "model.switch.drain_timeout",
                                "Drain timeout expired; terminating running requests",
                                Map::new(),
                            );
                            break;
                        }
                        let wait = (deadline - now).min(Duration::from_millis(50));
                        tokio::select! {
                            _ = self.lease_notify.notified() => {}
                            _ = tokio::time::sleep(wait) => {}
                            _ = wait_for_shutdown(&mut shutdown_rx) => {
                                return Err(shutting_down_error());
                            }
                        }
                    }
                }
            }

            if self.shutdown_phase().is_shutting_down() {
                return Err(shutting_down_error());
            }
            if previous.is_some() || self.child.lock().await.is_some() {
                self.stop_current().await;
            }
            if self.shutdown_phase().is_shutting_down() {
                return Err(shutting_down_error());
            }

            match self.start_model(target).await {
                Ok(()) => {
                    let elapsed = switch_started.elapsed().as_millis() as u64;
                    let mut inner = self.inner.lock().await;
                    inner.last_switch_ms = Some(elapsed);
                    inner.last_model = previous.clone();
                    drop(inner);
                    self.logger.event(
                        "info",
                        "model.switch.done",
                        &format!(
                            "Model {} ready after {} ms (drain started with {} active requests)",
                            target_ref.name, elapsed, active_at_start
                        ),
                        Logger::with_fields(vec![
                            ("model", json!(target_ref.name.clone())),
                            ("modelKey", json!(target_ref.key.clone())),
                        ]),
                    );
                    Ok(())
                }
                Err(super::supervisor::StartFailure::Shutdown) => Err(shutting_down_error()),
                Err(super::supervisor::StartFailure::Message(message)) => {
                    let unavailable = if self.cfg.model(target).is_some() {
                        self.model_unavailable_error(target).await
                    } else {
                        Some(model_not_found_error())
                    };
                    if let Some(err) = unavailable {
                        self.logger.event(
                            "info",
                            "model.switch.unavailable",
                            &format!(
                                "Model {} was not started: not available locally or still downloading",
                                target_ref.name
                            ),
                            Logger::with_fields(vec![
                                ("model", json!(target_ref.name.clone())),
                                ("modelKey", json!(target_ref.key.clone())),
                                ("upstreamModel", json!(target_ref.upstream_id.clone())),
                            ]),
                        );
                        Err(err)
                    } else {
                        self.logger.error(
                            "model.switch.failed",
                            &format!("Model switch failed: {message}"),
                            Logger::with_fields(vec![
                                ("model", json!(target_ref.name.clone())),
                                ("modelKey", json!(target_ref.key.clone())),
                                ("upstreamModel", json!(target_ref.upstream_id.clone())),
                            ]),
                        );
                        Err(ApiError::engine_failed(message))
                    }
                }
            }
        }
        .await;

        {
            let mut inner = self.inner.lock().await;
            inner.pending_switch = None;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::RouterState;
    use super::*;
    use crate::config::Config;
    use crate::shutdown::ShutdownPhase;
    use crate::stats::StatsEngine;
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
    use tokio::sync::{Mutex, Notify, watch};

    fn test_config(dir: &Path) -> Arc<Config> {
        let path = dir.join("config.json");
        let raw = json!({
            "listen": { "port": 18080 },
            "splash": {
                "command": "true",
                "port": 18081,
                "stateFile": dir.join("state.json").to_string_lossy(),
            },
            "models": [
                { "id": "owner/Model-A", "name": "Model-A" },
                { "id": "owner/Model-B", "name": "Model-B" },
            ],
        });
        std::fs::write(&path, raw.to_string()).unwrap();
        Arc::new(Config::load(&path).unwrap())
    }

    fn test_manager(cfg: Arc<Config>) -> Arc<Manager> {
        let model_slots = cfg.model_slots();
        let (shutdown, keepalive) = watch::channel(ShutdownPhase::Running);
        Arc::new(Manager {
            cfg,
            logger: Logger::new(None),
            client: reqwest::Client::new(),
            proxy_started_at: String::new(),
            proxy_started_instant: Instant::now(),
            inner: Mutex::new(RouterState::new(model_slots)),
            stats: Arc::new(StatsEngine::in_memory(Logger::new(None))),
            queue: Mutex::new(VecDeque::new()),
            wake: Notify::new(),
            lease_notify: Notify::new(),
            active_count: AtomicUsize::new(0),
            child: Mutex::new(None),
            prep_handle: Mutex::new(None),
            pending_checks: StdMutex::new(BTreeSet::new()),
            check_wake: Notify::new(),
            operation_lock: Arc::new(Mutex::new(())),
            shutdown,
            _shutdown_keepalive: keepalive,
            shutdown_finished: AtomicBool::new(false),
            serving_pid: AtomicI32::new(0),
            prep_pid: AtomicI32::new(0),
        })
    }

    #[tokio::test]
    async fn grants_bind_ready_model_and_instance_for_request_and_switch() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(test_config(dir.path()));
        let model = mgr.cfg.model(0).unwrap();
        let model_ref = ModelRef::from_model(&model);
        let instance = {
            let mut inner = mgr.inner.lock().await;
            let (instance, _, _) = inner.begin_serving(0, &model.name, &model.id);
            inner.remember_model_ref(model_ref.clone());
            inner.set_starting_pid(Some(4711));
            assert!(inner.mark_serving_ready(0).is_some());
            instance
        };

        let (request_tx, request_rx) = oneshot::channel();
        let (switch_tx, switch_rx) = oneshot::channel();
        {
            let mut queue = mgr.queue.lock().await;
            queue.push_back(QueueEntry {
                model: 0,
                model_ref: model_ref.clone(),
                kind: QueueKind::Request,
                created_at: Instant::now(),
                tx: request_tx,
            });
            queue.push_back(QueueEntry {
                model: 0,
                model_ref: model_ref.clone(),
                kind: QueueKind::Switch,
                created_at: Instant::now(),
                tx: switch_tx,
            });
        }
        let previous = ModelRef {
            slot: 0,
            key: "previous-key".into(),
            name: "Previous".into(),
            upstream_id: "owner/previous".into(),
        };
        mgr.inner.lock().await.last_model = Some(previous.clone());
        mgr.grant_ready_entries(0, PreviousSource::Switch).await;

        let request_grant = request_rx.await.unwrap().unwrap();
        let switch_grant = switch_rx.await.unwrap().unwrap();
        for grant in [&request_grant, &switch_grant] {
            assert_eq!(grant.model, model_ref);
            assert_eq!(grant.instance_id, instance);
            assert_eq!(grant.previous_model, Some(previous.clone()));
        }
        assert!(request_grant.lease.is_some());
        assert!(switch_grant.lease.is_none());
        drop(request_grant);
        drop(switch_grant);
        assert_eq!(mgr.active_count.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn live_stats_use_stable_keys_and_keep_display_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(test_config(dir.path()));
        let model = mgr.cfg.model(0).unwrap();
        let model_ref = ModelRef::from_model(&model);
        let id = mgr
            .begin_request(
                "POST",
                "/v1/chat/completions",
                model_ref.clone(),
                None,
                false,
                None,
                false,
                None,
            )
            .await;
        mgr.finish_request(id, Some(200), "ok", None, None).await;

        let stats = mgr.stats_snapshot("all").await;
        assert_eq!(stats["byModelKey"][model_ref.key.as_str()]["total"], 1);
        assert_eq!(stats["byModel"][model_ref.name.as_str()]["total"], 1);
    }

    #[tokio::test]
    async fn queued_status_uses_snapshot_after_catalog_remove() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_manager(test_config(dir.path()));
        let model = mgr.cfg.model(1).unwrap();
        let model_ref = ModelRef::from_model(&model);
        {
            let mut inner = mgr.inner.lock().await;
            inner.remember_model_ref(model_ref.clone());
            inner.begin_serving(1, &model.name, &model.id);
            inner.pending_switch = Some(1);
            inner.last_model = Some(model_ref.clone());
        }
        let (tx, _rx) = oneshot::channel();
        mgr.queue.lock().await.push_back(QueueEntry {
            model: 1,
            model_ref: model_ref.clone(),
            kind: QueueKind::Request,
            created_at: Instant::now(),
            tx,
        });
        mgr.cfg.remove_model(1, None).unwrap();

        let status = mgr.status_snapshot("all").await;
        assert_eq!(
            status["proxy"]["queued"][0]["model"].as_str(),
            Some(model_ref.name.as_str())
        );
        assert_eq!(
            status["proxy"]["queued"][0]["modelKey"].as_str(),
            Some(model_ref.key.as_str())
        );
        assert_eq!(
            status["proxy"]["currentModel"].as_str(),
            Some(model_ref.name.as_str())
        );
        assert_eq!(
            status["proxy"]["lastModel"].as_str(),
            Some(model_ref.name.as_str())
        );
        assert_eq!(
            status["proxy"]["pendingSwitch"].as_str(),
            Some(model_ref.name.as_str())
        );
        assert_eq!(
            status["proxy"]["upstreamModel"].as_str(),
            Some(model_ref.upstream_id.as_str())
        );
    }
}
