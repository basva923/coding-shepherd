#!/bin/sh
# Build static release binaries: the web UI, then the server (which embeds the
# UI) and the worker. Output goes to ./dist:
#
#   dist/shepherd                         the server
#   dist/shepherd-worker                  the worker (same platform)
#   dist/shepherd-worker-linux-<arch>     the same worker under the name the server
#                                     hands out to machines being enrolled
#
# The binaries are statically linked (glibc with crt-static), so they run on
# any Linux distribution of the same architecture, musl-based ones included.
# The server serves the worker builds that sit next to it: keep the files
# together, or drop extra shepherd-worker-linux-<arch> builds next to it.
#
#   scripts/build.sh                                   full build for this machine
#   scripts/build.sh --no-voice                        leave out speech (no ONNX Runtime)
#   scripts/build.sh --target aarch64-unknown-linux-gnu  cross-compile (needs
#                                                      gcc-aarch64-linux-gnu, g++-aarch64-linux-gnu)
#   scripts/build.sh --skip-web                        reuse an existing web/dist
set -eu
cd "$(dirname "$0")/.."

features=""
target=""
web=1
while [ $# -gt 0 ]; do
    case "$1" in
        --no-voice) features="--no-default-features" ;;
        --target) target="$2"; shift ;;
        --target=*) target="${1#--target=}" ;;
        --skip-web) web=0 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 1 ;;
    esac
    shift
done

if [ -z "$target" ]; then
    target="$(uname -m)-unknown-linux-gnu"
fi
arch="${target%%-*}"

case "$target" in
    aarch64-unknown-linux-gnu)
        if [ "$(uname -m)" != aarch64 ]; then
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
            export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
            export CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++
            export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
        fi
        ;;
    x86_64-unknown-linux-gnu) ;;
    *) echo "unsupported target $target (use x86_64-unknown-linux-gnu or aarch64-unknown-linux-gnu)" >&2; exit 1 ;;
esac

if [ "$web" = 1 ]; then
    echo "==> web UI"
    (cd web && npm ci --no-audit --no-fund && npm run build)
fi

echo "==> server and worker ($target, static)"
rustup target add "$target" >/dev/null 2>&1 || true
# An explicit --target keeps crt-static away from build scripts and proc macros.
# shellcheck disable=SC2086
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" \
    cargo build --release --locked --target "$target" -p shepherd-server -p shepherd-worker $features

mkdir -p dist
out="target/$target/release"
cp "$out/shepherd" "$out/shepherd-worker" dist/
cp "$out/shepherd-worker" "dist/shepherd-worker-linux-$arch"

ls -lh dist
echo "Run: dist/shepherd"
