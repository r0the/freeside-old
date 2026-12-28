# ADR 0006: Configuration Ownership and Reload

- Status: accepted
- Date: 2026-12-28
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md),
  [0003-installation-and-service-account](0003-installation-and-service-account.md)

## Context

Freeside started with a single `config.json` containing both operator
settings (listeners, Splash, WireGuard host settings, DynDNS) and
server-managed resources (`wireguard.peers[]`, later possibly runtime-added
models). Both the app/operator and the server wrote that file, and a running
server needed to pick up changes while serving requests.

Polling `config.json` from the server made external edits visible, but it
mixed ownership, introduced background reloading and required
read-modify-write coordination across processes.

## Decision

### D1 — Separate files by ownership

- `config.json` is the **operator/app configuration**. The server only reads
  it (at startup and on `SIGHUP`); it never writes it.
- Server-managed resources live in their own files under the state
  directory:
  - `wireguard-peers.json` (`0600`): peer metadata (name, public key,
    allowed IP, PSK, note, timestamps). Legacy `wireguard.peers[]` in
    `config.json` is migrated once at startup and ignored afterwards.
  - `wireguard.json` (`0600`): server/peer private keys.
  - Curated models remain in `config.json` (`models[]`). Runtime-added model
    definitions belong in a server-managed store (planned `models.json`/
    SQLite) and are merged with the curated list; the curated list wins on
    name conflicts.
- The server's local API remains the primary way to mutate managed resources
  (peer create/rotate/delete). CLI peer commands write the same managed files
  and signal a running server.

### D2 — App edits, CLI validates and signs, server reloads

- The macOS app edits `config.json` directly for the local profile:
  acquire the sibling lock (`.config.json.lock`), mutate only the target
  section, write a `0600` temporary file, run
  `freeside --config <temp> config validate`, replace `config.json` atomically,
  and call `freeside --config <path> config reload`.
- `config validate` validates `config.json` together with
  `wireguard-peers.json`.
- `config reload` validates first and sends `SIGHUP` to the running server
  (PID from the instance lock `freeside.lock`). Without a running server it
  succeeds with a notice; the config is read on next start.
- No HTTP write endpoints exist for host configuration
  (`POST /v1/proxy/wireguard/config`, `POST /v1/proxy/ddns` return `404`).
  `GET` views remain read-only.
- The server has no file watcher/polling. `SIGHUP` reloads the operator
  configuration, DynDNS, WireGuard settings and managed peer/key files, and
  updates the tunnel helper. Listener/startup-only fields (`enabled`, `bind`,
  `port`, `allowedCidrs`, `listen`, `splash`, `maxBodyBytes`) require a server
  restart; the app restarts the local server after WireGuard changes.
- `GET /v1/proxy/ddns/check|update` (HTTP triggers) are local-listener only.

## Consequences

### Positive

- One owner per file; no server rewrites of operator configuration and no
  polling.
- Reload timing is explicit (startup or `SIGHUP`) and follows the
  Apache/Nginx-style edit → validate → reload convention.
- Tokens/secrets stay in `config.json`/`wireguard.json` (mode `0600`); the
  app never passes them through CLI arguments.
- Peer data can grow or move to SQLite without touching operator config.

### Negative

- Manual edits require an explicit `config validate` + `config reload` (or
  restart); they are not picked up automatically.
- The app carries a small JSON edit/write layer in Swift (covered by tests);
  it must keep the operator-side schema in sync with Rust validation.
- `SIGHUP` itself cannot return errors; `config reload` validates first and
  runtime failures are logged (`config.reload_failed`).
