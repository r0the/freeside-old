//! Persistent model catalog (`models.json`).
//!
//! Models live in a server-managed file next to the state files, not in
//! `config.json`. Every model has a stable `key` that never changes on rename
//! and is never reused after deletion. Removed entries stay in the file as
//! tombstones so old log/stat references keep their meaning and runtime slot
//! indices stay stable across restarts.

use crate::config::{Model, ModelFile, lock_config_file};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub const CATALOG_FILE: &str = "models.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default)]
    created: Option<f64>,
    /// Present for removed catalog entries (tombstones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted_at: Option<String>,
}

/// Input for adding a new model.
#[derive(Debug, Clone, Default)]
pub struct NewModel {
    pub id: String,
    pub name: Option<String>,
    pub aliases: Vec<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub created: Option<f64>,
}

#[derive(Debug, Clone)]
struct SlotEntry {
    key: String,
    name: Option<String>,
    id: String,
    aliases: Vec<String>,
    args: Vec<String>,
    env: HashMap<String, String>,
    created: f64,
    deleted_at: Option<String>,
    model: Option<Arc<Model>>,
}

#[derive(Debug)]
struct CatalogInner {
    slots: Vec<SlotEntry>,
    by_name: HashMap<String, usize>,
    default_slot: usize,
    active_count: usize,
}

#[derive(Debug)]
pub struct Catalog {
    path: PathBuf,
    inner: RwLock<CatalogInner>,
}

/// Stable key: readable ASCII slug plus a short random suffix.
fn generate_key(source: &str, taken: &HashSet<String>) -> String {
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
        if getrandom::fill(&mut bytes).is_err() {
            continue;
        }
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
            return candidate;
        }
    }
    format!("model-{}", std::process::id())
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

impl Catalog {
    pub fn path_for_state_dir(state_dir: &Path) -> PathBuf {
        state_dir.join(CATALOG_FILE)
    }

    pub fn load(path: PathBuf) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("read model catalog {}", path.display()))?;
        let file: CatalogFile = serde_json::from_str(&raw)
            .with_context(|| format!("parse model catalog {}", path.display()))?;
        let catalog = Self::from_file(path, file)?;
        Ok(Some(catalog))
    }

    fn from_file(path: PathBuf, file: CatalogFile) -> Result<Self> {
        if file.models.is_empty() {
            bail!("{}: models must not be empty", path.display());
        }
        let mut slots = Vec::with_capacity(file.models.len());
        let mut by_name = HashMap::new();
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
            let active = m.deleted_at.is_none();
            if active && m.key != m.key.trim() {
                bail!(
                    "{}: models[{i}].key must not contain surrounding whitespace",
                    path.display()
                );
            }
            let name = m.name.clone().unwrap_or_else(|| m.id.clone());
            let slot_entry = SlotEntry {
                key: m.key.clone(),
                name: Some(name.clone()),
                id: m.id.clone(),
                aliases: m.aliases.clone(),
                args: m.args.clone(),
                env: m.env.clone(),
                created: m.created.unwrap_or(0.0),
                deleted_at: m.deleted_at.clone(),
                model: None,
            };
            slots.push(slot_entry);
            if active {
                let mut accepted = vec![name];
                accepted.extend(m.aliases.iter().cloned());
                let mut seen_here = HashSet::new();
                for a in accepted {
                    if !seen_here.insert(a.clone()) {
                        continue;
                    }
                    if by_name.insert(a.clone(), i).is_some() {
                        bail!(
                            "Model name or alias \"{a}\" is used multiple times (must be unique)"
                        );
                    }
                }
            }
        }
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
        })
    }

    /// Creates a new `models.json` containing the first model.
    pub fn create_with_model(path: PathBuf, input: NewModel) -> Result<Self> {
        validate_fields(
            0,
            &input.id,
            input.name.as_deref(),
            &input.aliases,
            input.created,
        )?;
        let name = input.name.clone().unwrap_or_else(|| input.id.clone());
        let key = generate_key(&name, &HashSet::new());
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
                created: input.created,
                deleted_at: None,
            }],
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = lock_config_file(&path)?;
        let mut body = serde_json::to_vec_pretty(&file)?;
        body.push(b'\n');
        let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&temp)
                .with_context(|| format!("write {}", temp.display()))?;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            std::io::Write::write_all(&mut f, &body)?;
            f.sync_all()?;
        }
        fs::rename(&temp, &path).with_context(|| format!("replace {}", path.display()))?;
        Self::load(path)?.ok_or_else(|| anyhow!("failed to reload newly created catalog"))
    }

    /// Builds an in-memory catalog from the deprecated `models[]` in
    /// `config.json`. Nothing is written until the catalog is persisted or
    /// mutated.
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
            let name = m.name.clone().unwrap_or_else(|| m.id.clone());
            let key = generate_key(&name, &keys);
            keys.insert(key.clone());
            entries.push(CatalogModelFile {
                key,
                id: m.id.clone(),
                name: Some(name),
                aliases: m.aliases.clone(),
                args: m.args.clone(),
                env: m.env.clone(),
                created: m.created,
                deleted_at: None,
            });
        }
        // Resolve defaultModel by name/alias to key.
        let default_key = match default_model {
            Some(name) => entries
                .iter()
                .find(|m| m.name.as_deref() == Some(name) || m.aliases.iter().any(|a| a == name))
                .map(|m| m.key.clone())
                .ok_or_else(|| {
                    anyhow!("defaultModel \"{name}\" does not match any model or alias")
                })?,
            None => entries[0].key.clone(),
        };
        let file = CatalogFile {
            version: default_version(),
            default_model: Some(default_key),
            models: entries,
        };
        Self::from_file(path, file)
    }

    /// Writes a migrated in-memory catalog to disk if `models.json` does not
    /// exist yet.
    pub fn ensure_persisted(&self) -> Result<bool> {
        if self.path.is_file() {
            return Ok(false);
        }
        self.save()?;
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

    fn write_file(&self, file: &CatalogFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = lock_config_file(&self.path)?;
        let mut body = serde_json::to_vec_pretty(file)?;
        body.push(b'\n');
        let temp = self
            .path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&temp)
                .with_context(|| format!("write {}", temp.display()))?;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            std::io::Write::write_all(&mut f, &body)?;
            f.sync_all()?;
        }
        if let Err(err) = fs::rename(&temp, &self.path) {
            let _ = fs::remove_file(&temp);
            return Err(err).with_context(|| format!("replace {}", self.path.display()));
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let inner = self.inner.read().unwrap();
        let file = self.to_file(&inner);
        drop(inner);
        self.write_file(&file)
    }

    fn save_inner(&self, inner: &CatalogInner) -> Result<()> {
        let file = self.to_file(inner);
        self.write_file(&file)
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

    pub fn resolve(&self, name: &str) -> Option<usize> {
        self.inner.read().unwrap().by_name.get(name).copied()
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
        let mut by_name = HashMap::new();
        let mut active = 0usize;
        for (i, slot) in inner.slots.iter().enumerate() {
            if slot.model.is_none() {
                continue;
            }
            active += 1;
            let name = slot.name.clone().unwrap_or_else(|| slot.id.clone());
            let mut accepted = vec![name];
            accepted.extend(slot.aliases.iter().cloned());
            let mut seen = HashSet::new();
            for a in accepted {
                if !seen.insert(a.clone()) {
                    continue;
                }
                if by_name.insert(a.clone(), i).is_some() {
                    bail!("Model name or alias \"{a}\" is used multiple times (must be unique)");
                }
            }
        }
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
                    created: entry.created,
                }));
            }
        }
    }

    pub fn add(&self, input: NewModel) -> Result<Arc<Model>> {
        let mut inner = self.inner.write().unwrap();
        let index = inner.slots.len();
        validate_fields(
            index,
            &input.id,
            input.name.as_deref(),
            &input.aliases,
            input.created,
        )?;
        let name = input.name.clone().unwrap_or_else(|| input.id.clone());
        // Reject duplicate names/aliases before mutating anything.
        {
            let mut accepted = vec![name.clone()];
            accepted.extend(input.aliases.iter().cloned());
            let mut seen = HashSet::new();
            for a in accepted {
                if !seen.insert(a.clone()) {
                    continue;
                }
                if inner.by_name.contains_key(&a) {
                    bail!("Model name or alias \"{a}\" is used multiple times (must be unique)");
                }
            }
        }
        let taken = Self::taken_keys(&inner);
        let key = generate_key(&name, &taken);
        let entry = SlotEntry {
            key,
            name: Some(name),
            id: input.id,
            aliases: input.aliases,
            args: input.args,
            env: input.env,
            created: input.created.unwrap_or(0.0),
            deleted_at: None,
            model: None,
        };
        inner.slots.push(entry);
        Self::refresh_model(&mut inner, index);
        let previous = Self::rebuild_names(&mut inner);
        if let Err(err) = previous {
            inner.slots.pop();
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        if let Err(err) = self.save_inner(&inner) {
            inner.slots.pop();
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        Ok(inner.slots[index].model.clone().expect("just refreshed"))
    }

    /// Marks a catalog entry as removed (keeps a tombstone) and returns the
    /// removed model. Weights are not touched.
    pub fn remove(&self, slot: usize, new_default: Option<usize>) -> Result<Arc<Model>> {
        let mut inner = self.inner.write().unwrap();
        let Some(entry) = inner.slots.get(slot) else {
            bail!("unknown model slot {slot}");
        };
        let Some(model) = entry.model.clone() else {
            bail!("model is already removed");
        };
        if inner.active_count <= 1 {
            bail!("cannot remove the last model; add another model first");
        }
        let previous_default = inner.default_slot;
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
            inner.default_slot = new_default;
        }
        let old_deleted = inner.slots[slot].deleted_at.clone();
        inner.slots[slot].deleted_at = Some(crate::stats::now_iso());
        inner.slots[slot].model = None;
        if let Err(err) = Self::rebuild_names(&mut inner) {
            inner.slots[slot].deleted_at = old_deleted;
            inner.default_slot = previous_default;
            Self::refresh_model(&mut inner, slot);
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        if let Err(err) = self.save_inner(&inner) {
            inner.slots[slot].deleted_at = old_deleted;
            inner.default_slot = previous_default;
            Self::refresh_model(&mut inner, slot);
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        Ok(model)
    }

    pub fn set_default(&self, slot: usize) -> Result<Arc<Model>> {
        let mut inner = self.inner.write().unwrap();
        if inner
            .slots
            .get(slot)
            .map(|s| s.model.is_none())
            .unwrap_or(true)
        {
            bail!("not an active model");
        }
        let previous = inner.default_slot;
        inner.default_slot = slot;
        if let Err(err) = self.save_inner(&inner) {
            inner.default_slot = previous;
            return Err(err);
        }
        Ok(inner.slots[slot].model.clone().unwrap())
    }

    pub fn rename(
        &self,
        slot: usize,
        new_name: Option<String>,
        new_aliases: Option<Vec<String>>,
    ) -> Result<Arc<Model>> {
        let mut inner = self.inner.write().unwrap();
        if inner
            .slots
            .get(slot)
            .map(|s| s.model.is_none())
            .unwrap_or(true)
        {
            bail!("not an active model");
        }
        let old_name = inner.slots[slot].name.clone();
        let old_aliases = inner.slots[slot].aliases.clone();
        if let Some(name) = new_name {
            if name.trim().is_empty() {
                bail!("model name must not be empty");
            }
            inner.slots[slot].name = Some(name);
        }
        if let Some(aliases) = new_aliases {
            for a in &aliases {
                if a.trim().is_empty() {
                    bail!("aliases must be non-empty strings");
                }
            }
            inner.slots[slot].aliases = aliases;
        }
        Self::refresh_model(&mut inner, slot);
        if let Err(err) = Self::rebuild_names(&mut inner) {
            inner.slots[slot].name = old_name;
            inner.slots[slot].aliases = old_aliases;
            Self::refresh_model(&mut inner, slot);
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        if let Err(err) = self.save_inner(&inner) {
            inner.slots[slot].name = old_name;
            inner.slots[slot].aliases = old_aliases;
            Self::refresh_model(&mut inner, slot);
            let _ = Self::rebuild_names(&mut inner);
            return Err(err);
        }
        Ok(inner.slots[slot].model.clone().unwrap())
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
                created: None,
            },
            ModelFile {
                id: "owner/B".into(),
                name: Some("Model-B".into()),
                aliases: vec![],
                args: vec![],
                env: HashMap::new(),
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
        assert!(err.contains("unique"));
    }
}
