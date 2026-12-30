# Configuration

Path: `~/Library/Application Support/Freeside/config.json` (or `--config PATH` /
`$FREESIDE_CONFIG`). Template: [config.example.json](../config.example.json).

| Field | Default | Meaning |
| --- | --- | --- |
| `listen.port` | `8000` | Port of the local listener, which always binds to `127.0.0.1` (loopback). `listen.host` is not configurable and is rejected as an unknown field. |
| `management.bind` | – | Optional bind address of a separate management-only listener. No additional listener is started when omitted; set `0.0.0.0` only for an explicit LAN deployment. |
| `management.port` | `8002` | Port of the optional management-only listener; must differ from the other HTTP listeners. Requires `management.bind`. Startup-only. |
| `tunnel.enabled` | `false` | Enable the additional HTTP listener for clients reachable through an external tunnel/VPN (for example WireGuard). Freeside does not manage the tunnel itself. Startup-only. |
| `tunnel.bind` / `tunnel.port` | `0.0.0.0` / `8080` | Bind address and port of the tunnel listener; must differ from `listen.port` (and from the management port when configured). Startup-only. |
| `tunnel.allowedCidrs` | `["192.0.2.0/24"]` | Allowed source networks for the tunnel listener (socket peer address, not `X-Forwarded-For`). Must not be empty when enabled. |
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
| `splash.stateFile` | `~/Library/Application Support/Freeside/state.json` | PID/model of the running instance; `models.json`, `stats.jsonl`, `ddns.json`, `management-token` and `freeside.lock` live alongside it (written with mode `0600`). |
| `FREESIDE_MANAGEMENT_TOKEN` | generated `management-token` file | Optional environment override for the management Bearer token. The token is never stored in `config.json` or returned by the API. |
| `splash.env` | `{}` | Additional environment variables for Splash. `SPLASH_API_KEY` is reserved and always overwritten by the generated internal key. |
| `dependencies.splashDir` | `~/Library/Application Support/Freeside/runtime/splash` | Where bundled Splash payloads are installed. |
| `maxBodyBytes` | `"128M"` | Maximum request body size (number or `K`/`M`/`G`). |

For an explicit local-network management listener, add for example:

```json
"management": {"bind": "0.0.0.0", "port": 8002}
```

This listener serves only `/v1/admin/*`; it does not expose inference or the
other proxy routes. It uses HTTP without TLS, so use a trusted LAN or a TLS
reverse proxy for untrusted networks.

To make the server reachable through a tunnel managed by another app (for
example WireGuard), add a `tunnel` section:

```json
"tunnel": {
  "enabled": true,
  "bind": "0.0.0.0",
  "port": 8080,
  "allowedCidrs": ["192.0.2.0/24"]
}
```

The tunnel listener exposes the HTTP API to sources in `allowedCidrs`; other
source addresses receive `403`. Management routes still require the Bearer
token, and local-listener-only controls remain unavailable through the tunnel.
Binding `0.0.0.0` tolerates the tunnel interface appearing after server start;
the CIDR allowlist restricts access to tunnel clients.

Unknown configuration keys are rejected with an error naming the field, so a
misspelled setting is never silently ignored. The internal Splash API key is
generated automatically for every server process and cannot be configured:
`splash.apiKey` is rejected as an unknown field, and `SPLASH_API_KEY` from the
environment is ignored.

Models are configured in the server-managed `models.json` next to the state
file, not in `config.json`. Model names and aliases must be unique there.
Freeside passes the model's stable `key` as Splash's single
`--served-model-name`, rewrites the `model` field in requests to that key and
rewrites responses back to the client-facing name or alias.

## Model catalog (`models.json`)

The catalog is the single source of truth for models and is managed by
`freeside models …` or the authenticated `/v1/admin/models` API (see
[api.md](api.md)). Fields:

| Field | Meaning |
| --- | --- |
| `defaultModel` | Stable key of the model used when a request has no `model`. |
| `models[].key` | Stable, unique, never-reused identifier (also used in logs as `modelKey`, in stats and as Splash `served-model-name`). Generated on add; survives renames. |
| `models[].id` | Hugging Face model ID for `splash serve --model`. |
| `models[].name` / `models[].aliases` | Client-facing name and alternative names. |
| `models[].generationDefaults` | Optional validated generation defaults: `temperature` (0–2), `topP` (0–1) and non-negative integer `topK`. Missing client values are filled at forwarding; explicit client values win. |
| `models[].lora` | Optional typed LoRA reference (`id`, optional `revision` and local `path`). |
| `models[].args` / `models[].env` | Legacy fields only; they are not accepted by the admin API and their values are not returned. New configurations must use the typed fields above. |
| `models[].created` | Unix time for `/v1/models`. |
| `models[].deletedAt` | Present on removed entries (tombstones); these stay in the file so keys are never reused and old log/stat references remain resolvable. |

Removing a catalog entry (`freeside models remove` or authenticated `DELETE
/v1/admin/models/{key}`) keeps the weights and refuses while the model is
loaded, preparing, has running requests or is the default model (pass a new
default or choose one explicitly). Deleting weights is a separate, explicitly
confirmed action (`freeside models delete-weights <key>` or authenticated
`DELETE /v1/admin/models/{key}/weights` with `{"confirm":"<key>"}`); it is
only allowed for removed entries, refuses shared upstream IDs still used by an
active entry, and asks for confirmation in the CLI unless `--yes` is given.

Legacy `models[]` and `defaultModel` in `config.json` are migrated once into
`models.json` on first server start (or on the first offline `freeside models`
change) and ignored afterwards; the server never rewrites `config.json`.

## Configuration ownership and reloading

`config.json` is the **operator configuration**. The macOS app (for the local
profile) or an operator edits it directly; the server only reads it — at
startup and when it receives `SIGHUP`. There is no file watcher/polling. The
app writes through a sibling lock (`.config.json.lock`), a `0600` temporary
file, validates it with `freeside --config <temp> config validate`, and
replaces `config.json` atomically before calling `freeside config reload`.

The CLI does not modify `config.json`; it validates and signals:

```sh
freeside --config PATH config validate   # config.json
freeside --config PATH config reload     # validate, then SIGHUP the server
```

`config reload` validates first and sends `SIGHUP` to the running server
(PID from the instance lock). If no server is running it succeeds with a
notice; the configuration is read on the next start. Manual edits follow the
same rule: `config validate` + `config reload` (or a restart). Server startup
and reload only read the file; there is no regular reloading during
operation.

**What is reloaded live:** the DynDNS configuration is re-read on `SIGHUP`
and applies live. Model catalog changes applied through `freeside models` /
the authenticated model API take effect live in the running server; manual
edits of `models.json` require a restart. Startup-only settings (`listen`,
`management`, `tunnel`, `splash`, `maxBodyBytes`) always require a restart. Token and
listener changes are not applied by `SIGHUP`.

**Server-managed resources** are not stored in `config.json`:

- `models.json` holds the model catalog (definitions, stable keys and
  removed-entry tombstones). It is written atomically with mode `0600`.
- `management-token` holds the management API Bearer token. It is generated
  atomically with mode `0600` on server startup and is never exposed through
  the API or logs. Back it up together with the other state secrets.

HTTP write endpoints for host configuration no longer exist:
`POST /v1/proxy/ddns` returns `404`. `GET /v1/proxy/ddns` remains read-only;
`POST /v1/proxy/ddns/check|update` is local-listener-only.

The macOS app updates host-level settings for the local server and shows
DynDNS state read-only for remote profiles. See
[installation.md](installation.md) for runtime dependencies and payload
management, [docs/adr/0006-configuration-ownership-and-reload.md](adr/0006-configuration-ownership-and-reload.md)
for the decision, and [ddns.md](ddns.md) for the DynDNS setup.
