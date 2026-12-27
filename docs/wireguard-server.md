# Server Tunnel Setup (`wireguard-go`)

Companion to [ADR 0002](adr/0002-remote-access-architecture.md) and
[docs/tunnel-profile.md](tunnel-profile.md).

macOS has no WireGuard kernel driver, so the server tunnel runs in userspace
on a `utun` device with **`wireguard-go`** (MIT) and the standard
`wireguard-tools` (`wg`, `wg-quick`). The Freeside core only generates peer
profiles and reads status; it never starts the tunnel by default and never
runs `sudo` or Homebrew.

## 1. Install the OS packages once

Install `wireguard-go` and `wireguard-tools` manually (for example with your
package manager or from upstream releases). `wireguard-go` is MIT;
`wireguard-tools` is GPL-2.0 and is used as a separate OS program, never
linked into Freeside. Put both on `PATH` (or set `wireguardAdmin.wgCommand` to
the `wg` binary). `freeside doctor` probes them when `wireguardAdmin.enabled`
is true.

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
    "enabled": true,
    "wgCommand": "wg"
  }
}
```

`endpoint` is what clients use to reach the Mac's UDP port (public
IP/DDNS hostname + port). If omitted, `ddns.domain` + `listenPort` is used.
Peer creation fails with `409 endpoint_not_configured` while neither is set.

## 3. Generate the server configuration

```sh
# Write a 0600 file (contains the server private key):
freeside wireguard server-config --output "$HOME/.local/state/freeside/wg0.conf"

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

## 4. Start the tunnel and the one-time privileged step

`wireguard-go` and `wg setconf` need no root. Only the interface address and
route (and IP forwarding, if the Mac should route between networks) need
root. The core never runs `sudo`; these commands are the documented manual
step:

```sh
# 1. Create the userspace interface and apply the peer configuration.
wireguard-go utun7 &
wg setconf utun7 <(freeside wireguard server-config)

# 2. One-time privileged step: give the interface its address and route.
sudo ifconfig utun7 inet 10.77.0.1/24 10.77.0.1 alias
sudo route -q -n add -inet 10.77.0.0/24 -interface utun7
```

The route/address is needed once per tunnel interface start (repeat the
`sudo` lines if the interface is recreated after a reboot). Optional:
allow `10.77.0.0/24` on the macOS firewall (and UDP 51820 from the internet
for the WireGuard endpoint). Routing to the Mac's own `10.77.0.1` address
does **not** need IP forwarding (`sudo sysctl -w
net.inet.ip.forwarding=1` is only needed to route between other networks).

If you want to automate the privileged step, a narrowly scoped `sudoers`
entry for the exact `ifconfig`/`route` commands (or a LaunchDaemon) is an
operator choice; it is explicitly not a dependency of the core or the
Freeside LaunchAgent.

Remote clients then use `http://10.77.0.1:8080/v1` (example) as their API base
URL.

## 5. Manage peers

Create a peer and show its QR code in the macOS app (**WireGuard** tab), or
on the CLI:

```sh
freeside wireguard peer add iphone --note "Beispielgerät"
freeside wireguard peer qr iphone
freeside wireguard peer list
```

After peers are added, rotated or removed with the CLI or API, apply the
updated server configuration to the running interface:

```sh
wg setconf utun7 <(freeside wireguard server-config)
```

Rotating or deleting a peer removes the old public key from the generated
server configuration; the old client profile stops working once the new
configuration is applied.

## 6. Read-only status and diagnostics

```sh
freeside wireguard status          # human-readable
freeside wireguard status --json   # same shape as GET /wireguard/status
freeside doctor                    # probes wg, wireguard-go, ports, Splash
curl http://127.0.0.1:8000/wireguard/status
```

`/wireguard/status` runs `wg show all dump` outside the async runtime and
never exposes private keys or preshared keys. If `wg` or the interface is
unavailable it returns `"status": "unavailable"` with an error message
instead of failing. No write operation is ever performed by the status path.
