# HTTP API

| Method and path | Behavior |
| --- | --- |
| `POST /v1/chat/completions` | Resolve the model from `model`, start/switch Splash, forward the request (including SSE streaming). Without `model`: running model or `defaultModel`. |
| `POST /v1/completions` | Same as `/v1/chat/completions` for legacy completions. |
| `POST /v1/responses` | Same as `/v1/chat/completions` for the Responses API. |
| `GET /v1/models` | Configured models/aliases plus live metadata of the loaded model; unconfigured entries reported by Splash are appended as live entries (`configured: false`). |
| `GET /v1/models/{id}` | Single model entry (ID or alias, URL-encoded). |
| `POST /v1/proxy/switch` | Requires header `X-Freeside-Action: switch`; body `{"model":"…"}` (missing/empty `model` falls back to `defaultModel`): preload/switch the model. |
| `POST /v1/proxy/download` | Requires header `X-Freeside-Action: download`; body `{"model":"…"}` (missing/empty `model` falls back to `defaultModel`): start a model download/preparation in a separate process. |
| `POST /v1/proxy/download/cancel` | Requires header `X-Freeside-Action: cancel`; body `{"model":"…"}` (missing/empty `model` falls back to `defaultModel`): cancel a running download; partial cache data is kept. |
| `GET /v1/responses/{id}` | Forwarded to the running Splash instance. |
| `DELETE /v1/responses/{id}` | Forwarded to the running Splash instance. |
| `GET /health` | `200` while Freeside is running (includes the Freeside version). |
| `GET /ready` | `200` only with a ready Splash instance, otherwise `503` with phase. |
| `GET /`, `GET /status`, `GET /status/` | HTML status page in browsers or with `?format=html`; JSON otherwise (`?format=json`, `?range=day\|week\|month\|all`). Includes the Freeside version and the `ddns` status section. |
| `GET /wireguard/status` | Read-only `wg show all dump` status merged with configured peers (interface, handshakes, traffic; never private/preshared keys; degrades to `"status":"unavailable"`). |
| `GET /v1/proxy/wireguard/config` | Local listener only: saved WireGuard/remote-access configuration plus helper and tunnel status (read-only). |
| `GET /v1/proxy/wireguard/peers` | Configured peers and tunnel endpoint without private or preshared keys. |
| `POST /v1/proxy/wireguard/peers` | Requires `X-Freeside-Action: wireguard-peer-create` (local listener only); body `{"name":"…","note":"…","presharedKey":true}`; creates keys/address and returns `{peer, profile, conf}`. |
| `POST /v1/proxy/wireguard/peers/{name}/profile` | Requires `X-Freeside-Action: wireguard-peer-profile` (local listener only); returns the peer's canonical `freeside-tunnel` v1 JSON profile (contains the private key). |
| `POST /v1/proxy/wireguard/peers/{name}/qr` | Requires `X-Freeside-Action: wireguard-peer-qr` (local listener only); returns the peer profile as QR PNG (contains the private key). |
| `POST /v1/proxy/wireguard/peers/{name}/rotate` | Requires `X-Freeside-Action: wireguard-peer-rotate` (local listener only); new keys/PSK, returns updated `{peer, profile, conf}`. |
| `DELETE /v1/proxy/wireguard/peers/{name}` | Requires `X-Freeside-Action: wireguard-peer-delete` (local listener only); removes the peer. |
| `GET /v1/proxy/ddns` | DynDNS configuration and status as JSON (token is write-only: only `tokenSet`/`tokenSource` are exposed). |
| `POST /v1/proxy/ddns/check` | Local listener only; requires header `X-Freeside-Action: ddns-check`; fetches the current public IP without updating DNS. |
| `POST /v1/proxy/ddns/update` | Local listener only; requires header `X-Freeside-Action: ddns-update`; checks the IP and updates DNS when changed (`{"force":true}` sends regardless). |
| `GET /v1/proxy/stats` | Session and overall statistics as JSON (`?range=day\|week\|month\|all`). |
| `GET /v1/proxy/deps` | Runtime dependencies: Splash version/source/support and the local model inventory with sizes. |
| `GET /v1/proxy/log` | Splash log of the current instance, paginated (`?after=<seq>&limit=<n>`). |
| `GET /favicon.svg` | Project icon as favicon. |
| `GET /apple-touch-icon.svg` | Project icon as Apple touch icon. |
| `GET /app-icon.svg` | Project icon. |
| All other routes | `404` (OpenAI error format). |

Host-level configuration is intentionally **not writable via HTTP**. The
WireGuard listener/tunnel settings and the DynDNS configuration live in
`config.json`, which the app (for the local profile) or an operator edits
directly. The CLI only validates and signals a reload:
`freeside --config PATH config validate` checks `config.json` together with
the managed peer file, and `freeside --config PATH config reload` sends
`SIGHUP` to the running server. The former `POST /v1/proxy/wireguard/config`
and `POST /v1/proxy/ddns` endpoints do not exist (`404`). The server never
writes `config.json`; WireGuard peers are stored in the server-managed
`wireguard-peers.json`. A running server reads `config.json` only at startup
and on `SIGHUP` (no polling): DDNS and tunnel state are applied on reload,
while listener changes take effect after a server restart. See
[configuration.md](configuration.md), [wireguard-server.md](wireguard-server.md)
and [ddns.md](ddns.md).

The API is deliberately limited to OpenAI routes; Anthropic routes
(`/v1/messages*`) do not exist. Client request headers are filtered through an
explicit allowlist: only `Content-Type` and `Content-Encoding` are forwarded,
while Freeside generates `Host`, the final `Content-Length` and an internal
`Authorization: Bearer <key>` using the automatically generated Splash API
key. Client `Authorization`,
`x-api-key`, `Origin`, `Cookie`, `X-Forwarded-*` and all other headers are
**never** forwarded to Splash. See
[header-forwarding.md](header-forwarding.md).

## HTTPS

HTTPS is not implemented in the current version. The server listens on HTTP
on loopback and on the WireGuard listener. For public access, terminate TLS
with a reverse proxy such as Caddy or add native TLS support (for example
with `rustls`).
