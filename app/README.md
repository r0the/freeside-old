# Freeside macOS App

Native SwiftUI client for a freeside server.

The app manages server profiles, polls `/health` and `/status?format=json`,
and provides a dashboard (phase, model, uptime, requests, models, stats),
server installation, service control, model control and a menu-bar extra.

## Layout

- `Sources/FreesideCore/` – platform-independent core: models, async HTTP
  client (`FreesideClient`), DynDNS, dependency and WireGuard peer models
  (`Ddns.swift`, `Dependencies.swift`, `Wireguard.swift`), profile
  persistence (`ProfileStore`). Tested without Xcode.
- `Sources/Freeside/` – SwiftUI app shell: `AppViewModel` (2 s polling),
  `ContentView` with a sidebar for the local section (**Splash** and
  **Remote-Zugang**) and the configured provider profiles. Selecting
  **Splash** opens the local server view with the Splash check section at the
  top (version and required Splash checks), installation and service control.
  Selecting **Remote-Zugang** (`RemoteAccessTabView`) shows a top
  **Remote-Zugang aktivieren** toggle. Enabling it installs or updates the
  privileged helper and bundled tools when needed (one admin prompt), starts
  the local server and applies the remote-access configuration; disabling it
  stops the tunnel. The view shows the tunnel server URL
  (`http://<server-address>:<port>`), opens the WireGuard configuration in a
  dialog (Zurücksetzen / Speichern / Abbrechen, saving restarts the server)
  and offers peer management (`WireguardTabView`: create a peer, show its QR
  code, rotate/delete).
  Selecting a provider profile opens `DashboardView` with **Status**,
  **Abhängigkeiten** (`DependenciesTabView`: Splash version/source and the
  model inventory) and **DynDNS** tabs, plus a `MenuBarExtra`. The DynDNS
  configuration is edited for the local profile directly in `config.json`
  (locked, `0600` temp file, CLI-validated, atomically replaced); the app
  then calls `freeside config reload` (SIGHUP) so the running server applies
  it live. Remote profiles show the DynDNS state read-only.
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
  tools once after an admin prompt and keeps them in sync with the app.
- Minimum deployment target: macOS 26 (Liquid Glass).
- App Store distribution is deferred ([ADR 0005](../docs/adr/0005-app-distribution-and-sandbox.md)).
  Signing, notarization and Sparkle auto-update are not implemented and
  require a Developer ID certificate.
