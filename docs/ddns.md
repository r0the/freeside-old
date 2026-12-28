# DynDNS

The generic DynDNS client runs in `serve` as an independent background task
(disabled by default). It fetches the public IP from `ddns.ipCheckUrl`, sends
the provider update only when the IP changes (or on `--force`), persists the
last reported IP atomically, and never logs the token or substituted update
URL.

```sh
freeside ddns check            # show current IP, no update
freeside ddns update [--force]
```

Status is included in `GET /status` JSON under `ddns`, in `freeside doctor`,
in `GET /v1/proxy/ddns` (without the token), and in the macOS app's
**DynDNS** tab.

## Configuration

DynDNS is a host-level setting and lives in `config.json` (`ddns` section);
the server never writes `config.json`. Edit it in the macOS app (local
profile) or directly in the file. `ddns.token` is optional when
`FREESIDE_DDNS_TOKEN` is set in the server environment; the token is never
returned by the API or logged. The token source is exposed as
`tokenSet`/`tokenSource` only.

After a direct edit, validate and apply:

```sh
freeside --config PATH config validate   # validates config.json + peer data
freeside --config PATH config reload     # validates, then sends SIGHUP
```

A running server reloads the DDNS section on `SIGHUP` and applies it live
(no restart, no polling). The app does this automatically after saving the
local configuration. Remote profiles (over WireGuard) show DynDNS state
read-only.

`POST /v1/proxy/ddns` does not exist; the configuration cannot be changed
via HTTP. `POST /v1/proxy/ddns/check` and `/v1/proxy/ddns/update` remain
local-listener-only diagnostics and require `X-Freeside-Action`; they are
rejected over the WireGuard listener.

Configuration fields are documented in [configuration.md](configuration.md);
ownership and reload rules in
[configuration.md](configuration.md#configuration-ownership-and-reloading)
and [ADR 0006](adr/0006-configuration-ownership-and-reload.md); API endpoints
in [api.md](api.md).
