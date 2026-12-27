#!/bin/sh
# Download the macOS arm64 Splash runtime payload for bundling into the app
# and release archives. Usage: fetch-splash-payload.sh OUT_DIR [VERSION]
# The version defaults to splash-payload.version at the repository root and
# can be overridden with SPLASH_PAYLOAD_VERSION.
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
out_dir=${1:?usage: fetch-splash-payload.sh OUT_DIR [VERSION]}
version=${2:-${SPLASH_PAYLOAD_VERSION:-$(cat "$repo_root/splash-payload.version")}}

asset="splash-${version}-arm64-macos26.tar.gz"
url="https://github.com/incoai/splash/releases/download/${version}/${asset}"
target="$out_dir/splash-payload.tar.gz"

mkdir -p "$out_dir"
tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/freeside-splash-payload.XXXXXX")
trap 'rm -rf "$tmp_dir"' EXIT HUP INT TERM

curl -fsSL "$url" -o "$tmp_dir/$asset"
curl -fsSL "$url.sha256" -o "$tmp_dir/$asset.sha256"

expected=$(awk 'NR == 1 { print $1 }' "$tmp_dir/$asset.sha256")
actual=$(shasum -a 256 "$tmp_dir/$asset" | awk '{ print $1 }')
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    printf 'checksum mismatch for %s (expected %s, got %s)\n' \
        "$asset" "$expected" "$actual" >&2
    exit 1
fi

mv "$tmp_dir/$asset" "$target"
printf 'Fetched Splash %s payload -> %s\n' "$version" "$target"
