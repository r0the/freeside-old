# Server Tunnel Setup (`wireguard-go`)

Companion to [ADR 0002](adr/0002-remote-access-architecture.md) and
[docs/tunnel-profile.md](tunnel-profile.md).

macOS has no WireGuard kernel driver, so the server tunnel runs in userspace
on a `utun` device with **`wireguard-go`** (MIT) and `wg` from
`wireguard-tools`. The Freeside core generates peer profiles and status; a
separately installed root LaunchDaemon helper starts and configures the
tunnel. Nothing depends on Homebrew.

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

After that, saving the configuration and changing peers apply the tunnel
settings without further password prompts. The helper starts the bundled
`wireguard-go` as root, configures the interface address and route for the
validated tunnel subnet, applies the server configuration with `wg setconf`,
and restores the tunnel after a reboot. It listens only on a UID-checked
local socket and accepts no arbitrary commands or paths.

The manual fallback remains possible for development; the helper runs as root
because creating and configuring a `utun` interface requires root on macOS.

## 2. Configure `config.json`

```jsonc
{
  "wireguard": {
    "enabled": true,                 // enables the HTTP listener on :8080 with allowlist
    "bind": "0.0.0.0",
    "port": 8080,                    // Freeside API port inside the tunnel
    "allowedCidrs": ["10.77.0.0/24"],
    "interface": "utun7",            // wireguard-go interface name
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

With the helper installed, enabling **Remote-Zugang aktivieren** (or saving
a configuration while the server runs) starts and applies the tunnel
automatically; turning the toggle off stops the tunnel. Peer creation,
rotation and deletion are pushed to the running tunnel immediately; no
manual `wg setconf` is needed.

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

Create a peer and show its QR code in the macOS app under **Remote-Zugang**,
or on the CLI:

```sh
freeside wireguard peer add iphone --note "Beispielgerät"
freeside wireguard peer qr iphone
freeside wireguard peer list
```

Peer write operations (create, QR, rotate, delete) and the configuration API
are local-listener only. Remote peer administration is intentionally deferred
until an authentication/user model exists.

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
