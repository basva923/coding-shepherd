#!/bin/sh
# Turn the binaries in ./dist (from scripts/build.sh) into release files in
# ./release. Together they are a *release feed*: a directory (or URL) the
# installer and `shepherd update` install from.
#
#   release/coding-shepherd-linux-<arch>.tar.gz   shepherd, shepherd-worker, README, LICENSE
#   release/shepherd-worker-linux-<arch>          the bare worker, which install.sh puts
#                                                 next to servers of the other architecture
#   release/install.sh                            the installer
#   release/release.json                          version and release notes (from CHANGELOG.md)
#   release/SHA256SUMS                            checksums of the above
#
#   scripts/package.sh <arch>          x86_64 or aarch64: archive the binaries in ./dist
#   scripts/package.sh --finish        add install.sh, release.json and SHA256SUMS
set -eu
cd "$(dirname "$0")/.."
mkdir -p release

if [ "${1:-}" = --finish ]; then
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
    cp install.sh release/
    node scripts/release-notes.mjs "$version" --json >release/release.json
    (cd release && rm -f SHA256SUMS && sha256sum -- * >SHA256SUMS.tmp && mv SHA256SUMS.tmp SHA256SUMS && cat SHA256SUMS)
    exit 0
fi

arch="${1:?usage: scripts/package.sh <x86_64|aarch64> | --finish}"
name="coding-shepherd-linux-$arch"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir "$stage/$name"
cp dist/shepherd dist/shepherd-worker README.md LICENSE "$stage/$name/"
# Reproducible archive: fixed order, owner and timestamps.
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='2000-01-01 00:00:00Z' \
    -C "$stage" -czf "release/$name.tar.gz" "$name"
cp dist/shepherd-worker "release/shepherd-worker-linux-$arch"
ls -lh "release/$name.tar.gz" "release/shepherd-worker-linux-$arch"
