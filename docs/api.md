# HTTP API

| Method and path | Behavior |
| --- | --- |
| `POST /v1/chat/completions` | Resolve the model from `model`, start/switch Splash, forward the request (including SSE streaming). Without `model`: running model or `defaultModel`. |
| `POST /v1/completions` | Same as `/v1/chat/completions` for legacy completions. |
| `POST /v1/responses` | Same as `/v1/chat/completions` for the Responses API. |
| `GET /v1/models` | Configured models (each with its `aliases`, `modelKey`) plus live metadata of the loaded model; unconfigured entries reported by Splash are appended as live entries (`configured: false`). |
| `GET /v1/models/{id}` | Single configured model entry by name, upstream ID or alias (URL-encoded); live unconfigured entries are only listed by `GET /v1/models`. |
| `GET /v1/admin/models` | Authenticated model catalog: active models with stable `key`, `default`, typed `generationDefaults`/LoRA, current `availability` and removed-entry tombstones. Legacy `args`/`env` values are never returned. |
| `GET /v1/admin/models/presets` | Authenticated curated model presets embedded in the server binary. |
| `GET /v1/admin/models/{key}` | Authenticated single active catalog entry by stable key. |
| `POST /v1/admin/models` | Authenticated add; body `{"id":"…","name":"…","aliases":[…],"generationDefaults":{"temperature":0.7,"topP":0.9,"topK":40},"lora":{"id":"owner/adapter","revision":"main"},"default":false}` or `{"preset":"…"}`. Unknown fields and legacy `args`/`env` are rejected; returns `201 Created` with the generated `key`. |
| `PATCH /v1/admin/models/{key}` | Authenticated rename/alias update; body `{"name":"…","aliases":[…]}`; the stable `key` does not change. |
| `PUT /v1/admin/models/{key}/default` | Authenticated set-default operation. |
| `DELETE /v1/admin/models/{key}` | Authenticated remove from catalog; optional body `{"newDefault":"<key|name>"}`; keeps weights and leaves a tombstone. Refuses while loaded/preparing/busy or when the default model has no replacement. |
| `DELETE /v1/admin/models/{key}/weights` | Authenticated destructive weight deletion; body `{"confirm":"<key>"}`; only for a removed entry and refuses shared/upstream or active use. |
| `POST /v1/admin/models/{key}/download` | Authenticated start preparation; `key` may be a stable key, name or alias; returns `202 Accepted`. |
| `DELETE /v1/admin/models/{key}/download` | Authenticated cancel preparation; returns `202 Accepted`; partial cache data is kept. |
| `GET /v1/admin/models/{key}/lora` | Authenticated LoRA availability for the model's typed adapter reference. |
| `POST /v1/admin/models/{key}/lora/download` | Authenticated LoRA download/ensure; staged files are activated only after a complete download. |
| `POST /v1/admin/models/{key}/switch` | Authenticated preload/switch; `key` may be a stable key, name or alias. |
| `GET /v1/responses/{id}` | Resolved/forwarded like a request without `model` (running model or `defaultModel`, started/switched as needed). |
| `DELETE /v1/responses/{id}` | Resolved/forwarded like a request without `model` (running model or `defaultModel`, started/switched as needed). |
| `GET /health` | `200` while Freeside is running (`status: "ok"`, includes the Freeside version and `ready`); `503` with `status: "shutting_down"` during shutdown. |
| `GET /ready` | `200` only with a ready Splash instance (`status: "ready"`, `model`), otherwise `503` with the phase in `status`. |
| `GET /`, `GET /status`, `GET /status/` | HTML status page in browsers or with `?format=html`; JSON otherwise (`?format=json`, invalid/missing `range` falls back to `all`; `?range=day\|week\|month\|all`). Includes the Freeside version and the `ddns` status section. |
| `GET /wireguard/status` | Read-only `wg show all dump` status merged with configured peers (interface, handshakes, traffic; never private/preshared keys; `"status":"disabled"` when `wireguardAdmin.enabled` is false, degrades to `"status":"unavailable"` if `wg` fails). |
| `GET /v1/proxy/wireguard/config` | Local listener only: saved WireGuard/remote-access configuration plus helper and tunnel status (read-only). |
| `GET /v1/proxy/wireguard/peers` | Configured peers and tunnel endpoint without private or preshared keys. |
| `POST /v1/proxy/wireguard/peers` | Requires `X-Freeside-Action: wireguard-peer-create` (local listener only); body `{"name":"…","note":"…","presharedKey":true}` (`name` required, `note`/`presharedKey` optional, `presharedKey` defaults to `wireguard.presharedKey`); creates keys/address and returns `201 Created` with `{peer, profile, conf}` (contains the private key). |
| `POST /v1/proxy/wireguard/peers/{name}/profile` | Requires `X-Freeside-Action: wireguard-peer-profile` (local listener only); returns the peer's canonical `freeside-tunnel` v1 JSON profile (contains the private key). |
| `POST /v1/proxy/wireguard/peers/{name}/qr` | Requires `X-Freeside-Action: wireguard-peer-qr` (local listener only); returns the peer profile as QR PNG (contains the private key). |
| `POST /v1/proxy/wireguard/peers/{name}/rotate` | Requires `X-Freeside-Action: wireguard-peer-rotate` (local listener only); new keys and PSK (when enabled), returns updated `{peer, profile, conf}` (contains the private key). |
| `DELETE /v1/proxy/wireguard/peers/{name}` | Requires `X-Freeside-Action: wireguard-peer-delete` (local listener only); removes the peer and returns `{"removed":"…"}`. |
| `GET /v1/proxy/ddns` | DynDNS configuration and status as JSON (the token is never exposed: only `tokenSet`/`tokenSource` are returned). |
| `POST /v1/proxy/ddns/check` | Local listener only; requires header `X-Freeside-Action: ddns-check`; fetches the current public IP and updates the status without updating DNS. |
| `POST /v1/proxy/ddns/update` | Local listener only; requires header `X-Freeside-Action: ddns-update`; checks the IP and updates DNS when changed (`{"force":true}` sends regardless); returns `409 ddns_disabled` when DDNS is disabled. |
| `GET /v1/proxy/stats` | Session and overall statistics as JSON (`?range=day\|week\|month\|all`, invalid/missing falls back to `all`). |
| `GET /v1/proxy/deps` | Runtime dependencies: Splash version/source/support and the local model inventory with sizes. |
| `GET /v1/proxy/log` | Splash log of the current instance, paginated (`?after=<seq>&limit=<n>`; `after` is exclusive, default limit 5000, max 20000). Returns `lines`, `nextAfter`, `hasMore`, `instanceId`, `truncated` and `droppedLines`. |
| `GET /favicon.svg` | Project icon as favicon. |
| `GET /apple-touch-icon.svg` | Project icon as Apple touch icon. |
| `GET /app-icon.svg` | Project icon. |
| All other routes | `404` (OpenAI error format). |

`availability.download` includes `repo` when Splash reports a repository. Progress is tracked per repository; file-level progress is exposed only if Splash provides it.

## Management authentication and listeners

Every `/v1/admin/*` route, including reads, requires exactly one
`Authorization: Bearer <token>` header. Missing, malformed, duplicate or invalid
credentials return `401 unauthorized`. The token is generated on server startup
in `management-token` next to `splash.stateFile` with mode `0600`, or supplied
through `FREESIDE_MANAGEMENT_TOKEN`. It is never written to `config.json`, logs,
or API responses. The CLI reads it internally; the macOS app uses the local
state file or a separate Keychain entry for remote profiles.

The API is available on the loopback listener, on allowlisted WireGuard sources,
and on the optional management-only local-network listener. WireGuard CIDR
allowlisting is an additional network boundary, not a substitute for the Bearer
token. The former `/v1/proxy/models…`, `/v1/proxy/download…` and
`/v1/proxy/switch` routes have been removed and return `404`. The OpenAI-compatible
`/v1/models` and inference routes are unchanged and do not use the management
token.

The JSON status response contains `splashLog` metadata only (`instanceId`,
`model`, `modelId`, `seq`, `total`, `truncated`, `droppedLines`); it never contains log lines or
`recentOutput`. Fetch log lines exclusively from `GET /v1/proxy/log`, following
`nextAfter` while `hasMore` is true. When `instanceId` changes, reset the cursor
and start again with `after=0`; `droppedLines` reports lines no longer retained
by the server. The HTML status page and the macOS app use this paginated
endpoint rather than reading log lines from the status response.

On the WireGuard listener, requests from sources outside
`wireguard.allowedCidrs` are rejected with `403` before routing; routes marked
local-listener-only return `403` there as well.

Host-level configuration is intentionally **not writable via HTTP**. The
WireGuard listener/tunnel settings and the DynDNS configuration live in
`config.json`, which the app (for the local profile) or an operator edits
directly. The CLI only validates and signals a reload:
`freeside --config PATH config validate` checks `config.json` together with
the managed peer file, and `freeside --config PATH config reload` validates
first, then sends `SIGHUP` to the running server (or reports that no server is
running). The former `POST /v1/proxy/wireguard/config`
and `POST /v1/proxy/ddns` endpoints do not exist (`404`). The server never
writes `config.json`; WireGuard peers are stored in the server-managed
`wireguard-peers.json`. A running server reads `config.json` only at startup
and on `SIGHUP` (no polling): DDNS and tunnel state are applied on reload,
while listener changes take effect after a server restart. See
[configuration.md](configuration.md), [wireguard-server.md](wireguard-server.md)
and [ddns.md](ddns.md).

Next to the management API, the inference API is deliberately limited to
OpenAI routes; Anthropic routes (`/v1/messages*`) do not exist. Client request headers are filtered through an
explicit allowlist: only single-valued `Content-Type` and `Content-Encoding`
are forwarded (duplicates are dropped), while Freeside generates the upstream
`Host`, the final `Content-Length` and an internal
`Authorization: Bearer <key>` using the automatically generated Splash API
key. Client `Authorization`,
`x-api-key`, `Origin`, `Cookie`, `X-Forwarded-*` and all other headers are
**never** forwarded to Splash. See
[header-forwarding.md](header-forwarding.md).

## HTTPS

HTTPS is not implemented in the current version. The server listens on HTTP
on loopback, on the WireGuard listener and, when explicitly configured, on the
management-only local-network listener. WireGuard provides encrypted transport
for tunnel clients. A local-network HTTP listener does **not** provide TLS:
use a trusted LAN and a Bearer token, or terminate TLS with a reverse proxy such
as Caddy before exposing it to untrusted networks. For public access, terminate
TLS with a reverse proxy or add native TLS support (for example with `rustls`).
