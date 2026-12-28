# ADR 0007: Single WireGuard Interface and Client Mode in the macOS App

- Status: accepted
- Date: 2026-12-28
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md),
  [0005-app-distribution-and-sandbox](0005-app-distribution-and-sandbox.md),
  [0006-configuration-ownership-and-reload](0006-configuration-ownership-and-reload.md),
  [tunnel-profile.md](../tunnel-profile.md)

## Context

Freeside's core generates WireGuard peer profiles and its root helper runs
the server tunnel. Remote server profiles in the macOS app only stored a
base URL, so reaching a remote Freeside server over WireGuard required manual
WireGuard setup outside the app.

## Decision

The macOS app manages exactly **one** WireGuard interface per machine with
an explicit role in **Remote-Zugang**: `Aus`, `Server` or `Client`.

- **Server** is the existing remote-access mode: local WireGuard listener,
  peer management (create clients), and server tunnel.
- **Client** imports one peer's canonical `freeside-tunnel` v1 JSON exported
  by the remote server (for example copied from Remote-Zugang). The profile
  includes the peer private key and optional preshared key; it is stored in
  the Keychain, while `profiles.json` keeps only non-secret summary data
  (endpoint, peer address, AllowedIPs, API base URL). The API base URL is
  derived from `api.statusUrl`.
- In client mode the local server has `wireguard.enabled = false`, offers no
  WireGuard listener and no peer management.
- Multiple WireGuard remote profiles may be stored, but only one is selected
  in client mode. Role switches and client profile changes are explicit in
  Remote-Zugang; adding a provider never switches the role.
- The privileged helper keeps a single active tunnel and one `0600` desired
  state with `mode: server | client` (legacy states without `mode` are
  server). Server stops are scoped so a local server reload cannot stop a
  client tunnel; cross-role applies are rejected until the active role is
  stopped.
- Client tunnels use `wireguard-go` on a free `utunN`, set the peer address
  (`/32`) and MTU with `ifconfig`, apply the peer configuration with
  `wg setconf`, and route `server.allowedIps` through the interface. Route
  conflicts are reported instead of silently replacing an existing route.
- The app passes the profile JSON to the helper bridge via stdin, never as
  command-line arguments or logs.

## Consequences

### Positive

- One role and one tunnel per machine keeps the helper model simple and
  prevents conflicting server/client routes.
- Remote Freeside servers are reachable over WireGuard from the app without
  a separate manual WireGuard configuration.

### Negative

- A machine cannot simultaneously serve its own WireGuard clients and be a
  client of another Freeside server.
- The macOS app keeps using the privileged helper outside the App Sandbox
  (see ADR 0005).
- Client mode does not implement DNS settings from tunnel profiles.

### Neutral / later

- Replacing a rotated peer profile or importing QR codes can be added later
  without changing the stored profile model.
