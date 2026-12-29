#!/bin/sh
# Run the end-to-end tests against throwaway servers with the scripted mock
# agent. Spends no AI credits and touches nothing outside temporary
# directories.
#
#   1. scripts/smoke.mjs   the HTTP API, a real worker process, enrollment,
#                          join keys, files, commands, updates
#   2. e2e/ (Playwright)   every feature of the web UI in a real browser
#
#   scripts/e2e.sh                         uses target/debug binaries
#   scripts/e2e.sh target/release          or binaries from another directory
#   scripts/e2e.sh --api-only [dir]        only step 1 (no browser needed)
#   scripts/e2e.sh [dir] -- <args>         pass arguments to Playwright, e.g.
#                                          scripts/e2e.sh -- tests/files.spec.ts
#
# Needs: node 26+ (LTS), git, curl, python3 (the port forwarding script is
# run as it is handed out), and for step 2 a browser: either
# `npx playwright install chromium` in e2e/, or SHEPHERD_E2E_CHANNEL=chrome
# to use an installed Chrome. Set SHEPHERD_VOICE_MODELS to a directory with
# the speech models to include the voice tests. The server and worker
# binaries must be built (cargo build --workspace).
set -eu
cd "$(dirname "$0")/.."

api_only=0
bin=target/debug
while [ $# -gt 0 ]; do
    case "$1" in
        --api-only) api_only=1 ;;
        --) shift; break ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        *) bin=$1 ;;
    esac
    shift
done
bin=$(cd "$bin" && pwd)
if [ ! -x "$bin/shepherd" ] || [ ! -x "$bin/shepherd-worker" ]; then
    echo "error: no shepherd binaries in $bin (run: cargo build --workspace)" >&2
    exit 1
fi

port=${SHEPHERD_E2E_PORT:-7790}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/shepherd-e2e.XXXXXX")
pid=

# shellcheck disable=SC2317,SC2329 # called by the trap below
cleanup() {
    if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT INT TERM

# The real Copilot CLI is kept out so every session uses the scripted agent,
# whatever is installed on this machine.
export COPILOT_CLI_PATH=/nonexistent/copilot
export CLAUDE_CLI_PATH=/nonexistent/claude
# Terminals get a shell that reads no profile and keeps no history.
export SHELL=/bin/sh

echo "==> API smoke test"
# Routines may run every minute here, so that one is seen to run on schedule.
SHEPHERD_UPDATE_URL=off SHEPHERD_ROUTINE_MIN_MINUTES=1 "$bin/shepherd" --mock --listen "127.0.0.1:$port" --public-url "http://localhost:$port" --data-dir "$tmp/data" >"$tmp/server.log" 2>&1 &
pid=$!

token=
for _ in $(seq 1 100); do
    token=$(grep -oE '[A-Z0-9]{4}(-[A-Z0-9]{4}){3}' "$tmp/server.log" | head -n 1 || true)
    [ -n "$token" ] && break
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
done
if [ -z "$token" ]; then
    echo "error: the server did not start" >&2
    cat "$tmp/server.log" >&2
    exit 1
fi

status=0
SHEPHERD_URL="http://localhost:$port" SHEPHERD_TOKEN="$token" SHEPHERD_WORKER_BIN="$bin/shepherd-worker" node scripts/smoke.mjs || status=$?
if [ "$status" -ne 0 ]; then
    echo "--- server log" >&2
    tail -n 50 "$tmp/server.log" >&2
    exit "$status"
fi
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true
pid=

[ "$api_only" = 1 ] && exit 0

echo "==> browser tests"
cd e2e
[ -d node_modules ] || npm ci --no-audit --no-fund
SHEPHERD_BIN_DIR="$bin" SHEPHERD_E2E_PORT=$((port + 1)) npx playwright test "$@"
