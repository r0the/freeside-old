# Server Tunnel Setup (`wireguard-go`)

Companion to [ADR 0002](adr/0002-remote-access-architecture.md) and
[docs/tunnel-profile.md](tunnel-profile.md).

macOS has no WireGuard kernel driver, so the server tunnel runs in userspace
on a `utun` device with **`wireguard-go`** (MIT) and `wg` from
`wireguard-tools`. The Freeside core generates peer profiles and status; a
separately installed root LaunchDaemon helper starts and configures the
tunnel. Nothing depends on Homebrew.

The macOS app manages exactly **one** WireGuard interface per machine, with
an explicit role chosen in **Remote-Zugang**: `Server` (this document) or
`Client`. A client imports a peer's `freeside-tunnel` JSON profile from a
remote Freeside server and cannot start a local server listener or manage
peers at the same time. See
[tunnel-profile.md](tunnel-profile.md#7-macos-app-wireguard-server-or-client-mode-single-interface).

## 1. Bundled tools and the privileged helper

`wireguard-go` (MIT) and the `wg` helper from `wireguard-tools` (GPL-2.0) are
bundled with Freeside under `Resources/tools` (versions and licenses in
`Resources/Tools/VERSIONS`). There is **no Homebrew, PATH or system-package
fallback**; only these bundled copies are used.

In the macOS app open the **Remote-Zugang** sidebar entry and turn on
**Remote-Zugang aktivieren**. If the helper or bundled tools are missing or
outdated, macOS asks once for administrator authorization and installs them
before starting the server and tunnel. The helper is installed as a root
LaunchDaemon:

- `/Library/PrivilegedHelperTools/dev.freeside.wireguard-helper`
- `/Library/PrivilegedHelperTools/freeside-tools/{wireguard-go,wg}`
- `/Library/LaunchDaemons/dev.freeside.wireguard-helper.plist`

Privileged installation accepts only root-owned source files and directories
whose complete path is not group/other writable. The app uses its embedded
bundle binary for this operation; user-owned development, download and
home-directory paths are rejected. This is the trust anchor for the currently
unsigned distribution.

After that, saving the configuration and changing peers apply the tunnel
settings without further password prompts. The helper starts the bundled
`wireguard-go` as root, configures the interface address and route for the
validated tunnel subnet, applies the server configuration with `wg setconf`,
and restores the tunnel after a reboot. A supervisor checks the
`wireguard-go` child and rebuilds the last desired configuration after an
unexpected exit, with backoff; an explicit stop suppresses automatic restart.
Sync and stop failures are reported instead of being hidden. The helper
listens only on a UID-checked local socket and accepts no arbitrary commands
or paths through its IPC API.

The manual fallback remains possible for development; the helper runs as root
because creating and configuring a `utun` interface requires root on macOS.

## 2. Configure `config.json` / wireguard settings

Host-level WireGuard settings live in `config.json` (`wireguard` and
`wireguardAdmin`); the server never writes this file. Edit it in the macOS
app (local profile) or directly, then validate and reload:

```sh
freeside --config PATH config validate   # config.json + wireguard-peers.json
freeside --config PATH config reload     # validates, then SIGHUP to the server
```

The app writes through the `.config.json.lock` lock, a `0600` temporary file,
runs `config validate`, replaces `config.json` atomically, and restarts the
local server for listener changes. `POST /v1/proxy/wireguard/config` does not
exist. The server reads `config.json` only at startup and on `SIGHUP` (no
polling); `SIGHUP` reloads the WireGuard operator settings, managed peers and
key state and updates the tunnel helper. Listener fields (`enabled`, `bind`,
`port`, `allowedCidrs`, `interface`, `listenPort`, `serverAddress`) still take
effect after a server restart.

```jsonc
{
  "wireguard": {
    "enabled": true,                 // enables the HTTP listener on :8080 with allowlist
    "bind": "0.0.0.0",
    "port": 8080,                    // Freeside API port inside the tunnel
    "allowedCidrs": ["10.77.0.0/24"],
    "interface": "utun7",            // preferred name; the helper picks a free utunN
    "listenPort": 51820,             // WireGuard UDP port
    "serverAddress": "10.77.0.1/24", // tunnel address + subnet
    "endpoint": "freeside.example.com:51820", // or use ddns.domain
    "presharedKey": true,
    "peers": []
  },
  "wireguardAdmin": {
    "enabled": true
  }
}
```

`endpoint` is what clients use to reach the Mac's UDP port (public
IP/DDNS hostname + port). If omitted, `ddns.domain` + `listenPort` is used.
Peer creation fails with `409 endpoint_not_configured` while neither is set.
The macOS app shows the detected public IP as the endpoint and stores
`<public-ip>:<listenPort>` in `wireguard.endpoint` (detected through
`ddns.ipCheckUrl` via the local DDNS check endpoint), so generated peer
profiles use the public IP. If detection fails, the existing `endpoint` /
DDNS fallback stays in effect. Changing the endpoint affects only profiles
exported afterwards; already imported client profiles keep the old address.
`wireguard.interface` is only a preferred name: the bundled helper asks
`wireguard-go` for a free `utunN` to avoid colliding with existing
VPN/Apple interfaces; the name matters for the manual fallback below.

Peer metadata is **not** stored in `config.json`: the server manages
`wireguard-peers.json` (mode `0600`) next to the state files and keeps peer
private keys in `wireguard.json`. Existing `wireguard.peers[]` entries in
`config.json` are migrated once at startup into `wireguard-peers.json` and
ignored afterwards; the server never rewrites `config.json`.

## 3. Generate the server configuration

```sh
# Write a 0600 file (contains the server private key):
freeside wireguard server-config --output "$HOME/Library/Application Support/Freeside/wg0.conf"

# Or stream it for wg setconf:
freeside wireguard server-config
```

The generated configuration is:

```ini
[Interface]
PrivateKey = <server private key>
ListenPort = 51820

[Peer]
# iphone
PublicKey = <peer public key>
PresharedKey = <peer preshared key>
AllowedIPs = 10.77.0.5/32
```

`AllowedIPs` per peer is always the single `/32` peer address, never the
subnet; `PersistentKeepalive` is set in the generated client profiles.

## 4. Tunnel lifecycle and peer changes

With the helper installed, enabling **Remote-Zugang aktivieren** updates
`config.json`, validates it, restarts the server and starts the tunnel;
turning the toggle off stops the tunnel. Peer creation, rotation and deletion
(via the local API or CLI) are written to `wireguard-peers.json` and pushed
to the running tunnel immediately; CLI peer commands also signal a running
server (`SIGHUP`) so it reloads the managed peer/key files. Changes to
listener/interface settings still require a server restart (the app performs
it automatically). The tunnel process is managed by the root LaunchDaemon and
survives a server restart or reboot until it is disabled or the helper is
uninstalled.

Without the helper, the documented manual sequence requires **root** for
both creating the `utun` device and applying the configuration. Running
`wireguard-go utun7` as a regular user fails with `Failed to create TUN
device: operation not permitted`; `wg setconf` also needs root to configure
the interface. Run the following from an interactive terminal (the `sudo`
prompts ask for your administrator password):

```sh
# Bundled tools: app bundle path, or `<release>/tools` next to the CLI binary.
TOOLS="/Applications/Freeside.app/Contents/Resources/tools"

# 1. Generate the server configuration (section 3).
freeside wireguard server-config --output "$HOME/Library/Application Support/Freeside/wg0.conf"

# 2. Authenticate once, then create the userspace interface as root.
sudo -v
sudo "$TOOLS/wireguard-go" utun7 &

# 3. Apply the peer configuration once the interface is up.
sudo "$TOOLS/wg" setconf utun7 "$HOME/Library/Application Support/Freeside/wg0.conf"

# 4. Give the interface its address and route.
sudo ifconfig utun7 inet 10.77.0.1/24 10.77.0.1 alias
sudo route -q -n add -inet 10.77.0.0/24 -interface utun7
```

`ifconfig` and `route` are system tools under `/sbin`; the `wireguard-go`
and `wg` binaries come from the bundled tools directory shown above (the
privileged helper uses its own copy under
`/Library/PrivilegedHelperTools/freeside-tools`). Without the helper, peer
changes require regenerating `wg0.conf` and rerunning `wg setconf`. The
interface, address and route must be recreated after a reboot. Optional:
allow UDP 51820 through the macOS firewall and your router. Routing to the
Mac's own `10.77.0.1` address does not need IP forwarding.

## 5. Manage peers

Create a peer and show its QR code or copy its canonical `freeside-tunnel`
JSON profile in the macOS app under **Remote-Zugang** (Server mode), or on
the CLI (`freeside wireguard peer profile <name>`):

```sh
freeside wireguard peer add iphone --note "Beispielgerät"
freeside wireguard peer qr iphone
freeside wireguard peer list
```

Peer write operations (create, QR, rotate, delete) are local-listener only;
`GET /v1/proxy/wireguard/config` is read-only and local-listener only.
Host settings are edited in `config.json` (app/manual) and validated/reloaded
via the CLI. Remote peer administration is intentionally deferred until an
authentication/user model exists.

## 6. Read-only status and diagnostics

```sh
freeside wireguard status          # human-readable
freeside wireguard status --json   # same shape as GET /wireguard/status
freeside doctor                    # probes wg, wireguard-go, helper, ports, Splash
curl http://127.0.0.1:8000/wireguard/status
```

`/wireguard/status` runs `wg show all dump` outside the async runtime and
never exposes private keys or preshared keys. If `wg` or the interface is
unavailable it returns `"status": "unavailable"` with an error message
instead of failing. No write operation is ever performed by the status path.
