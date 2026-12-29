# Versioning and releases

Freeside uses [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).
A released version is identified by an annotated Git tag `vMAJOR.MINOR.PATCH`
(pre-releases: `vMAJOR.MINOR.PATCH-rc.1`) on `main`. The matching section in
[CHANGELOG.md](../CHANGELOG.md) is the release note.

Versioning applies to the Freeside program. The configuration schema, the
OpenAI-compatible API, and Splash's own versions are separate contracts and
are not encoded in the Freeside version.

## Rules

- Before `1.0.0`, `MINOR` is bumped for breaking changes or larger feature
  milestones, and `PATCH` for backwards-compatible fixes and small
  improvements. `1.0.0` is reserved for the point where the externally used
  API and configuration are considered stable.
- From `1.0.0` on, standard SemVer rules apply.
- Pre-release identifiers sort before the corresponding final release
  (`0.3.0-rc.1 < 0.3.0`). Build metadata is not part of a release version.
- Tags and published releases are immutable. If a release is broken, fix it
  and publish a new patch version instead of moving the tag.
- The version is bumped as part of the release, not for every commit.

## Branch workflow

- `main` is the only long-lived branch. Protect it on GitHub and merge changes
  through pull requests with green CI; do not push directly to `main`.
- Feature and fix work uses short-lived `feature/<name>` or `fix/<name>`
  branches from the current `main`. Open a pull request to `main` and delete
  the branch after it is merged.
- Releases do not need a separate release branch. Prepare the version bump and
  changelog in a dedicated pull request to `main`; after the pull request is
  merged, create the annotated release tag on `main`.
- Release tags are immutable. Hotfixes use a new patch version and tag rather
  than moving an existing tag.
- Delete merged feature and fix branches locally and on GitHub, then prune
  stale remote-tracking references.

## Single source of truth

The version in `Cargo.toml` (`[package] version`) is authoritative;
`Cargo.lock` repeats it for the local package and must be updated with it.
No other file stores the current Freeside version.

All runtime output derives from Cargo's `CARGO_PKG_VERSION`:

- `freeside --version` and the CLI help header
- `freeside doctor`
- `GET /health` (`version`)
- `GET /status` JSON (`proxy.version`) and the HTML status page header
- release artifacts created from the matching tag

The local release script verifies that the current commit is tagged with the
version in `Cargo.toml` before it builds or publishes anything, and rejects
lightweight tags.

## Changelog

User-visible changes are collected under `## [Unreleased]` in
[CHANGELOG.md](../CHANGELOG.md), grouped as `Added`, `Changed`, `Deprecated`,
`Removed`, `Fixed`, or `Security`. On release, that section moves to
`## [X.Y.Z] - YYYY-MM-DD` and the comparison links at the bottom are updated.

## Release checklist

1. Ensure `main` is green and contains all changes for the release through
   pull requests.
2. Open a release pull request to `main` with the new version in `Cargo.toml`
   and the updated `Cargo.lock` (for example by running `cargo check`).
3. In that pull request, move the `Unreleased` changelog entries under the new
   version and date, and update the comparison links.
4. Run the checks from the README on the release pull request:
   `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
   `cargo test`.
5. Merge the release pull request into `main` and ensure `main` is green after
   the merge. The release commit in the pull request uses a message such as
   `chore(release): vX.Y.Z`.
6. Create an annotated tag on the merged `main` commit:
   ```sh
   git tag -a vX.Y.Z -m "Freeside vX.Y.Z"
   ```
7. Push `main` and the tag:
   ```sh
   git push origin main vX.Y.Z
   ```
8. Run `./scripts/release.sh` from the tagged `main` commit on an
   `aarch64-apple-darwin` Mac. It verifies the annotated tag matches
   `Cargo.toml`, builds the release binary, fetches the pinned Splash payload
   (`splash-payload.version`, checksum-verified), archives it with
   `README.md`, `LICENSE`, `CHANGELOG.md`, `config.example.json`,
   `splash-payload.tar.gz`, and `tools/` (bundled `wg`/`wireguard-go` with
   their license files and `VERSIONS`), and generates `SHA256SUMS` and
   `RELEASE_NOTES.md`. It does not publish anything.
9. Publish manually in the GitHub web UI: select the tag, use
   `RELEASE_NOTES.md` as the release notes, upload the release archive and
   `SHA256SUMS`, and verify the published release and checksum file.

Releases are built and published locally, not with GitHub Actions. `CI` runs
formatting, Clippy, and tests for pull requests and pushes to `main`.
