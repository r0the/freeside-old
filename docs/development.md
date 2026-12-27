# Development

## Requirements

- Rust (edition 2024) to build
- `splash` in `PATH` or configured binary — the app bundle and release archives
  include a Splash payload, so no system-wide install is needed (see
  [installation.md](installation.md))
- optional: WireGuard interface (e.g. `10.77.0.1/24`)
- a logged-in user session: the server runs as a LaunchAgent (see
  [ADR 0003](adr/0003-installation-and-service-account.md))

## Build and run

Run the following commands from the repository root:

```sh
cargo build --release
mkdir -p "$HOME/Library/Application Support/Freeside"
cp config.example.json "$HOME/Library/Application Support/Freeside/config.json"
chmod 600 "$HOME/Library/Application Support/Freeside/config.json"
# edit config.json (models, ports, optional WireGuard)
./target/release/freeside --config "$HOME/Library/Application Support/Freeside/config.json" serve
```

Local clients keep using `http://127.0.0.1:8000/v1`:

```sh
curl http://127.0.0.1:8000/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "Qwen4-35B-A3B",
    "messages": [{"role": "user", "content": "Hello"}]
  }'
```

See [configuration.md](configuration.md) for all settings.

## Tests

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The integration tests start the binary against the Rust test double
`src/bin/fake_splash.rs` (no Node.js dependency) and cover model resolution,
alias rewriting, streaming, model switching, drain, failure and crash cases,
availability checks, download cancellation, header sanitization, body limits,
and the WireGuard allowlist.

Versioning and release checks are described in [versioning.md](versioning.md).
