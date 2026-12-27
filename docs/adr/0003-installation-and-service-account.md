# ADR 0003: Installation and Service Account

- Status: accepted
- Date: 2026-12-27
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md)

## Context

Freeside must be installable by a non-technical user on a Mac (Apple
Silicon) and run unattended. Two questions had to be answered:

1. How are external runtime dependencies (Splash, the WireGuard helper)
   installed and managed?
2. Should the server run as the logged-in user (LaunchAgent) or as a
   separate, dedicated system account (LaunchDaemon)?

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
- `release.json` is read at install time and recorded; the Splash version
  is pinned against the output adapter in `src/splash_output.rs`, so
  core and payload versions move together. A version whose fixtures are
  not covered is reported by `doctor` as incompatible.
- `splash.command` defaults to the bundled payload and falls back to a
  system installation only if explicitly configured. Homebrew is
  **detected read-only** and reported, never invoked.
- `THIRD_PARTY_NOTICES` is shipped verbatim with the payload.
- The core never installs into `/usr/local` or a shared prefix.

> **Amendment (2026-12-27, after implementation):** the bundled payload
> is started with only `PYTHONPATH` pointing at its root. `SPLASH_DATA_DIR`
> is **not** set. Setting it would point Splash at a fresh, empty model
> store under `runtime/splash/data`, which would hide the models already
> installed in `~/Library/Application Support/Splash/models` (they would
> be re-installed from the HuggingFace cache). Splash keeps `runtime/` and
> `pin-owners/` in Application Support regardless of `SPLASH_DATA_DIR`, so
> the standard store is used and shared with a system installation.
> `SPLASH_DATA_DIR` remains available as an explicit operator setting via
> `splash.env`.

### D2 — The model store is managed by the core, the weights stay in the HF cache

- The model store is Splash's standard
  `~/Library/Application Support/Splash/models` (shared across payload
  versions and a system installation). The core enumerates and reports
  it read-only. The store holds symlinks and metadata, not weights.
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

### D3 — The server runs as the logged-in user; no separate account

The server runs as a **LaunchAgent** in the `gui/<uid>` domain.

Rationale, in the order that mattered:

1. **The model store and the HF cache are per user.** A separate account
   would have its own empty `~/.cache/huggingface` and its own
   `~/Library/Application Support/Splash`. The model weights would have
   to be downloaded a second time, and `SPLASH_DATA_DIR` does not
   relocate the cache. For a single-operator deployment this is the
   decisive argument.
2. **The LaunchAgent is already implemented and tested.** `service
   install|start|stop|restart|status|uninstall` exists, the app drives it,
   and the state, config and log paths are already defined per user.
3. **The app is a user-level app.** It installs the agent, reads the
   config and talks to the server over loopback. A system daemon in
   `/Library/LaunchDaemons` would need root to install, a separate
   keychain/credential story, and a second IPC surface for the app.

Trade-offs and how they are contained:

- **The server does not start before login.** A headless Mac must have a
  user logged in, or auto-login must be
  enabled. This is a documented prerequisite, not a hidden failure.
- **The server runs with the user's privileges.** It therefore also runs
  as that user on the LAN. The trust zones already compensate: the
  WireGuard listener admits only allowlisted source addresses, the local
  listener binds to `127.0.0.1`, and control writes require the
  `X-Freeside-Action` header.
- **A user account is still the isolation boundary.** The point of a
  dedicated account is to keep a compromised or buggy server out of the
  operator's home directory. If Freeside ever runs models from
  user-supplied paths, or is opened to a wider network, the account
  separation becomes necessary again.

### D4 — A dedicated account is the documented escape hatch

If the server must run without a logged-in user, or must be isolated from
the operator's home directory, the supported configuration is:

- a dedicated, non-login system account (e.g. `freeside`),
- a **LaunchDaemon** in `/Library/LaunchDaemons` with `UserName` set to
  that account,
- the payload, the model store and the HF cache installed under that
  account's home,
- `SPLASH_DATA_DIR` set in the daemon's `EnvironmentVariables`.

This path is documented but not the default, because of the duplicate
download consequence in D3. It is the route to take if the deployment
grows beyond a single trusted operator.

## Consequences

### Positive

- Installation is self-contained: no Homebrew, no system-wide prefix, no
  sudo.
- The Splash version is pinned against the output adapter, so status
  parsing stays reliable.
- Model management can report real sizes and remove a model completely,
  including its cached weights.
- No duplicate download of model weights, and the existing agent/app code paths
  keep working unchanged.

### Negative

- The payload is several hundred megabytes and must be shipped with the
  app or downloaded on first run.
- The server needs a logged-in user; auto-login is a prerequisite for
  headless operation.
- The model store and the cache are two locations
  (`~/Library/Application Support/Splash/models` and
  `~/.cache/huggingface`), which the core presents as one inventory; the
  mapping between a store selection and a cache repository must drop the
  quantization suffix.
- The store and the weights are not relocatable by the core; sharing a
  store across users would need support from Splash.

### Neutral / later

- The dedicated-account path is fully specified, so it can be implemented
  later without redesign.
- Model weights could be moved to a shared, size-managed location; that
  requires support from Splash and is out of scope here.

## Follow-ups

1. `src/runtime.rs` — payload install, version record, compatibility check
   against the adapter, `freeside deps …`, `/v1/proxy/deps`.
2. Model inventory: enumerate store selections, map to cache entries via
   `pin-owners`, report sizes, remove selection before cache.
3. `splash.command` defaults to the bundled payload; keep the system
   fallback explicit.
4. Document the logged-in-user prerequisite and the auto-login setting.
5. Ship `THIRD_PARTY_NOTICES` with the payload.
