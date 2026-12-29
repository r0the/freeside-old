# Freeside macOS App

Native SwiftUI client for a freeside server.

The app manages server profiles, polls `/health` and `/status?format=json`,
and provides separate activity and model views (phase, uptime, requests,
models, stats), server installation, service control, model control and a
menu-bar extra.

## Layout

- `Sources/FreesideCore/` – platform-independent core: models, async HTTP
  client (`FreesideClient`), model catalog types (`ModelCatalog.swift`),
  DynDNS, dependency and WireGuard peer models
  (`Ddns.swift`, `Dependencies.swift`, `Wireguard.swift`), `freeside-tunnel`
  JSON profiles (`TunnelProfile.swift`), Keychain profile storage
  (`KeychainStore.swift`), profile persistence (`ProfileStore`). Tested
  without Xcode.
- `Sources/Freeside/` – SwiftUI app shell: `AppViewModel` (2 s polling),
  `ContentView` with a sidebar divided into **Lokal** (**Server**,
  **Modelle**, **Aktivität**, **Remote-Zugang** and **DynDNS**) and **Remote**
  (the configured remote provider profiles). Selecting **Modelle**
  (`ModelsView`) manages the local server's
  model catalog (`models.json`): add models (id, name, aliases, args, env,
  default), rename, set default, remove from the catalog (weights are kept)
  and delete weights of removed entries after explicit confirmation by
  entering the model key. Active models show availability/progress and offer
  download/cancel controls. Mutation controls are disabled when the local
  server is not running or belongs to another user.
  Selecting **Server** opens the local server view with installation and
  service control (**Server-Management**) and a combined **Doctor** panel
  below it showing all diagnostic checks and the Splash dependency status.
  Selecting **DynDNS** (`DdnsView`) opens the local DynDNS status and
  configuration.
  Selecting **Remote-Zugang** (`RemoteAccessTabView`) selects the single
  WireGuard role for this machine explicitly: **Aus**, **Server** or
  **Client**. **Server** installs or updates the privileged helper and
  bundled tools when needed (one admin prompt), starts the local server,
  applies the remote-access configuration, shows the public IP as endpoint
  (`<public-ip>:<listenPort>`, detected via `ddns.ipCheckUrl`), opens the
  WireGuard configuration in a dialog (Zurücksetzen / Speichern / Abbrechen,
  saving restarts the server) and offers peer management
  (`WireguardTabView`: create a peer, show its QR code, copy its
  `freeside-tunnel` JSON profile, rotate/delete). The app stores the detected
  public IP as `wireguard.endpoint` when remote access is enabled or the
  Remote-Zugang view is opened, so generated peer profiles use it. **Client**
  disables the local WireGuard listener, picks one of the stored WireGuard
  remote profiles and applies that peer profile as a client tunnel through
  the same helper. Adding a remote provider never switches the role.
  Provider profiles created with **„Über WireGuard erreichbar“** import the
  peer's canonical JSON; only a non-secret summary is written to
  `profiles.json`, the full profile with keys lives in the Keychain.
  The helper stores a single `0600` desired state (`mode` server or client)
  and restores it after restart/reboot. Route conflicts with foreign
  interfaces are reported instead of taking over the route.
  Selecting **Aktivität** under **Lokal** opens the former local provider
  dashboard as an activity view without a model overview. Selecting a remote
  provider opens `DashboardView` with **Modelle** (`RemoteModelsTabView`:
  configured models and model-store inventory), **Aktivität** (status without
  a model overview) and **Abhängigkeiten** (`DependenciesTabView`: Splash
  version/source) tabs, plus a `MenuBarExtra`. The DynDNS configuration is
  edited in the local **DynDNS** view directly in `config.json` (locked,
  `0600` temp file, CLI-validated, atomically replaced); the app then calls
  `freeside config reload` (SIGHUP) so the running server applies it live.
- Host-level WireGuard settings are edited the same way by the local
  Remote-Zugang dialog and toggle (`LocalService.saveWireguardConfig`); the
  app validates via the CLI and restarts the local server so the listener
  picks up the changes. The server never writes `config.json`; peers live in
  the server-managed `wireguard-peers.json`.
- `scripts/make-bundle.sh` – assembles an unsigned `Freeside.app` from a
  release build, including the Splash payload (`splash-payload.tar.gz`, fetched
  from the pinned `../splash-payload.version` if no archive is supplied),
  bundled WireGuard tools (`Resources/Tools`) and the config template.
- `scripts/make-pkg.sh` – packages the assembled app into an unsigned
  `Freeside-<version>.pkg` with the macOS Installer wizard
  (`Installer.app`, German welcome and conclusion pages from
  `Resources/Installer/`). Installs `Freeside.app` to `/Applications`.
- `scripts/make-icon.sh` – regenerates `Resources/Freeside.icns` from the
  single source of truth `../app-icon.svg` (Material Design Icons
  «router», white on `#cb3a3a`); the PNG iconset is temporary only.

## Build & test

Requires **Xcode** (SwiftUI macros such as `@State` are not shipped with
the CommandLineTools). With only CommandLineTools installed, the core and
its tests still build:

```sh
cd app
swift build --target FreesideCoreTests
swift test --skip-build        # `swift test` alone also builds the UI target
```

With Xcode:

```sh
swift build                      # or: open Package.swift in Xcode
swift test
./scripts/make-bundle.sh         # unsigned build/Freeside.app (version from ../Cargo.toml)
./scripts/make-pkg.sh            # unsigned build/Freeside-<version>.pkg (Installer wizard)
```

## Notes

- Profiles live in `~/Library/Application Support/Freeside/profiles.json`
  (atomic writes). Default profile: `http://127.0.0.1:8000` (local).
  WireGuard profile secrets are stored in the Keychain, keyed by profile
  UUID; never in `profiles.json`.
- Remote profiles use plain HTTP (HTTPS is not yet implemented); they belong
  on the WireGuard network. WireGuard configuration and all peer writes
  (create, QR, rotate, delete) are local-listener only and get `403` on the
  WireGuard listener. Host-level WireGuard and DynDNS configuration lives in
  `config.json` (edited by the app/operator) and is validated/reloaded via
  the CLI (`freeside config validate`, `freeside config reload`); the
  corresponding HTTP POST endpoints do not exist. Remote peer administration
  awaits a user/auth model.
  See [docs/api.md](../docs/api.md) and
  [docs/tunnel-profile.md](../docs/tunnel-profile.md).
- WireGuard tools are bundled in `Resources/Tools`; there is no Homebrew or
  PATH fallback. Enabling Remote-Zugang installs the root tunnel helper and
  tools once after an admin prompt and keeps them in sync with the app. The
  privileged installer uses the embedded bundle binary and requires root-owned,
  non-group/other-writable source paths; user-owned development bundles are
  rejected.
- Minimum deployment target: macOS 26 (Liquid Glass).
- App Store distribution is deferred ([ADR 0005](../docs/adr/0005-app-distribution-and-sandbox.md)).
  Signing, notarization and Sparkle auto-update are not implemented and
  require a Developer ID certificate.
