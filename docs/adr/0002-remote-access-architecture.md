# ADR 0002: Remote Access Architecture (WireGuard, Clients, Runtime Dependencies)

- Status: accepted
- Date: 2026-12-27
- Related: [0001-language-rust](0001-language-rust.md)

## Context

Freeside lets users run local LLMs on a Mac and reach them remotely. The
core exposes a WireGuard listener with a CIDR allowlist (`wireguard` config
section, `403` for sources outside the allowlist), but nothing creates or
manages WireGuard itself. Remote clients for other platforms do not exist.

Three questions had to be answered:

1. How should remote access be architected?
2. Should WireGuard be integrated into Freeside, or are there alternatives?
3. How should external runtime dependencies (Splash, WireGuard tools) be managed?

Research surfaced hard constraints:

- **macOS has no WireGuard kernel driver.** Every tunnel runs in userspace
  (`wireguard-go`, MIT) on the `utun` device. Creating the `utun` device with
  `wireguard-go` requires root on macOS (an unprivileged start fails with
  `Failed to create TUN device: operation not permitted`); `wg setconf` as
  well as `ifconfig`/`route`/`sysctl` are privileged operations too.
- **Apple Network Extensions require an entitlement.** A macOS/iOS app that
  owns a tunnel needs
  `com.apple.developer.networking.networkextension`
  (`packet-tunnel-provider-systemextension` on macOS outside the App Store,
  `packet-tunnel-provider` on iOS). It requires an Apple Developer Program
  membership and, on macOS, a Developer ID provisioning profile that
  Gatekeeper evaluates on *every launch*.
- **Licensing is asymmetric.** `wireguard-go`, `wireguard-apple`
  (WireGuardKit) and `wireguard-windows` (embeddable-dll-service) are MIT
  and therefore embeddable. `wireguard-tools`, `wireguard-nt` sources and
  `wintun` are GPL-2.0 and therefore not linkable into a proprietary app.
- **iOS has no fallback.** Without the entitlement, a third-party app cannot
  own a WireGuard tunnel on iOS at all.
- **The server side needs no entitlement.** A Mac can act as a
  WireGuard server with `wireguard-go` plus one privileged setup step.

## Decision

We adopt **"core-first, thin clients"** (Option A) and treat the Apple
Network Extension as an *optimisation*, not a prerequisite.

### D1 — The core generates all tunnel configuration; clients only apply it

The Freeside core owns peer management and is the single source of truth:

- `src/tunnel.rs` — canonical profile format `freeside-tunnel` v1, key
  generation, `.conf`/QR export.
- `src/wireguard_admin.rs` — read-only status via `wg show all dump`.
- Operator `wireguard` settings in `config.json`, managed peers in
  `wireguard-peers.json`, endpoints under `/v1/proxy/wireguard/*`, CLI
  `freeside wireguard …`.
- Host-level WireGuard and DynDNS settings live in the operator-owned
  `config.json` and are edited by the app or an operator; the CLI validates
  and signals a reload (`freeside config validate`, `freeside config reload`
  → `SIGHUP`), and the HTTP API exposes read-only views for these sections.
  The server never writes `config.json`; peer metadata lives in the
  server-managed `wireguard-peers.json`. Peer writes remain local-listener
  only. See ADR 0006.
- Crypto via `x25519-dalek` (RustCrypto, audited); QR via the `qrcode` crate.
- WireGuard keys: the server private key and other peers' secrets are **never**
  forwarded to clients. A peer receives only its own profile — its own private
  key (generated at enrolment/rotation) and its own optional preshared key —
  as documented in [docs/tunnel-profile.md](../tunnel-profile.md).

Clients import a generated profile. A client never hand-writes `AllowedIPs`
or `PersistentKeepalive`, which removes the two most common configuration
error classes.

### D2 — Clients are thin, and are separate products from the management app

Three distinct artefacts, not one:

| Artefact | Platforms | Management | Tunnel |
| --- | --- | --- | --- |
| Server (core + Splash) | macOS | – | – |
| Management client | macOS, iOS | yes | no |
| Tunnel client | macOS, iOS, Windows | no | yes |

The Windows client is a **separate repository** (`freeside-windows`, C#) —
different language, toolchain, CI and signing. Only the profile format is
shared.

### D3 — Platform tunnel strategies, in order of preference

| Platform | Strategy |
| --- | --- |
| macOS client | Own app with WireGuardKit/NE *if* the entitlement is obtained; otherwise import into the official WireGuard app. |
| iOS client | Official WireGuard app (App Store) + QR import. Own app without NE is a *management* client only. |
| Windows client | Import into official WireGuard for Windows (`wireguard.exe /installtunnel`). A standalone client via `embeddable-dll-service` + `tunnel.dll` + `wireguard.dll` is a later option. |

WireGuard is a registered trademark of WireGuard LLC. It must not be used as
the product name, bundle id, or logo. We say "WireGuard-compatible tunnel".

### D4 — The server's own tunnel needs no Apple entitlement

The server host runs the bundled `wireguard-go` (MIT) as a separate process
under the privileged LaunchDaemon helper (`src/wireguard_helper.rs`). The
core generates peer configuration and reads status read-only via the bundled
`wg` (`src/wireguard_admin.rs`). The helper installs copies of the bundled
tools under `/Library/PrivilegedHelperTools/freeside-tools/`, starts
`wireguard-go` as root and configures the interface address, routes and
server configuration. It accepts only a UID-checked local socket with a
narrow command set, not arbitrary commands or paths. A manual `sudo` setup
remains possible for development; a `sudoers` entry is not a core dependency.

### D5 — Runtime dependencies are bundled and managed without Homebrew

`src/runtime.rs` manages the **Splash payload** and the Splash model
inventory:

- a versioned, self-contained **bundled payload** for Splash, installed to
  `~/Library/Application Support/Freeside/runtime/splash/<version>/`,
- a **minimum-version check** between bundled Splash version and the
  `splash_output` adapter (the adapter accepts Splash 1.9 and newer),
- CLI `freeside deps list|doctor|splash-dir|install [ARCHIVE]|update
  [ARCHIVE]|remove VERSION` and `freeside deps models [remove ID]`,
- `/v1/proxy/deps` endpoints and a "Dependencies" tab in the app.

The WireGuard tools are a separate, fixed bundle rather than part of the
Splash runtime manager:

- `wg` (wireguard-tools, GPL-2.0) and `wireguard-go` (MIT) ship in
  `Resources/tools` in the app bundle and in a sibling `tools/` directory in
  CLI releases, with versions and licenses in `VERSIONS`.
- `src/wireguard_admin.rs` resolves only these bundled tools (no `PATH`
  or system-package fallback) for read-only
  `wg show all dump` status and for the `wg`/`wireguard-go` checks in
  `freeside doctor`.
- `src/wireguard_helper.rs` installs copies of the bundled tools for the
  privileged helper and starts the server tunnel with them.

Homebrew is **never** invoked by the core and is not a fallback. Runtime
tools (Splash, `wireguard-go`, `wg`) are bundled with the release. Rationale:
Homebrew is often a shared, group-owned installation; `brew install` from a
background service would produce unattended sudo prompts and is untestable.
Splash is checked against the output adapter's minimum supported version
(1.9), so a bundled payload keeps that pair controlled. (0.5.0 removed the
earlier system-path fallback.)

`doctor` does **not** detect or report Homebrew installations, and there is
no versioned `wg`/`wireguard-go` payload manager analogous to Splash. Any
such diagnostics or management would be a follow-up; it would not introduce a
runtime fallback to Homebrew.

### D6 — The tunnel profile format is the contract between server and clients

`freeside-tunnel` v1 (documented in `docs/tunnel-profile.md`) carries the
server public key, endpoint, PSK, the peer address, MTU, keepalive, and the
**API base URL** the client needs. It converts to `.conf` (Windows/external
apps), to `NETunnelProviderProtocol.providerConfiguration` (macOS/iOS own
apps), and to a QR payload.

## Consequences

### Positive

- Development of the core, the peer management, the profile format, the QR
  flow and the Windows client does not require an Apple account.
- The Windows client stays small: it imports a profile and does not carry a
  VPN stack.
- The valuable part (core, peer management, profiles) is platform-neutral
  and reusable for every client.
- Configuration errors are eliminated by generation instead of hand-editing.

### Negative

- The server needs `wireguard-go` and one privileged setup step; the tunnel
  is not started by the Freeside LaunchAgent by default.
- The user installs the official WireGuard app in addition to Freeside.
- The management client on iOS cannot bring up its own tunnel; it needs the
  official app running (or the entitlement obtained).
- `src/runtime.rs` is a new, non-trivial subsystem with real state
  (downloads, unpacking, version compatibility, cleanup).

### Neutral / later

- Obtaining the Apple entitlement later turns the macOS/iOS clients into
  fully integrated apps without changing the core. Nothing decided here is
  wasted.
- Tailscale remains a documented emergency fallback (kernel mode only; the
  userspace mode lacks transparent routing, which the product requires).
- SSH tunnelling is a power-user fallback only, not a product feature.
- HTTPS/TLS complements but does not replace WireGuard.

## Implementation status and follow-ups

Implemented:

1. `src/tunnel.rs` — profile format, key generation, `.conf`/QR export.
2. `src/wireguard_admin.rs` — read-only status, `doctor` integration.
3. Peer management (`wireguard-peers.json`, legacy `wireguard.peers[]` migrated) + `/v1/proxy/wireguard/*` endpoints.
4. `docs/tunnel-profile.md` — the profile format, versioned.
5. `src/runtime.rs` — bundled Splash payload manager and model inventory.
6. `deny_unknown_fields` on the config — a misspelled key is not silently
   ignored.
7. Single-instance lock.
8. Bundled WireGuard tools plus privileged helper.

Still open / planned:

1. Windows client in a separate repository.
2. Optional read-only Homebrew diagnostics in `doctor` (never a runtime
   fallback), if needed.
3. Versioned management of the WireGuard tools analogous to the Splash
   payload, if needed; today they are a fixed bundled set.
