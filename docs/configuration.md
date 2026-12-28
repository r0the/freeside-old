# Configuration

Path: `~/Library/Application Support/Freeside/config.json` (or `--config PATH` /
`$FREESIDE_CONFIG`). Template: [config.example.json](../config.example.json).

| Field | Default | Meaning |
| --- | --- | --- |
| `listen.port` | `8000` | Port of the local listener, which always binds to `127.0.0.1` (loopback). `listen.host` is not configurable and is rejected as an unknown field. |
| `wireguard.enabled` | `false` | Enable the WireGuard listener. |
| `wireguard.bind` / `wireguard.port` | `0.0.0.0` / `8080` | Bind address and port of the WireGuard listener. |
| `wireguard.allowedCidrs` | `["10.77.0.0/24"]` | Allowed source networks (socket peer address, not `X-Forwarded-For`). |
| `wireguard.interface` | `utun7` | Preferred server tunnel interface name; the privileged helper allocates a free `utunN` automatically. Used as the manual-fallback interface name. |
| `wireguard.listenPort` | `51820` | WireGuard UDP listen port. |
| `wireguard.serverAddress` | `10.77.0.1/24` | Server address/subnet inside the tunnel. |
| `wireguard.endpoint` | `ddns.domain:listenPort` or – | Endpoint advertised in client profiles (`host:port`). |
| `wireguard.presharedKey` | `true` | Generate a preshared key for new peers. |
| `wireguard.peers[]` | `[]` | Legacy/deprecated: migrated once to the server-managed `wireguard-peers.json` and ignored afterwards. Managed peers contain `name`, `publicKey`, a single `/32` in `allowedIps`, optional `presharedKey`, `createdAt`, `note`. |
| `wireguardAdmin.enabled` | `wireguard.enabled` | Enable read-only `wg show all dump` status/doctor probe. |
| `splash.command` | ignored | Legacy compatibility field (`splash`); only the bundled Splash payload is used. |
| `splash.port` | `8001` | Internal Splash port (must differ from `listen.port`). |
| `splash.defaultArgs` | `[]` | Arguments passed to every `splash serve`. |
| `splash.startTimeoutMinutes` | `30` | Maximum wait for `/ready` after startup. |
| `splash.shutdownTimeoutSeconds` | `30` | Graceful shutdown time before `SIGKILL`. |
| `splash.drainWaitSeconds` | `120` | Time to wait for running requests before a model switch. `0` = do not wait. |
| `shutdown.graceSeconds` | `10` | Grace period after `SIGINT`/`SIGTERM` for in-flight requests and streams to finish before forced cancellation. `0` = force immediately. |
| `ddns.enabled` | `false` | Enable the background DynDNS client. |
| `ddns.updateUrl` | – | Provider update URL (`https://` only) with `{ip}`, `{token}` and `{domain}` placeholders; values are URL-encoded. |
| `ddns.domain` | – | Hostname/domain for `{domain}`. |
| `ddns.token` | `$FREESIDE_DDNS_TOKEN` or `null` | Provider token for `{token}` (never returned by the API or logged). |
| `ddns.ipCheckUrl` | – | `https://` URL returning the current public IP as plain text. |
| `ddns.intervalSeconds` | `300` | Check interval in seconds. The last reported IP is stored in `ddns.json` next to the state file. |
| `splash.logFile` | `~/Library/Logs/Freeside/freeside.log` | JSON Lines log; `null` disables file logging. |
| `splash.stateFile` | `~/Library/Application Support/Freeside/state.json` | PID/model of the running instance; `stats.jsonl`, `ddns.json`, `wireguard.json` and `freeside.lock` live alongside it (written with mode `0600`). |
| `splash.env` | `{}` | Additional environment variables for Splash. `SPLASH_API_KEY` is reserved and always overwritten by the generated internal key. |
| `dependencies.splashDir` | `~/Library/Application Support/Freeside/runtime/splash` | Where bundled Splash payloads are installed. |
| `maxBodyBytes` | `"128M"` | Maximum request body size (number or `K`/`M`/`G`). |
| `defaultModel` | first model name | Model for requests without `model`. |
| `models[].name` / `models[].id` | `id` / – | Client name and Hugging Face ID for `splash serve --model`. |
| `models[].aliases` | `[]` | Alternative client names. |
| `models[].args` / `models[].env` | `[]` / `{}` | Model-specific arguments/environment. |
| `models[].created` | `0` | Unix time for `/v1/models`. |

Unknown configuration keys are rejected with an error naming the field, so a
misspelled setting is never silently ignored. The internal Splash API key is
generated automatically for every server process and cannot be configured:
`splash.apiKey` is rejected as an unknown field, and `SPLASH_API_KEY` from the
environment is ignored.

Model names and aliases must be unique. Names containing whitespace or URL
characters are not passed to Splash as `--served-model-name`; instead,
Freeside rewrites the `model` field in the request body to the real model ID
and renames the response back.

## Configuration ownership and reloading

`config.json` is the **operator configuration**. The macOS app (for the local
profile) or an operator edits it directly; the server only reads it — at
startup and when it receives `SIGHUP`. There is no file watcher/polling. The
app writes through a sibling lock (`.config.json.lock`), a `0600` temporary
file, validates it with `freeside --config <temp> config validate`, and
replaces `config.json` atomically before calling `freeside config reload`.

The CLI does not modify `config.json`; it validates and signals:

```sh
freeside --config PATH config validate   # config.json + managed peer data
freeside --config PATH config reload     # validate, then SIGHUP the server
```

`config reload` validates first and sends `SIGHUP` to the running server
(PID from the instance lock). If no server is running it succeeds with a
notice; the configuration is read on the next start. Manual edits follow the
same rule: `config validate` + `config reload` (or a restart). Server startup
and reload only read the file; there is no regular reloading during
operation.

**What is reloaded live:** DynDNS configuration, WireGuard operator settings
and the managed peer/key files are re-read on `SIGHUP` and the tunnel helper is
updated (`DDNS` applies live; WireGuard listener fields `enabled`, `bind`,
`port`, `allowedCidrs` still require a server restart). Startup-only settings
(`listen`, `splash`, `maxBodyBytes`) always require a restart.

**Server-managed resources** are not stored in `config.json`:

- `wireguard-peers.json` (next to the state files, mode `0600`) holds peer
  metadata (`name`, `publicKey`, `allowedIps`, `presharedKey`, `createdAt`,
  `note`). The server writes it through the local peer API; CLI `wireguard
  peer` commands write it too and signal the running server. Legacy
  `wireguard.peers[]` in `config.json` is migrated once at startup and ignored
  afterwards (the server does not rewrite `config.json` to remove it).
- `wireguard.json` holds the server/peer private keys.
- Curated models remain in `config.json` (`models[]`). If a future feature
  adds models at runtime, those definitions belong in a server-managed file
  (planned `models.json`, later SQLite) rather than in `config.json`; the
  operator model list stays the base and wins on name conflicts.

HTTP write endpoints for host configuration no longer exist:
`POST /v1/proxy/wireguard/config` and `POST /v1/proxy/ddns` return `404`.
`GET /v1/proxy/wireguard/config` and `GET /v1/proxy/ddns` remain read-only;
`POST /v1/proxy/ddns/check|update` is local-listener-only.

The macOS app updates host-level settings for the local server and shows
DynDNS state read-only for remote profiles. See
[installation.md](installation.md) for runtime dependencies and payload
management, [docs/adr/0006-configuration-ownership-and-reload.md](adr/0006-configuration-ownership-and-reload.md)
for the decision, and [ddns.md](ddns.md) /
[wireguard-server.md](wireguard-server.md) for the respective setups.
