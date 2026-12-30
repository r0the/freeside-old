# Freeside macOS App

Native SwiftUI client for a freeside server.

The app manages server profiles, polls `/health` and `/status?format=json`,
and provides separate activity and model views (phase, uptime, requests,
models, stats), server installation, service control, model control and a
menu-bar extra.

## Layout

- `Sources/FreesideCore/` – platform-independent core: models, async HTTP
  client (`FreesideClient`), model catalog types (`ModelCatalog.swift`),
  DynDNS and dependency models (`Ddns.swift`, `Dependencies.swift`), Keychain
  secret storage (`KeychainStore.swift`), profile persistence (`ProfileStore`).
  Tested without Xcode.
- `Sources/Freeside/` – SwiftUI app shell: `AppViewModel` (2 s polling),
  `ContentView` with a sidebar divided into **Lokal** (**Server**,
  **Modelle**, **Aktivität**, and **DynDNS**) and **Remote** (**Modelle** and
  **Aktivität**). Both **Modelle** destinations use the same
  `ModelsView` for the model catalog (`models.json`): add models (id, name,
  aliases, args, env, default), rename, set default, remove from the catalog
  (weights are kept) and delete weights of removed entries after explicit
  confirmation by entering the model key. Active models show availability/
  progress and offer download/cancel and load/switch controls. The local destination uses the
  local server profile; the remote destination uses the single configured
  remote profile and its management token. Mutation controls are disabled when
  the selected server cannot be managed.
  Selecting **Server** opens the local server view with installation and
  service control (**Server-Management**) and a combined **Doctor** panel
  below it showing all diagnostic checks and the Splash dependency status.
  Selecting **DynDNS** (`DdnsView`) opens the local DynDNS status and
  configuration.
  Selecting **Aktivität** under either **Lokal** or **Remote** opens the same
  `DashboardView`: **Aktivität** (status without a model overview) and
  **Abhängigkeiten** (`DependenciesTabView`: Splash version/source), plus a
  `MenuBarExtra`. The DynDNS configuration is edited in the local **DynDNS**
  view directly in `config.json` (locked,
  `0600` temp file, CLI-validated, atomically replaced); the app then calls
  `freeside config reload` (SIGHUP) so the running server applies it live.
- `scripts/make-bundle.sh` – assembles an unsigned `Freeside.app` from a
  release build, including the Splash payload (`splash-payload.tar.gz`, fetched
  from the pinned `../splash-payload.version` if no archive is supplied) and
  the config template.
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
  Management tokens are stored in the Keychain, keyed by profile UUID; never in
  `profiles.json`.
- Remote profiles use plain HTTP (HTTPS is not yet implemented); the server
  exposes them through the optional `tunnel` listener when clients connect via
  a separate tunnel/VPN app. DynDNS
  configuration lives in `config.json` (edited by the app/operator) and is
  validated/reloaded via the CLI (`freeside config validate`,
  `freeside config reload`); the corresponding HTTP POST endpoints do not
  exist. See [docs/api.md](../docs/api.md).
- Minimum deployment target: macOS 26 (Liquid Glass).
- App Store distribution is deferred ([ADR 0005](../docs/adr/0005-app-distribution-and-sandbox.md)).
  Signing, notarization and Sparkle auto-update are not implemented and
  require a Developer ID certificate.
