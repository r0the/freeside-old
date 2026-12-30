use super::Manager;
use crate::catalog::NewModel;
use crate::config::Model;
use crate::error::ApiError;
use crate::logger::Logger;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn bad_request(err: anyhow::Error) -> ApiError {
    ApiError::new(400, "invalid_model", format!("{err:#}"))
}

fn conflict(err: anyhow::Error) -> ApiError {
    ApiError::new(409, "model_conflict", format!("{err:#}"))
}

impl Manager {
    pub fn model_json(&self, model: &Model) -> Value {
        json!({
            "key": model.key,
            "slot": model.slot,
            "id": model.id,
            "name": model.name,
            "aliases": model.aliases,
            "generationDefaults": model.generation_defaults.clone(),
            "lora": model.lora.clone(),
            "created": model.created,
            "default": model.slot == self.cfg.default_model(),
        })
    }

    pub async fn lora_availability(&self, slot: usize) -> Result<Value, ApiError> {
        let model = self
            .cfg
            .model(slot)
            .ok_or_else(|| ApiError::new(404, "model_not_found", "model is not active"))?;
        let Some(lora) = model.lora.clone() else {
            return Err(ApiError::new(
                409,
                "lora_not_configured",
                "model has no LoRA adapter",
            ));
        };
        let availability_lora = lora.clone();
        let available =
            tokio::task::spawn_blocking(move || crate::lora::availability(&availability_lora))
                .await
                .map_err(|err| {
                    ApiError::new(500, "internal_error", format!("lora task failed: {err}"))
                })?
                .map_err(|err| ApiError::new(409, "lora_error", err))?;
        Ok(json!({
            "object": "model.lora",
            "key": model.key.clone(),
            "id": lora.id.clone(),
            "available": available,
        }))
    }

    pub async fn download_lora(self: &Arc<Self>, slot: usize) -> Result<Value, ApiError> {
        let model = self
            .cfg
            .model(slot)
            .ok_or_else(|| ApiError::new(404, "model_not_found", "model is not active"))?;
        let Some(lora) = model.lora.clone() else {
            return Err(ApiError::new(
                409,
                "lora_not_configured",
                "model has no LoRA adapter",
            ));
        };
        crate::lora::ensure_downloaded(&lora)
            .await
            .map_err(|err| ApiError::new(409, "lora_download_failed", err))?;
        if self.cfg.model(slot).is_none() {
            return Err(ApiError::new(404, "model_not_found", "model is not active"));
        }
        Ok(json!({
            "object": "model.lora.download",
            "key": model.key.clone(),
            "id": lora.id.clone(),
            "available": true,
        }))
    }

    pub async fn catalog_models_json(&self) -> Value {
        let inner = self.inner.lock().await;
        let models: Vec<Value> = self
            .cfg
            .models()
            .iter()
            .map(|m| {
                let mut value = self.model_json(m);
                if let Some(obj) = value.as_object_mut() {
                    let availability = inner.model_availability_json(m.slot);
                    if !availability.is_null() {
                        obj.insert("availability".into(), availability);
                    }
                }
                value
            })
            .collect();
        json!({
            "object": "model.catalog",
            "defaultModel": self.cfg.default_model_name(),
            "models": models,
            "removed": self.cfg.catalog.tombstones(),
        })
    }

    pub async fn add_model(self: &Arc<Self>, input: NewModel) -> Result<Value, ApiError> {
        self.add_model_with_default(input, false).await
    }

    pub async fn add_model_with_default(
        self: &Arc<Self>,
        input: NewModel,
        make_default: bool,
    ) -> Result<Value, ApiError> {
        let cfg = self.cfg.clone();
        let model =
            tokio::task::spawn_blocking(move || cfg.add_model_with_default(input, make_default))
                .await
                .map_err(|err| {
                    ApiError::new(500, "internal_error", format!("catalog task failed: {err}"))
                })?
                .map_err(bad_request)?;
        {
            let mut inner = self.inner.lock().await;
            inner.ensure_model_slots(self.cfg.model_slots());
        }
        self.logger.event(
            "info",
            "model.catalog.add",
            &format!("Added model {} ({})", model.name, model.key),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                ("upstreamModel", json!(model.id)),
            ]),
        );
        // Check availability in the background via the normal prep flow.
        let _ = self.start_check_only(model.slot).await;
        Ok(self.model_json(&model))
    }

    pub async fn remove_model(
        &self,
        slot: usize,
        new_default: Option<usize>,
    ) -> Result<Value, ApiError> {
        let model = self
            .cfg
            .model(slot)
            .ok_or_else(|| ApiError::new(404, "model_not_found", "model is not active"))?;
        let _op = self.operation_lock.lock().await;
        {
            let inner = self.inner.lock().await;
            if inner.serving.current_model() == Some(slot) {
                return Err(ApiError::new(
                    409,
                    "model_in_use",
                    format!(
                        "Model {} is currently loaded; switch to another model first",
                        model.name
                    ),
                ));
            }
            if inner.pending_switch == Some(slot) {
                return Err(ApiError::new(
                    409,
                    "model_in_use",
                    format!("A switch to {} is in progress", model.name),
                ));
            }
            if inner.prep.as_ref().is_some_and(|j| j.model == slot) {
                return Err(ApiError::new(
                    409,
                    "model_in_use",
                    format!("A preparation job for {} is running", model.name),
                ));
            }
            if inner.active.values().any(|r| r.model_key == model.key) {
                return Err(ApiError::new(
                    409,
                    "model_in_use",
                    format!("Requests for {} are still running", model.name),
                ));
            }
            // Grants increment active_count before the HTTP request is
            // registered in inner.active. Refuse removal while any grant is
            // outstanding, including that small post-grant window.
            if self.active_count.load(Ordering::Acquire) > 0 {
                return Err(ApiError::new(
                    409,
                    "model_in_use",
                    "Requests are still granted or running",
                ));
            }
        }
        let cfg = self.cfg.clone();
        let removed = tokio::task::spawn_blocking(move || cfg.remove_model(slot, new_default))
            .await
            .map_err(|err| {
                ApiError::new(500, "internal_error", format!("catalog task failed: {err}"))
            })?
            .map_err(conflict)?;
        // Fail any requests queued for the removed model.
        let mut failed = Vec::new();
        {
            let mut q = self.queue.lock().await;
            let mut keep = std::collections::VecDeque::new();
            while let Some(entry) = q.pop_front() {
                if entry.model == slot {
                    failed.push(entry);
                } else {
                    keep.push_back(entry);
                }
            }
            *q = keep;
        }
        for entry in failed {
            let _ = entry.tx.send(Err(ApiError::new(
                404,
                "model_not_found",
                format!("model '{}' was removed", removed.name),
            )));
        }
        self.wake.notify_one();
        self.logger.event(
            "info",
            "model.catalog.remove",
            &format!(
                "Removed model {} ({}) from the catalog (weights kept)",
                removed.name, removed.key
            ),
            Logger::with_fields(vec![
                ("model", json!(removed.name)),
                ("modelKey", json!(removed.key)),
                ("upstreamModel", json!(removed.id)),
            ]),
        );
        Ok(self.model_json(&removed))
    }

    pub async fn set_default_model(&self, slot: usize) -> Result<Value, ApiError> {
        let cfg = self.cfg.clone();
        let model = tokio::task::spawn_blocking(move || cfg.set_default_model(slot))
            .await
            .map_err(|err| {
                ApiError::new(500, "internal_error", format!("catalog task failed: {err}"))
            })?
            .map_err(conflict)?;
        self.logger.event(
            "info",
            "model.catalog.default",
            &format!("Default model is now {} ({})", model.name, model.key),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
            ]),
        );
        Ok(self.model_json(&model))
    }

    pub async fn rename_model(
        &self,
        slot: usize,
        name: Option<String>,
        aliases: Option<Vec<String>>,
    ) -> Result<Value, ApiError> {
        let cfg = self.cfg.clone();
        let model = tokio::task::spawn_blocking(move || cfg.rename_model(slot, name, aliases))
            .await
            .map_err(|err| {
                ApiError::new(500, "internal_error", format!("catalog task failed: {err}"))
            })?
            .map_err(conflict)?;
        self.logger.event(
            "info",
            "model.catalog.rename",
            &format!("Model {} ({}) updated", model.name, model.key),
            Logger::with_fields(vec![
                ("model", json!(model.name)),
                ("modelKey", json!(model.key)),
                ("upstreamModel", json!(model.id)),
            ]),
        );
        Ok(self.model_json(&model))
    }

    /// Deletes the weights of a model entry that was already removed from the
    /// catalog. Requires an explicit confirmation token (the model key).
    pub async fn delete_model_weights(
        &self,
        slot: usize,
        confirmation: &str,
    ) -> Result<Value, ApiError> {
        let Some((key, name, id)) = self.cfg.catalog.removed_info(slot) else {
            return Err(ApiError::new(
                409,
                "model_not_removed",
                "Remove the model from the catalog before deleting its weights",
            ));
        };
        if confirmation.trim() != key {
            return Err(ApiError::new(
                400,
                "confirmation_required",
                format!("To delete the weights, confirm with the model key \"{key}\""),
            ));
        }
        let shared = self.cfg.catalog.active_with_id(&id);
        if !shared.is_empty() {
            let names: Vec<String> = shared.iter().map(|m| m.name.clone()).collect();
            return Err(ApiError::new(
                409,
                "weights_in_use",
                format!(
                    "Weights of {} are still used by: {}. Refusing to delete shared weights",
                    id,
                    names.join(", ")
                ),
            ));
        }
        {
            let inner = self.inner.lock().await;
            if let Some(current) = inner.serving.current_model()
                && self.cfg.model(current).is_some_and(|m| m.id == id)
            {
                return Err(ApiError::new(
                    409,
                    "weights_in_use",
                    "The model is currently loaded by Splash",
                ));
            }
            if let Some(job) = inner.prep.as_ref()
                && self.cfg.model(job.model).is_some_and(|m| m.id == id)
            {
                return Err(ApiError::new(
                    409,
                    "weights_in_use",
                    "A preparation job is using these weights",
                ));
            }
        }
        let id_for_task = id.clone();
        let removal =
            tokio::task::spawn_blocking(move || crate::runtime::remove_model(&id_for_task))
                .await
                .map_err(|err| {
                    ApiError::new(500, "internal_error", format!("delete task failed: {err}"))
                })?
                .map_err(|err| ApiError::new(409, "weights_delete_failed", format!("{err:#}")))?;
        self.logger.event(
            "info",
            "model.weights.delete",
            &format!(
                "Deleted weights of {} ({}; {} freed)",
                name, id, removal.bytes_freed
            ),
            Logger::with_fields(vec![
                ("model", json!(name)),
                ("modelKey", json!(key)),
                ("upstreamModel", json!(id)),
                ("bytesFreed", json!(removal.bytes_freed)),
                ("pinOwnersRemoved", json!(removal.pin_owners_removed)),
                ("pinsRemoved", json!(removal.pins_removed)),
                ("snapshotsRemoved", json!(removal.snapshots_removed)),
                ("blobsRemoved", json!(removal.blobs_removed)),
                ("resolvedRemoved", json!(removal.resolved_removed)),
            ]),
        );
        Ok(json!({
            "object": "model.weights.delete",
            "key": key,
            "id": id,
            "name": name,
            "pinOwnersRemoved": removal.pin_owners_removed,
            "pinsRemoved": removal.pins_removed,
            "snapshotsRemoved": removal.snapshots_removed,
            "blobsRemoved": removal.blobs_removed,
            "bytesFreed": removal.bytes_freed,
            "resolvedRemoved": removal.resolved_removed,
        }))
    }
}
