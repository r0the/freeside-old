# Runtime Dependencies

Freeside runs exactly one Splash instance, so Splash is a hard runtime
dependency. It is managed as a self-contained, versioned payload — the core
never invokes a package manager.

```
~/Library/Application Support/Freeside/runtime/splash/<version>/   # payload
~/Library/Application Support/Splash/models/                       # model store
~/.cache/huggingface/hub/                                          # model weights
```

| Command | Purpose |
| --- | --- |
| `freeside deps list` | Splash version/source and the local model inventory with sizes. |
| `freeside deps doctor` | Same, plus an error exit when Splash is missing or unsupported. |
| `freeside deps splash-dir` | Show the payload directory and installed versions. |
| `freeside deps install [ARCHIVE]` | Install a Splash payload from a `.tar.gz` (unpacked atomically, versioned by `release.json`); without an archive, the bundled `splash-payload.tar.gz` is used. |
| `freeside deps update [ARCHIVE]` | Install a new payload version, verify it, then remove the superseded versions (keeps them if the new payload is incomplete). |
| `freeside deps remove VERSION` | Remove an installed payload (the data directory is kept). |
| `freeside deps models` | List the local models and their sizes. |
| `freeside deps models remove ID` | Remove a model's store selection first, then only the cache snapshots/blobs no other selection pins (`pin-owners`). Asks for confirmation first (`--yes` for scripts); prefer `freeside models remove` + `delete-weights` for the catalog. |

The output adapter accepts Splash **1.9 and newer** (`major.minor >= 1.9`,
`src/runtime.rs::version_supported`). `doctor` and `deps doctor` report older
or unparseable versions as unsupported. This is a minimum-version gate, not a
per-version fixture check: the fixtures in `tests/fixtures/splash_output/` are
adapter regression tests, not a runtime compatibility allowlist. The model
store is Splash's standard
`~/Library/Application Support/Splash/models`; the weights stay in the
per-user HuggingFace cache; the inventory is read-only, model deletion is
explicit through `deps models remove`. The release artifacts and the app
bundle include `splash-payload.tar.gz` (version pinned in
`splash-payload.version`). A single-instance lock (`freeside.lock` in the
state directory) prevents a second core from managing the same Splash
instance. See [installation.md](installation.md) and
[splash-output.md](splash-output.md).
