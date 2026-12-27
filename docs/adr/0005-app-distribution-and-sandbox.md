# ADR 0005: App Distribution and Sandbox

- Status: accepted
- Date: 2026-12-27
- Related: [0002-remote-access-architecture](0002-remote-access-architecture.md),
  [0003-installation-and-service-account](0003-installation-and-service-account.md),
  [0004-local-user-vs-service-user](0004-local-user-vs-service-user.md)

## Context

The macOS app is currently built locally without signing and packaged as a
`.pkg` that installs `Freeside.app` to `/Applications`. Signing,
notarization and Sparkle auto-update are separate follow-up work and require
a Developer ID certificate.

Distribution through the Mac App Store would require the app to be
sandboxed. The current installation and service model relies on
capabilities that the App Sandbox does not allow:

- The app drives `freeside service install|start|stop|restart|status|uninstall`
  and thereby manages a LaunchAgent in `~/Library/LaunchAgents`
  (`dev.freeside.plist`) via `launchctl` in the user's GUI domain
  ([ADR 0004](0004-local-user-vs-service-user.md)).
- Enabling Remote-Zugang installs a root WireGuard helper and bundled tools
  to `/Library/PrivilegedHelperTools` and a LaunchDaemon to
  `/Library/LaunchDaemons` through a one-time administrator prompt
  (`osascript`), started from the app ([ADR 0002](0002-remote-access-architecture.md)).
- The app executes the bundled `freeside` server binary and Splash payload
  as background processes. The server reads and writes per-user paths
  (`~/Library/Application Support/Freeside`, `~/Library/Application Support/Splash`,
  `~/.cache/huggingface`) and serves local and WireGuard listeners
  ([ADR 0003](0003-installation-and-service-account.md)).
- The app itself talks to the server over loopback and, for runtime
  configuration changes, uses the server API rather than editing
  `config.json` directly.

## Decision

### Mac App Store and sandbox are deferred

App Store distribution with App Sandbox is deferred. If it becomes a goal,
this decision must be revisited. App Store distribution and App Sandbox
would need alternatives for the parts above, at minimum:

- service control without writing `~/Library/LaunchAgents` or arbitrary
  `launchctl` calls, for example `SMAppService` or a login item;
- a sandbox-compatible replacement for the root WireGuard helper and the
  `osascript` admin install, or a server/helper installed separately outside
  the App Store;
- sandbox-accessible config, state and model paths (app container or
  security-scoped bookmarks) and a way to run Splash without unrestricted
  access to the user's home directory;
- review of bundled third-party tools and a background server process.

If the App Store becomes a goal, a new ADR should record the concrete
architecture, including whether the app is distributed alone or together
with a separate server installer.

### Existing installation and service control remain unchanged

The current installation model remains the supported one: LaunchAgent in
the logged-in user's domain, root WireGuard helper installed with a one-time
administrator prompt, per-user config, state and model paths as described in
ADR 0003 and ADR 0004. `freeside service` manages the LaunchAgent, the app
invokes it, and remote access uses the admin-installed root helper as
documented. Config changes at runtime continue to go through the API.

## Consequences

### Positive

- The existing LaunchAgent, root helper, bundled Splash and per-user path
  model keep working without redesign.
- A future App Store decision is not blocked by an irreversible commitment.

### Negative

- The app cannot be offered in the Mac App Store while this decision stands.

### Neutral / later

- Mac App Store distribution remains a possible later option. It would
  require a dedicated architecture and likely a separate server/helper
  installation path.
