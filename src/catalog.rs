//! Persistent model catalog (`models.json`).
//!
//! Models live in a server-managed file next to the state files, not in
//! `config.json`. Every model has a stable `key` that never changes on rename
//! and is never reused after deletion. Removed entries stay in the file as
//! tombstones so old log/stat references keep their meaning and runtime slot
//! indices stay stable across restarts.

use crate::config::{
    GenerationDefaults, Lora, Model, ModelFile, lock_config_file, lora_from_legacy_args,
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub const CATALOG_FILE: &str = "models.json";

/// `flock` is the cross-process lock. This mutex also covers separate Catalog
/// instances in one process, where platform flock semantics must not be relied
/// on for read-modify-write serialization.
static CATALOG_PROCESS_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    models: Vec<CatalogModelFile>,
}

fn default_version() -> u32 {
    1
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogModelFile {
    key: String,
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation_defaults: Option<GenerationDefaults>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lora: Option<Lora>,
    #[serde(default)]
    created: Option<f64>,
    /// Present for removed catalog entries (tombstones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted_at: Option<String>,
}

/// Input for adding a new model.
///
/// `args` and `env` are retained for legacy callers.  The typed fields are the
/// preferred API; legacy LoRA arguments are converted only when the typed
/// `lora` field is absent.
#[derive(Clone, Default)]
pub struct NewModel {
    pub id: String,
    pub name: Option<String>,
    pub aliases: Vec<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub generation_defaults: Option<GenerationDefaults>,
    pub lora: Option<Lora>,
    pub created: Option<f64>,
}

#[derive(Clone)]
struct SlotEntry {
    key: String,
    name: Option<String>,
    id: String,
    aliases: Vec<String>,
    args: Vec<String>,
    env: HashMap<String, String>,
    generation_defaults: Option<GenerationDefaults>,
    lora: Option<Lora>,
    created: f64,
    deleted_at: Option<String>,
    model: Option<Arc<Model>>,
}

#[derive(Clone)]
struct CatalogInner {
    slots: Vec<SlotEntry>,
    by_name: HashMap<String, usize>,
    default_slot: usize,
    active_count: usize,
}

pub struct Catalog {
    path: PathBuf,
    inner: RwLock<CatalogInner>,
    /// Serializes snapshots within one Catalog instance.  The file lock below
    /// additionally serializes separate processes.
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Catalog")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// An error which is distinct from an ordinary unresolved reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogResolveError {
    AmbiguousUpstreamId { id: String, slots: Vec<usize> },
}

impl std::fmt::Display for CatalogResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AmbiguousUpstreamId { id, slots } => write!(
                f,
                "ambiguous upstream model id \"{id}\" matches active model slots {slots:?}"
            ),
        }
    }
}

impl std::error::Error for CatalogResolveError {}

#[allow(dead_code)]
pub type ResolveError = CatalogResolveError;

/// Stable key: readable ASCII slug plus a short random suffix.
fn generate_key(source: &str, taken: &HashSet<String>) -> Result<String> {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let base = if slug.is_empty() { "model" } else { slug };
    for _ in 0..64 {
        let mut bytes = [0u8; 3];
        getrandom::fill(&mut bytes).context("failed to generate a random model catalog key")?;
        let n = ((bytes[0] as u32) << 16 | (bytes[1] as u32) << 8 | bytes[2] as u32) % 36u32.pow(4);
        let mut suffix = String::new();
        let mut v = n;
        for _ in 0..4 {
            let digit = (v % 36) as u8;
            suffix.push(if digit < 10 {
                (b'0' + digit) as char
            } else {
                (b'a' + digit - 10) as char
            });
            v /= 36;
        }
        let candidate = format!("{base}-{suffix}");
        if !taken.contains(&candidate) {
            return Ok(candidate);
        }
    }
    // A PID-only fallback could collide across processes and would make key
    // generation appear successful without checking uniqueness.
    bail!("could not generate a unique model catalog key for \"{source}\"")
}

fn validate_fields(
    index: usize,
    id: &str,
    name: Option<&str>,
    aliases: &[String],
    created: Option<f64>,
) -> Result<()> {
    if id.trim().is_empty() {
        bail!("models[{index}].id is missing or empty");
    }
    if let Some(name) = name
        && name.trim().is_empty()
    {
        bail!("models[{index}].name must be a non-empty string");
    }
    for alias in aliases {
        if alias.trim().is_empty() {
            bail!("models[{index}].aliases must be a list of non-empty strings");
        }
    }
    if let Some(c) = created
        && !c.is_finite()
    {
        bail!("models[{index}].created must be a number (Unix time)");
    }
    Ok(())
}

fn validate_typed_fields(
    generation_defaults: Option<&GenerationDefaults>,
    lora: Option<&Lora>,
) -> Result<()> {
    if let Some(defaults) = generation_defaults {
        defaults.validate()?;
    }
    if let Some(lora) = lora {
        lora.validate()?;
    }
    Ok(())
}

fn typed_or_legacy_lora(args: &[String], typed: Option<Lora>) -> Result<Option<Lora>> {
    match typed {
        Some(lora) => {
            lora.validate()?;
            Ok(Some(lora))
        }
        None => lora_from_legacy_args(args),
    }
}

impl Catalog {
    pub fn path_for_state_dir(state_dir: &Path) -> PathBuf {
        state_dir.join(CATALOG_FILE)
    }

    fn read_file(path: &Path) -> Result<CatalogFile> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read model catalog {}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("parse model catalog {}", path.display()))
    }

    pub fn load(path: PathBuf) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let file = Self::read_file(&path)?;
        let catalog = Self::from_file(path, file)?;
        Ok(Some(catalog))
    }

    fn from_file(path: PathBuf, file: CatalogFile) -> Result<Self> {
        if file.models.is_empty() {
            bail!("{}: models must not be empty", path.display());
        }
        let mut slots = Vec::with_capacity(file.models.len());
        let mut keys = HashSet::new();
        for (i, m) in file.models.iter().enumerate() {
            if m.key.trim().is_empty() {
                bail!("{}: models[{i}].key must not be empty", path.display());
            }
            if !keys.insert(m.key.clone()) {
                bail!(
                    "{}: model key \"{}\" is used multiple times",
                    path.display(),
                    m.key
                );
            }
            validate_fields(i, &m.id, m.name.as_deref(), &m.aliases, m.created)?;
            validate_typed_fields(m.generation_defaults.as_ref(), m.lora.as_ref())?;
            let active = m.deleted_at.is_none();
            if active && m.key != m.key.trim() {
                bail!(
                    "{}: models[{i}].key must not contain surrounding whitespace",
                    path.display()
                );
            }
            let name = m.name.clone().unwrap_or_else(|| m.id.clone());
            let lora = typed_or_legacy_lora(&m.args, m.lora.clone())?;
            let slot_entry = SlotEntry {
                key: m.key.clone(),
                name: Some(name),
                id: m.id.clone(),
                aliases: m.aliases.clone(),
                args: m.args.clone(),
                env: m.env.clone(),
                generation_defaults: m.generation_defaults.clone(),
                lora,
                created: m.created.unwrap_or(0.0),
                deleted_at: m.deleted_at.clone(),
                model: None,
            };
            slots.push(slot_entry);
        }
        let by_name = Self::build_name_index(&slots)?;
        let mut model_slots = Vec::new();
        for (i, slot) in slots.iter_mut().enumerate() {
            if slot.deleted_at.is_none() {
                let model = Arc::new(Model {
                    key: slot.key.clone(),
                    slot: i,
                    name: slot.name.clone().unwrap_or_else(|| slot.id.clone()),
                    id: slot.id.clone(),
                    aliases: slot.aliases.clone(),
                    args: slot.args.clone(),
                    env: slot.env.clone(),
                    generation_defaults: slot.generation_defaults.clone(),
                    lora: slot.lora.clone(),
                    created: slot.created,
                });
                slot.model = Some(model.clone());
                model_slots.push((i, model));
            }
        }
        let default_slot = match file.default_model.as_deref() {
            Some(key) => slots
                .iter()
                .position(|s| s.key == key && s.deleted_at.is_none())
                .ok_or_else(|| {
                    anyhow!(
                        "{}: defaultModel \"{key}\" does not match any active model key",
                        path.display()
                    )
                })?,
            None => model_slots
                .first()
                .map(|(slot, _)| *slot)
                .ok_or_else(|| anyhow!("{}: no active models", path.display()))?,
        };
        let active_count = model_slots.len();
        Ok(Self {
            path,
            inner: RwLock::new(CatalogInner {
                slots,
                by_name,
                default_slot,
                active_count,
            }),
            write_lock: Mutex::new(()),
        })
    }

    /// Builds the name/alias index and validates all key/name/alias collisions
    /// globally.  Keys of tombstones are included because they are never
    /// reused and must not become ambiguous with an active name.
    fn build_name_index(slots: &[SlotEntry]) -> Result<HashMap<String, usize>> {
        let mut key_owners = HashMap::new();
        for (i, slot) in slots.iter().enumerate() {
            if key_owners.insert(slot.key.clone(), i).is_some() {
                bail!("Model key \"{}\" is used multiple times", slot.key);
            }
        }
        let mut by_name = HashMap::new();
        for (i, slot) in slots.iter().enumerate() {
            if slot.deleted_at.is_some() {
                continue;
            }
            let name = slot.name.clone().unwrap_or_else(|| slot.id.clone());
            let mut accepted = vec![name];
            accepted.extend(slot.aliases.iter().cloned());
            let mut seen_here = HashSet::new();
            for accepted_name in accepted {
                // Preserve the old behavior for a redundant name/alias within
                // one entry, but never allow it to collide with another entry
                // or with any stable key.
                if !seen_here.insert(accepted_name.clone()) {
                    continue;
                }
                if let Some(owner) = key_owners.get(&accepted_name) {
                    bail!(
                        "Model name or alias \"{accepted_name}\" collides with model key of slot {owner}"
                    );
                }
                if by_name.insert(accepted_name.clone(), i).is_some() {
                    bail!(
                        "Model name or alias \"{accepted_name}\" is used multiple times (must be unique)"
                    );
                }
            }
        }
        Ok(by_name)
    }

    /// Creates a new `models.json` containing the first model.
    pub fn create_with_model(path: PathBuf, input: NewModel) -> Result<Self> {
        Self::validate_new_model(&input, 0)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let process_write = CATALOG_PROCESS_WRITE_LOCK.lock().unwrap();
        let lock = lock_config_file(&path)?;
        // If another process won the creation race, add to that catalog
        // instead of replacing its snapshot with our first-model snapshot.
        if path.is_file() {
            let existing = Self::load(path.clone())?
                .ok_or_else(|| anyhow!("failed to reload existing model catalog"))?;
            drop(lock);
            drop(process_write);
            existing.add(input)?;
            return Ok(existing);
        }
        let name = input.name.clone().unwrap_or_else(|| input.id.clone());
        let key = generate_key(&name, &HashSet::new())?;
        let lora = typed_or_legacy_lora(&input.args, input.lora.clone())?;
        let file = CatalogFile {
            version: default_version(),
            default_model: Some(key.clone()),
            models: vec![CatalogModelFile {
                key,
                id: input.id,
                name: Some(name),
                aliases: input.aliases,
                args: input.args,
                env: input.env,
                generation_defaults: input.generation_defaults,
                lora,
                created: input.created,
                deleted_at: None,
            }],
        };
        Self::write_snapshot_locked(&path, &file)?;
        drop(lock);
        drop(process_write);
        Self::load(path)?.ok_or_else(|| anyhow!("failed to reload newly created catalog"))
    }

    fn validate_new_model(input: &NewModel, index: usize) -> Result<()> {
        validate_fields(
            index,
            &input.id,
            input.name.as_deref(),
            &input.aliases,
            input.created,
        )?;
        validate_typed_fields(input.generation_defaults.as_ref(), input.lora.as_ref())?;
        // Validate known legacy LoRA forms now, even when a typed value will
        // take precedence; malformed known flags should not be hidden.
        if input.lora.is_none() {
            let _ = typed_or_legacy_lora(&input.args, None)?;
        }
        Ok(())
    }

    /// Builds an in-memory catalog from the deprecated `models[]` in
    /// `config.json`. Nothing is written until the catalog is persisted or
    /// mutated. `Config::load` performs that migration explicitly.
    pub fn from_legacy(
        path: PathBuf,
        models: &[ModelFile],
        default_model: Option<&str>,
    ) -> Result<Self> {
        if models.is_empty() {
            bail!(
                "models must be defined in {}; the legacy models[] list in config.json must not be empty",
                path.display()
            );
        }
        let mut keys: HashSet<String> = HashSet::new();
        let mut entries = Vec::new();
        for (i, m) in models.iter().enumerate() {
            validate_fields(i, &m.id, m.name.as_deref(), &m.aliases, m.created)?;
            validate_typed_fields(m.generation_defaults.as_ref(), m.lora.as_ref())?;
            let name = m.name.clone().unwrap_or_else(|| m.id.clone());
            let key = generate_key(&name, &keys)?;
            keys.insert(key.clone());
            let lora = typed_or_legacy_lora(&m.args, m.lora.clone())?;
            entries.push(CatalogModelFile {
                key,
                id: m.id.clone(),
                name: Some(name),
                aliases: m.aliases.clone(),
                args: m.args.clone(),
                env: m.env.clone(),
                generation_defaults: m.generation_defaults.clone(),
                lora,
                created: m.created,
                deleted_at: None,
            });
        }
        let file = CatalogFile {
            version: default_version(),
            default_model: None,
            models: entries,
        };
        let catalog = Self::from_file(path, file)?;
        let default_slot = match default_model {
            Some(value) => catalog
                .resolve_checked(value)?
                .ok_or_else(|| anyhow!("defaultModel \"{value}\" does not match any model"))?,
            None => catalog.inner.read().unwrap().default_slot,
        };
        catalog.inner.write().unwrap().default_slot = default_slot;
        Ok(catalog)
    }

    /// Writes a migrated in-memory catalog to disk if `models.json` does not
    /// exist yet. The existence check and write are covered by the same lock.
    pub fn ensure_persisted(&self) -> Result<bool> {
        let _process_write = CATALOG_PROCESS_WRITE_LOCK.lock().unwrap();
        let _write = self.write_lock.lock().unwrap();
        let _file_lock = lock_config_file(&self.path)?;
        if self.path.is_file() {
            // Refresh a stale in-memory view if another process created the
            // catalog while this instance was waiting for the lock.
            self.reload_locked()?;
            return Ok(false);
        }
        let inner = self.inner.read().unwrap();
        let file = self.to_file(&inner);
        drop(inner);
        Self::write_snapshot_locked(&self.path, &file)?;
        Ok(true)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn to_file(&self, inner: &CatalogInner) -> CatalogFile {
        CatalogFile {
            version: default_version(),
            default_model: inner.slots.get(inner.default_slot).map(|s| s.key.clone()),
            models: inner
                .slots
                .iter()
                .map(|s| CatalogModelFile {
                    key: s.key.clone(),
                    id: s.id.clone(),
                    name: s.name.clone(),
                    aliases: s.aliases.clone(),
                    args: s.args.clone(),
                    env: s.env.clone(),
                    generation_defaults: s.generation_defaults.clone(),
                    lora: s.lora.clone(),
                    created: if s.created == 0.0 {
                        None
                    } else {
                        Some(s.created)
                    },
                    deleted_at: s.deleted_at.clone(),
                })
                .collect(),
        }
    }

    /// Writes one snapshot with a unique temporary file. The caller holds the
    /// catalog file lock, so the check/write sequence is serialized across
    /// processes as well as threads.
    fn write_snapshot_locked(path: &Path, file: &CatalogFile) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut body = serde_json::to_vec_pretty(file)?;
        body.push(b'\n');
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let filename = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| CATALOG_FILE.into());
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{filename}."))
            .suffix(".tmp")
            .tempfile_in(parent)
            .with_context(|| format!("create temporary catalog in {}", parent.display()))?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(&body)?;
        temp.as_file().sync_all()?;
        temp.persist(path)
            .map_err(|err| anyhow!("replace {}: {}", path.display(), err.error))?;
        Ok(())
    }

    /// Reloads the latest on-disk snapshot while the file lock is held. This is
    /// what prevents a stale Catalog instance from overwriting another
    /// process's read-modify-write update.
    fn reload_locked(&self) -> Result<()> {
        if !self.path.is_file() {
            return Ok(());
        }
        let file = Self::read_file(&self.path)?;
        let fresh = Self::from_file(self.path.clone(), file)?;
        let fresh_inner = fresh.inner.read().unwrap().clone();
        *self.inner.write().unwrap() = fresh_inner;
        Ok(())
    }

    /// Runs a read-modify-write transaction on a cloned snapshot. The live
    /// in-memory snapshot is replaced only after the atomic persistence step
    /// succeeds, which gives every mutation complete rollback on failure.
    fn update<T, F>(&self, operation: F) -> Result<T>
    where
        F: FnOnce(&mut CatalogInner) -> Result<T>,
    {
        let _process_write = CATALOG_PROCESS_WRITE_LOCK.lock().unwrap();
        let _write = self.write_lock.lock().unwrap();
        let _file_lock = lock_config_file(&self.path)?;
        self.reload_locked()?;
        let mut live = self.inner.write().unwrap();
        let mut candidate = live.clone();
        let result = operation(&mut candidate)?;
        let file = self.to_file(&candidate);
        Self::write_snapshot_locked(&self.path, &file)?;
        *live = candidate;
        Ok(result)
    }

    pub fn slots_len(&self) -> usize {
        self.inner.read().unwrap().slots.len()
    }

    #[allow(dead_code)]
    pub fn active_count(&self) -> usize {
        self.inner.read().unwrap().active_count
    }

    pub fn models(&self) -> Vec<Arc<Model>> {
        let inner = self.inner.read().unwrap();
        inner.slots.iter().filter_map(|s| s.model.clone()).collect()
    }

    pub fn model(&self, slot: usize) -> Option<Arc<Model>> {
        let inner = self.inner.read().unwrap();
        inner.slots.get(slot).and_then(|s| s.model.clone())
    }

    pub fn model_by_key(&self, key: &str) -> Option<Arc<Model>> {
        let inner = self.inner.read().unwrap();
        inner
            .slots
            .iter()
            .find(|s| s.key == key && s.model.is_some())
            .and_then(|s| s.model.clone())
    }

    /// Legacy name/alias lookup. Use `resolve_checked` for key and upstream-id
    /// resolution with explicit ambiguity errors.
    pub fn resolve(&self, name: &str) -> Option<usize> {
        self.inner.read().unwrap().by_name.get(name).copied()
    }

    fn resolve_inner(inner: &CatalogInner, value: &str) -> Result<Option<usize>> {
        // Precedence is intentional: stable key, then name/alias, then ID.
        if let Some(slot) = inner
            .slots
            .iter()
            .position(|s| s.deleted_at.is_none() && s.key == value)
        {
            return Ok(Some(slot));
        }
        if let Some(slot) = inner.by_name.get(value) {
            return Ok(Some(*slot));
        }
        let matches: Vec<usize> = inner
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.deleted_at.is_none() && s.id == value)
            .map(|(i, _)| i)
            .collect();
        match matches.as_slice() {
            [] => Ok(None),
            [slot] => Ok(Some(*slot)),
            _ => Err(anyhow!(CatalogResolveError::AmbiguousUpstreamId {
                id: value.to_string(),
                slots: matches,
            })),
        }
    }

    /// Checked resolution with explicit not-found and ambiguity semantics.
    /// `Ok(None)` is not found; ambiguous upstream IDs are errors.
    pub fn resolve_checked(&self, value: &str) -> Result<Option<usize>> {
        let inner = self.inner.read().unwrap();
        Self::resolve_inner(&inner, value)
    }

    #[allow(dead_code)]
    pub fn resolve_ref_checked(&self, value: &str) -> Result<Option<usize>> {
        self.resolve_checked(value)
    }

    #[allow(dead_code)]
    pub fn require_resolved(&self, value: &str) -> Result<usize> {
        self.resolve_checked(value)?
            .ok_or_else(|| anyhow!("model '{value}' not found"))
    }

    pub fn default_slot(&self) -> usize {
        self.inner.read().unwrap().default_slot
    }

    pub fn default_model(&self) -> Option<Arc<Model>> {
        let slot = self.default_slot();
        self.model(slot)
    }

    pub fn tombstones(&self) -> Vec<Value> {
        let inner = self.inner.read().unwrap();
        inner
            .slots
            .iter()
            .filter(|s| s.model.is_none())
            .map(|s| {
                serde_json::json!({
                    "key": s.key,
                    "id": s.id,
                    "name": s.name,
                    "deletedAt": s.deleted_at,
                    "slot": inner.slots.iter().position(|x| x.key == s.key),
                })
            })
            .collect()
    }

    /// Details of a removed catalog slot (tombstone).
    pub fn removed_info(&self, slot: usize) -> Option<(String, String, String)> {
        let inner = self.inner.read().unwrap();
        inner.slots.get(slot).and_then(|s| {
            if s.model.is_none() {
                Some((
                    s.key.clone(),
                    s.name.clone().unwrap_or_else(|| s.id.clone()),
                    s.id.clone(),
                ))
            } else {
                None
            }
        })
    }

    /// Active catalog entries that use the given upstream model id.
    pub fn active_with_id(&self, id: &str) -> Vec<Arc<Model>> {
        let inner = self.inner.read().unwrap();
        inner
            .slots
            .iter()
            .filter(|s| s.id == id && s.model.is_some())
            .filter_map(|s| s.model.clone())
            .collect()
    }

    pub fn slot_for_key(&self, key: &str) -> Option<usize> {
        let inner = self.inner.read().unwrap();
        inner.slots.iter().position(|s| s.key == key)
    }

    fn taken_keys(inner: &CatalogInner) -> HashSet<String> {
        inner.slots.iter().map(|s| s.key.clone()).collect()
    }

    fn rebuild_names(inner: &mut CatalogInner) -> Result<()> {
        let by_name = Self::build_name_index(&inner.slots)?;
        let active = inner
            .slots
            .iter()
            .filter(|slot| slot.deleted_at.is_none())
            .count();
        inner.by_name = by_name;
        inner.active_count = active;
        Ok(())
    }

    fn refresh_model(inner: &mut CatalogInner, slot: usize) {
        if let Some(entry) = inner.slots.get_mut(slot) {
            if entry.deleted_at.is_some() {
                entry.model = None;
            } else {
                entry.model = Some(Arc::new(Model {
                    key: entry.key.clone(),
                    slot,
                    name: entry.name.clone().unwrap_or_else(|| entry.id.clone()),
                    id: entry.id.clone(),
                    aliases: entry.aliases.clone(),
                    args: entry.args.clone(),
                    env: entry.env.clone(),
                    generation_defaults: entry.generation_defaults.clone(),
                    lora: entry.lora.clone(),
                    created: entry.created,
                }));
            }
        }
    }

    fn add_inner(inner: &mut CatalogInner, input: NewModel) -> Result<Arc<Model>> {
        let index = inner.slots.len();
        Self::validate_new_model(&input, index)?;
        let name = input.name.clone().unwrap_or_else(|| input.id.clone());
        // Check collisions before changing the candidate snapshot.
        {
            let mut accepted = vec![name.clone()];
            accepted.extend(input.aliases.iter().cloned());
            let mut seen = HashSet::new();
            for accepted_name in accepted {
                if !seen.insert(accepted_name.clone()) {
                    continue;
                }
                if inner.by_name.contains_key(&accepted_name)
                    || inner.slots.iter().any(|s| s.key == accepted_name)
                {
                    bail!(
                        "Model name or alias \"{accepted_name}\" is used multiple times or collides with a key"
                    );
                }
            }
        }
        let mut taken = Self::taken_keys(inner);
        taken.extend(inner.by_name.keys().cloned());
        let key = generate_key(&name, &taken)?;
        let lora = typed_or_legacy_lora(&input.args, input.lora.clone())?;
        let entry = SlotEntry {
            key,
            name: Some(name),
            id: input.id.clone(),
            aliases: input.aliases.clone(),
            args: input.args.clone(),
            env: input.env.clone(),
            generation_defaults: input.generation_defaults.clone(),
            lora,
            created: input.created.unwrap_or(0.0),
            deleted_at: None,
            model: None,
        };
        inner.slots.push(entry);
        Self::refresh_model(inner, index);
        Self::rebuild_names(inner)?;
        Ok(inner.slots[index].model.clone().expect("just refreshed"))
    }

    pub fn add(&self, input: NewModel) -> Result<Arc<Model>> {
        self.update(|inner| Self::add_inner(inner, input))
    }

    pub fn add_with_default(&self, input: NewModel, make_default: bool) -> Result<Arc<Model>> {
        self.update(|inner| {
            let model = Self::add_inner(inner, input)?;
            if make_default {
                inner.default_slot = model.slot;
            }
            Ok(model)
        })
    }

    /// Marks a catalog entry as removed (keeps a tombstone) and returns the
    /// removed model. Weights are not touched.
    pub fn remove(&self, slot: usize, new_default: Option<usize>) -> Result<Arc<Model>> {
        self.update(|inner| {
            let Some(entry) = inner.slots.get(slot) else {
                bail!("unknown model slot {slot}");
            };
            let Some(model) = entry.model.clone() else {
                bail!("model is already removed");
            };
            if inner.active_count <= 1 {
                bail!("cannot remove the last model; add another model first");
            }
            if inner.default_slot == slot {
                let Some(new_default) = new_default else {
                    bail!(
                        "model \"{}\" is the default model; pass --new-default or set another default first",
                        model.name
                    );
                };
                if new_default == slot {
                    bail!("new default must be a different active model");
                }
                if inner
                    .slots
                    .get(new_default)
                    .map(|s| s.model.is_none())
                    .unwrap_or(true)
                {
                    bail!("new default is not an active model");
                }
            }
            // All validation is complete before the candidate is mutated.
            if inner.default_slot == slot {
                inner.default_slot = new_default.unwrap();
            }
            inner.slots[slot].deleted_at = Some(crate::stats::now_iso());
            inner.slots[slot].model = None;
            Self::rebuild_names(inner)?;
            Ok(model)
        })
    }

    pub fn set_default(&self, slot: usize) -> Result<Arc<Model>> {
        self.update(|inner| {
            if inner
                .slots
                .get(slot)
                .map(|s| s.model.is_none())
                .unwrap_or(true)
            {
                bail!("not an active model");
            }
            inner.default_slot = slot;
            Ok(inner.slots[slot].model.clone().unwrap())
        })
    }

    pub fn rename(
        &self,
        slot: usize,
        new_name: Option<String>,
        new_aliases: Option<Vec<String>>,
    ) -> Result<Arc<Model>> {
        self.update(|inner| {
            if inner
                .slots
                .get(slot)
                .map(|s| s.model.is_none())
                .unwrap_or(true)
            {
                bail!("not an active model");
            }
            // Validate every requested value before mutating even the candidate.
            if let Some(name) = &new_name
                && name.trim().is_empty()
            {
                bail!("model name must not be empty");
            }
            if let Some(aliases) = &new_aliases
                && aliases.iter().any(|a| a.trim().is_empty())
            {
                bail!("aliases must be non-empty strings");
            }
            let mut updated_entry = inner.slots[slot].clone();
            if let Some(name) = new_name {
                updated_entry.name = Some(name);
            }
            if let Some(aliases) = new_aliases {
                updated_entry.aliases = aliases;
            }
            // Validate the complete prospective name index before changing
            // the candidate entry itself.
            let mut prospective_slots = inner.slots.clone();
            prospective_slots[slot] = updated_entry.clone();
            Self::build_name_index(&prospective_slots)?;
            inner.slots[slot] = updated_entry;
            Self::refresh_model(inner, slot);
            Self::rebuild_names(inner)?;
            Ok(inner.slots[slot].model.clone().unwrap())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_catalog(dir: &Path) -> Catalog {
        let path = dir.join(CATALOG_FILE);
        let models = vec![
            ModelFile {
                id: "owner/A".into(),
                name: Some("Model-A".into()),
                aliases: vec!["a".into()],
                args: vec![],
                env: HashMap::new(),
                generation_defaults: None,
                lora: None,
                created: None,
            },
            ModelFile {
                id: "owner/B".into(),
                name: Some("Model-B".into()),
                aliases: vec![],
                args: vec![],
                env: HashMap::new(),
                generation_defaults: None,
                lora: None,
                created: None,
            },
        ];
        Catalog::from_legacy(path, &models, None).unwrap()
    }

    #[test]
    fn keys_are_stable_unique_and_not_reused() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        let models = cat.models();
        assert_eq!(models.len(), 2);
        assert!(models[0].key.starts_with("model-a-"));
        assert_ne!(models[0].key, models[1].key);

        let key = models[0].key.clone();
        let renamed = cat.rename(0, Some("Renamed".into()), None).unwrap();
        assert_eq!(renamed.key, key);
        assert_eq!(cat.resolve("Renamed"), Some(0));
        assert_eq!(cat.resolve("Model-A"), None);

        let removed_key = cat.remove(1, None).unwrap().key.clone();
        assert_eq!(cat.active_count(), 1);
        let added = cat
            .add(NewModel {
                id: "owner/C".into(),
                name: Some("Model-B".into()),
                ..Default::default()
            })
            .unwrap();
        assert_ne!(added.key, removed_key);
        assert_eq!(added.slot, 2);

        // Reload keeps slot indices and tombstones.
        let reloaded = Catalog::load(cat.path().to_path_buf()).unwrap().unwrap();
        assert_eq!(reloaded.slots_len(), 3);
        assert_eq!(reloaded.resolve("Renamed"), Some(0));
        assert_eq!(reloaded.resolve("Model-B"), Some(2));
        assert!(reloaded.model(1).is_none());
        assert_eq!(reloaded.model(2).unwrap().key, added.key);
    }

    #[test]
    fn removing_default_requires_new_default_and_never_removes_last() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        assert!(cat.remove(0, None).is_err());
        cat.remove(0, Some(1)).unwrap();
        assert_eq!(cat.default_slot(), 1);
        assert!(cat.remove(1, None).is_err());
    }

    #[test]
    fn rejects_duplicate_name_or_alias() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        let err = cat
            .add(NewModel {
                id: "owner/C".into(),
                name: Some("a".into()),
                ..Default::default()
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains("unique") || err.contains("collides"));
    }

    #[test]
    fn checked_resolution_honors_precedence_and_rejects_ambiguous_ids() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        let key = cat.model(0).unwrap().key.clone();
        assert_eq!(cat.resolve_checked(&key).unwrap(), Some(0));
        assert_eq!(cat.resolve_checked("a").unwrap(), Some(0));
        assert_eq!(cat.resolve_checked("owner/A").unwrap(), Some(0));
        assert_eq!(cat.resolve_checked("missing").unwrap(), None);

        cat.add(NewModel {
            id: "owner/A".into(),
            name: Some("Another-A".into()),
            ..Default::default()
        })
        .unwrap();
        let err = cat.resolve_checked("owner/A").unwrap_err();
        assert!(err.downcast_ref::<CatalogResolveError>().is_some());
        assert!(err.to_string().contains("ambiguous"));
    }

    #[test]
    fn rename_validates_everything_and_rolls_back_persistence_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        cat.ensure_persisted().unwrap();
        let original = cat.model(0).unwrap();
        assert!(
            cat.rename(
                0,
                Some("Valid-but-not-applied".into()),
                Some(vec!["".into()]),
            )
            .is_err()
        );
        assert_eq!(cat.model(0).unwrap().name, original.name);

        // Make the destination unwritable as a file without touching the live
        // snapshot. The atomic persist operation then fails after validation.
        fs::remove_file(cat.path()).unwrap();
        fs::create_dir(cat.path()).unwrap();
        assert!(cat.rename(0, Some("Not-applied".into()), None).is_err());
        assert_eq!(cat.model(0).unwrap().name, original.name);
        assert_eq!(cat.model(0).unwrap().aliases, original.aliases);
    }

    #[test]
    fn key_name_collisions_are_rejected_globally() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CATALOG_FILE);
        let value = serde_json::json!({
            "version": 1,
            "defaultModel": "fixed-key",
            "models": [
                {"key": "fixed-key", "id": "owner/A", "name": "A"},
                {"key": "other-key", "id": "owner/B", "name": "fixed-key"}
            ]
        });
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let err = Catalog::load(path).unwrap_err();
        assert!(err.to_string().contains("collides"));
    }

    #[test]
    fn add_with_default_is_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        cat.ensure_persisted().unwrap();
        let previous_default = cat.default_slot();
        let model = cat
            .add_with_default(
                NewModel {
                    id: "owner/C".into(),
                    name: Some("Model-C".into()),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        assert_eq!(cat.default_slot(), model.slot);
        assert_ne!(previous_default, model.slot);

        let before = cat.models();
        assert!(
            cat.add_with_default(
                NewModel {
                    id: "owner/invalid".into(),
                    name: Some("".into()),
                    ..Default::default()
                },
                true,
            )
            .is_err()
        );
        assert_eq!(cat.models().len(), before.len());
        assert_eq!(cat.default_slot(), model.slot);
    }

    #[test]
    fn concurrent_catalog_instances_do_not_lose_updates() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        cat.ensure_persisted().unwrap();
        let path = cat.path().to_path_buf();
        let first = Catalog::load(path.clone()).unwrap().unwrap();
        let second = Catalog::load(path).unwrap().unwrap();
        let mut threads = Vec::new();
        for (index, catalog) in [first, second].into_iter().enumerate() {
            threads.push(std::thread::spawn(move || {
                catalog.add(NewModel {
                    id: format!("owner/concurrent-{index}"),
                    name: Some(format!("Concurrent-{index}")),
                    ..Default::default()
                })
            }));
        }
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        let loaded = Catalog::load(cat.path().to_path_buf()).unwrap().unwrap();
        assert_eq!(loaded.models().len(), 4);
        assert!(loaded.resolve("Concurrent-0").is_some());
        assert!(loaded.resolve("Concurrent-1").is_some());
    }

    #[test]
    fn typed_model_fields_and_legacy_lora_are_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let cat = tmp_catalog(dir.path());
        let model = cat
            .add(NewModel {
                id: "owner/C".into(),
                name: Some("Model-C".into()),
                args: vec!["--lora=adapter".into(), "--unknown".into()],
                generation_defaults: Some(GenerationDefaults {
                    temperature: Some(0.5),
                    top_p: Some(0.9),
                    top_k: Some(40),
                }),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            model.generation_defaults.as_ref().unwrap().temperature,
            Some(0.5)
        );
        assert_eq!(model.lora.as_ref().unwrap().id, "adapter");
        let loaded = Catalog::load(cat.path().to_path_buf()).unwrap().unwrap();
        assert_eq!(
            loaded.model(2).unwrap().lora.as_ref().unwrap().id,
            "adapter"
        );
    }
}
