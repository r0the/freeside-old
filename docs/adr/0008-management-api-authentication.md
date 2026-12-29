# ADR 0008: Authenticated Model Management API

- Status: accepted
- Date: 2026-12-29
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md),
  [0006-configuration-ownership-and-reload](0006-configuration-ownership-and-reload.md)

## Context

The previous model API mixed an OpenAI-compatible `/v1/models` catalog with
`/v1/proxy/models…` management routes. `X-Freeside-Action` only selected an
operation; it did not authenticate a caller. Catalog mutations were restricted
to the loopback listener, while download/cancel/switch relied only on the
WireGuard source allowlist. This made remote administration inconsistent and
did not provide a credential boundary.

## Decision

### D1 — One management namespace

Model management uses `/v1/admin/models` with resource-oriented methods:

- `GET`/`POST /v1/admin/models`
- `GET`/`PATCH`/`DELETE /v1/admin/models/{key}`
- `PUT /v1/admin/models/{key}/default`
- `DELETE /v1/admin/models/{key}/weights`
- `POST`/`DELETE /v1/admin/models/{key}/download`
- `POST /v1/admin/models/{key}/switch`

The old model-control routes return `404`. `/v1/models` and the inference routes
remain unchanged so existing OpenAI clients are not forced onto the management
credential.

### D2 — Bearer authentication on every management route

All management routes, including reads, require exactly one
`Authorization: Bearer <token>` header. Missing or invalid credentials return
`401`. The token is independent of the per-process Splash key.

The server generates a random token in `management-token` beside
`splash.stateFile`, writes it atomically with mode `0600`, and reuses it across
restarts. `FREESIDE_MANAGEMENT_TOKEN` can override it for secret managers and
service environments. The token is never written to `config.json`, logs, or API
responses. The CLI reads it internally; the app uses the local state file or a
separate Keychain service for remote profiles.

### D3 — Explicit listener boundaries

The API works on the loopback listener and on allowlisted WireGuard sources.
An optional `management.bind`/`management.port` starts a separate listener that
serves only `/v1/admin/*`; it cannot expose inference, status, or other proxy
control routes. Listener and token changes require a restart, not a silent
`SIGHUP` reload. WireGuard CIDR allowlisting remains an additional boundary.

### D4 — Security trade-offs

A LAN listener is HTTP, not HTTPS. It is intended for a trusted LAN with a
Bearer token; untrusted networks require a TLS reverse proxy or native TLS.
The token file must be included in secret backups and protected with `0600`.
Rotation is an operator operation: replace the file or environment token and
restart; there is no unauthenticated token-management endpoint.

### D5 — Migration and rollback

CLI, Swift client, and status-page actions are migrated together. Existing
model keys, tombstones, confirmation checks, and in-use protections are reused.
Rollback means restoring the previous server binary and client configuration;
the token file is simply ignored by that version. `models.json` and state-secret
backups must be restored together if a rollback includes data changes.

## Verification

Unit tests cover token generation, file permissions, and Bearer parsing.
Integration tests cover missing/wrong credentials, local and WireGuard access,
removal of legacy routes, remote mutations, and the management-only LAN
listener's inability to expose inference endpoints.
