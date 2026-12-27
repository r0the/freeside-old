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
  `ContentView` with a sidebar for **Lokale Server** and the configured
  provider profiles. Selecting **Lokale Server** opens the separate local
  server management view (installation and service control, without the
  provider tabs). Selecting a provider profile opens `DashboardView` with
  **Status**, **Abhängigkeiten** (`DependenciesTabView`: Splash version/source
  and the model inventory), **DynDNS** and **WireGuard**
  (`WireguardTabView`: create a peer, show its QR code, rotate/delete) tabs,
  plus a `MenuBarExtra`.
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
./scripts/make-bundle.sh 0.1.0   # unsigned build/Freeside.app
./scripts/make-pkg.sh 0.1.0      # unsigned build/Freeside-0.1.0.pkg (Installer wizard)
```

## Notes

- Profiles live in `~/Library/Application Support/Freeside/profiles.json`
  (atomic writes). Default profile: `http://127.0.0.1:8000` (local).
- Remote profiles use plain HTTP (HTTPS is not yet implemented); they belong
  on the WireGuard network. Remote writes allowed by the listener work: DynDNS
  configuration and WireGuard peer deletion. Enrolment actions (create peer,
  show QR code, rotate) only work on the local listener; remote profiles get
  `403` there. See [docs/api.md](../docs/api.md) and
  [docs/tunnel-profile.md](../docs/tunnel-profile.md).
- Minimum deployment target: macOS 26 (Liquid Glass).
- Signing, notarization and Sparkle auto-update are not implemented; they
  require a Developer ID certificate.
