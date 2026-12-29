# Tunnel Profile Format (`freeside-tunnel` v1)

- Status: stable v1 (2026-12-27)
- Related: [ADR 0002](adr/0002-remote-access-architecture.md),
  [docs/wireguard-server.md](wireguard-server.md)

`freeside-tunnel` v1 is the contract between the Freeside core and tunnel
clients. The core is the single source of truth for peers, keys, addresses,
routes and keepalive settings; clients only apply a generated profile and
never hand-write `AllowedIPs` or `PersistentKeepalive`.

The implementation lives in `src/tunnel.rs`. All keys are generated with
`x25519-dalek` (RustCrypto), encoded as standard padded base64 and are
exactly 32 bytes.

## 1. Canonical JSON

```jsonc
{
  "format": "freeside-tunnel",
  "version": 1,
  "server": {
    "publicKey": "…",          // base64, 32 bytes (X25519 public key)
    "endpoint": "freeside.example.com:51820",
    "presharedKey": "…",       // optional, base64 32 bytes; omitted without PSK
    "allowedIps": ["10.77.0.0/24"]
  },
  "peer": {
    "privateKey": "…",         // base64, 32 bytes, clamped X25519 private key
    "address": "10.77.0.5/32",
    "dns": null,               // optional string
    "mtu": 1420,
    "keepalive": 25            // PersistentKeepalive in seconds
  },
  "api": {
    "baseUrl": "http://10.77.0.1:8080/v1",
    "statusUrl": "http://10.77.0.1:8080/status"
  }
}
```

| Field | Meaning |
| --- | --- |
| `format` / `version` | Always `"freeside-tunnel"` / `1`. Unknown formats/versions are rejected. |
| `server.publicKey` | Server X25519 public key. |
| `server.endpoint` | Public/DDNS `host:port` of the server's WireGuard UDP listener (`wireguard.endpoint`, falling back to `ddns.domain` + `wireguard.listenPort`). |
| `server.presharedKey` | Per-peer preshared key when enabled (`wireguard.presharedKey`, default `true`). |
| `server.allowedIps` | Networks routed through the tunnel: the server subnet (`10.77.0.0/24`). |
| `peer.privateKey` | The peer's own private key, generated at enrolment/rotation. |
| `peer.address` | The peer's single `/32` address inside the server subnet. |
| `peer.dns` | Reserved optional DNS value; currently `null`. |
| `peer.mtu` | Client MTU (`1420`). |
| `peer.keepalive` | Client `PersistentKeepalive` (`25`). |
| `api.baseUrl` / `api.statusUrl` | Freeside API/status reachable through the tunnel (`http://<serverAddressIp>:<wireguard.port>`). |

The profile JSON is decoded strictly (`deny_unknown_fields`) and validated
(`TunnelProfile::validate`): format/version, key lengths, endpoint shape,
non-empty IPv4 CIDRs and `http(s)` API URLs.

## 2. Conversions

### `.conf` (official WireGuard apps, Windows client)

`TunnelProfile::to_wireguard_conf()` renders standard `wg-quick` text:

```ini
[Interface]
PrivateKey = …
Address = 10.77.0.5/32
MTU = 1420

[Peer]
PublicKey = …
PresharedKey = …
Endpoint = freeside.example.com:51820
AllowedIPs = 10.77.0.0/24
PersistentKeepalive = 25
```

`DNS` is only emitted when `peer.dns` is non-empty. This `.conf` text is what
the official WireGuard apps import (file or QR). The Windows client is
expected to call `wireguard.exe /installtunnel <name>` with this configuration.

### Network Extension (`NETunnelProviderProtocol`)

`TunnelProfile::to_provider_configuration()` returns an object for own
macOS/iOS Network Extension clients:

```jsonc
{
  "WgQuickConfig": "<the .conf text>",
  "freesideTunnel": { /* the canonical profile */ }
}
```

WireGuardKit reads `WgQuickConfig`; `freesideTunnel` is available for
application logic. This target is optional and requires the Apple Network
Extension entitlement (see ADR 0002).

### QR payload

The QR payload is the `.conf` text, **not** the JSON profile. A QR code
therefore opens directly in the official WireGuard app.

```sh
freeside wireguard peer qr iphone                          # terminal QR (UTF-8 blocks)
freeside wireguard peer qr iphone --output iphone-qr.png   # PNG, mode 0600
```

`POST /v1/proxy/wireguard/peers/{name}/qr` returns the QR code as `image/png`
(512 px minimum, black/white, quiet zone). Because both the QR code and the
`.conf` contain the peer's private key, treat them as secrets.

## 3. Key lifecycle and storage

| Secret | Stored where | Exposed by |
| --- | --- | --- |
| Server private key | State file `~/Library/Application Support/Freeside/wireguard.json`, mode `0600` | `freeside wireguard server-config` only |
| Peer private keys | Same state file, mode `0600` | Create/rotate response (`profile.peer.privateKey`), `.conf`, QR code |
| Peer preshared keys | `wireguard-peers.json` (`peers[].presharedKey`), mode `0600` | Server config generation; never in peer listings/status |
| Peer public keys | `wireguard-peers.json` (`peers[].publicKey`) | Peer listing, server config, status |

The core never puts private keys in `config.json`, logs, peer listings
(`GET /v1/proxy/wireguard/peers`), `GET /wireguard/status` or `/status`.
A peer listing exposes only `presharedKeySet`/`hasStoredPrivateKey` booleans.
The peer's private key is returned to the client only at enrolment and
rotation (and when explicitly requesting that peer's `.conf`/QR code).

If someone manually adds a peer to `config.json` with only a `publicKey`, the
core cannot show a QR code for it (`409 peer_key_unavailable`); rotating the
peer generates a new key pair and stores the private key.

## 4. Server-side peer rules

Peers are stored in the server-managed file `wireguard-peers.json` next to
the state files (mode `0600`), not in `config.json`:

```json
{
  "peers": [
    {
      "name": "iphone",
      "publicKey": "…",
      "allowedIps": ["10.77.0.5/32"],
      "presharedKey": "…",
      "createdAt": "2026-12-27T10:00:00Z",
      "note": "Beispielgerät"
    }
  ]
}
```

Legacy `wireguard.peers[]` in `config.json` is migrated once at startup into
`wireguard-peers.json` and ignored afterwards; the server never rewrites
`config.json`. Managed peers are validated together with the operator config
(`freeside config validate`).

Validation enforced at startup and on API updates:

- `name`: 1–64 characters from `A-Z a-z 0-9 - _ .`, unique.
- `publicKey`: required, valid base64 32-byte key, unique.
- `allowedIps`: exactly one IPv4 `/32` address, inside the
  `wireguard.serverAddress` subnet, not the server's own address and not
  used by another peer. The server never routes a peer's whole subnet.
- `presharedKey`: optional valid 32-byte base64 key.
- New peers allocate the first free host address in the subnet (`.2`,
  `.3`, …).

`freeside wireguard server-config` renders the server's `wg setconf`
configuration with `[Interface] PrivateKey/ListenPort` and one `[Peer]` per
configured peer (with `AllowedIPs` set to the peer's `/32` and the preshared
key when present). See [docs/wireguard-server.md](wireguard-server.md).

## 5. API and CLI

All write endpoints require `X-Freeside-Action`; enrolment endpoints (create,
QR, rotate) are rejected on the WireGuard listener and only work on the local
listener.

| Method and path | Action header | Behavior |
| --- | --- | --- |
| `GET /wireguard/status` | – | Read-only `wg show all dump` status merged with configured peers (no secrets). Degrades with `"status":"unavailable"` when `wg` or the interface is unavailable. |
| `GET /v1/proxy/wireguard/peers` | – | Configured peers, endpoint; no private/preshared keys. |
| `POST /v1/proxy/wireguard/peers` | `wireguard-peer-create` | Body `{"name":"…","note":"…","presharedKey":true}`; creates keys/address, persists `wireguard-peers.json`/`wireguard.json`, returns `201` with `{peer, profile, conf}`. |
| `POST /v1/proxy/wireguard/peers/{name}/profile` | `wireguard-peer-profile` | Returns the peer's canonical `freeside-tunnel` v1 JSON profile (contains the private key; local listener only). |
| `POST /v1/proxy/wireguard/peers/{name}/qr` | `wireguard-peer-qr` | Returns the peer profile as `image/png` QR code. |
| `POST /v1/proxy/wireguard/peers/{name}/rotate` | `wireguard-peer-rotate` | Generates new private/public key (and new PSK when enabled), updates the managed peer/key files, returns `{peer, profile, conf}`. Old profile stops working. |
| `DELETE /v1/proxy/wireguard/peers/{name}` | `wireguard-peer-delete` | Removes the peer from the managed peer/key files (local listener only). |

CLI:

```sh
freeside wireguard status [--json]
freeside wireguard peer list
freeside wireguard peer add <name> [--note TEXT] [--psk|--no-psk]
freeside wireguard peer rotate <name>
freeside wireguard peer remove <name>
freeside wireguard peer conf <name>
freeside wireguard peer profile <name>
freeside wireguard peer qr <name> [--output FILE.png]
freeside wireguard server-config [--output FILE]
```

`peer add`, `rotate`, `conf` and `profile` print secret material (private
key); treat stdout and any written file as secret. The macOS app's
**Remote-Zugang** sidebar entry creates peers, shows the QR code, copies the
canonical profile JSON, rotates and deletes them.

## 7. macOS App: WireGuard Server or Client Mode (Single Interface)

The macOS app manages at most **one** WireGuard tunnel per machine. The
**Remote-Zugang** view selects the role explicitly: `Aus`, `Server` or
`Client`.

- **Server** uses the controls described in
  [wireguard-server.md](wireguard-server.md). It can create peers for new
  clients.
- **Client** imports a peer's canonical `freeside-tunnel` v1 JSON (for
  example copied from the server's Remote-Zugang view) when adding a remote
  provider in the app. The JSON is validated strictly and stored in the
  Keychain; only a non-secret summary (endpoint, peer address, AllowedIPs,
  API URL) is kept in `profiles.json`. The client mode starts `wireguard-go`
  with the peer address (`/32`), MTU, peer private key, server public key,
  optional PSK, endpoint, AllowedIPs routes and PersistentKeepalive through
  the privileged helper. Client routes must be non-overlapping /16-/32
  tunnel networks, must not use special address ranges, and must contain the
  peer address in at least one route. Cleanup deletes only routes that were
  successfully added and still owned by the tunnel interface.
- In client mode there is no local WireGuard listener and no peer
  management. The local Freeside server runs at most on loopback with
  `wireguard.enabled = false`.
- Multiple WireGuard remote profiles may be stored; only one is selected in
  client mode. Changing the mode or the selected client profile is explicit
  in Remote-Zugang and replaces/stops the previous tunnel. Adding a provider
  never switches the role.
- The helper persists one `0600` desired state (mode server or client),
  restores it on restart/reboot, and rejects cross-role applies until the
  active role is stopped. See
  [ADR 0007](adr/0007-single-wireguard-interface-and-client-mode.md).

## 6. Bootstrap

The preferred bootstrap is the QR code shown by the macOS app and scanned
with the official WireGuard app: no open endpoint, no TLS requirement on the
LAN, nothing to type on the client. `.conf` export is the fallback (and the
Windows route). Enrolment endpoints are never exposed on the WireGuard
listener.

## 8. Versioning

The format is versioned (`version: 1`). Additive optional fields may be
added within v1 only if old clients can ignore them; strict decoders reject
unknown fields. Breaking changes require `version: 2` and a migration in
clients. The JSON field names are camelCase; the Rust module validates the
format/version on decode.
