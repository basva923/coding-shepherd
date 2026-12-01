#!/bin/sh
# Coding Shepherd installer: downloads the static Linux binaries of a
# release, verifies their checksums and installs them. Run it again to
# upgrade; settings and data are kept. (`shepherd update` does exactly that.)
#
# Personal install (the default; no root needed): binaries in ~/.local, and
# the server runs as a systemd user service of your account:
#
#   curl -fsSL https://github.com/basva923/coding-shepherd/releases/latest/download/install.sh | sh
#
#   ... | sh -s -- --public-url https://shepherd.example.com     reachable from other devices
#
# System-wide install for a shared server (root; a dedicated account):
#
#   ... | sudo sh -s -- --system --public-url https://shepherd.example.com
#
# Options
#   --public-url <url>    address people and workers use to reach the server  [default: http://localhost:<port>]
#   --listen <addr:port>  address the server listens on                [default: 127.0.0.1:7700]
#   --version <tag>       release to install, e.g. v0.3.0             [default: latest]
#   --base-url <url>      take the release files from this URL (a mirror) instead of GitHub
#   --from <dir>          take the release files from a directory instead of downloading
#   --no-service          only install the binaries; start the server yourself with `shepherd`
#   --system              system-wide: binaries in /usr/local, a system service running as
#                         --user (created if missing), data in /var/lib/coding-shepherd
#   --user <name>         (--system) account the service runs as     [default: shepherd]
#   --prefix <dir>        install under <dir>/bin and <dir>/lib      [default: ~/.local, or /usr/local for --system]
#   --data-dir <dir>      database, keys and voice models            [default: ~/.local/share/coding-shepherd]
#   --uninstall           remove the binaries and the service (data and settings are kept)
#
# An install of Code Orchestrator (the project's former name) is moved over:
# its service, settings and data become Coding Shepherd's.
# Environment: SHEPHERD_REPO=<owner/repo> installs from a fork.
set -eu

repo="${SHEPHERD_REPO:-basva923/coding-shepherd}"
version=latest
base_url=
prefix=
mode=user
system_user=
public_url=
listen=
data_dir=
from=
uninstall=0

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --public-url) public_url="${2:?--public-url needs a value}"; shift ;;
        --listen) listen="${2:?--listen needs a value}"; shift ;;
        --version) version="${2:?--version needs a value}"; shift ;;
        --base-url) base_url="${2:?--base-url needs a value}"; shift ;;
        --no-service) mode=none ;;
        --system) mode=system ;;
        --user) system_user="${2:?--user needs a value}"; shift ;;
        --prefix) prefix="${2:?--prefix needs a value}"; shift ;;
        --data-dir) data_dir="${2:?--data-dir needs a value}"; shift ;;
        --from) from="${2:?--from needs a value}"; shift ;;
        --uninstall) uninstall=1 ;;
        -h|--help) sed -n '2,34p' "$0" 2>/dev/null || say "see https://github.com/$repo#install"; exit 0 ;;
        *) die "unknown option $1 (see --help)" ;;
    esac
    shift
done

is_root=0
[ "$(id -u)" = 0 ] && is_root=1

# Where things are, for this kind of install and for the Code Orchestrator
# install it may replace.
case "$mode" in
    system)
        [ "$is_root" = 1 ] || die "--system needs root: pipe the script to 'sudo sh -s -- --system ...'"
        prefix=${prefix:-/usr/local}
        default_data=/var/lib/coding-shepherd
        unit=/etc/systemd/system/coding-shepherd.service
        envfile=/etc/coding-shepherd.env
        old_unit=/etc/systemd/system/code-orchestrator.service
        old_envfile=/etc/code-orchestrator.env
        old_data=/var/lib/code-orchestrator
        ;;
    user)
        if [ "$is_root" = 1 ]; then
            die "this installs Coding Shepherd for your own account: run it without sudo (or use --system for a system-wide service, --no-service for the binaries only)"
        fi
        prefix=${prefix:-$HOME/.local}
        default_data="${XDG_DATA_HOME:-$HOME/.local/share}/coding-shepherd"
        unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/coding-shepherd.service"
        # `shepherd` reads this file too, so `shepherd token` and `shepherd enroll` match the service.
        envfile="${XDG_CONFIG_HOME:-$HOME/.config}/coding-shepherd/shepherd.env"
        old_unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/code-orchestrator.service"
        old_envfile="${XDG_CONFIG_HOME:-$HOME/.config}/code-orchestrator/orch.env"
        old_data="${XDG_DATA_HOME:-$HOME/.local/share}/code-orchestrator"
        ;;
    none)
        if [ -z "$prefix" ]; then
            if [ "$is_root" = 1 ]; then prefix=/usr/local; else prefix="$HOME/.local"; fi
        fi
        ;;
esac
libdir="$prefix/lib/coding-shepherd"
bindir="$prefix/bin"

if [ "$mode" = system ]; then
    ctl() { systemctl "$@"; }
else
    ctl() { systemctl --user "$@"; }
fi
user_systemd_works() { command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; }

# ---- uninstall ---------------------------------------------------------------

if [ "$uninstall" = 1 ]; then
    if [ "$mode" != none ] && [ -f "$unit" ]; then
        ctl disable --now coding-shepherd.service >/dev/null 2>&1 || true
        rm -f "$unit"
        ctl daemon-reload >/dev/null 2>&1 || true
        say "Removed the service ($envfile and the data directory were kept)."
    fi
    for link in "$bindir/shepherd" "$bindir/shepherd-worker"; do
        case "$(readlink "$link" 2>/dev/null || true)" in "$libdir"/*) rm -f "$link" ;; esac
    done
    rm -rf "$libdir"
    say "Removed $libdir."
    exit 0
fi

# ---- platform ------------------------------------------------------------------

[ "$(uname -s)" = Linux ] || die "Coding Shepherd currently runs on Linux only"
case "$(uname -m)" in
    x86_64|amd64) arch=x86_64; other=aarch64 ;;
    aarch64|arm64) arch=aarch64; other=x86_64 ;;
    *) die "unsupported CPU architecture $(uname -m) (supported: x86_64, aarch64)" ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    die "sha256sum (coreutils) is needed to verify the download"
fi

if [ -n "$from" ]; then
    fetch() { cp "$from/$1" "$2" 2>/dev/null || die "$from/$1 not found"; }
    source_desc="$from"
else
    if [ -n "$base_url" ]; then
        base=${base_url%/}
        source_desc="$base"
    elif [ "$version" = latest ]; then
        base="https://github.com/$repo/releases/latest/download"
        source_desc="$repo (latest)"
    else
        base="https://github.com/$repo/releases/download/$version"
        source_desc="$repo ($version)"
    fi
    if command -v curl >/dev/null 2>&1; then
        fetch() { curl -fsSL --retry 3 -o "$2" "$base/$1" || die "download failed: $base/$1"; }
    elif command -v wget >/dev/null 2>&1; then
        fetch() { wget -q -O "$2" "$base/$1" || die "download failed: $base/$1"; }
    else
        die "curl or wget is needed"
    fi
fi

if [ "$mode" = system ]; then
    command -v systemctl >/dev/null 2>&1 || die "--system needs systemd"
fi
mkdir -p "$bindir" "$libdir" 2>/dev/null || true
if [ ! -w "$bindir" ] || [ ! -w "$libdir" ]; then
    die "cannot write to $prefix; choose another --prefix"
fi

# ---- download and verify ---------------------------------------------------------

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

bundle="coding-shepherd-linux-$arch.tar.gz"
extra="shepherd-worker-linux-$other"
say "Downloading Coding Shepherd for linux-$arch from $source_desc ..."
fetch SHA256SUMS "$tmp/SHA256SUMS"
listed() { awk -v n="$1" '$2 == n || $2 == "*" n { print $1 }' "$tmp/SHA256SUMS"; }
verify() {
    want=$(listed "$1")
    [ -n "$want" ] || die "$1 is not listed in SHA256SUMS"
    got=$(sha256 "$tmp/$1")
    [ "$got" = "$want" ] || die "checksum mismatch for $1 (expected $want, got $got)"
}
fetch "$bundle" "$tmp/$bundle"
verify "$bundle"
# The worker for the other architecture lets this server hand it out to such
# machines. A build made for one architecture only (a test deploy) lacks it.
if [ -n "$(listed "$extra")" ]; then
    fetch "$extra" "$tmp/$extra"
    verify "$extra"
else
    extra=
fi
say "Checksums verified."

tar -xzf "$tmp/$bundle" -C "$tmp"
src="$tmp/coding-shepherd-linux-$arch"
if [ ! -x "$src/shepherd" ] || [ ! -x "$src/shepherd-worker" ]; then
    die "$bundle does not contain shepherd and shepherd-worker"
fi

# ---- install ---------------------------------------------------------------------

# Copy, then rename over the old file: safe while the old binary is running.
put() {
    cp "$1" "$2.new"
    chmod 755 "$2.new"
    mv -f "$2.new" "$2"
}
put "$src/shepherd" "$libdir/shepherd"
put "$src/shepherd-worker" "$libdir/shepherd-worker-linux-$arch"
if [ -n "$extra" ]; then
    put "$tmp/$extra" "$libdir/$extra"
else
    rm -f "$libdir/shepherd-worker-linux-$other"
fi
ln -sfn "$libdir/shepherd" "$bindir/shepherd"
ln -sfn "$libdir/shepherd-worker-linux-$arch" "$bindir/shepherd-worker"
installed=$("$bindir/shepherd" version)
say "Installed $installed to $libdir (commands: $bindir/shepherd, $bindir/shepherd-worker)."
case ":$PATH:" in *":$bindir:"*) ;; *) say "Note: $bindir is not on your PATH." ;; esac

if [ "$mode" = none ]; then
    say ""
    say "Start the server:   shepherd        (http://localhost:7700)"
    say "Options:            shepherd --help"
    exit 0
fi

if [ "$mode" = user ] && ! user_systemd_works; then
    say ""
    say "No systemd user session is available here, so no service was installed."
    say "Start the server yourself with: $bindir/shepherd"
    say "(On a server reached over SSH, 'sudo loginctl enable-linger $(id -un)' and logging in again"
    say " usually enables it; then rerun this installer.)"
    exit 0
fi

# ---- take over a Code Orchestrator install --------------------------------------------

# The project was called Code Orchestrator before 0.3. Stop its service and
# carry its settings and data over, once: nothing here touches an install
# that already has Coding Shepherd's own files.
old_user=
if [ -f "$old_unit" ]; then
    say "Moving the Code Orchestrator install over to Coding Shepherd ..."
    old_user=$(sed -n 's/^User=//p' "$old_unit" | head -n 1)
    ctl disable --now code-orchestrator.service >/dev/null 2>&1 || true
    rm -f "$old_unit"
fi
if [ -f "$old_envfile" ] && [ ! -f "$envfile" ]; then
    mkdir -p "$(dirname "$envfile")"
    sed 's/^ORCH_/SHEPHERD_/' "$old_envfile" >"$envfile"
    rm -f "$old_envfile"
    rmdir "$(dirname "$old_envfile")" 2>/dev/null || true
fi
if [ -d "$old_data" ] && [ ! -e "$default_data" ]; then
    mv "$old_data" "$default_data"
fi
rm -rf "$prefix/lib/code-orchestrator"
for old in "$bindir/orch" "$bindir/orch-worker"; do
    case "$(readlink "$old" 2>/dev/null || true)" in */lib/code-orchestrator/*) rm -f "$old" ;; esac
done

# ---- settings ----------------------------------------------------------------------

# A setting given earlier is kept unless it is given again now.
setting() { sed -n "s/^$1=//p" "$envfile" 2>/dev/null | tail -n 1; }
listen=${listen:-$(setting SHEPHERD_LISTEN)}
listen=${listen:-127.0.0.1:7700}
public_url=${public_url:-$(setting SHEPHERD_PUBLIC_URL)}
data_dir=${data_dir:-$(setting SHEPHERD_DATA_DIR)}
data_dir=${data_dir:-$default_data}
# The settings pointed at the old default directory, which has just moved.
if [ "$data_dir" = "$old_data" ] && [ ! -e "$old_data" ]; then
    data_dir=$default_data
fi

if [ "$mode" = system ]; then
    system_user=${system_user:-${old_user:-shepherd}}
    if ! id "$system_user" >/dev/null 2>&1; then
        useradd --system --create-home --home-dir "$data_dir" --shell /usr/sbin/nologin "$system_user"
        say "Created system user $system_user."
    fi
    run_as=$system_user
    home=$(getent passwd "$run_as" | cut -d: -f6)
    mkdir -p "$data_dir"
    chown "$run_as:$(id -gn "$run_as")" "$data_dir"
else
    run_as=$(id -un)
    home=$HOME
    mkdir -p "$data_dir"
fi
chmod 700 "$data_dir"
# The database of a Code Orchestrator install, under its new name.
if [ -f "$data_dir/orchestrator.db" ] && [ ! -e "$data_dir/shepherd.db" ]; then
    ctl stop coding-shepherd.service >/dev/null 2>&1 || true
    for suffix in "" -wal -shm; do
        if [ -e "$data_dir/orchestrator.db$suffix" ]; then
            mv "$data_dir/orchestrator.db$suffix" "$data_dir/shepherd.db$suffix"
        fi
    done
fi

# Rewrite the three settings this installer manages and keep every other
# line (a release feed, a token for the agent, ...). The file may hold a
# token, so only the account that runs the server can read it.
mkdir -p "$(dirname "$envfile")"
(
    umask 077
    {
        say "# Coding Shepherd server settings (see: shepherd --help). Apply changes with:"
        say "#   $([ "$mode" = system ] && echo "systemctl restart coding-shepherd" || echo "systemctl --user restart coding-shepherd")"
        say "SHEPHERD_LISTEN=$listen"
        say "SHEPHERD_PUBLIC_URL=$public_url"
        say "SHEPHERD_DATA_DIR=$data_dir"
        grep -vE '^(SHEPHERD_LISTEN|SHEPHERD_PUBLIC_URL|SHEPHERD_DATA_DIR)=|^# (Coding Shepherd|Code Orchestrator) server settings|^#   systemctl ' "$envfile" 2>/dev/null || true
    } >"$envfile.new"
)
mv -f "$envfile.new" "$envfile"
if [ "$mode" = system ]; then
    chown "root:$(id -gn "$run_as")" "$envfile"
    chmod 640 "$envfile"
else
    chmod 600 "$envfile"
fi

# ---- service -------------------------------------------------------------------------

# Agent CLIs (GitHub Copilot) usually live in per-user directories that a
# service's default PATH lacks: give it ~/.local/bin and the installing PATH.
service_path=$(printf '%s' "$home/.local/bin:$PATH:/usr/local/bin:/usr/bin:/bin" | sed 's/%/%%/g')

if [ "$mode" = system ]; then
    identity="User=$run_as
Group=$(id -gn "$run_as")
Environment=HOME=$home
WorkingDirectory=$home"
    wanted=multi-user.target
else
    identity="WorkingDirectory=%h"
    wanted=default.target
fi

mkdir -p "$(dirname "$unit")"
cat >"$unit" <<EOF
[Unit]
Description=Coding Shepherd
Documentation=https://github.com/$repo
After=network-online.target
Wants=network-online.target

[Service]
$identity
EnvironmentFile=$envfile
Environment="PATH=$service_path"
ExecStart=$libdir/shepherd serve
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
# Half of these are for connections, the rest for the server's own work.
LimitNOFILE=65536

[Install]
WantedBy=$wanted
EOF

since=$(date '+%Y-%m-%d %H:%M:%S')
if [ "$mode" = system ]; then
    journal() { journalctl -u coding-shepherd --since "$since" --no-pager -o cat 2>/dev/null || true; }
    as_owner="sudo -u $run_as "
    token_cmd="sudo -u $run_as $bindir/shepherd token --data-dir $data_dir"
    enroll_cmd="sudo -u $run_as $bindir/shepherd enroll --data-dir $data_dir --public-url <url>"
    update_cmd="sudo shepherd update"
    logs="journalctl -u coding-shepherd"
else
    journal() { journalctl --user -u coding-shepherd --since "$since" --no-pager -o cat 2>/dev/null || true; }
    as_owner=
    token_cmd="shepherd token"
    enroll_cmd="shepherd enroll"
    update_cmd="shepherd update"
    logs="journalctl --user -u coding-shepherd"
fi
ctl daemon-reload
ctl enable coding-shepherd.service >/dev/null 2>&1
ctl restart coding-shepherd.service
say "Service coding-shepherd is running as $run_as (logs: $logs)."

if [ "$mode" = user ]; then
    # Without lingering, user services stop at logout and wait for a login after a reboot.
    if [ "$(loginctl show-user "$run_as" -p Linger --value 2>/dev/null || true)" != yes ]; then
        if loginctl enable-linger "$run_as" >/dev/null 2>&1; then
            say "Enabled lingering: the server keeps running after you log out and starts at boot."
        else
            say "Note: run 'sudo loginctl enable-linger $run_as' to keep the server running after"
            say "      you log out and to start it at boot."
        fi
    fi
fi

# Wait until the server is up, then show the registration token it printed
# (only a server without an account prints one).
port=${listen##*:}
i=0
while [ $i -lt 50 ]; do
    if command -v curl >/dev/null 2>&1; then
        curl -fsS -o /dev/null "http://127.0.0.1:$port/api/auth/state" 2>/dev/null && break
    else
        journal | grep -q 'Listening' && break
    fi
    i=$((i + 1))
    sleep 0.2
done
sleep 0.5
token=$(journal | grep -oE '[A-Z0-9]{4}(-[A-Z0-9]{4}){3}' | tail -n 1 || true)
setup_needed=1
if command -v curl >/dev/null 2>&1 && ! curl -fsS "http://127.0.0.1:$port/api/auth/state" 2>/dev/null | grep -q '"setup_needed":true'; then
    setup_needed=0
fi
if [ -z "$token" ] && [ "$setup_needed" = 1 ]; then
    # The journal is not readable here: issue a fresh (15-minute) token instead.
    # shellcheck disable=SC2086
    token=$($as_owner "$bindir/shepherd" token --data-dir "$data_dir" 2>/dev/null | grep -oE '[A-Z0-9]{4}(-[A-Z0-9]{4}){3}' | head -n 1 || true)
fi

url=${public_url:-http://localhost:$port}
say ""
say "Open $url"
if [ -n "$token" ] && [ "$setup_needed" = 1 ]; then
    say "and create your account with this one-time registration token:"
    say ""
    say "    $token"
fi
say ""
say "New registration token:  $token_cmd"
say "Add a worker:            $enroll_cmd"
say "Update:                  $update_cmd"
say "Settings:                $envfile"
