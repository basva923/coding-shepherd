#!/bin/sh
# Build this checkout and install it on a machine over SSH: the quick way to
# put a development build on a test server.
#
#   scripts/deploy.sh <ssh-target> [installer options]
#
#   scripts/deploy.sh me@testbox
#   scripts/deploy.sh me@testbox --public-url https://shepherd.example.com
#
# It builds static release binaries for this machine's architecture (the
# target must have the same one), copies them over and runs the installer
# there with `--from`, as that user: a first run installs the personal
# service, later runs upgrade it and keep its settings and data. Workers
# that are connected to that server update themselves from it.
#
#   --skip-build    deploy what is already in ./release
set -eu
cd "$(dirname "$0")/.."

[ $# -ge 1 ] || { sed -n '2,16p' "$0"; exit 1; }
target=$1
shift
build=1
if [ "${1:-}" = --skip-build ]; then
    build=0
    shift
fi

arch=$(uname -m)
if [ "$build" = 1 ]; then
    scripts/build.sh
    rm -rf release
    scripts/package.sh "$arch"
    scripts/package.sh --finish >/dev/null
fi
[ -f "release/coding-shepherd-linux-$arch.tar.gz" ] || { echo "error: nothing to deploy in ./release (run without --skip-build)" >&2; exit 1; }

remote_arch=$(ssh "$target" uname -m)
[ "$remote_arch" = "$arch" ] || { echo "error: $target is $remote_arch, this build is $arch" >&2; exit 1; }

# Quote the installer options for the remote shell.
options=
for option in "$@"; do
    options="$options '$(printf '%s' "$option" | sed "s/'/'\\\\''/g")'"
done

dir=$(ssh "$target" 'mktemp -d')
echo "==> copying the release to $target:$dir"
scp -q release/* "$target:$dir/"
echo "==> installing"
# shellcheck disable=SC2029 # the options are meant to expand here
ssh "$target" "sh '$dir/install.sh' --from '$dir' $options; status=\$?; rm -rf '$dir'; exit \$status"
