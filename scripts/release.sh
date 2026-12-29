#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo_root"

fail() {
    printf 'release: %s\n' "$*" >&2
    exit 1
}

[ -z "$(git status --porcelain)" ] || fail "working tree is not clean"
branch=$(git symbolic-ref --quiet --short HEAD) ||
    fail "HEAD is detached; check out main"
[ "$branch" = "main" ] || fail "release must be run from main (current: $branch)"
tag=$(git describe --tags --exact-match HEAD 2>/dev/null) ||
    fail "HEAD is not tagged (expected annotated tag vX.Y.Z)"
[ "$(git cat-file -t "$tag")" = "tag" ] ||
    fail "tag $tag must be annotated (create it with git tag -a)"
version=$(cargo metadata --locked --no-deps --format-version 1 |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["packages"][0]["version"])')
[ "v$version" = "$tag" ] ||
    fail "tag $tag does not match Cargo.toml version $version"

gh auth status >/dev/null 2>&1 ||
    fail "gh is not authenticated; run gh auth refresh -h github.com"

if gh release view "$tag" >/dev/null 2>&1; then
    fail "GitHub release $tag already exists"
fi

host=$(rustc -vV | awk '/^host: / { print $2 }')
[ "$host" = "aarch64-apple-darwin" ] ||
    fail "release artifacts must be built on aarch64-apple-darwin (host: $host)"

if ! xcodebuild -version >/dev/null 2>&1; then
    fail "Xcode is required to build Freeside.app and the .pkg"
fi

cargo build --locked --release

target_dir=${CARGO_TARGET_DIR:-target}
binary="$target_dir/release/freeside"
dist_dir="$target_dir/release-dist"
name="freeside-$tag-$host"
stage="$dist_dir/$name"

payload_archive=${SPLASH_PAYLOAD_ARCHIVE:-}
if [ -z "$payload_archive" ]; then
    ./scripts/fetch-splash-payload.sh "$dist_dir"
    payload_archive="$dist_dir/splash-payload.tar.gz"
fi
[ -f "$payload_archive" ] || fail "payload archive not found: $payload_archive"

tools_src="app/Resources/Tools"
for tool in wg wireguard-go LICENSE.wireguard-go LICENSE.wireguard-tools VERSIONS; do
    [ -f "$tools_src/$tool" ] || fail "bundled WireGuard file missing: $tools_src/$tool"
done

app_dir="$repo_root/app/build/Freeside.app"
pkg_name="Freeside-$version.pkg"
pkg="$dist_dir/$pkg_name"
app/scripts/make-bundle.sh "$version" "$payload_archive"
app/scripts/make-pkg.sh "$version" "$app_dir" "$pkg"

rm -rf "$stage" "$dist_dir/$name.tar.gz" "$dist_dir/SHA256SUMS"
mkdir -p "$stage/tools"
cp "$binary" README.md LICENSE CHANGELOG.md config.example.json "$stage/"
cp "$payload_archive" "$stage/splash-payload.tar.gz"
cp "$tools_src/wg" "$tools_src/wireguard-go" \
    "$tools_src/LICENSE.wireguard-go" "$tools_src/LICENSE.wireguard-tools" \
    "$tools_src/VERSIONS" "$stage/tools/"
chmod 755 "$stage/tools/wg" "$stage/tools/wireguard-go"
tar -C "$dist_dir" -czf "$dist_dir/$name.tar.gz" "$name"
(cd "$dist_dir" && shasum -a 256 "$name.tar.gz" "$pkg_name" >SHA256SUMS)

notes="$dist_dir/RELEASE_NOTES.md"
awk -v heading="## [$version]" '
    index($0, heading) == 1 { found = 1; next }
    found && /^## / { exit }
    found && /^\[[^]]+\]: / { exit }
    found {
        if (!started && $0 ~ /^[[:space:]]*$/) next
        started = 1
        print
    }
' CHANGELOG.md >"$notes"
grep -q '[^[:space:]]' "$notes" ||
    fail "no changelog entry for $tag in CHANGELOG.md"

git ls-remote --exit-code --tags origin "refs/tags/$tag" >/dev/null ||
    fail "tag $tag has not been pushed to origin"

gh release create "$tag" \
    "$dist_dir/$name.tar.gz" \
    "$pkg" \
    "$dist_dir/SHA256SUMS" \
    --verify-tag \
    --title "Freeside $tag" \
    --notes-file "$notes"
