#!/bin/sh
# Build an unsigned Installer package (.pkg) with the native macOS installer
# wizard from an assembled Freeside.app. Run scripts/make-bundle.sh first.
#
# Usage: make-pkg.sh [VERSION] [APP_PATH] [OUTPUT_PKG]
# Without VERSION the version is read from ../Cargo.toml.
set -eu
cd "$(dirname "$0")/.."

fail() {
    printf 'make-pkg: %s\n' "$*" >&2
    exit 1
}

VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' ../Cargo.toml | head -1)}"
APP="${2:-build/Freeside.app}"
OUTPUT="${3:-build/Freeside-$VERSION.pkg}"

[ -n "$VERSION" ] || fail "could not determine version"
[ -d "$APP" ] || fail "app bundle not found: $APP (run scripts/make-bundle.sh first)"
[ -f "$APP/Contents/Info.plist" ] || fail "app bundle has no Info.plist: $APP"
[ -f Resources/Installer/Distribution.xml.in ] || fail "missing Resources/Installer/Distribution.xml.in"
[ -f Resources/Installer/welcome.html ] || fail "missing Resources/Installer/welcome.html"
[ -f Resources/Installer/conclusion.html ] || fail "missing Resources/Installer/conclusion.html"

app_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' \
    "$APP/Contents/Info.plist")
[ "$app_version" = "$VERSION" ] ||
    fail "$APP is version $app_version, expected $VERSION"

stage=$(mktemp -d "${TMPDIR:-/tmp}/freeside-pkg.XXXXXX")
trap 'rm -rf "$stage"' EXIT HUP INT TERM

mkdir -p "$stage/root" "$stage/resources"
ditto "$APP" "$stage/root/Freeside.app"

pkgbuild \
    --root "$stage/root" \
    --identifier "dev.freeside.app" \
    --version "$VERSION" \
    --install-location "/Applications" \
    --ownership recommended \
    "$stage/Freeside-component.pkg"

sed "s/@VERSION@/$VERSION/g" Resources/Installer/Distribution.xml.in \
    > "$stage/Distribution.xml"
sed "s/@VERSION@/$VERSION/g" Resources/Installer/welcome.html \
    > "$stage/resources/welcome.html"
sed "s/@VERSION@/$VERSION/g" Resources/Installer/conclusion.html \
    > "$stage/resources/conclusion.html"

mkdir -p "$(dirname "$OUTPUT")"
rm -f "$OUTPUT"
productbuild \
    --distribution "$stage/Distribution.xml" \
    --resources "$stage/resources" \
    --package-path "$stage" \
    "$OUTPUT" >/dev/null

printf 'Built %s (version %s, unsigned)\n' "$OUTPUT" "$VERSION"
