# Installation and Operation

Companion to [ADR 0003](adr/0003-installation-and-service-account.md).
This file holds the practical steps: what gets installed where, how models
are managed, and what the operator has to know.

## 1. What is installed, and where

```
~/Library/Application Support/Freeside/
├── freeside                       # the Rust core (installed copy)
├── runtime/
│   └── splash/
│       └── <version>/             # versioned payload
│           ├── python/            # venv: huggingface_hub, httpx, …
│           ├── engine/            # Metal binary + metallib
│           ├── server/            # server package
│           ├── install/           # launcher and helpers
│           ├── release.json       # { version, commit, clean }
│           └── THIRD_PARTY_NOTICES
└── config.json → ~/.config/freeside/config.json

~/Library/Application Support/Splash/   # Splash's own store (metadata)
│   ├── models/                        # selections + resolved + metadata
│   ├── pin-owners/                    # which selection pins which blob
│   ├── runtime/                       # serve records and locks
│   └── thinking.key

~/.cache/huggingface/hub/           # the weights (size depends on installed models)

~/.config/freeside/config.json      # configuration (0600)
~/.local/state/freeside/            # state.json, stats.jsonl, ddns.json, wireguard.json (0600)
~/Library/Logs/Freeside/            # JSON Lines logs
~/Library/LaunchAgents/dev.freeside.plist
```

**Two separate places hold model data.** The core presents them as one
inventory:

| Location | Content | Managed by |
| --- | --- | --- |
| `Splash/models` | model store (symlink tree, metadata) | Splash (shared across payload versions) |
| `~/.cache/huggingface/hub` | the actual GGUF weights | HuggingFace cache |

The bundled payload is started with `PYTHONPATH` only, **not**
`SPLASH_DATA_DIR`: Splash keeps its `runtime/` and `pin-owners/` in
Application Support anyway, and setting the variable would point it at a
fresh empty store and hide the existing models.

## 2. Installation (no sudo, no Homebrew)

The macOS app is distributed as an Installer package, `Freeside-<version>.pkg`.
It is built from the assembled `Freeside.app` (which bundles the core and the
Splash payload, version pinned in `splash-payload.version`):

```sh
cd app
./scripts/make-bundle.sh "$(sed -n 's/^version = "\(.*\)"/\1/p' ../Cargo.toml | head -1)"
./scripts/make-pkg.sh      # unsigned build/Freeside-<version>.pkg
```

Double-clicking the package opens the native macOS installer wizard
(Welcome → Install → Summary). It installs `Freeside.app` to `/Applications`
and asks for an administrator password for that copy. DMG drag & drop is not
used; a DMG cannot run an installer wizard by itself.

After launching Freeside, the app sets up the local server for the logged-in
user (the app runs these steps from its **Lokaler Server** panel):

1. Copy the core to `~/Library/Application Support/Freeside/freeside`.
2. Install/update the bundled payload to
   `~/Library/Application Support/Freeside/runtime/splash/<version>/`
   (the app runs `freeside deps update` with `FREESIDE_SPLASH_PAYLOAD`).
3. Write `~/.config/freeside/config.json` from the bundled template,
   mode `0600`.
4. Generate the LaunchAgent plist and register it:
   `freeside service install`, then
   `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.freeside.plist`.
5. Start.

`serve` also holds a single-instance lock in the state directory
(`freeside.lock`), so a second core started with the same configuration exits
with a clear error instead of touching the running instance or Splash.

The core then manages the payload itself:

```
freeside deps list                    # Splash version/source + model inventory
freeside deps doctor                  # exit 1 when Splash is missing/unsupported
freeside deps splash-dir              # payload directory and installed versions
freeside deps install [ARCHIVE]       # unpack a payload (or the bundled splash-payload.tar.gz)
freeside deps update [ARCHIVE]        # install a new version, then remove old ones
freeside deps remove VERSION          # remove a payload, keep the data dir
freeside deps models                  # local models with sizes
freeside deps models remove ID        # remove selection first, then unpinned cache blobs
```

`deps list` reports the Splash version and where it came from
(bundled, system, configured path), plus the model inventory and its size.

### Splash version compatibility

`src/splash_output.rs` parses Splash's human-readable output as a fallback
behind structured signals. That parsing is version-dependent. The core
therefore keeps the payload version and the adapter in step:

- the payload's `release.json` gives `{ version, commit, clean }`;
- the fixtures in `tests/fixtures/splash_output/` declare which output
  shapes are covered (`v1-current.json`, `v0-legacy.json`,
  `v2-json-events.json`);
- `doctor` reports a payload version whose shapes are not covered as
  incompatible (`splash-version`), and `deps install` warns about it.

## 3. Model management

### Where the data actually is

The model store holds symlinks, not weights:

```
Splash/models/
├── .selections/components-<sha>  → ../.resolved/<sha>
├── meta-models/<name>             → ../.resolved/<sha>
├── unsloth/<name>                 → ../.resolved/<sha>
├── .resolved/<sha>/               # config.json, model.json, target/, tokenizer/, …
└── .metadata/<sha>/               # config.json
```

The weights are blobs in `~/.cache/huggingface/hub/models--<org>--<name>/`
(`blobs/`, `snapshots/`, `refs/`). `Splash/pin-owners/<sha>` records which
selection pins which cache entry, together with the volume UUID the pin
belongs to.

### Operations

```
freeside deps models                     # id, size, available (inventory)
freeside deps models remove <id>         # delete selection + unpinned cache blobs
```

Deletion removes the selection link in the store first, then its
`pin-owners` record and `refs/splash/<owner>` cache references. A snapshot
and its cache blobs are deleted only when no other selection still pins
them; shared blobs stay while another snapshot references them. The resolved
assembly is removed once no selection links it. A model held by a running
Splash server is refused — stop the server first. The core never removes a
cache entry it cannot attribute to a known model id, and never touches
another user's cache.

`deps update` installs the new payload archive, verifies that launcher,
engine and interpreter are complete, and only then removes the older
versions. A failed or incomplete update leaves the existing payloads in
place.

### Model sizes in the inventory

`~/.cache/huggingface/hub` holds the local weights. The inventory maps a
store selection (`unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL`) to its cache
repository (`models--unsloth--Qwen4-35B-A3B-GGUF`, dropping the
quantization suffix) and sums the files in its snapshot directories, so the
reported size for a model matches `du`.

## 4. Service account: logged-in user, not a separate account

The server runs as the **logged-in user**, as a LaunchAgent in the
`gui/<uid>` domain.

### Why

The decisive reason is the model data. The weights live in
`~/.cache/huggingface` — **per user**, and not relocatable by the core
(Splash's `SPLASH_DATA_DIR` moves only its data directory, not the cache).
A separate system account would have an empty HuggingFace cache and its own
empty `~/Library/Application Support/Splash`, so the model weights would
have to be downloaded a second time.

Secondary reasons: the LaunchAgent path is already implemented and tested
(`service install|start|stop|restart|status|uninstall`), the app already
drives it, and the config/state/log paths are already defined per user. A
LaunchDaemon in `/Library/LaunchDaemons` would additionally require root to
install, a separate keychain story, and a second IPC surface for the app.

### Trade-offs

- **The server does not start before login.** For a headless Mac, enable
  auto-login for the operator account. Documented as a prerequisite, not a
  hidden failure.
- **The server runs with the user's privileges**, so it also runs as that
  user on the LAN. The existing trust zones compensate: the WireGuard
  listener admits only allowlisted source addresses, the local listener
  binds to `127.0.0.1`, control writes require `X-Freeside-Action`.

### When a dedicated account becomes necessary

A separate account is the right answer when the server must

- run **without any logged-in user**, or
- be **isolated from the operator's home directory** — e.g. because models
  are loaded from user-supplied paths, or the deployment grows beyond one
  trusted operator.

The supported configuration in that case:

```
/Library/LaunchDaemons/dev.freeside.plist   # UserName = freeside
```

- a dedicated, non-login system account,
- the payload, model store and HF cache under that account's home,
- `SPLASH_DATA_DIR` in the daemon's `EnvironmentVariables`,
- root required to install the plist.

It is documented but not the default, because of the duplicate download
consequence.

## 5. Operator checklist

- [ ] Operator account logged in (or auto-login enabled) for the server to run.
- [ ] The server host has a stable network address if clients connect
      from outside the local network.
- [ ] Firewall: allow the core binary; the WireGuard listener expects
      allowlisted sources only.
- [ ] Models present locally, or a download started from the status page.
- [ ] `freeside deps doctor` clean — Splash version compatible with the
      output adapter.
- [ ] Config file mode `0600`, secrets not in the config where avoidable
      (`splash.apiKey`, `ddns.token` accept environment overrides).

## 6. Current limitations

- The launchd plist is written as a string template in `src/main.rs`; a
  dedicated-account variant is not implemented.
- The `wg` helper is not bundled.
