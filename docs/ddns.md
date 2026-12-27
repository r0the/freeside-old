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
and can be managed from the macOS app's **DynDNS** tab for each Anbieter
(`/v1/proxy/ddns` endpoints). Updates use the same trust zones as model
control and require the `X-Freeside-Action` header.

Configuration fields are documented in [configuration.md](configuration.md);
API endpoints in [api.md](api.md).
