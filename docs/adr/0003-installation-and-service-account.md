# ADR 0003: Installation and Runtime Dependencies

- Status: accepted
- Date: 2026-12-27
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md),
  [0004-local-user-vs-service-user](0004-local-user-vs-service-user.md)

## Context

Freeside must be installable by a non-technical user on a Mac (Apple
Silicon) and run unattended. The question addressed here is how external
runtime dependencies (Splash, the WireGuard helper) are installed and
managed. The account model for the server (logged-in user vs. dedicated
system account) is recorded separately in
[ADR 0004](0004-local-user-vs-service-user.md).

Findings from the installed Splash 1.9.2 (Homebrew formula `incoai/tap`):

- Splash is a **self-contained payload**, not a script with dependencies:
  `libexec/python` (218 MB, a venv with `huggingface_hub`, `httpx`,
  `cryptography`, `PIL`, …), `libexec/engine` (101 MB, the Metal
  `splash` binary + `splash.metallib`), `libexec/server` (1.5 MB),
  `libexec/install` (720 KB). Total **321 MB**.
- `libexec/release.json` carries `version`, `commit` and `clean`, so a
  payload identifies itself unambiguously.
- `install/paths.py` resolves everything from `ROOT` and honours two
  environment variables:
  - `SPLASH_DATA_DIR` — relocates the **model store** and the thinking
    key. Must be an absolute path.
  - `PACKAGED` — true when `release.json` exists, which selects the
    packaged layout (`engine/splash`, `python/bin/python3`) over the source
    checkout layout (`.venv`, `build/splash`).
- The **model store** is `~/Library/Application Support/Splash/models`:
  a tree of symlinks (`.selections`, `meta-models`, `unsloth`) pointing
  into `.resolved/<sha256>` and `.metadata/<sha256>`, whose directories are
  `drwx------` (owner-only).
- The **actual weights** live in the HuggingFace cache,
  `~/.cache/huggingface/hub`, outside the model store. Their size depends
  on the installed models (tens of gigabytes per model). `pin-owners`
  records which selection pins which cache entry, keyed by a volume UUID.
- `~/.cache/huggingface` is **per user**. It is not relocatable by
  `SPLASH_DATA_DIR`.

Consequences for the two questions follow from the permissions model, not
from preference.

## Decision

### D1 — Splash is bundled as a versioned, self-contained payload

The core ships with a Splash payload and installs it to

```
~/Library/Application Support/Freeside/runtime/splash/<version>/
```

- The payload is a release archive of the upstream layout
  (`python/`, `engine/`, `server/`, `install/`, `release.json`,
  `THIRD_PARTY_NOTICES`). It is **not** rebuilt from a Homebrew formula.
- `release.json` is read at install time and recorded. The output adapter
  in `src/splash_output.rs` accepts Splash 1.9 and newer (`major.minor >=
  1.9`); older or unparseable versions are reported by `doctor` as
  incompatible. The fixtures in `tests/fixtures/splash_output/` test the
  adapter and are not a per-version runtime allowlist.
- Resolution uses **only** the bundled payload installed under
  `~/Library/Application Support/Freeside/runtime/splash/<version>/`
  (newest installed version). There is no `PATH`, system-package,
  configured-path or Homebrew fallback. `splash.command` is accepted as a
  legacy configuration field but is ignored; `dependencies.splashDir` only
  selects the payload base directory.
- Homebrew is never invoked, and `freeside doctor`/`deps` do not detect or
  report Homebrew installations; the Homebrew formula was only examined to
  understand the upstream payload layout. Optional read-only Homebrew
  diagnostics would be a separate follow-up, never a runtime fallback.
- `THIRD_PARTY_NOTICES` is shipped verbatim with the payload.
- The core never installs into `/usr/local` or a shared prefix.

> **Amendment (2026-12-27, after implementation):** the bundled payload
> is started with only `PYTHONPATH` pointing at its root. `SPLASH_DATA_DIR`
> is **not** set. Setting it would point Splash at a fresh, empty model
> store under `runtime/splash/data`, which would hide the models already
> installed in `~/Library/Application Support/Splash/models` (they would
> be re-installed from the HuggingFace cache). Splash keeps `runtime/` and
> `pin-owners/` in Application Support regardless of `SPLASH_DATA_DIR`, so
> the standard store is used and shared with any separately installed
> Splash installation (which Freeside itself never invokes).
> `SPLASH_DATA_DIR` remains available as an explicit operator setting via
> `splash.env`.

### D2 — The model store is managed by the core, the weights stay in the HF cache

- The model store is Splash's standard
  `~/Library/Application Support/Splash/models` (shared across payload
  versions and with any separately installed Splash). The core enumerates
  and reports it read-only. The store holds symlinks and metadata, not
  weights.
- The **weights** remain in the HuggingFace cache. The core lists them
  read-only through the cache layout and reports size, and deletes them
  through the cache's own revision/ref mechanism — never by removing
  directories that Splash or the Hub still pin.
- A store selection (`org/name:quant`) maps to the cache repository
  (`models--org--name`) by dropping the quantization suffix.
- Deleting a model therefore has two parts: the selection in the model
  store and the pinned blobs in the cache. The core must remove the
  selection first, then the cache entry; a pinned blob is only removed
  when no selection refers to it. This is what `pin-owners` is for.
- The core never deletes anything it cannot attribute to a known model
  id, and never touches the cache of another user.

### D3 — Account model

The choice of account model (logged-in user via LaunchAgent vs. dedicated
system account via LaunchDaemon) is recorded in
[ADR 0004](0004-local-user-vs-service-user.md) and is not repeated here.

## Consequences

### Positive

- Installation is self-contained: no Homebrew, no system-wide prefix, no
  sudo.
- The Splash version is checked against the output adapter's minimum
  supported version (1.9), so older payloads are rejected instead of
  being mis-parsed.
- Model management can report real sizes and remove a model completely,
  including its cached weights.

### Negative

- The payload is several hundred megabytes and must be shipped with the
  app or downloaded on first run.
- The model store and the cache are two locations
  (`~/Library/Application Support/Splash/models` and
  `~/.cache/huggingface`), which the core presents as one inventory; the
  mapping between a store selection and a cache repository must drop the
  quantization suffix.
- The store and the weights are not relocatable by the core; sharing a
  store across users would need support from Splash.

### Neutral / later

- Model weights could be moved to a shared, size-managed location; that
  requires support from Splash and is out of scope here.

## Follow-ups

1. `src/runtime.rs` — payload install, version record, minimum-version check
   against the adapter, `freeside deps …`, `/v1/proxy/deps`.
2. Model inventory: enumerate store selections, map to cache entries via
   `pin-owners`, report sizes, remove selection before cache.
3. Bundled-only Splash resolution: `splash.command` is legacy/ignored;
   removed `dependencies.useBundled` keys are rejected as unknown fields;
   no system fallback.
4. Ship `THIRD_PARTY_NOTICES` with the payload.
