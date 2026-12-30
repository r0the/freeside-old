# ADR 0006: Configuration Ownership and Reload

- Status: accepted
- Date: 2026-12-28
- Related: [0003-installation-and-service-account](0003-installation-and-service-account.md)

## Context

Freeside started with a single `config.json` containing both operator
settings (listeners, Splash, DynDNS) and server-managed resources (later
runtime-added models). Both the app/operator and the server wrote that file,
and a running server needed to pick up changes while serving requests.

Polling `config.json` from the server made external edits visible, but it
mixed ownership, introduced background reloading and required
read-modify-write coordination across processes.

## Decision

### D1 — Separate files by ownership

- `config.json` is the **operator/app configuration**. The server only reads
  it (at startup and on `SIGHUP`); it never writes it.
- Server-managed resources live in their own files under the state
  directory:
  - `models.json` (`0600`): model catalog definitions, stable keys and
    removed-entry tombstones.
- The server's local API remains the primary way to mutate managed resources
  (model catalog). CLI `freeside models` commands write the same `models.json`
  and notify a running server.

### D2 — App edits, CLI validates and signals, server reloads

- The macOS app edits `config.json` directly for the local profile:
  acquire the sibling lock (`.config.json.lock`), mutate only the target
  section, write a `0600` temporary file, run
  `freeside --config <temp> config validate`, replace `config.json` atomically,
  and call `freeside --config <path> config reload`.
- `config validate` validates `config.json`.
- `config reload` validates first and sends `SIGHUP` to the running server
  (PID from the instance lock `freeside.lock`). Without a running server it
  succeeds with a notice; the config is read on next start.
- No HTTP write endpoints exist for host configuration
  (`POST /v1/proxy/ddns` returns `404`). `GET` views remain read-only.
- The server has no file watcher/polling. `SIGHUP` reloads the operator
  configuration and DynDNS. Listener/startup-only fields (`listen`,
  `management`, `splash`, `maxBodyBytes`) require a server restart; the app
  restarts the local server after listener changes.
- `POST /v1/proxy/ddns/check|update` (HTTP triggers) are local-listener only.

## Consequences

### Positive

- One owner per file; no server rewrites of operator configuration and no
  polling.
- Reload timing is explicit (startup or `SIGHUP`) and follows the
  Apache/Nginx-style edit → validate → reload convention.
- Secret tokens stay in `config.json` or `management-token` (mode `0600`);
  the app never passes them through CLI arguments.
- The model catalog can grow or move to SQLite without touching operator
  config.

### Negative

- Manual edits require an explicit `config validate` + `config reload` (or
  restart); they are not picked up automatically.
- The app carries a small JSON edit/write layer in Swift (covered by tests);
  it must keep the operator-side schema in sync with Rust validation.
- `SIGHUP` itself cannot return errors; `config reload` validates first and
  runtime failures are logged (`config.reload_failed`).
