#!/bin/sh
# Assemble a local, unsigned Freeside.app from a release SwiftPM build.
# Requires Xcode (SwiftUI macro plugins are not in CommandLineTools).
# Signing/notarization is a later phase (see app/README.md).
#
# Usage: make-bundle.sh [VERSION] [SPLASH_PAYLOAD_ARCHIVE]
# Without VERSION the version is read from ../Cargo.toml. Without a payload
# archive, target/release/splash-payload.tar.gz is used if present, otherwise
# the pinned Splash payload is downloaded (see ../splash-payload.version).
set -eu
cd "$(dirname "$0")/.."

VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' ../Cargo.toml | head -1)}"
PAYLOAD="${2:-${SPLASH_PAYLOAD_ARCHIVE:-}}"

[ -n "$VERSION" ] || {
    printf 'make-bundle: could not determine version\n' >&2
    exit 1
}
APP_DIR="build/Freeside.app"
tmp_payload_dir=""

cleanup() {
    if [ -n "$tmp_payload_dir" ]; then
        rm -rf "$tmp_payload_dir"
    fi
}
trap cleanup EXIT HUP INT TERM

if [ -z "$PAYLOAD" ] && [ -f ../target/release/splash-payload.tar.gz ]; then
    PAYLOAD=../target/release/splash-payload.tar.gz
fi
if [ -z "$PAYLOAD" ]; then
    tmp_payload_dir=$(mktemp -d "${TMPDIR:-/tmp}/freeside-app-payload.XXXXXX")
    ../scripts/fetch-splash-payload.sh "$tmp_payload_dir"
    PAYLOAD="$tmp_payload_dir/splash-payload.tar.gz"
fi
if [ ! -f "$PAYLOAD" ]; then
    printf 'make-bundle: payload archive not found: %s\n' "$PAYLOAD" >&2
    exit 1
fi

swift build -c release --product Freeside
cargo build --release --manifest-path ../Cargo.toml

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp ".build/release/Freeside" "$APP_DIR/Contents/MacOS/Freeside"
# Embedded server binary (installed by the app's first-run setup), the
# config template it is seeded from, and the bundled Splash payload.
cp ../target/release/freeside "$APP_DIR/Contents/Resources/freeside"
cp ../config.example.json "$APP_DIR/Contents/Resources/config.example.json"
cp "$PAYLOAD" "$APP_DIR/Contents/Resources/splash-payload.tar.gz"
# Bundled WireGuard tools (no PATH/Homebrew fallback at runtime).
mkdir -p "$APP_DIR/Contents/Resources/tools"
cp Resources/Tools/wireguard-go "$APP_DIR/Contents/Resources/tools/wireguard-go"
cp Resources/Tools/wg "$APP_DIR/Contents/Resources/tools/wg"
cp Resources/Tools/LICENSE.wireguard-go "$APP_DIR/Contents/Resources/tools/LICENSE.wireguard-go"
cp Resources/Tools/LICENSE.wireguard-tools "$APP_DIR/Contents/Resources/tools/LICENSE.wireguard-tools"
cp Resources/Tools/VERSIONS "$APP_DIR/Contents/Resources/tools/VERSIONS"
chmod 755 "$APP_DIR/Contents/Resources/tools/wireguard-go" "$APP_DIR/Contents/Resources/tools/wg"
# App icon (regenerate with scripts/make-icon.sh from ../app-icon.svg).
cp Resources/Freeside.icns "$APP_DIR/Contents/Resources/Freeside.icns"
sed -e "s/\$(MARKETING_VERSION)/$VERSION/" \
    -e "s/\$(CURRENT_PROJECT_VERSION)/$VERSION/" \
    -e "s/\$(DEVELOPMENT_LANGUAGE)/en/" \
    Resources/Info.plist > "$APP_DIR/Contents/Info.plist"
plutil -lint "$APP_DIR/Contents/Info.plist"
echo "Built $APP_DIR (version $VERSION, unsigned, with Splash payload)"
