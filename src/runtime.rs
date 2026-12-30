//! Runtime dependency management.
//!
//! Freeside supervises one Splash instance, so Splash is a hard runtime
//! dependency. Splash ships as a self-contained payload (a Python
//! environment, a Metal engine binary, a server package and a launcher),
//! not as a script with external dependencies. This module locates that
//! payload, reports its version, and checks the version against the
//! output adapter in [`crate::splash_output`], which parses Splash's
//! human-readable output and is therefore version-dependent.
//!
//! The core never invokes a package manager. A payload is installed from
//! a release archive into a versioned directory; a system-wide Splash
//! installation may be *detected* and reported, but is never modified.
//!
//! See `docs/adr/0003-installation-and-service-account.md`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Where the Splash payload is looked for, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplashSource {
    /// A payload Freeside installed itself.
    Bundled,
    /// A Splash found on `PATH` or in a well-known location.
    System,
    /// A path the operator configured explicitly.
    Configured,
}

impl SplashSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SplashSource::Bundled => "bundled",
            SplashSource::System => "system",
            SplashSource::Configured => "configured",
        }
    }
}

/// The identity of an installed Splash payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplashPayload {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    pub source: SplashSource,
    /// `release.json` marks a packaged install; a source checkout has no
    /// such file and a different internal layout.
    #[serde(default)]
    pub packaged: bool,
}

impl SplashPayload {
    /// Whether this payload meets the output adapter's minimum version.
    ///
    /// The adapter accepts Splash 1.9 and newer. The fixtures in
    /// `tests/fixtures/splash_output/` are adapter regression tests, not a
    /// per-version runtime allowlist.
    pub fn is_supported(&self) -> bool {
        version_supported(&self.version)
    }
}

/// The minimum Splash `major.minor` accepted by the output adapter.
pub const MIN_SUPPORTED_VERSION: &str = "1.9";

/// Human-readable reason for a Splash version below the supported minimum.
pub fn unsupported_version_message(version: &str) -> String {
    format!(
        "Splash {version} is not supported by the output adapter (requires Splash {MIN_SUPPORTED_VERSION} or newer)"
    )
}

/// Whether a Splash version meets the adapter's minimum version.
///
/// This is a minimum-version check (`major.minor >= 1.9`), not a
/// per-version fixture check. Older or unparseable versions are reported
/// as unsupported so `doctor` can say so instead of silently mis-parsing
/// the status output.
pub fn version_supported(version: &str) -> bool {
    let Ok((major, minor)) = parse_semver(version) else {
        return false;
    };
    (major, minor) >= (1, 9)
}

/// Splits `1.9.2` into `(1, 9)`. Versions without a minor part are read
/// as `(major, 0)`.
fn parse_semver(version: &str) -> Result<(u32, u32)> {
    let trimmed = version.trim();
    let trimmed = trimmed
        .strip_prefix('v')
        .unwrap_or(trimmed)
        .split(['-', '+'])
        .next()
        .unwrap_or(trimmed);
    let mut parts = trimmed.split('.');
    let major: u32 = parts
        .next()
        .and_then(|p| p.trim().parse().ok())
        .context("version has no major part")?;
    let minor: u32 = parts
        .next()
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or(0);
    Ok((major, minor))
}

/// Reads `release.json` from a payload root.
///
/// The file is written by Splash's release process and carries the
/// version, the commit it was built from, and whether the build tree was
/// clean.
pub fn read_release_json(root: &Path) -> Result<SplashPayload> {
    let path = root.join("release.json");
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("no release.json in {}", root.display()))?;
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("release.json in {} is not valid JSON", root.display()))?;
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .with_context(|| format!("release.json in {} has no version", root.display()))?
        .to_string();
    let commit = value
        .get("commit")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    Ok(SplashPayload {
        version,
        commit,
        root: Some(root.display().to_string()),
        source: SplashSource::Bundled,
        packaged: true,
    })
}

/// The layout of an installed Splash payload.
///
/// A packaged payload resolves its interpreter and engine relative to
/// its own root; a source checkout uses a virtual environment and a build
/// directory instead.
pub struct SplashLayout {
    pub root: PathBuf,
    /// Whether this is a packaged install, i.e. it has a `release.json`.
    pub packaged: bool,
}

impl SplashLayout {
    /// The layout of an installed payload.
    pub fn of(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            packaged: root.join("release.json").is_file(),
        }
    }

    /// The launcher that `splash.command` must point at.
    ///
    /// The Homebrew formula installs a small shell wrapper; a payload
    /// carries its own launcher script.
    pub fn launcher(&self) -> Option<PathBuf> {
        let candidates = [
            self.root.join("install/launcher.py"),
            self.root.join("bin/splash"),
            self.root.join("splash"),
        ];
        candidates.into_iter().find(|p| p.is_file())
    }

    /// The interpreter of a packaged payload.
    pub fn interpreter(&self) -> Option<PathBuf> {
        let candidate = self.root.join("python/bin/python3");
        candidate.is_file().then_some(candidate)
    }

    /// The engine binary of a packaged payload.
    pub fn engine(&self) -> Option<PathBuf> {
        let candidate = self.root.join("engine/splash");
        candidate.is_file().then_some(candidate)
    }

    /// Whether this payload carries its own interpreter.
    ///
    /// A packaged payload does; a source checkout uses a virtual
    /// environment instead.
    pub fn has_interpreter(&self) -> bool {
        self.interpreter().is_some()
    }

    /// The command that starts this payload.
    ///
    /// A packaged payload carries a Python launcher that must be run
    /// through the payload's own interpreter, and it needs
    /// `PYTHONPATH` pointing at the payload root so the launcher can
    /// import its sibling packages. A source checkout instead has a
    /// launcher script that can be executed directly.
    ///
    /// `SPLASH_DATA_DIR` is deliberately **not** set: Splash then uses its
    /// standard `~/Library/Application Support/Splash/models` store, the
    /// same store a system installation uses. That keeps existing models
    /// visible when switching to the bundled payload, and it matches
    /// where Splash always keeps `runtime/` and `pin-owners/`.
    pub fn command(&self) -> Option<SplashCommand> {
        let launcher = self.launcher()?;
        if launcher.extension().is_some_and(|ext| ext == "py") {
            let interpreter = self.interpreter()?;
            return Some(SplashCommand {
                program: interpreter,
                prefix_args: vec![launcher.display().to_string()],
                env: vec![("PYTHONPATH".to_string(), self.root.display().to_string())],
            });
        }
        Some(SplashCommand {
            program: launcher,
            prefix_args: Vec::new(),
            env: Vec::new(),
        })
    }
}

/// The directory a payload is installed into.
///
/// Versioned, so an update never overwrites a working installation and
/// an old version can be removed once the new one is verified.
pub fn install_dir(base: &Path, version: &str) -> PathBuf {
    base.join(version)
}

/// The base directory for payloads.
///
/// Defaults to `~/Library/Application Support/Freeside/runtime/splash`,
/// matching where the macOS app installs the core.
pub fn default_base() -> PathBuf {
    crate::config::expand_home("~/Library/Application Support/Freeside/runtime/splash")
}

/// Lists the payload versions installed under `base`, newest first.
///
/// Versions are compared numerically, not lexically, so `1.10` sorts
/// after `1.9`.
pub fn list_installed(base: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut versions: Vec<String> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.path().is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "data" {
                return None;
            }
            parse_semver(&name).ok()?;
            Some(name)
        })
        .collect();
    versions.sort_by(|a, b| {
        let pa = parse_semver(a).unwrap_or((0, 0));
        let pb = parse_semver(b).unwrap_or((0, 0));
        pb.cmp(&pa).then_with(|| a.cmp(b))
    });
    versions
}

/// Reads the version of an installed payload directory.
pub fn installed_version(base: &Path) -> Option<String> {
    let versions = list_installed(base);
    versions.first().cloned()
}

/// Finds the bundled Splash payload.
///
/// Only the bundled payload is supported: there is no configured/system/PATH
/// fallback. `configured` and `search_paths` remain in the signature for
/// compatibility with older callers/tests but are ignored.
pub fn locate(
    base: &Path,
    _configured: Option<&str>,
    _search_paths: &[PathBuf],
) -> Option<SplashPayload> {
    let version = installed_version(base)?;
    let root = install_dir(base, &version);
    let mut payload = read_release_json(&root).ok()?;
    payload.source = SplashSource::Bundled;
    Some(payload)
}

/// One entry of the model inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEntry {
    /// The model's id as configured, e.g. `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL`.
    pub id: String,
    /// The name shown in the model store.
    pub name: String,
    /// Size of the weights in bytes, if they could be determined.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Whether the weights are present locally.
    pub available: bool,
}

/// The model store of Splash.
///
/// Splash keeps a tree of symlinks: `.selections`, `meta-models` and
/// vendor directories point into `.resolved/<digest>`, whose metadata
/// lives in `.metadata/<digest>`. The weights are *not* here — they are
/// blobs in the HuggingFace cache.
pub struct ModelStore {
    pub root: PathBuf,
}

impl ModelStore {
    /// Reads the store under a Splash data directory.
    pub fn open(data_dir: &Path) -> Option<Self> {
        let root = data_dir.join("models");
        root.is_dir().then_some(Self { root })
    }

    /// The store Splash uses by default for a packaged install.
    pub fn default_store() -> Option<Self> {
        Self::open(&crate::config::expand_home(
            "~/Library/Application Support/Splash",
        ))
    }

    /// The HuggingFace cache of the current user.
    pub fn cache_dir() -> PathBuf {
        std::env::var_os("HF_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::config::expand_home("~/.cache/huggingface"))
            .join("hub")
    }

    /// The selection links of the store.
    ///
    /// Each link name ends in the digest of the resolved model, which is
    /// how a selection maps to a resolved directory.
    pub fn selections(&self) -> Vec<Selection> {
        let mut found = Vec::new();
        for group in ["meta-models", "unsloth", "meta-llama"] {
            let dir = self.root.join(group);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if !path.is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let Ok(target) = fs::read_link(&path) else {
                    continue;
                };
                let digest = target
                    .file_name()
                    .map(|d| d.to_string_lossy().to_string())
                    .unwrap_or_default();
                found.push(Selection {
                    id: format!("{group}/{name}"),
                    name: name.clone(),
                    digest,
                    path: path.clone(),
                });
            }
        }
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found
    }

    /// The size of the weights backing a resolved model.
    ///
    /// The resolved assembly's `model.json` identifies the exact HuggingFace
    /// repositories, revisions and files used by this selection. In
    /// particular, the resolved digest is not a HuggingFace commit and the
    /// selection id does not describe all of the sources in an assembly.
    #[allow(dead_code)]
    pub fn weight_size(&self, selection: &Selection) -> Option<u64> {
        self.weight_size_in(&Self::cache_dir(), selection)
    }

    /// Testable variant of [`ModelStore::weight_size`] with an explicit cache.
    #[allow(dead_code)]
    pub fn weight_size_in(&self, cache_dir: &Path, selection: &Selection) -> Option<u64> {
        self.inventory_size_in(cache_dir, selection)
    }

    /// Whether all files needed by the selection's resolved assembly are present.
    #[allow(dead_code)]
    pub fn is_available(&self, selection: &Selection) -> bool {
        self.is_available_in(&Self::cache_dir(), selection)
    }

    /// Testable variant of [`ModelStore::is_available`] with an explicit cache.
    #[allow(dead_code)]
    pub fn is_available_in(&self, cache_dir: &Path, selection: &Selection) -> bool {
        self.inventory_size_in(cache_dir, selection).is_some()
    }

    /// Builds the inventory using an explicit HuggingFace cache directory.
    pub fn model_entries_in(&self, cache_dir: &Path) -> Vec<ModelEntry> {
        self.selections()
            .into_iter()
            .map(|selection| {
                let (available, size_bytes) = self.selection_inventory_in(cache_dir, &selection);
                ModelEntry {
                    id: selection.id,
                    name: selection.name,
                    size_bytes,
                    available,
                }
            })
            .collect()
    }

    fn selection_inventory_in(
        &self,
        cache_dir: &Path,
        selection: &Selection,
    ) -> (bool, Option<u64>) {
        match self.inventory_size_in(cache_dir, selection) {
            Some(size) => (true, Some(size)),
            None => (false, None),
        }
    }

    fn inventory_size_in(&self, cache_dir: &Path, selection: &Selection) -> Option<u64> {
        let resolved = self.resolved_assembly_dir(selection)?;
        let record = read_assembly_record(&resolved.join("model.json"))?;
        let sources = record.get("sources")?.as_object()?;
        if sources.is_empty() {
            return None;
        }

        // Validate all source entries before using the removal code's source
        // collector. A partially readable assembly must not produce a plausible
        // but incomplete inventory result.
        for source in sources.values() {
            let repo = source.get("repo")?.as_str()?;
            let revision = source.get("revision")?.as_str()?;
            let repo_name = cache_repo_name(repo)?;
            if !valid_cache_repo_name(&repo_name) || !valid_cache_revision(revision) {
                return None;
            }
        }

        let files = assembly_cache_files(&record)?;
        if files.is_empty() {
            return None;
        }

        // Use the collector extracted from read_assembly_sources for the
        // repository/revision set, without adding a repository inferred from
        // selection.id.
        let mut repo_commits = HashMap::new();
        collect_assembly_sources(&record, &mut repo_commits);
        if repo_commits.is_empty() {
            return None;
        }

        // Every source named by the assembly must have its exact snapshot.
        // Other snapshots in the same repository are irrelevant to inventory.
        for (repo, revisions) in &repo_commits {
            for revision in revisions {
                let snapshot = cache_dir.join(repo).join("snapshots").join(revision);
                if !snapshot.is_dir() {
                    return None;
                }
            }
        }

        // Only files explicitly listed by the resolved assembly contribute to
        // the size. Resolve symlinks so multiple snapshot links to one blob are
        // counted once within this selection.
        let mut blobs = HashSet::new();
        let mut total = 0u64;
        for file in files {
            let path = cache_dir
                .join(&file.repo)
                .join("snapshots")
                .join(&file.revision)
                .join(&file.relative);
            let metadata = fs::metadata(&path).ok()?;
            if !metadata.is_file() {
                return None;
            }
            let blob = fs::canonicalize(&path).ok()?;
            if blobs.insert(blob) {
                total = total.checked_add(metadata.len())?;
            }
        }

        // Preserve the old inventory's conservative treatment of empty or
        // incomplete weight directories.
        (total > 0).then_some(total)
    }

    fn resolved_assembly_dir(&self, selection: &Selection) -> Option<PathBuf> {
        let digest = Path::new(&selection.digest);
        let mut components = digest.components();
        if !matches!(components.next(), Some(std::path::Component::Normal(_)))
            || components.next().is_some()
        {
            return None;
        }

        // A selection link normally resolves directly to the assembly. Prefer
        // that target when it has the expected digest, while retaining the
        // store-root path as a fallback for manually constructed selections.
        if let Ok(linked) = fs::canonicalize(&selection.path)
            && linked.file_name().and_then(|name| name.to_str()) == Some(selection.digest.as_str())
        {
            return Some(linked);
        }
        Some(self.root.join(".resolved").join(&selection.digest))
    }
}

/// A selection link in the model store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The store path of the selection, e.g. `unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL`.
    pub id: String,
    /// The name of the selection.
    pub name: String,
    /// The digest of the resolved model.
    pub digest: String,
    /// The link itself.
    pub path: PathBuf,
}

/// Maps a store path to the HuggingFace cache directory name.
///
/// The cache uses `models--<org>--<repo>`; the store uses
/// `<org>/<repo>:<quantization>`. The quantization suffix is not part
/// of the repository name, so it must be dropped before the lookup.
fn cache_repo_name(selection_id: &str) -> Option<String> {
    let (org, rest) = selection_id.split_once('/')?;
    if org.is_empty() || rest.is_empty() {
        return None;
    }
    // The cache directory name cannot contain ':'.
    let repo = rest.split(':').next().unwrap_or(rest);
    if repo.is_empty() {
        return None;
    }
    Some(format!("models--{org}--{repo}"))
}

/// The dependency report shown in `doctor` and the status page.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyReport {
    pub splash: SplashReport,
    pub models: Vec<ModelEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplashReport {
    /// The version of the Splash that will be used, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub source: SplashSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Whether the adapter understands this version's output.
    pub supported: bool,
    /// Set when the version is not supported by the adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Builds the dependency report.
///
/// `configured` is the operator's `splash.command`, `base` the payload
/// directory. A missing Splash is reported, not an error: the server
/// reports it through `doctor` and the status page.
pub fn report(base: &Path, configured: Option<&str>, search_paths: &[PathBuf]) -> DependencyReport {
    let payload = locate(base, configured, search_paths);
    let splash = match payload {
        Some(payload) => {
            let supported = payload.is_supported();
            SplashReport {
                warning: if supported {
                    None
                } else {
                    Some(unsupported_version_message(&payload.version))
                },
                version: Some(payload.version),
                source: payload.source,
                root: payload.root,
                supported,
            }
        }
        None => SplashReport {
            version: None,
            source: SplashSource::Bundled,
            root: None,
            supported: false,
            warning: Some(
                "Bundled Splash payload not found; install it with `freeside deps install`"
                    .to_string(),
            ),
        },
    };
    let models = model_entries();
    DependencyReport { splash, models }
}

/// Builds the model inventory from the store.
pub fn model_entries() -> Vec<ModelEntry> {
    let Some(store) = ModelStore::default_store() else {
        return Vec::new();
    };
    store.model_entries_in(&ModelStore::cache_dir())
}

/// Builds the model inventory from explicit store and HuggingFace cache paths.
#[allow(dead_code)]
pub fn model_entries_in(store_root: &Path, cache_dir: &Path) -> Vec<ModelEntry> {
    ModelStore {
        root: store_root.to_path_buf(),
    }
    .model_entries_in(cache_dir)
}

/// The JSON shape of the report, as served by `/v1/proxy/deps`.
pub fn report_json(report: &DependencyReport) -> Value {
    json!({
        "splash": report.splash,
        "models": report.models,
    })
}

/// The status fragment added to the `/status` document.
pub fn status_json(report: &DependencyReport) -> Value {
    let mut splash = Map::new();
    if let Some(version) = &report.splash.version {
        splash.insert("version".into(), json!(version));
    }
    splash.insert("source".into(), json!(report.splash.source.as_str()));
    splash.insert("supported".into(), json!(report.splash.supported));
    if let Some(warning) = &report.splash.warning {
        splash.insert("warning".into(), json!(warning));
    }
    let models: Vec<Value> = report
        .models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "name": m.name,
                "available": m.available,
                "sizeBytes": m.size_bytes,
            })
        })
        .collect();
    json!({ "splash": Value::Object(splash), "models": models })
}

/// Checks that an installed payload is complete.
///
/// A payload needs its launcher and its engine binary. A packaged
/// payload additionally needs its own interpreter, because its launcher
/// is a Python script rather than an executable. A partially copied
/// payload is detected here rather than at the first model load.
pub fn payload_is_complete(root: &Path) -> bool {
    let layout = SplashLayout::of(root);
    if layout.launcher().is_none() || layout.engine().is_none() {
        return false;
    }
    if layout.packaged && !layout.has_interpreter() {
        return false;
    }
    true
}

/// Where a payload is unpacked to, and whether it already exists.
pub fn payload_target(base: &Path, version: &str) -> PathBuf {
    install_dir(base, version)
}

/// The directories searched for a system-wide Splash installation.
///
/// LaunchAgents and GUI apps start with a minimal `PATH` that omits
/// Homebrew and per-user bin directories, so those are searched
/// explicitly.
pub fn search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            paths.push(dir);
        }
    }
    for dir in [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        crate::config::expand_home("~/.local/bin"),
    ] {
        if !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    paths
}

/// The command that starts Splash, preferring the bundled payload.
///
/// The bundled payload is used when one is installed and the operator did
/// not configure an explicit path. Otherwise the configured command is
/// resolved the usual way: an absolute path, a name on `PATH`, or a
/// well-known location.
///
/// The returned command is what Freeside spawns; the payload's launcher
/// is started through its interpreter, because a packaged payload carries
/// a Python launcher rather than an executable.
pub fn resolve_splash_command(
    base: &Path,
    _configured: &str,
    _search_paths: &[PathBuf],
) -> Option<SplashCommand> {
    let version = installed_version(base)?;
    let root = install_dir(base, &version);
    SplashLayout::of(&root).command()
}

/// A resolved command that starts Splash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplashCommand {
    /// The program to execute.
    pub program: PathBuf,
    /// Arguments that precede the Splash arguments.
    pub prefix_args: Vec<String>,
    /// Environment variables the Splash process needs.
    pub env: Vec<(String, String)>,
}

impl SplashCommand {
    /// The full argument list for a `splash serve` invocation.
    pub fn args(&self, splash_args: &[String]) -> Vec<String> {
        let mut all = self.prefix_args.clone();
        all.extend(splash_args.iter().cloned());
        all
    }
}

/// Validates a version string for use as a directory name.
///
/// The version becomes a path element, so it must not contain a
/// separator or any other character that could escape the directory.
pub fn validate_version(version: &str) -> Result<()> {
    let trimmed = version.trim();
    if trimmed.is_empty() {
        bail!("Splash version must not be empty");
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        bail!("Splash version must not contain path separators");
    }
    if trimmed.starts_with('.') {
        bail!("Splash version must not start with a dot");
    }
    if trimmed == "data" {
        bail!("Splash version must not be \"data\" (reserved for the model store)");
    }
    Ok(())
}

/// Installs a Splash payload from a `.tar.gz` archive.
///
/// The archive is unpacked into a temporary directory first and moved
/// into place afterwards, so a failed install never leaves a
/// half-written payload behind. The version is taken from the archive's
/// `release.json`; the archive must contain it.
///
/// A payload is never installed over an existing one of the same
/// version: the operator decides whether to remove it first.
pub fn install_payload(base: &Path, archive: &Path) -> Result<SplashPayload> {
    // The base directory must exist before a staging directory can be
    // created next to the payloads.
    fs::create_dir_all(base).with_context(|| format!("cannot create {}", base.display()))?;

    let file = fs::File::open(archive)
        .with_context(|| format!("cannot open payload archive {}", archive.display()))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);
    // The archive is unpacked as the user who runs the install, so
    // restoring timestamps and modes from the archive must not be
    // attempted: it fails without root on some filesystems, and the
    // payload's own permissions are what the installer decides.
    tar.set_preserve_permissions(false);
    tar.set_preserve_mtime(false);

    let staging = tempfile::tempdir_in(base.parent().unwrap_or(base))
        .context("cannot create a staging directory for the payload")?;
    let staging_path = staging.path().to_path_buf();

    // Refuse entries that would escape the staging directory.
    for entry in tar.entries().context("cannot read the payload archive")? {
        let mut entry = entry.context("cannot read a payload archive entry")?;
        let path = entry
            .path()
            .context("payload archive entry has no path")?
            .to_path_buf();
        let display = path.display().to_string();
        if path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            bail!("payload archive contains a path traversal entry: {display}");
        }
        // The archive is unpacked as the user who runs the install, so
        // restoring timestamps and modes from the archive must not be
        // attempted: it fails without root on some filesystems, and the
        // payload's own permissions are what the installer decides.
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(staging_path.join(&path))
                .with_context(|| format!("cannot create payload directory {display}"))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(staging_path.join(parent))
                .with_context(|| format!("cannot create payload directory for {display}"))?;
        }
        // `unpack_in` appends the entry's path to the destination and
        // creates the intermediate directories; `unpack` would treat the
        // destination as the file's own path.
        entry
            .unpack_in(&staging_path)
            .with_context(|| format!("cannot unpack payload entry {display}"))?;
    }

    // The archive may wrap the payload in a single top-level directory.
    let root = locate_release_json(&staging_path)?;
    let version = read_release_json(&root)?.version;
    validate_version(&version)?;

    let target = payload_target(base, &version);
    if target.exists() {
        bail!(
            "Splash {version} is already installed at {}; remove it first",
            target.display()
        );
    }
    fs::create_dir_all(base).with_context(|| format!("cannot create {}", base.display()))?;
    fs::create_dir_all(base).with_context(|| format!("cannot create {}", base.display()))?;
    fs::rename(&root, &target)
        .with_context(|| format!("cannot move the unpacked payload to {}", target.display()))?;
    staging.close().ok();

    let mut payload = read_release_json(&target)?;
    payload.source = SplashSource::Bundled;
    Ok(payload)
}

/// Finds the directory that holds `release.json` below `root`.
///
/// A payload archive usually contains the payload directly, but it may
/// also wrap it in one directory.
fn locate_release_json(root: &Path) -> Result<PathBuf> {
    if root.join("release.json").is_file() {
        return Ok(root.to_path_buf());
    }
    let entries = fs::read_dir(root).with_context(|| format!("cannot read {}", root.display()))?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() && path.join("release.json").is_file() {
            return Ok(path);
        }
    }
    bail!("payload archive does not contain a release.json")
}

/// Removes an installed payload version.
///
/// Only the payload directory is removed. The model store lives in
/// Splash's own Application Support directory and is left untouched, so
/// existing models remain available to any remaining or reinstalled
/// payload.
pub fn remove_payload(base: &Path, version: &str) -> Result<()> {
    validate_version(version)?;
    let target = payload_target(base, version);
    if !target.is_dir() {
        bail!("Splash {version} is not installed in {}", base.display());
    }
    fs::remove_dir_all(&target).with_context(|| format!("cannot remove {}", target.display()))?;
    Ok(())
}

/// Name of the payload archive shipped next to the binary or inside the app bundle.
pub const PAYLOAD_ARCHIVE_NAME: &str = "splash-payload.tar.gz";

/// Finds the Splash payload archive shipped with Freeside.
///
/// The archive can be overridden with `FREESIDE_SPLASH_PAYLOAD`; otherwise
/// `splash-payload.tar.gz` is looked for next to the executable and in the
/// macOS app bundle's `Resources` directory.
pub fn bundled_payload_archive() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("FREESIDE_SPLASH_PAYLOAD") {
        let value = value.to_string_lossy();
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            let path = crate::config::expand_home(trimmed);
            if path.is_file() {
                return Some(path);
            }
            return None;
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    bundled_payload_archive_in(dir)
}

fn bundled_payload_archive_in(exe_dir: &Path) -> Option<PathBuf> {
    [
        exe_dir.join(PAYLOAD_ARCHIVE_NAME),
        exe_dir.join("Resources").join(PAYLOAD_ARCHIVE_NAME),
        exe_dir
            .join("..")
            .join("Resources")
            .join(PAYLOAD_ARCHIVE_NAME),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Result of `deps update`.
#[derive(Debug, Clone)]
pub struct PayloadUpdate {
    pub payload: SplashPayload,
    pub removed: Vec<String>,
}

/// Installs a new payload version and removes the superseded ones.
///
/// The new payload is installed and checked for completeness first; only
/// then are older versions removed. If the new payload is incomplete it is
/// discarded and the existing versions stay untouched.
pub fn update_payload(base: &Path, archive: &Path) -> Result<PayloadUpdate> {
    let payload = install_payload(base, archive)?;
    let new_root = payload_target(base, &payload.version);
    if !payload_is_complete(&new_root) {
        let _ = remove_payload(base, &payload.version);
        bail!(
            "Splash {} payload in {} is incomplete (missing launcher, engine or interpreter); existing payloads were kept",
            payload.version,
            new_root.display()
        );
    }
    let mut removed = Vec::new();
    for version in list_installed(base) {
        if version == payload.version {
            continue;
        }
        remove_payload(base, &version)?;
        removed.push(version);
    }
    Ok(PayloadUpdate { payload, removed })
}

/// Result of removing a model from the Splash store and cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRemoval {
    pub id: String,
    pub pin_owners_removed: usize,
    pub pins_removed: usize,
    pub snapshots_removed: usize,
    pub blobs_removed: usize,
    pub bytes_freed: u64,
    pub resolved_removed: bool,
}

/// Removes a model: its store selection first, then the cache entries that
/// no other selection pins.
pub fn remove_model(model_id: &str) -> Result<ModelRemoval> {
    let store = ModelStore::default_store().with_context(|| "Splash model store not found")?;
    let pin_owners = crate::config::expand_home("~/Library/Application Support/Splash/pin-owners");
    remove_model_in(&store.root, &ModelStore::cache_dir(), &pin_owners, model_id)
}

/// Removes a model given explicit store, cache and pin-owner directories.
///
/// The selection link is removed first. Its `pin-owners` record and
/// `refs/splash/<owner>` references are deleted afterwards; a snapshot and
/// its blobs are removed only when no remaining reference pins them.
pub fn remove_model_in(
    store_root: &Path,
    cache_dir: &Path,
    pin_owners_dir: &Path,
    model_id: &str,
) -> Result<ModelRemoval> {
    validate_model_id(model_id)?;
    let selection_path = store_root.join(model_id);
    let meta = fs::symlink_metadata(&selection_path).with_context(|| {
        format!(
            "model '{model_id}' is not installed in {}",
            store_root.display()
        )
    })?;
    if !meta.file_type().is_symlink() {
        bail!(
            "refusing to remove {}: not a model selection link",
            selection_path.display()
        );
    }

    let resolved = fs::canonicalize(&selection_path).ok();
    if let Some(resolved) = &resolved
        && assembly_is_held(resolved)
    {
        bail!("model '{model_id}' is being served; stop it, then remove it");
    }

    let selection_canonical = fs::canonicalize(selection_path.parent().unwrap_or(store_root))
        .unwrap_or_else(|_| selection_path.parent().unwrap_or(store_root).to_path_buf())
        .join(
            selection_path
                .file_name()
                .map(|name| name.to_os_string())
                .unwrap_or_default(),
        );

    // Collect the cache repositories/commits the selection's assembly refers
    // to, before its links disappear.
    let mut repo_commits: HashMap<String, HashSet<String>> = HashMap::new();
    if let Some(repo) = cache_repo_name(model_id) {
        repo_commits.entry(repo).or_default();
    }
    if let Some(resolved) = &resolved {
        read_assembly_sources(&resolved.join("model.json"), &mut repo_commits);
    }

    // Find the pin-owners records that belong to this selection path.
    let mut owners = HashSet::new();
    let mut owner_records = Vec::new();
    if let Ok(entries) = fs::read_dir(pin_owners_dir) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_hex_digest(&name, 64) || !path.is_file() {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(record) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(link) = record.get("link").and_then(Value::as_str) else {
                continue;
            };
            let record_path = Path::new(link);
            if record_path == selection_path || record_path == selection_canonical {
                owners.insert(name);
                owner_records.push(path);
            }
        }
    }

    // The selection goes first. If this fails, no cache data has been
    // touched yet.
    fs::remove_file(&selection_path)
        .with_context(|| format!("cannot remove selection {}", selection_path.display()))?;

    // Retire the selection's pins and pin-owner records.
    let mut pins_removed = 0usize;
    for owner in &owners {
        pins_removed += remove_owner_pins(cache_dir, owner, &mut repo_commits);
    }
    let mut pin_owners_removed = 0usize;
    for record in owner_records {
        if fs::remove_file(&record).is_ok() {
            pin_owners_removed += 1;
        }
    }

    // Remove snapshots and blobs that are no longer referenced by any pin or
    // cache ref. Shared blobs are kept as long as another snapshot links them.
    let mut snapshots_removed = 0usize;
    let mut blobs_removed = 0usize;
    let mut bytes_freed = 0u64;
    let mut repos: Vec<_> = repo_commits.into_iter().collect();
    repos.sort_by(|a, b| a.0.cmp(&b.0));
    for (repo_name, commits) in repos {
        let repo_dir = cache_dir.join(&repo_name);
        if !repo_dir.is_dir() {
            continue;
        }
        let mut referenced_commits = HashSet::new();
        collect_ref_commits(&repo_dir.join("refs"), &mut referenced_commits);
        for commit in commits {
            if !is_hex_digest(&commit, 40) && !is_hex_digest(&commit, 64) {
                continue;
            }
            if referenced_commits.contains(&commit) {
                continue;
            }
            let snapshot = repo_dir.join("snapshots").join(&commit);
            if snapshot.is_dir() {
                fs::remove_dir_all(&snapshot).with_context(|| {
                    format!("cannot remove cache snapshot {}", snapshot.display())
                })?;
                snapshots_removed += 1;
            }
            remove_empty_dir(&repo_dir.join("snapshots"));
        }
        let (removed, freed) = remove_unreferenced_blobs(&repo_dir)?;
        blobs_removed += removed;
        bytes_freed += freed;
        cleanup_empty_repo(&repo_dir);
    }

    // Drop the resolved assembly once no selection link refers to it.
    let mut resolved_removed = false;
    if let Some(resolved) = &resolved
        && !resolved_is_linked(store_root, resolved)
    {
        if fs::remove_dir_all(resolved).is_ok() {
            resolved_removed = true;
        }
        remove_empty_dir(&store_root.join(".resolved"));
    }

    Ok(ModelRemoval {
        id: model_id.to_string(),
        pin_owners_removed,
        pins_removed,
        snapshots_removed,
        blobs_removed,
        bytes_freed,
        resolved_removed,
    })
}

fn validate_model_id(model_id: &str) -> Result<()> {
    if model_id.trim().is_empty() {
        bail!("model id must not be empty");
    }
    if model_id.contains('\0') {
        bail!("invalid model id");
    }
    let path = Path::new(model_id);
    let parts: Vec<_> = path
        .components()
        .map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_none()) {
        bail!("invalid model id '{model_id}' (expected GROUP/NAME)");
    }
    if parts
        .iter()
        .flatten()
        .any(|part| part.is_empty() || part.starts_with('.'))
    {
        bail!("invalid model id '{model_id}' (path components must not be hidden)");
    }
    Ok(())
}

fn is_hex_digest(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn assembly_is_held(resolved: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = fs::File::open(resolved.join("model.json")) else {
        return false;
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return false;
    }
    let err = std::io::Error::last_os_error();
    matches!(
        err.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    )
}

#[derive(Debug, Clone)]
struct AssemblyCacheFile {
    repo: String,
    revision: String,
    relative: PathBuf,
}

fn read_assembly_record(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

fn collect_assembly_sources(record: &Value, repo_commits: &mut HashMap<String, HashSet<String>>) {
    if let Some(sources) = record.get("sources").and_then(Value::as_object) {
        for source in sources.values() {
            let Some(repo) = source.get("repo").and_then(Value::as_str) else {
                continue;
            };
            let Some(repo_name) = cache_repo_name(repo) else {
                continue;
            };
            let commits = repo_commits.entry(repo_name).or_default();
            if let Some(revision) = source.get("revision").and_then(Value::as_str) {
                commits.insert(revision.to_string());
            }
        }
    }
    if let Some(files) = record.get("files").and_then(Value::as_object) {
        for file in files.values() {
            let Some(path) = file.get("path").and_then(Value::as_str) else {
                continue;
            };
            if let Some((repo_name, commit)) = cache_repo_from_path(Path::new(path)) {
                repo_commits.entry(repo_name).or_default().insert(commit);
            }
        }
    }
}

fn read_assembly_sources(path: &Path, repo_commits: &mut HashMap<String, HashSet<String>>) {
    if let Some(record) = read_assembly_record(path) {
        collect_assembly_sources(&record, repo_commits);
    }
}

fn valid_cache_repo_name(repo: &str) -> bool {
    repo.len() > "models--".len()
        && repo.starts_with("models--")
        && !repo.contains('/')
        && !repo.contains('\\')
        && !repo.contains('\0')
}

fn valid_cache_revision(revision: &str) -> bool {
    !revision.is_empty()
        && revision != "."
        && revision != ".."
        && !revision.contains('/')
        && !revision.contains('\\')
        && !revision.contains('\0')
}

fn valid_relative_cache_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn assembly_cache_files(record: &Value) -> Option<Vec<AssemblyCacheFile>> {
    let files = record.get("files")?.as_object()?;
    let mut result = Vec::new();
    for file in files.values() {
        let path = file.get("path")?.as_str()?;
        if let Some((repo, revision, relative)) = cache_file_from_path(Path::new(path)) {
            if !valid_cache_repo_name(&repo)
                || !valid_cache_revision(&revision)
                || !valid_relative_cache_path(&relative)
            {
                return None;
            }
            result.push(AssemblyCacheFile {
                repo,
                revision,
                relative,
            });
        }
    }
    Some(result)
}

fn cache_file_from_path(path: &Path) -> Option<(String, String, PathBuf)> {
    let components: Vec<String> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_string))
        .collect();
    for index in 0..components.len() {
        let name = &components[index];
        if name.starts_with("models--")
            && components.get(index + 1).map(String::as_str) == Some("snapshots")
            && let Some(commit) = components.get(index + 2)
        {
            let mut relative = PathBuf::new();
            for component in &components[index + 3..] {
                relative.push(component);
            }
            return Some((name.clone(), commit.clone(), relative));
        }
    }
    None
}

fn cache_repo_from_path(path: &Path) -> Option<(String, String)> {
    cache_file_from_path(path).map(|(repo, commit, _)| (repo, commit))
}

fn remove_owner_pins(
    cache_dir: &Path,
    owner: &str,
    repo_commits: &mut HashMap<String, HashSet<String>>,
) -> usize {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.filter_map(Result::ok) {
        let repo_dir = entry.path();
        if !repo_dir.is_dir() {
            continue;
        }
        let Some(repo_name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !repo_name.starts_with("models--") {
            continue;
        }
        let owner_dir = repo_dir.join("refs/splash").join(owner);
        let Ok(meta) = fs::symlink_metadata(&owner_dir) else {
            continue;
        };
        let commits = repo_commits.entry(repo_name).or_default();
        collect_pin_refs(&owner_dir, commits, &mut removed);
        if meta.is_dir() {
            if fs::remove_dir_all(&owner_dir).is_ok() {
                remove_empty_dir(&repo_dir.join("refs/splash"));
                remove_empty_dir(&repo_dir.join("refs"));
            }
        } else {
            fs::remove_file(&owner_dir).ok();
        }
    }
    removed
}

fn collect_pin_refs(dir: &Path, commits: &mut HashSet<String>, count: &mut usize) {
    fn visit(path: &Path, commits: &mut HashSet<String>, count: &mut usize) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                visit(&path, commits, count);
                continue;
            }
            *count += 1;
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && (is_hex_digest(name, 40) || is_hex_digest(name, 64))
            {
                commits.insert(name.to_string());
            }
            if let Ok(raw) = fs::read_to_string(&path) {
                let commit = raw.trim();
                if is_hex_digest(commit, 40) || is_hex_digest(commit, 64) {
                    commits.insert(commit.to_string());
                }
            }
        }
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.is_dir() {
        visit(dir, commits, count);
    } else {
        *count += 1;
        if let Some(name) = dir.file_name().and_then(|n| n.to_str())
            && (is_hex_digest(name, 40) || is_hex_digest(name, 64))
        {
            commits.insert(name.to_string());
        }
        if let Ok(raw) = fs::read_to_string(dir) {
            let commit = raw.trim();
            if is_hex_digest(commit, 40) || is_hex_digest(commit, 64) {
                commits.insert(commit.to_string());
            }
        }
    }
}

fn collect_ref_commits(path: &Path, commits: &mut HashSet<String>) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_ref_commits(&path, commits);
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && (is_hex_digest(name, 40) || is_hex_digest(name, 64))
        {
            commits.insert(name.to_string());
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            let commit = raw.trim();
            if is_hex_digest(commit, 40) || is_hex_digest(commit, 64) {
                commits.insert(commit.to_string());
            }
        }
    }
}

fn collect_snapshot_targets(path: &Path, targets: &mut HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::canonicalize(&path) {
                targets.insert(target);
            }
        } else if meta.is_dir() {
            collect_snapshot_targets(&path, targets);
        } else if meta.is_file()
            && let Ok(target) = fs::canonicalize(&path)
        {
            targets.insert(target);
        }
    }
}

fn remove_unreferenced_blobs(repo_dir: &Path) -> Result<(usize, u64)> {
    let mut referenced = HashSet::new();
    collect_snapshot_targets(&repo_dir.join("snapshots"), &mut referenced);
    let blobs_dir = repo_dir.join("blobs");
    let Ok(entries) = fs::read_dir(&blobs_dir) else {
        return Ok((0, 0));
    };
    let mut removed = 0usize;
    let mut freed = 0u64;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".incomplete") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() && !meta.file_type().is_symlink() {
            continue;
        }
        let Ok(target) = fs::canonicalize(&path) else {
            continue;
        };
        if referenced.contains(&target) {
            continue;
        }
        let size = meta.len();
        if fs::remove_file(&path).is_ok() {
            removed += 1;
            freed += size;
        }
    }
    remove_empty_dir(&blobs_dir);
    Ok((removed, freed))
}

fn cleanup_empty_repo(repo_dir: &Path) {
    for name in ["snapshots", "blobs", "refs", "trees", ".no_exist"] {
        remove_empty_dir(&repo_dir.join(name));
    }
    remove_empty_dir(repo_dir);
}

fn remove_empty_dir(dir: &Path) {
    let Ok(mut entries) = fs::read_dir(dir) else {
        return;
    };
    if entries.next().is_none() {
        let _ = fs::remove_dir(dir);
    }
}

fn resolved_is_linked(store_root: &Path, resolved: &Path) -> bool {
    let Ok(target) = fs::canonicalize(resolved) else {
        return false;
    };
    let Ok(groups) = fs::read_dir(store_root) else {
        return false;
    };
    for group in groups.filter_map(Result::ok) {
        let name = group.file_name();
        if name == ".resolved" || name == ".metadata" {
            continue;
        }
        let Ok(entries) = fs::read_dir(group.path()) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink()
                && fs::canonicalize(&path).ok().as_deref() == Some(target.as_path())
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_versions_numerically() {
        let mut versions = vec![
            "1.9.2".to_string(),
            "1.10.0".to_string(),
            "1.9.10".to_string(),
        ];
        versions.sort_by(|a, b| {
            let pa = parse_semver(a).unwrap();
            let pb = parse_semver(b).unwrap();
            pb.cmp(&pa).then_with(|| a.cmp(b))
        });
        assert_eq!(versions, vec!["1.10.0", "1.9.10", "1.9.2"]);
    }

    #[test]
    fn version_support_starts_at_1_9() {
        assert!(version_supported("1.9.0"));
        assert!(version_supported("1.9.2"));
        assert!(version_supported("1.10.0"));
        assert!(version_supported("2.0.0"));
        assert!(!version_supported("1.8.9"));
        assert!(!version_supported("0.9"));
        assert!(!version_supported("unknown"));
        assert!(!version_supported(""));
    }

    #[test]
    fn version_support_accepts_a_v_prefix() {
        assert!(version_supported("v1.9.2"));
    }

    #[test]
    fn missing_payload_recommends_valid_deps_install_command() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        let report = report(&base, None, &[]);
        let warning = report.splash.warning.expect("missing payload warning");
        assert!(
            warning.contains("`freeside deps install`"),
            "unexpected warning: {warning}"
        );
        assert!(
            !warning.contains("deps install splash"),
            "invalid archive argument in warning: {warning}"
        );
    }

    #[test]
    fn version_support_is_a_minimum_without_per_version_fixture_gate() {
        // No dedicated fixtures exist for 1.10 or 2.0; the runtime check is
        // deliberately the minimum version only.
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");

        let newer = base.join("1.10.0");
        fs::create_dir_all(&newer).unwrap();
        fs::write(newer.join("release.json"), r#"{"version":"1.10.0"}"#).unwrap();
        let newer_report = report(&base, None, &[]);
        assert_eq!(newer_report.splash.version.as_deref(), Some("1.10.0"));
        assert!(newer_report.splash.supported);
        assert!(newer_report.splash.warning.is_none());

        fs::remove_dir_all(&newer).unwrap();
        let old = base.join("1.8.9");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("release.json"), r#"{"version":"1.8.9"}"#).unwrap();
        let old_report = report(&base, None, &[]);
        assert_eq!(old_report.splash.version.as_deref(), Some("1.8.9"));
        assert!(!old_report.splash.supported);
        assert_eq!(
            old_report.splash.warning.as_deref(),
            Some(
                "Splash 1.8.9 is not supported by the output adapter (requires Splash 1.9 or newer)"
            )
        );
    }

    #[test]
    fn reads_release_json() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("release.json"),
            r#"{"version":"1.9.2","commit":"9b9c018","clean":true}"#,
        )
        .unwrap();
        let payload = read_release_json(root).unwrap();
        assert_eq!(payload.version, "1.9.2");
        assert_eq!(payload.commit.as_deref(), Some("9b9c018"));
        assert!(payload.packaged);
        assert!(payload.is_supported());
    }

    #[test]
    fn release_json_without_version_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("release.json"), r#"{"commit":"x"}"#).unwrap();
        let err = read_release_json(dir.path()).unwrap_err().to_string();
        assert!(err.contains("no version"), "unexpected error: {err}");
    }

    #[test]
    fn lists_installed_payloads_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        for version in ["1.9.2", "1.10.0", "data"] {
            fs::create_dir(dir.path().join(version)).unwrap();
        }
        fs::create_dir(dir.path().join("not-a-version")).unwrap();
        let versions = list_installed(dir.path());
        assert_eq!(versions, vec!["1.10.0", "1.9.2"]);
    }

    #[test]
    fn maps_selection_to_cache_repo_name() {
        // The quantization suffix is not part of the repository name.
        assert_eq!(
            cache_repo_name("unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL").as_deref(),
            Some("models--unsloth--Qwen4-35B-A3B-GGUF")
        );
        assert_eq!(
            cache_repo_name("unsloth/Qwen3.8-27B-GGUF").as_deref(),
            Some("models--unsloth--Qwen3.8-27B-GGUF")
        );
        assert_eq!(cache_repo_name("noslash"), None);
        assert_eq!(cache_repo_name("org/"), None);
    }

    #[test]
    fn validates_version_directory_names() {
        assert!(validate_version("1.9.2").is_ok());
        assert!(validate_version("").is_err());
        assert!(validate_version("../evil").is_err());
        assert!(validate_version("a/b").is_err());
        assert!(validate_version(".hidden").is_err());
        assert!(validate_version("data").is_err());
    }

    #[test]
    fn reads_selections_from_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models");
        fs::create_dir_all(models.join(".resolved/abc123")).unwrap();
        fs::create_dir_all(models.join("unsloth")).unwrap();
        std::os::unix::fs::symlink(
            "../.resolved/abc123",
            models.join("unsloth/Some-Model-GGUF:Q4_K_XL"),
        )
        .unwrap();
        let store = ModelStore { root: models };
        let selections = store.selections();
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].digest, "abc123");
        assert_eq!(selections[0].id, "unsloth/Some-Model-GGUF:Q4_K_XL");
    }

    fn link_inventory_selection(store_root: &Path, name: &str, digest: &str) {
        let group = store_root.join("unsloth");
        fs::create_dir_all(&group).unwrap();
        std::os::unix::fs::symlink(format!("../.resolved/{digest}"), group.join(name)).unwrap();
    }

    fn write_inventory_assembly(store_root: &Path, digest: &str, sources: Value, files: Value) {
        let resolved = store_root.join(".resolved").join(digest);
        fs::create_dir_all(&resolved).unwrap();
        fs::write(
            resolved.join("model.json"),
            serde_json::to_vec(&json!({
                "sources": sources,
                "files": files,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn link_inventory_cache_file(repo: &Path, revision: &str, relative: &str, blob: &Path) {
        let link = repo.join("snapshots").join(revision).join(relative);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(blob, link).unwrap();
    }

    fn inventory_cache_file(
        cache_dir: &Path,
        repo: &str,
        revision: &str,
        relative: &str,
    ) -> String {
        cache_dir
            .join(repo)
            .join("snapshots")
            .join(revision)
            .join(relative)
            .display()
            .to_string()
    }

    #[test]
    fn inventory_uses_referenced_commits_and_resolved_digests() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("models");
        let cache_dir = dir.path().join("hub");
        let repo_name = "models--unsloth--Model-GGUF";
        let repo = cache_dir.join(repo_name);
        let commit_a = "a".repeat(40);
        let commit_b = "b".repeat(40);
        let commit_other = "c".repeat(40);
        let digest_a = "1".repeat(64);
        let digest_b = "2".repeat(64);

        fs::create_dir_all(repo.join("blobs")).unwrap();
        let blob_a = repo.join("blobs/a.bin");
        let blob_b = repo.join("blobs/b.bin");
        let blob_other = repo.join("blobs/other.bin");
        fs::write(&blob_a, b"aaaa").unwrap();
        fs::write(&blob_b, b"bbbbbb").unwrap();
        fs::write(&blob_other, b"other").unwrap();
        link_inventory_cache_file(&repo, &commit_a, "model.gguf", &blob_a);
        link_inventory_cache_file(&repo, &commit_b, "model.gguf", &blob_b);
        link_inventory_cache_file(&repo, &commit_other, "model.gguf", &blob_other);
        // A file in a referenced snapshot but absent from model.json is not
        // part of this resolved assembly and must not affect its size.
        fs::write(
            repo.join("snapshots").join(&commit_a).join("unlisted.bin"),
            b"unlisted",
        )
        .unwrap();

        let path_a = inventory_cache_file(&cache_dir, repo_name, &commit_a, "model.gguf");
        let path_b = inventory_cache_file(&cache_dir, repo_name, &commit_b, "model.gguf");
        write_inventory_assembly(
            &store_root,
            &digest_a,
            json!({
                "target": {"repo": "unsloth/Model-GGUF", "revision": commit_a.as_str()}
            }),
            json!({
                "target/model.gguf": {"path": path_a}
            }),
        );
        write_inventory_assembly(
            &store_root,
            &digest_b,
            json!({
                "target": {"repo": "unsloth/Model-GGUF", "revision": commit_b.as_str()}
            }),
            json!({
                "target/model.gguf": {"path": path_b}
            }),
        );
        link_inventory_selection(&store_root, "Model-GGUF:Q4", &digest_a);
        link_inventory_selection(&store_root, "Model-GGUF:Q8", &digest_b);

        let entries = model_entries_in(&store_root, &cache_dir);
        assert_eq!(entries.len(), 2);
        let q4 = entries
            .iter()
            .find(|entry| entry.id.as_str() == "unsloth/Model-GGUF:Q4")
            .unwrap();
        let q8 = entries
            .iter()
            .find(|entry| entry.id.as_str() == "unsloth/Model-GGUF:Q8")
            .unwrap();
        assert!(q4.available);
        assert!(q8.available);
        assert_eq!(q4.size_bytes, Some(4));
        assert_eq!(q8.size_bytes, Some(6));
    }

    #[test]
    fn inventory_deduplicates_shared_blobs_within_one_selection() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("models");
        let cache_dir = dir.path().join("hub");
        let repo_name = "models--unsloth--Model-GGUF";
        let repo = cache_dir.join(repo_name);
        let commit_a = "a".repeat(40);
        let commit_b = "b".repeat(40);
        let digest = "3".repeat(64);

        fs::create_dir_all(repo.join("blobs")).unwrap();
        let shared = repo.join("blobs/shared.bin");
        let only_a = repo.join("blobs/only-a.bin");
        let only_b = repo.join("blobs/only-b.bin");
        fs::write(&shared, b"shared").unwrap();
        fs::write(&only_a, b"a").unwrap();
        fs::write(&only_b, b"bb").unwrap();
        link_inventory_cache_file(&repo, &commit_a, "shared.bin", &shared);
        link_inventory_cache_file(&repo, &commit_a, "only-a.bin", &only_a);
        link_inventory_cache_file(&repo, &commit_b, "shared.bin", &shared);
        link_inventory_cache_file(&repo, &commit_b, "only-b.bin", &only_b);

        let path_a_shared = inventory_cache_file(&cache_dir, repo_name, &commit_a, "shared.bin");
        let path_a_only = inventory_cache_file(&cache_dir, repo_name, &commit_a, "only-a.bin");
        let path_b_shared = inventory_cache_file(&cache_dir, repo_name, &commit_b, "shared.bin");
        let path_b_only = inventory_cache_file(&cache_dir, repo_name, &commit_b, "only-b.bin");
        write_inventory_assembly(
            &store_root,
            &digest,
            json!({
                "target": {"repo": "unsloth/Model-GGUF", "revision": commit_a.as_str()},
                "draft": {"repo": "unsloth/Model-GGUF", "revision": commit_b.as_str()}
            }),
            json!({
                "target/shared.bin": {"path": path_a_shared},
                "target/only-a.bin": {"path": path_a_only},
                "draft/shared.bin": {"path": path_b_shared},
                "draft/only-b.bin": {"path": path_b_only}
            }),
        );
        link_inventory_selection(&store_root, "Model-GGUF:Q4", &digest);

        let store = ModelStore { root: store_root };
        let selection = store.selections().into_iter().next().unwrap();
        let expected = b"shared".len() as u64 + b"a".len() as u64 + b"bb".len() as u64;
        assert_eq!(store.weight_size_in(&cache_dir, &selection), Some(expected));
        assert!(store.is_available_in(&cache_dir, &selection));
    }

    #[test]
    fn inventory_handles_broken_or_missing_model_json() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("models");
        let cache_dir = dir.path().join("hub");
        let digest = "4".repeat(64);
        link_inventory_selection(&store_root, "Model-GGUF:Q4", &digest);
        let model_json = store_root
            .join(".resolved")
            .join(&digest)
            .join("model.json");
        fs::create_dir_all(model_json.parent().unwrap()).unwrap();

        fs::write(&model_json, b"{broken").unwrap();
        let entries = model_entries_in(&store_root, &cache_dir);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].available);
        assert_eq!(entries[0].size_bytes, None);

        fs::write(&model_json, b"{}").unwrap();
        let entries = model_entries_in(&store_root, &cache_dir);
        assert!(!entries[0].available);
        assert_eq!(entries[0].size_bytes, None);

        fs::remove_file(&model_json).unwrap();
        let entries = model_entries_in(&store_root, &cache_dir);
        assert!(!entries[0].available);
        assert_eq!(entries[0].size_bytes, None);
    }

    #[test]
    fn reports_a_missing_splash_without_failing() {
        let dir = tempfile::tempdir().unwrap();
        let report = report(dir.path(), None, &[]);
        assert!(report.splash.version.is_none());
        assert!(!report.splash.supported);
        assert!(report.splash.warning.is_some());
    }

    #[test]
    fn report_json_carries_splash_and_models() {
        let dir = tempfile::tempdir().unwrap();
        let report = report(dir.path(), None, &[]);
        let value = report_json(&report);
        assert!(value.get("splash").is_some());
        assert!(value.get("models").is_some());
        let status = status_json(&report);
        assert!(status.get("splash").unwrap().get("source").is_some());
    }

    /// Builds a minimal payload archive.
    fn payload_archive(dir: &Path, wrap: bool) -> PathBuf {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            fs::File::create(dir.join("payload.tar.gz")).unwrap(),
            flate2::Compression::fast(),
        ));
        let prefix = if wrap { "splash-payload/" } else { "" };
        let release = format!("{prefix}release.json");
        let mut header = tar::Header::new_gnu();
        header.set_size(r#"{"version":"1.9.2","commit":"abc"}"#.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                release,
                &br#"{"version":"1.9.2","commit":"abc"}"#[..],
            )
            .unwrap();
        let launcher = format!("{prefix}install/launcher.py");
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, launcher, &b"pass"[..])
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        dir.join("payload.tar.gz")
    }

    #[test]
    fn installs_a_payload_and_reports_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let archive = payload_archive(dir.path(), false);
        let base = dir.path().join("runtime/splash");
        let payload = install_payload(&base, &archive).unwrap();
        assert_eq!(payload.version, "1.9.2");
        assert_eq!(payload.source, SplashSource::Bundled);
        assert!(base.join("1.9.2/release.json").is_file());
        assert!(base.join("1.9.2/install/launcher.py").is_file());
        assert_eq!(installed_version(&base).as_deref(), Some("1.9.2"));
    }

    #[test]
    fn installs_a_payload_wrapped_in_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let archive = payload_archive(dir.path(), true);
        let base = dir.path().join("runtime/splash");
        let payload = install_payload(&base, &archive).unwrap();
        assert_eq!(payload.version, "1.9.2");
        // The wrapper directory must not become part of the install path.
        assert!(base.join("1.9.2/release.json").is_file());
    }

    #[test]
    fn refuses_to_install_over_an_existing_payload() {
        let dir = tempfile::tempdir().unwrap();
        let archive = payload_archive(dir.path(), false);
        let base = dir.path().join("runtime/splash");
        install_payload(&base, &archive).unwrap();
        let err = install_payload(&base, &archive).unwrap_err().to_string();
        assert!(err.contains("already installed"), "unexpected error: {err}");
    }

    #[test]
    fn removes_an_installed_payload_only() {
        let dir = tempfile::tempdir().unwrap();
        let archive = payload_archive(dir.path(), false);
        let base = dir.path().join("runtime/splash");
        install_payload(&base, &archive).unwrap();
        // The model store lives in Splash's own Application Support
        // directory, so removing a payload never touches it.
        remove_payload(&base, "1.9.2").unwrap();
        assert!(!base.join("1.9.2").exists());
    }

    #[test]
    fn remove_rejects_a_version_that_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        fs::create_dir_all(&base).unwrap();
        let err = remove_payload(&base, "9.9.9").unwrap_err().to_string();
        assert!(err.contains("not installed"), "unexpected error: {err}");
    }

    #[test]
    fn detects_an_incomplete_payload() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("payload");
        fs::create_dir_all(root.join("install")).unwrap();
        fs::write(root.join("install/launcher.py"), "pass").unwrap();
        // The engine binary is missing.
        assert!(!payload_is_complete(&root));
        fs::create_dir_all(root.join("engine")).unwrap();
        fs::write(root.join("engine/splash"), "x").unwrap();
        assert!(payload_is_complete(&root));
    }

    #[test]
    fn resolves_the_bundled_payload_over_a_system_command() {
        let dir = tempfile::tempdir().unwrap();
        let archive = payload_archive(dir.path(), false);
        let base = dir.path().join("runtime/splash");
        install_payload(&base, &archive).unwrap();
        // The payload has no interpreter, so no command can be built from
        // it; the configured command must not be silently used instead.
        let command = resolve_splash_command(&base, "splash", &[]);
        assert!(command.is_none());
    }

    #[test]
    fn prefers_the_bundled_payload_when_it_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        let root = base.join("1.9.2");
        fs::create_dir_all(root.join("install")).unwrap();
        fs::create_dir_all(root.join("engine")).unwrap();
        fs::create_dir_all(root.join("python/bin")).unwrap();
        fs::write(root.join("release.json"), r#"{"version":"1.9.2"}"#).unwrap();
        fs::write(root.join("install/launcher.py"), "pass").unwrap();
        fs::write(root.join("engine/splash"), "x").unwrap();
        fs::write(root.join("python/bin/python3"), "x").unwrap();
        let command = resolve_splash_command(&base, "splash", &[]).unwrap();
        assert!(command.program.ends_with("python/bin/python3"));
        assert_eq!(
            command.prefix_args,
            vec![root.join("install/launcher.py").display().to_string()]
        );
        assert!(
            command
                .env
                .iter()
                .any(|(k, v)| k == "PYTHONPATH" && v.contains("1.9.2"))
        );
        // The standard Splash store must be used; relocating it would hide
        // existing models.
        assert!(
            !command.env.iter().any(|(k, _)| k == "SPLASH_DATA_DIR"),
            "bundled splash must not relocate the model store"
        );
    }

    #[test]
    fn explicit_system_path_is_ignored_in_favour_of_bundled_payload() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        let root = base.join("1.9.2");
        fs::create_dir_all(root.join("install")).unwrap();
        fs::create_dir_all(root.join("engine")).unwrap();
        fs::create_dir_all(root.join("python/bin")).unwrap();
        fs::write(root.join("release.json"), r#"{"version":"1.9.2"}"#).unwrap();
        fs::write(root.join("install/launcher.py"), "pass").unwrap();
        fs::write(root.join("engine/splash"), "x").unwrap();
        fs::write(root.join("python/bin/python3"), "x").unwrap();
        let explicit = dir.path().join("my-splash");
        fs::write(&explicit, "x").unwrap();
        let command = resolve_splash_command(&base, explicit.to_str().unwrap(), &[]).unwrap();
        assert!(command.program.ends_with("python/bin/python3"));
    }

    #[test]
    fn payload_versions_are_not_installed_over_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        fs::create_dir_all(base.join("1.9.2")).unwrap();
        fs::create_dir_all(base.join("1.10.0")).unwrap();
        assert_eq!(installed_version(&base).as_deref(), Some("1.10.0"));
    }

    fn payload_archive_version(
        dir: &Path,
        file_name: &str,
        version: &str,
        complete: bool,
    ) -> PathBuf {
        let path = dir.join(file_name);
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            fs::File::create(&path).unwrap(),
            flate2::Compression::fast(),
        ));
        let release = format!(r#"{{"version":"{version}","commit":"abc"}}"#);
        let mut header = tar::Header::new_gnu();
        header.set_size(release.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "release.json", release.as_bytes())
            .unwrap();
        let mut add = |name: &str, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, data).unwrap();
        };
        add("install/launcher.py", b"pass");
        if complete {
            add("engine/splash", b"x");
            add("python/bin/python3", b"x");
        }
        builder.into_inner().unwrap().finish().unwrap();
        path
    }

    #[test]
    fn update_installs_new_payload_and_removes_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        let old = payload_archive_version(dir.path(), "old.tar.gz", "1.9.2", true);
        install_payload(&base, &old).unwrap();
        let new = payload_archive_version(dir.path(), "new.tar.gz", "1.10.0", true);
        let update = update_payload(&base, &new).unwrap();
        assert_eq!(update.payload.version, "1.10.0");
        assert_eq!(update.removed, vec!["1.9.2"]);
        assert_eq!(list_installed(&base), vec!["1.10.0"]);
        assert!(!base.join("1.9.2").exists());
        assert!(base.join("1.10.0/release.json").is_file());
    }

    #[test]
    fn update_keeps_existing_payload_when_new_one_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("runtime/splash");
        let old = payload_archive_version(dir.path(), "old.tar.gz", "1.9.2", true);
        install_payload(&base, &old).unwrap();
        let broken = payload_archive_version(dir.path(), "broken.tar.gz", "1.10.0", false);
        let err = update_payload(&base, &broken).unwrap_err().to_string();
        assert!(err.contains("incomplete"), "unexpected error: {err}");
        assert_eq!(list_installed(&base), vec!["1.9.2"]);
        assert!(base.join("1.9.2/release.json").is_file());
        assert!(!base.join("1.10.0").exists());
    }

    #[test]
    fn finds_bundled_payload_archive_next_to_executable_or_in_resources() {
        let dir = tempfile::tempdir().unwrap();
        let exe_dir = dir.path().join("bin");
        fs::create_dir_all(&exe_dir).unwrap();
        assert!(bundled_payload_archive_in(&exe_dir).is_none());
        let archive = exe_dir.join(PAYLOAD_ARCHIVE_NAME);
        fs::write(&archive, b"payload").unwrap();
        assert_eq!(bundled_payload_archive_in(&exe_dir), Some(archive));

        let resources_case = dir.path().join("bundle/Contents");
        let resources = resources_case.join("Resources");
        fs::create_dir_all(&resources).unwrap();
        let nested = resources_case.join("MacOS");
        fs::create_dir_all(&nested).unwrap();
        let resource_archive = resources.join(PAYLOAD_ARCHIVE_NAME);
        fs::write(&resource_archive, b"payload").unwrap();
        assert_eq!(
            bundled_payload_archive_in(&resources_case),
            Some(resource_archive)
        );
    }

    fn touched_selection(repo: &Path, tail: &str) -> PathBuf {
        let path = repo.join(tail);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, b"").unwrap();
        path
    }

    #[test]
    fn remove_model_removes_selection_then_only_unpinned_cache_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("Splash/models");
        let cache_dir = dir.path().join("huggingface/hub");
        let pin_dir = dir.path().join("Splash/pin-owners");

        // Store: two selections, the one to remove points at assembly abc123.
        fs::create_dir_all(store_root.join(".resolved/abc123")).unwrap();
        fs::create_dir_all(store_root.join(".resolved/def456")).unwrap();
        fs::create_dir_all(store_root.join("unsloth")).unwrap();
        let selection = store_root.join("unsloth/Model-GGUF:Q4");
        std::os::unix::fs::symlink("../.resolved/abc123", &selection).unwrap();
        let other_selection = store_root.join("unsloth/Other-GGUF:Q4");
        std::os::unix::fs::symlink("../.resolved/def456", &other_selection).unwrap();

        let target_commit = "a".repeat(40);
        let other_commit = "b".repeat(40);
        let draft_commit = "c".repeat(40);
        let owner1 = "1".repeat(64);
        let owner2 = "2".repeat(64);

        // The removed selection links a target and a draft cache repository.
        fs::write(
            store_root.join(".resolved/abc123/model.json"),
            serde_json::to_vec(&json!({
                "sources": {
                    "target": {"repo": "unsloth/Model-GGUF", "revision": target_commit},
                    "draft": {"repo": "incoai/Model-DFlash2", "revision": draft_commit}
                },
                "files": {}
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            store_root.join(".resolved/def456/model.json"),
            serde_json::to_vec(&json!({"sources": {}, "files": {}})).unwrap(),
        )
        .unwrap();

        // Pin-owner records: one belongs to the removed selection, one to another.
        fs::create_dir_all(&pin_dir).unwrap();
        fs::write(
            pin_dir.join(&owner1),
            serde_json::to_vec(&json!({
                "link": selection.display().to_string(),
                "volume": "VOLUME"
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            pin_dir.join(&owner2),
            serde_json::to_vec(&json!({
                "link": other_selection.display().to_string(),
                "volume": "VOLUME"
            }))
            .unwrap(),
        )
        .unwrap();

        let target_repo = cache_dir.join("models--unsloth--Model-GGUF");
        let draft_repo = cache_dir.join("models--incoai--Model-DFlash2");
        for repo in [&target_repo, &draft_repo] {
            fs::create_dir_all(repo.join("snapshots")).unwrap();
            fs::create_dir_all(repo.join("blobs")).unwrap();
            fs::create_dir_all(repo.join("refs/splash")).unwrap();
        }
        for blob in ["shared", "unique", "other"] {
            fs::write(target_repo.join("blobs").join(blob), blob.as_bytes()).unwrap();
        }
        fs::write(draft_repo.join("blobs/draft"), b"draft-bytes").unwrap();

        let removed_snapshot = target_repo.join("snapshots").join(&target_commit);
        fs::create_dir_all(&removed_snapshot).unwrap();
        std::os::unix::fs::symlink("../../blobs/shared", removed_snapshot.join("shared.bin"))
            .unwrap();
        std::os::unix::fs::symlink("../../blobs/unique", removed_snapshot.join("unique.bin"))
            .unwrap();

        let kept_snapshot = target_repo.join("snapshots").join(&other_commit);
        fs::create_dir_all(&kept_snapshot).unwrap();
        std::os::unix::fs::symlink("../../blobs/shared", kept_snapshot.join("shared.bin")).unwrap();
        std::os::unix::fs::symlink("../../blobs/other", kept_snapshot.join("other.bin")).unwrap();

        let draft_snapshot = draft_repo.join("snapshots").join(&draft_commit);
        fs::create_dir_all(&draft_snapshot).unwrap();
        std::os::unix::fs::symlink("../../blobs/draft", draft_snapshot.join("model.bin")).unwrap();

        touched_selection(
            &target_repo,
            &format!("refs/splash/{owner1}/{target_commit}"),
        );
        fs::write(
            target_repo.join(format!("refs/splash/{owner1}/{target_commit}")),
            &target_commit,
        )
        .unwrap();
        touched_selection(
            &target_repo,
            &format!("refs/splash/{owner2}/{other_commit}"),
        );
        fs::write(
            target_repo.join(format!("refs/splash/{owner2}/{other_commit}")),
            &other_commit,
        )
        .unwrap();
        touched_selection(&draft_repo, &format!("refs/splash/{owner1}/{draft_commit}"));
        fs::write(
            draft_repo.join(format!("refs/splash/{owner1}/{draft_commit}")),
            &draft_commit,
        )
        .unwrap();

        let removal =
            remove_model_in(&store_root, &cache_dir, &pin_dir, "unsloth/Model-GGUF:Q4").unwrap();
        assert_eq!(removal.pin_owners_removed, 1);
        assert_eq!(removal.snapshots_removed, 2);
        assert_eq!(removal.blobs_removed, 2);
        assert_eq!(
            removal.bytes_freed,
            b"unique".len() as u64 + b"draft-bytes".len() as u64
        );
        assert!(removal.resolved_removed);

        // Selection first, then its pins/records; unrelated ones stay.
        assert!(!selection.exists());
        assert!(!pin_dir.join(&owner1).exists());
        assert!(pin_dir.join(&owner2).exists());
        assert!(
            !target_repo
                .join(format!("refs/splash/{owner1}/{target_commit}"))
                .exists()
        );
        assert!(
            target_repo
                .join(format!("refs/splash/{owner2}/{other_commit}"))
                .exists()
        );
        assert!(!removed_snapshot.exists());
        assert!(kept_snapshot.exists());
        assert!(!draft_snapshot.exists());

        // Shared blob is still referenced by the other snapshot; unique ones are gone.
        assert!(target_repo.join("blobs/shared").is_file());
        assert!(target_repo.join("blobs/other").is_file());
        assert!(!target_repo.join("blobs/unique").exists());
        assert!(!draft_repo.join("blobs/draft").exists());
        assert!(other_selection.symlink_metadata().is_ok());
        assert!(!store_root.join(".resolved/abc123").exists());
        assert!(store_root.join(".resolved/def456").is_dir());
    }

    #[test]
    fn remove_model_refuses_regular_directory_and_unknown_id() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("Splash/models");
        let cache_dir = dir.path().join("hub");
        let pin_dir = dir.path().join("pin-owners");
        fs::create_dir_all(store_root.join("unsloth/Model-GGUF:Q4")).unwrap();
        let err = remove_model_in(&store_root, &cache_dir, &pin_dir, "unsloth/Model-GGUF:Q4")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("not a model selection link"),
            "unexpected error: {err}"
        );
        let err = remove_model_in(&store_root, &cache_dir, &pin_dir, "../escape")
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid model id"), "unexpected error: {err}");
    }
}
