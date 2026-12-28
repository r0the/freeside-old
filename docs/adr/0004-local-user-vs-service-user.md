# ADR 0004: Local User vs. Dedicated Service User

- Status: accepted
- Date: 2026-12-27
- Related: [0003-installation-and-service-account](0003-installation-and-service-account.md),
  [0002-remote-access-architecture](0002-remote-access-architecture.md)

## Context

Freeside's server component has to run unattended on a Mac (Apple
Silicon). Two operating models are possible:

- a **LaunchAgent** in the `gui/<uid>` domain of the logged-in user, or
- a **LaunchDaemon** in `/Library/LaunchDaemons` under a dedicated,
  non-login system account.

The choice affects where model data lives, what privileges the server has,
and whether it starts without a login session.

Findings that constrain the decision:

- The Splash **model store** is
  `~/Library/Application Support/Splash/models`: a tree of symlinks and
  metadata, not weights.
- The **actual weights** live in the HuggingFace cache at
  `~/.cache/huggingface/hub`. That cache is **per user** and is not
  relocatable through `SPLASH_DATA_DIR`; `SPLASH_DATA_DIR` moves only
  Splash's model store and thinking key.
- The macOS app is a user-level app. It installs and controls the server
  via `launchctl` in the user's GUI domain and talks to it over loopback.
- The LaunchAgent path (`service install|start|stop|restart|status|uninstall`)
  and the per-user config, state and log paths already exist and are driven
  by the app.

## Decision

### D1 — The server runs as the logged-in user via LaunchAgent

The server runs as a **LaunchAgent** in the `gui/<uid>` domain of the
logged-in user.

Rationale, in order of weight:

1. **Model data is per user.** A separate account would have its own empty
   `~/.cache/huggingface` and its own empty
   `~/Library/Application Support/Splash`, so the model weights would have
   to be downloaded a second time. For a single-operator deployment this is
   decisive.
2. **The LaunchAgent path already exists and is tested.** The app drives
   it, and config, state and log paths are already defined per user.
3. **The app is a user-level app.** A system daemon in
   `/Library/LaunchDaemons` would require root to install, a separate
   keychain/credential story, and a second IPC surface for the app.

### D2 — Trade-offs and containment

- **The server does not start before login.** A headless Mac needs
  auto-login for the operator account. This is a documented prerequisite,
  not a hidden failure.
- **The server runs with the user's privileges.** It therefore also runs
  as that user on the LAN. The existing trust zones compensate: the
  WireGuard listener admits only allowlisted source addresses, the local
  listener always binds to `127.0.0.1` (loopback), and control writes require
  the `X-Freeside-Action` header.
- **The user account remains the isolation boundary.** The purpose of a
  dedicated account is to keep a compromised or buggy server out of the
  operator's home directory. If Freeside ever runs models from
  user-supplied paths, or is exposed to a wider network or more than one
  trusted operator, account separation becomes necessary again.

### D3 — A dedicated account is a documented, non-implemented escape hatch

If the server must run without a logged-in user, or must be isolated from
the operator's home directory, the documented manual escape hatch is:

- a dedicated, non-login system account (e.g. `freeside`),
- a **LaunchDaemon** in `/Library/LaunchDaemons` with `UserName` set to
  that account,
- the payload, model store and HuggingFace cache under that account's
  home,
- `SPLASH_DATA_DIR` in the daemon's `EnvironmentVariables`,
- root to install the daemon plist.

This path is documented but not implemented as an automated or supported
mode (and not the default), because of the duplicate download consequence in
D1. It is not automated by `freeside service` or the macOS app; it requires
manual setup and is not covered by the standard tests.

## Consequences

### Positive

- No duplicate download of model weights.
- The existing LaunchAgent/app code paths keep working unchanged.
- No root privileges and no separate keychain story are needed for the
  standard operation.

### Negative

- The server needs a logged-in user; auto-login is a prerequisite for
  headless operation.
- The server runs with the operator's user privileges.
- The model store and the HuggingFace cache are tied to that user; sharing
  them across users would require support from Splash.

### Neutral / later

- The dedicated-account configuration is specified, so it can be
  automated later without redesign.
- Model weights could move to a shared, size-managed location; that
  requires support from Splash and is out of scope here.

## Follow-ups

1. Document the logged-in-user prerequisite and the auto-login setting.
2. Optionally automate the dedicated-account/LaunchDaemon variant if a
   deployment needs it, without changing the LaunchAgent default.
