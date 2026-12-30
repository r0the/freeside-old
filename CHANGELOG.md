# Changelog

All notable changes to Freeside are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
The versioning and release rules are described in
[docs/versioning.md](docs/versioning.md).

## [Unreleased]

### Added

- Optional generic tunnel listener (`tunnel.enabled`/`bind`/`port`/
  `allowedCidrs`) so the HTTP API can be reached through an external
  tunnel/VPN app without managing the tunnel in Freeside. Requests from
  sources outside `allowedCidrs` are rejected with `403`; management routes
  still require the Bearer token.

### Removed

- WireGuard support moved to a separate app. The server no longer starts a
  WireGuard listener or manages tunnel peers, status, profiles, or the
  privileged helper; the macOS app no longer bundles `wg`/`wireguard-go`,
  configures remote access, or manages client tunnels. Removed configuration
  keys (`wireguard`, `wireguardAdmin`), CLI commands, and
  `/wireguard/*`/`/v1/proxy/wireguard/*` endpoints are rejected with `404` or
  treated as unknown fields.

### Fixed

- At server startup and before every model start, Freeside now detects an old or
  foreign Splash instance listening on the configured Splash port and
  terminates it (SIGTERM, escalating to SIGKILL) so the port is free for the
  new per-process internal API key. A `401` from such an instance is logged as
  `cleanup.splash_key_mismatch`; processes that are not recognizable as Splash
  are left untouched and reported with `cleanup.foreign_port_unrecognized`.
  A `401 authentication_error` from Splash during inference is now reported as
  `splash.auth_rejected` instead of a generic `upstream_error`.

## [0.9.0] - 2026-12-29

### Added

- Authenticated model-management REST API under `/v1/admin/models` for local,
  WireGuard and optional management-only LAN access.
- Generated `0600` management token file with `FREESIDE_MANAGEMENT_TOKEN`
  override; CLI, macOS app and status-page actions use Bearer authentication.
- Release builds now include the macOS `Freeside.app` and a
  `Freeside-<version>.pkg` package alongside the server archive.

### Changed

- Removed the old `/v1/proxy/models…`, `/v1/proxy/download…` and
  `/v1/proxy/switch` routes; OpenAI-compatible `/v1/models` remains unchanged.
- Status responses now contain Splash log metadata only. Log lines are fetched
  separately through the cursor-paginated `/v1/proxy/log` endpoint; the HTML
  status page and macOS app use this endpoint instead of embedding log lines.

### Security

- Privileged WireGuard installation now accepts only root-owned source paths
  that are not group/other writable. Client routes are validated, and the
  helper supervises tunnels and restores them after unexpected exits with
  backoff.

### Fixed

- WireGuard peer create, rotate and remove operations now report helper
  synchronization failures instead of silently ignoring them. A failed apply
  no longer stops an existing live tunnel.

## [0.8.2] - 2026-12-28

### Added

- The macOS app's **Modelle** view shows availability, download progress and
  download/cancel buttons for each model; `GET /v1/proxy/models` includes the
  model availability state.

## [0.8.1] - 2026-12-28

### Changed

- Bundled Splash runtime payload updated to 1.9.3.

## [0.8.0] - 2026-12-28

### Added

- Server-managed model catalog `models.json` with a stable, never-reused
  `key` per model. Keys survive renames/deletions and are emitted as
  `modelKey` in logs, model-start history and statistics; Splash receives the
  key as `--served-model-name` and Freeside rewrites requests/responses.
- Model management via `freeside models list|add|rename|default|remove|delete-weights`
  and local-only HTTP endpoints `/v1/proxy/models…`. Removing a catalog entry
  (tombstone, weights kept) and deleting weights (explicit confirmation,
  refuses shared/in-use weights) are separate operations.
- Legacy `models[]`/`defaultModel` in `config.json` are migrated to
  `models.json` on first start and ignored afterwards.
- macOS app **Modelle** view for catalog management: add, rename, set
  default, remove from the catalog, and delete weights of removed entries
  after entering the model key as confirmation.

### Changed

- Model weights loaded by `freeside deps models remove` now require
  confirmation (`--yes` for scripts).

## [0.7.2] - 2026-12-28

### Changed

- The macOS app's Remote-Zugang server view shows the public IP address as
  the WireGuard endpoint and stores `<public-ip>:<listenPort>` in
  `wireguard.endpoint` for generated peer profiles (detected via
  `ddns.ipCheckUrl`).

### Fixed

- `freeside service start`/`restart` validate the configuration first and
  report configuration errors cleanly; the macOS app shows them in the
  Server view instead of a generic launchctl failure.

## [0.7.0] - 2026-12-28

### Added

- `freeside wireguard peer profile <name>` and
  `POST /v1/proxy/wireguard/peers/{name}/profile` (local listener,
  `X-Freeside-Action: wireguard-peer-profile`) export a peer's canonical
  `freeside-tunnel` JSON profile. The macOS app copies this JSON from the
  Remote-Zugang peer list.
- macOS app remote providers can be added as WireGuard profiles by pasting
  the peer JSON. Secrets are stored in the Keychain; `profiles.json` stores
  only a non-secret summary.
- Remote-Zugang now selects the single WireGuard role per machine explicitly:
  `Aus`, `Server` or `Client`. Client mode applies the imported peer profile
  as a local `wireguard-go` tunnel through the privileged helper, with one
  active client profile at a time.
- The WireGuard helper supports a client tunnel mode with a single `0600`
  desired state (`mode: server | client`) and scoped server/client stops.

### Changed

- WireGuard helper route setup reports conflicts with existing routes
  instead of silently replacing them.
- Adding a remote provider never switches the WireGuard role; role and client
  profile changes only happen explicitly in Remote-Zugang.
- The local listener always binds to `127.0.0.1`; `listen.host` was removed
  from the configuration and is rejected as an unknown field (`wireguard.bind`
  remains configurable).
- The macOS app sidebar now has **Server**, **Remote-Zugang** and **DynDNS**
  entries. The **Server** view combines **Server-Management** with a
  **Doctor** panel; DynDNS is configured in its own local **DynDNS** view
  instead of a provider dashboard tab.

## [0.6.0] - 2026-12-28

### Added

- Release archives (GitHub workflow and `scripts/release.sh`) now ship the
  bundled WireGuard tools (`wg`, `wireguard-go`), their license files and
  `VERSIONS` under `tools/` next to the `freeside` binary.
- `freeside doctor` now checks the privileged WireGuard helper installation,
  its root tools and LaunchDaemon state (`wireguard-helper` check).

### Fixed

- Installation and release documentation now describe the bundled WireGuard
  tools instead of claiming that the `wg` helper is not bundled.
- Splash compatibility reporting now states the actual rule consistently:
  the output adapter accepts Splash 1.9 and newer, while the output fixtures
  are adapter regression tests rather than a per-version runtime allowlist.

### Changed

- Configuration ownership separated (ADR 0006): `config.json` is the
  operator/app configuration and is never written by the server; the app
  edits it directly (lock, `0600` temp file, CLI validation, atomic replace).
  `freeside config validate` checks `config.json` together with managed peer
  data, and `freeside config reload` validates and sends `SIGHUP` to the
  running server. The server reads `config.json` only at startup and on
  `SIGHUP` (no polling); DDNS, WireGuard settings and managed peer/key files
  are applied on reload, listener/startup fields still require a restart.
  `POST /v1/proxy/wireguard/config` and `POST /v1/proxy/ddns` were removed;
  `GET` endpoints remain read-only and DDNS check/update triggers are
  local-listener only.
- WireGuard peer metadata now lives in the server-managed
  `wireguard-peers.json` (mode `0600`) next to the state files; legacy
  `wireguard.peers[]` in `config.json` is migrated once and ignored
  afterwards. CLI peer commands signal a running server to reload. The
  macOS app shows DynDNS configuration read-only for remote profiles and
  preserves `presharedKey`/`wireguardAdminEnabled` when editing WireGuard
  settings.
- Blocking filesystem operations, process probes (`ps`, `vm_stat`) and
  process spawns were moved off the async request, scheduler and preparation
  paths into `spawn_blocking` tasks or background writers (including log
  file writes). Router state locks are no longer held across blocking state
  writes.
- The legacy ignored config keys `dependencies.useBundled` and
  `wireguardAdmin.wgCommand` were removed; both are now rejected as unknown
  fields by strict config validation. The `wgCommand` field was also removed
  from the `doctor` JSON output.
- The internal Splash API key is now generated automatically for every server
  process and always used toward Splash (proxy requests, status/model probes,
  and all spawned Splash processes). `splash.apiKey` and the
  `SPLASH_API_KEY` environment override are no longer configurable:
  `splash.apiKey` in the config is rejected as an unknown field, and the
  `splash-api-key` doctor check plus `splash.apiKeySet` in the doctor JSON
  were removed.

## [0.5.5] - 2026-12-27

### Changed

- macOS app Remote-Zugang: shows the tunnel server URL
  (`http://<server-address>:<port>`) instead of the effective endpoint,
  renames the helper badge to "WireGuard installiert", and moves the
  WireGuard configuration into a dialog with Zurücksetzen / Speichern /
  Abbrechen (saving restarts the server, endpoint is no longer edited in the
  dialog).
- Preshared keys for new WireGuard peers and `wg` status/diagnostics are
  always enabled; their toggles were removed from the configuration dialog.
- `config.example.json` now references the LoRA under
  `~/.local/share/freeside/loras/german` and enables `wireguardAdmin` by
  default.

## [0.5.4] - 2026-12-27

### Fixed

- Installing/updating the WireGuard helper no longer fails with
  `launchctl bootstrap failed: 5: Input/output error`: the old LaunchDaemon
  job is now fully unloaded before replacing the helper, the socket is
  recreated, bootstrap is retried, and a job loaded despite an EIO response is
  verified via the helper socket before reporting success.

## [0.5.3] - 2026-12-27

### Changed

- macOS app: the local server entry is now labeled **Splash** with a Splash
  check section (version/source and required checks) at the top of the view;
  **Remote-Zugang** is its own sidebar entry below it.
- macOS app: **Remote-Zugang** now has a top **Remote-Zugang aktivieren**
  toggle. Enabling it checks/installs the privileged helper and bundled tools
  when needed, starts the local server, and applies the default remote-access
  configuration; disabling it stops the tunnel.

## [0.5.2] - 2026-12-27

### Fixed

- Bundled `wireguard-go` is now started with `WG_PROCESS_FOREGROUND=1`, so
  the helper keeps the real child PID, updates the existing interface instead
  of spawning duplicates, and can stop it cleanly.
- Starting/restarting the LaunchAgent after the server binary was replaced
  re-registers the job with launchd (`bootout` + `bootstrap`) when a plain
  kickstart/start fails or the old job is stuck (`EX_CONFIG`/stale LWCR).
- The Remote-Zugang view now offers **Server starten** when the local server
  is stopped and explains that saving requires a running server.

## [0.5.1] - 2026-12-27

### Added

- Remote-Zugang now surfaces the last tunnel helper error (for example a UDP
  port conflict) in the local server and Remote-Zugang views instead of only
  showing "Tunnel gestoppt".

### Fixed

- The WireGuard helper no longer requires the configured `utun7` name to be
  free: it asks `wireguard-go` for the next free `utunN`, avoiding collisions
  with existing VPN/Apple interfaces. The server also selects a free interface
  before handing the request to older helpers.
- The desired tunnel configuration is persisted by the helper and restored
  after a helper restart.

## [0.5.0] - 2026-12-27

### Added

- macOS app: **Lokaler Server → Remote-Zugang** tab with WireGuard server
  configuration (listener, endpoint, subnet, allowlist, interface, ports,
  preshared-key default), tunnel status, bundled root helper installation,
  automatic server restart after saving, and full peer management (create,
  QR, rotate, delete). Peer administration remains local-listener only.
- Privileged WireGuard helper (`freeside wireguard-helper`): installed as a
  root LaunchDaemon after one macOS admin prompt, runs the bundled
  `wireguard-go`, configures interface address/route, applies `wg setconf`,
  restores the tunnel on boot and exposes a narrow UID-checked local socket.
  Peer changes are synchronised to the running tunnel automatically.
- Local-only WireGuard configuration API: `GET/POST
  /v1/proxy/wireguard/config` (validated atomic config writes; POST requires
  `X-Freeside-Action: wireguard-config`).
- Bundled WireGuard tools (`wireguard-go` 0.0.20250522 and `wg` from
  wireguard-tools 1.0.20250521) with license notices and version manifest.
- macOS app now installs bundled tools next to the installed server binary.

### Changed

- Runtime resolution uses bundled tools only: no `PATH`, Homebrew, system
  Splash, `splash.command`, `wireguardAdmin.wgCommand` or `useBundled`
  fallback. The legacy config keys remain accepted for compatibility but are
  ignored. LaunchAgent PATH no longer includes Homebrew directories.
- WireGuard peer deletion is local-listener only, matching create/QR/rotate.
- The WireGuard peer tab moved from provider profiles to the local server's
  Remote-Zugang tab.

### Fixed

- Docs no longer claim that `wireguard-go` runs without root; the helper
  runs the tunnel as root with a narrow validated interface.

## [0.4.0] - 2026-12-27

### Added

- Tunnel core (ADR 0002): `freeside-tunnel` v1 profile format, X25519 key
  generation with `x25519-dalek`, `.conf` and QR export
  (`docs/tunnel-profile.md`). Peers are configured in `wireguard.peers[]`
  with per-peer `/32` allowed IPs; private keys live only in
  `~/.local/state/freeside/wireguard.json` (mode `0600`).
- WireGuard peer management: `/v1/proxy/wireguard/peers`, `.../{name}/qr`
  (PNG), `.../{name}/rotate` and `DELETE .../{name}` with
  `X-Freeside-Action`; enrolment endpoints are local-listener only. CLI
  `freeside wireguard status|peer|server-config`.
- Read-only tunnel status: `GET /wireguard/status` parses `wg show all dump`
  via `spawn_blocking` without exposing private/preshared keys and degrades
  gracefully; `freeside doctor` probes `wg` and `wireguard-go` when
  `wireguardAdmin.enabled`.
- macOS app: **WireGuard** tab to create peers, show the profile QR code,
  rotate and delete peers.
- Server tunnel setup: generated `wg setconf` config plus documented
  `wireguard-go` start and one-time `sudo` interface address/route step
  (`docs/wireguard-server.md`).

### Changed

- macOS distribution: the app is packaged as `Freeside-<version>.pkg`
  (`app/scripts/make-pkg.sh`) instead of a DMG. The package is installed via
  the native macOS Installer wizard (German welcome and conclusion pages) to
  `/Applications`; drag & drop is no longer needed.

## [0.3.3] - 2026-12-27

### Added

- macOS app: automatically updates an installed local server when its version
  differs from the app's bundled server version. The app shows the installed
  server version, replaces the server binary and bundled Splash payload, and
  restarts a running LaunchAgent. A manual "Aktualisieren" action remains
  available if the automatic update fails.

## [0.3.2] - 2026-12-27

### Fixed

- Local availability checks and model preparation (downloads) now start Splash
  through the same bundled-payload resolution as the serving supervisor
  (payload interpreter, launcher argument and `PYTHONPATH`). Previously they
  spawned the bare `splash.command`, so they failed with
  `No such file or directory` when no system `splash` was on `PATH` even
  though the bundled payload was installed.

## [0.3.1] - 2026-12-27

### Added

- Model deletion: `freeside deps models remove <id>` removes the model's store
  selection first, then its `pin-owners` record and cache references, and only
  the cache snapshots/blobs no other selection still pins. Models currently
  held by a running Splash server are refused.
- `freeside deps update [ARCHIVE]` installs a new Splash payload, verifies it
  is complete and then removes the superseded payload versions. If the new
  payload is incomplete, the existing versions are kept.
- Bundled Splash payload: `deps install` and `deps update` fall back to a
  shipped `splash-payload.tar.gz` (next to the binary, in the macOS app bundle
  or via `FREESIDE_SPLASH_PAYLOAD`). The app bundle script and both release
  paths include the pinned Splash payload (`splash-payload.version`, downloaded
  and checksum-verified by `scripts/fetch-splash-payload.sh`), and the macOS
  app installs/updates the payload before registering the LaunchAgent.
- Single-instance lock: `serve` holds an advisory lock
  (`freeside.lock` in the state directory) for its lifetime; a second core
  started with the same configuration exits cleanly with the running PID in
  the error message without touching the existing instance or Splash.

## [0.3.0] - 2026-12-27

### Added

- macOS app (SwiftUI, macOS 26): profiles for local and remote servers,
  dashboard with the full status page (also for remote profiles), menu-bar
  extra, **Abhängigkeiten** and **DynDNS** tabs per Anbieter, sidebar with
  icons, add and delete actions, and an app icon generated from
  `app-icon.svg` (liquid-glass «F» on red). Local server management covers
  binary resolution, installation, config seeding, LaunchAgent service
  control (install, start, stop, restart, uninstall) and `doctor`.
- Service management CLI: `freeside service start|stop|restart|status|uninstall`
  and machine-readable `freeside doctor --format json`.
- Startup checks complete before the server reports ready; check errors are
  reported instead of silently ignored, and the manual check/prepare action
  was removed.
- Prefill progress estimation for active streaming requests in the status
  page and statistics.
- Runtime dependency manager (`src/runtime.rs`): Splash is discovered as a
  bundled payload, a configured path or a system installation (Homebrew is
  only detected read-only), its `release.json` version is checked against
  the output adapter, and a payload can be installed atomically from a
  `.tar.gz` or removed; the data directory holding the model store is
  kept. The supervisor starts a bundled payload through its own interpreter.
  Local model inventory maps the Splash model store to the per-user
  HuggingFace cache and reports each model's size and availability.
  CLI `freeside deps list|doctor|splash-dir|models|install|remove`,
  `GET /v1/proxy/deps`, a `dependencies` section in `/status`, a "Runtime"
  panel on the status page, `doctor` checks `splash-version` and
  `splash-payload`, and an "Abhängigkeiten" tab in the macOS app.
- Strict configuration validation (`deny_unknown_fields` on all config
  structs): an unknown or misspelled key is rejected with an error naming
  the field instead of being silently ignored. New `dependencies.splashDir`
  and `dependencies.useBundled` settings.
- Installation and service-account architecture: [ADR 0003](docs/adr/0003-installation-and-service-account.md)
  and [docs/installation.md](docs/installation.md). Splash is bundled as a
  versioned, self-contained payload (the upstream layout with `python/`,
  `engine/`, `server/`, `install/` and `release.json`) instead of a
  Homebrew formula; the payload version is pinned against the output
  adapter in `src/splash_output.rs`. The bundled payload is started with
  only `PYTHONPATH`, so it uses Splash's standard model store
  (`~/Library/Application Support/Splash/models`) and existing models
  stay visible; the GGUF weights stay in the per-user HuggingFace cache.
  The server runs as the logged-in user (LaunchAgent, `gui/<uid>`); a
  dedicated system account with a LaunchDaemon is documented as the escape
  hatch for headless or isolated operation.
- Remote-access architecture: [ADR 0002](docs/adr/0002-remote-access-architecture.md).
  The core generates all
  WireGuard peer configuration and clients only apply it; the Apple Network
  Extension is an optimisation, not a prerequisite. Covers the tunnel core
  (`src/tunnel.rs`), the management/tunnel client split (macOS + iOS
  management, macOS + iOS + Windows tunnel clients, the Windows client in a
  separate repository), the runtime dependency manager (`src/runtime.rs`),
  and the Apple signing requirements.
- DynDNS client (`ddns` config section + `src/ddns.rs`): generic HTTPS update
  URL with URL-encoded `{ip}`, `{domain}` and `{token}` placeholders, separate
  IP check URL, change detection with atomically persisted last IP, token
  override via `FREESIDE_DDNS_TOKEN`, safe logging (no token or substituted
  URL), background task in `serve`, CLI `freeside ddns check|update [--force]`,
  status in `GET /status` and `doctor`, and configuration/control endpoints
  (`/v1/proxy/ddns`, `/ddns/check`, `/ddns/update`) with action-header
  protection.
- macOS app: new **DynDNS** tab per Anbieter for viewing status, checking the
  IP, triggering updates, and editing the server-side DynDNS configuration.

### Changed

- Statistics redesign: request statistics are now aggregated
  incrementally by a dedicated stats engine instead of rescanning all stored
  records on every status poll; `/status` and `/v1/proxy/stats` snapshots no
  longer scale with total request volume (memory is bounded by per-model
  daily rollups plus the 90-day retention window). The 90-day retention is
  enforced continuously — in-memory buckets are pruned and `stats.jsonl` is
  compacted atomically — and JSONL persistence runs through a bounded
  background writer, so request completion never waits on disk I/O under the
  router lock. Public JSON shapes are unchanged, except that the
  `succeeded`/`failed`/`aborted` outcome counters were removed from the
  statistics JSON (`/status`, `/v1/proxy/stats`).
- macOS app UI redesigned around Liquid Glass panels, a simplified
  provider list and aligned installation/operation sections.

### Fixed

- Service installation works without an existing config (template is seeded),
  reports actual LaunchAgent plist existence, and finds Splash without
  Homebrew in `PATH` (fallback locations and `PATH` in the plist).
- Service start reports success only once the process stays alive;
  `doctor` recognises its own running server on occupied ports.
- macOS app: process timeouts and idempotent install prevent dead buttons,
  context-sensitive service buttons, reopening the main window from the menu
  bar works again, and long paths are truncated.

## [0.2.0] - 2026-12-25

First feature-complete development release.

### Added

- OpenAI-compatible router for Splash with `/v1/chat/completions`,
  `/v1/completions`, `/v1/responses`, and `/v1/models` (including SSE
  streaming, aliases, and model-name rewriting).
- On-demand Splash supervision: one model at a time, FIFO request queue,
  draining before model switches, crash handling, and orphan cleanup.
- Offline availability checks and cancellable model downloads/preparation
  from the status page and control endpoints.
- Status page with models, active requests, download progress, memory usage,
  statistics, recent model starts, Splash output, and the running Freeside
  version; JSON status and statistics endpoints.
- Separate WireGuard listener with CIDR allowlist and action-header
  protection for control routes.
- Bounded request/response streaming, bounded shutdown with grace period,
  and cleanup of in-flight work on `SIGINT`/`SIGTERM`.
- Allowlisted client-header forwarding toward Splash.
- `doctor` diagnostics and macOS LaunchAgent generation via
  `service install`.
- Structured JSON Lines logging and persistent request statistics.

[Unreleased]: https://github.com/r0the/freeside/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/r0the/freeside/compare/v0.8.2...v0.9.0
[0.8.2]: https://github.com/r0the/freeside/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/r0the/freeside/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/r0the/freeside/compare/v0.7.2...v0.8.0
[0.7.2]: https://github.com/r0the/freeside/compare/v0.7.0...v0.7.2
[0.7.0]: https://github.com/r0the/freeside/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/r0the/freeside/compare/v0.5.5...v0.6.0
[0.5.5]: https://github.com/r0the/freeside/compare/v0.5.4...v0.5.5
[0.5.4]: https://github.com/r0the/freeside/compare/v0.5.3...v0.5.4
[0.5.3]: https://github.com/r0the/freeside/compare/v0.5.2...v0.5.3
[0.5.2]: https://github.com/r0the/freeside/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/r0the/freeside/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/r0the/freeside/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/r0the/freeside/compare/v0.3.3...v0.4.0
[0.3.3]: https://github.com/r0the/freeside/releases/tag/v0.3.3
[0.3.2]: https://github.com/r0the/freeside/releases/tag/v0.3.2
[0.3.1]: https://github.com/r0the/freeside/releases/tag/v0.3.1
[0.3.0]: https://github.com/r0the/freeside/releases/tag/v0.3.0
[0.2.0]: https://github.com/r0the/freeside/releases/tag/v0.2.0
