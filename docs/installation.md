# Installation and Operation

This guide describes what Freeside installs, how to install it, how models
are managed, and what to observe when running the server.

## 1. What is installed, and where

```
~/Library/Application Support/Freeside/
├── freeside                       # the Rust core (installed copy)
├── config.json                    # configuration (0600)
├── state.json                     # PID/model of the running instance (0600)
├── stats.jsonl                    # request statistics (0600)
├── ddns.json                      # last reported DDNS IP (0600)
├── wireguard.json                 # WireGuard server/peer keys (0600)
├── wireguard-peers.json           # server-managed WireGuard peer metadata (0600)
├── freeside.lock                  # single-instance lock
├── .config.json.lock              # advisory lock for app config edits
├── tools/                         # bundled wg + wireguard-go, licenses, VERSIONS
└── runtime/
│   └── splash/
│       └── <version>/             # versioned payload
│           ├── python/            # Python environment for Splash
│           ├── engine/            # Metal binary + metallib
│           ├── server/            # server package
│           ├── install/           # launcher and helpers
│           ├── release.json       # version information
│           └── THIRD_PARTY_NOTICES

~/Library/Application Support/Splash/   # Splash's own store (metadata)
│   ├── models/                        # selections + resolved + metadata
│   ├── pin-owners/                    # which selection pins which cache blob
│   ├── runtime/                       # serve records and locks
│   └── thinking.key

~/.cache/huggingface/hub/           # the model weights (size depends on installed models)

~/Library/Logs/Freeside/            # JSON Lines logs
~/Library/LaunchAgents/dev.freeside.plist
```

**Two separate places hold model data.** Freeside presents them as one
inventory:

| Location | Content | Managed by |
| --- | --- | --- |
| `Splash/models` | model store (symlink tree, metadata) | Splash (shared across payload versions) |
| `~/.cache/huggingface/hub` | the actual GGUF weights | HuggingFace cache |

## 2. Installation

The macOS app is distributed as an Installer package,
`Freeside-<version>.pkg`. Double-clicking the package opens the native
macOS installer wizard (Welcome → Install → Summary). It installs
`Freeside.app` to `/Applications` and asks for an administrator password
for that copy.

After launching Freeside, open the **Server** view in the sidebar. The
**Server-Management** section installs and controls the local server; the
**Doctor** panel below it shows the payload version and all required checks.
Installing and starting the local server are separate steps:

**Installieren** (or **Aktualisieren** when a newer server version is
available) prepares the local server for the logged-in user:

1. Copy the core to `~/Library/Application Support/Freeside/freeside` and
   the bundled WireGuard tools to `~/Library/Application Support/Freeside/tools/`.
2. Install or update the bundled Splash payload to
   `~/Library/Application Support/Freeside/runtime/splash/<version>/`.
3. Write `~/Library/Application Support/Freeside/config.json` from the
   bundled template, mode `0600`.
4. Generate the LaunchAgent plist (`freeside service install`). This step
   only writes the plist and does not load or start the agent.

**Starten** loads the LaunchAgent if needed (`launchctl bootstrap`) and starts
the server (`freeside service start`). **Stoppen** and **Neustart** control the
running agent. If the server is already running during an installation or
update, the app restarts it so the new version is used; if it is stopped,
installation leaves it stopped until **Starten** is clicked.

The server also holds a single-instance lock in the state directory
(`freeside.lock`), so a second instance started with the same configuration
exits with a clear error instead of interfering with the running instance.

The core then manages the bundled Splash payload and models itself:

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

`deps list` reports the bundled Splash payload version (the only supported
source) plus the model inventory and its size.

`freeside deps doctor` reports a missing Splash payload or a version older
than 1.9 as unsupported, and `freeside deps update` warns before installing
such a payload. Versions 1.9 and newer are accepted by the minimum-version
check; the output fixtures in `tests/fixtures/splash_output/` are adapter
tests, not a per-version allowlist.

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
freeside deps models remove <id>         # delete selection + unpinned cache blobs (asks first; --yes for scripts)

freeside models list                     # catalog (models.json) with stable keys
freeside models presets                  # curated model presets
freeside models add-preset <preset> [--name …] [--alias …] [--default]
freeside models add <id> [--name …] [--alias …] [--temperature …] [--top-p …] [--top-k …] [--lora-id …] [--lora-revision …] [--lora-path …] [--default]
# Legacy only: [--arg …] [--env K=V]; new API clients must use typed fields.
freeside models rename <model> [--name …] [--alias …] [--clear-aliases]
freeside models default <model>
freeside models remove <model> [--new-default …]   # catalog entry only; weights stay
freeside models delete-weights <key> [--yes]       # explicitly confirmed weight deletion
```

Catalog removal and weight deletion are separate steps: removing a model from
`models.json` leaves a tombstone and keeps its weights; `delete-weights`
requires a previously removed entry and an explicit confirmation (interactive
prompt or `--yes`). Deletion removes the selection link in the store first,
then its `pin-owners` record and `refs/splash/<owner>` cache references. A snapshot
and its cache blobs are deleted only when no other selection still pins
them; shared blobs stay while another snapshot references them. The resolved
assembly is removed once no selection links it. A model held by a running
Splash server is refused — stop the server first. Freeside never removes a
cache entry it cannot attribute to a known model id, and never touches
another user's cache.

`deps update` installs the new payload archive, verifies that launcher,
engine and interpreter are complete, and only then removes the older
versions. A failed or incomplete update leaves the existing payloads in
place.

### Stable model keys

Every catalog model has a stable `key` generated on add. It survives renames,
is never reused after deletion (tombstones stay in `models.json`), is passed to
Splash as `--served-model-name`, and is emitted as `modelKey` in logs, model
start history and statistics records so old entries stay attributable after a
rename or removal.

### Model sizes in the inventory

`~/.cache/huggingface/hub` holds the local weights. The inventory resolves the
selection's `model.json` assembly and uses its `sources`/`files` entries to find
the exact repositories, revisions and files required by that selection. Size
and availability are calculated only for those concrete snapshots; shared
blobs are counted once per selection. Other snapshots in the same Hugging Face
repository do not inflate the result. Missing or unreadable assembly metadata
is reported as unavailable with an unknown size rather than guessed.

## 4. Running the server

The server runs as the **logged-in user**, as a LaunchAgent in the
`gui/<uid>` domain. It therefore starts after login; for a headless Mac,
enable auto-login for the operator account.

The local listener always binds to `127.0.0.1` (loopback); `listen.host` is
not configurable. Remote clients connect through the optional WireGuard
listener instead.

### Manual LaunchAgent setup

```sh
cargo build --release
mkdir -p "$HOME/Library/Application Support/Freeside"
cp config.example.json "$HOME/Library/Application Support/Freeside/config.json"
chmod 600 "$HOME/Library/Application Support/Freeside/config.json"
./target/release/freeside --config "$HOME/Library/Application Support/Freeside/config.json" service install
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.freeside.plist
```

Stop/remove: `launchctl bootout gui/$(id -u)/dev.freeside` (the plist can be
deleted afterwards). `service install` only writes the plist and does not
start anything automatically.

Running the server under a dedicated system account is a documented manual
escape hatch, not an implemented or supported mode. It is not automated by the
app or by `freeside service`, and it is not covered by the standard setup.

## 5. Operator checklist

- [ ] Operator account logged in (or auto-login enabled) for the server to run.
- [ ] The server host has a stable network address if clients connect
      from outside the local network.
- [ ] Firewall: allow the core binary; the WireGuard listener expects
      allowlisted sources only.
- [ ] Models present locally, or a download started from the status page.
- [ ] `freeside deps doctor` clean.
- [ ] Config file mode `0600`, secrets not in the config where avoidable
      (`ddns.token` accepts an environment override; the internal Splash API
      key is generated automatically and cannot be configured).

## 6. Known limitations

- The server does not start before a user logs in on the Mac.
- A dedicated-account setup with a LaunchDaemon is a documented manual escape
  hatch only, not an implemented or automated mode; it is not automated by the
  app or by `freeside service` and not covered by the standard tests.
