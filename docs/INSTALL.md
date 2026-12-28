# Installing and running

The short version is in the [README](../README.md#install). This page has
the rest: options, other devices, proxies and updates.

- [What the installer does](#what-the-installer-does)
- [New device, or lost passkey](#new-device-or-lost-passkey)
- [HTTPS and other devices](#https-and-other-devices)
- [Proxies](#proxies)
- [Updates](#updates)

## What the installer does

Coding Shepherd is a personal application: install it as yourself, no root
needed.

```sh
curl -fsSL https://github.com/basva923/coding-shepherd/releases/latest/download/install.sh | sh
```

The installer downloads the static binaries for your architecture from the
[latest release](https://github.com/basva923/coding-shepherd/releases/latest),
verifies their SHA-256 checksums, installs `shepherd` and `shepherd-worker`
into `~/.local/bin`, and starts the server as a **systemd user service** of
your account. It then prints the address and the one-time registration token
for your account.

| | |
| --- | --- |
| Service | `systemctl --user status coding-shepherd`, logs: `journalctl --user -u coding-shepherd` |
| Settings | `~/.config/coding-shepherd/shepherd.env` (the `shepherd` command reads it too) |
| Data | `~/.local/share/coding-shepherd` (database, keys, voice models) |

To reach it from other devices, give it its HTTPS address (see
[HTTPS](#https-and-other-devices)):

```sh
curl -fsSL https://github.com/basva923/coding-shepherd/releases/latest/download/install.sh \
  | sh -s -- --public-url https://shepherd.example.com
```

Other options: `--version v0.3.0` pins a release, `--no-service` installs
only the binaries, `--uninstall` removes the binaries and the service (not
your data), and `--help` lists everything. The installer enables lingering
(`loginctl enable-linger`) so the server keeps running after you log out and
starts at boot; where that needs privileges it tells you the `sudo` command.
An existing Code Orchestrator install (the project's former name) is moved
over, with its settings and data.

**Shared server:** `sudo sh -s -- --system` installs into `/usr/local` and
runs a system service as a dedicated `shepherd` account (`--user` picks
another) with its data in `/var/lib/coding-shepherd` and settings in
`/etc/coding-shepherd.env`.

You can also download the binaries from the
[releases page](https://github.com/basva923/coding-shepherd/releases) and
check them with `sha256sum -c SHA256SUMS`, or [build from source](../CONTRIBUTING.md#development).

**Requirements:** Linux, `git`, `curl`, and at least one coding agent for
the account that runs sessions — on every worker machine, and on the server,
because Shepherd runs there:

- the [GitHub Copilot CLI](https://docs.github.com/copilot/how-tos/set-up/install-copilot-cli)
  (`npm install -g @github/copilot`), signed in from the **Workers** page,
  with `copilot login`, or with a token in `COPILOT_GITHUB_TOKEN`; or
- [Claude Code](https://code.claude.com/docs) (`claude`), signed in with
  `claude auth login`, or with a token from `claude setup-token` in
  `CLAUDE_CODE_OAUTH_TOKEN` (or an API key in `ANTHROPIC_API_KEY`).

A worker offers every agent it finds. Which one new sessions and new
Shepherd conversations use is set under **Settings → Models**; a session can
also pick one when it starts.

## New device, or lost passkey

Run `shepherd token` on the server (for a `--system` install:
`sudo -u shepherd shepherd token --data-dir /var/lib/coding-shepherd`) and use the
printed token under **New device? Use a registration token** on the sign-in
page. Signed-in devices can add passkeys under **Settings**.

## HTTPS and other devices

Passkeys require HTTPS everywhere except `localhost`. Put the server behind
anything that terminates TLS (Caddy, nginx, Tailscale Serve, Cloudflare
Tunnel) and tell the server its public address. With
[Caddy](https://caddyserver.com), which obtains and renews the certificate
itself:

```caddyfile
shepherd.example.com {
    reverse_proxy 127.0.0.1:7700
}
```

Then set the address in `~/.config/coding-shepherd/shepherd.env`
(`SHEPHERD_PUBLIC_URL=https://shepherd.example.com`) and run
`systemctl --user restart coding-shepherd`, or rerun the installer with
`--public-url https://shepherd.example.com`. Without the service:

```sh
shepherd --listen 127.0.0.1:7700 --public-url https://shepherd.example.com
```

For a LAN name served by your own certificate authority, point Caddy at its
ACME directory with a global `acme_ca https://ca.example.com/acme/directory`
option, and trust that CA's root on the devices you sign in from. Workers
trust the public CAs plus the machine's own CA store (or `SSL_CERT_FILE`), so
they connect once that root is installed on their machine too.

Passkeys are bound to the host name: choose it before you register and keep
it. `shepherd --help` lists all options.

Live updates reach the browser as an event stream over the page's own
connection, so they need nothing special from the proxy (with nginx, turn
`proxy_buffering` off for `/api/live`, or rely on the `X-Accel-Buffering`
header the server sends). Live voice travels the same way. Only the worker
link is a WebSocket, so the proxy has to pass `Upgrade` for `/api/worker/ws`
(Caddy and Tailscale Serve do by default).
Over plain HTTP/1.1 (no TLS) browsers allow six connections per site, and
each open tab keeps one for its updates; behind HTTPS there is no such limit.

## Proxies

Where the internet is behind an HTTP proxy, set the usual variables:

```sh
HTTPS_PROXY=http://proxy.example.com:3128
HTTP_PROXY=http://proxy.example.com:3128
NO_PROXY=localhost,.internal.example.com,10.0.0.0/8
```

- **Server.** Put them in `~/.config/coding-shepherd/shepherd.env`, or set
  them under **Settings → Network** (which takes precedence). They are used
  for update checks, the voice models and the agents of the built-in worker.
- **Workers.** `shepherd-worker join` takes them from its environment, an
  env file, or `--proxy` / `--no-proxy`, and stores them with the worker —
  the service that runs it does not have your shell's environment. The
  worker tunnels its link to the server and its updates through the proxy,
  and its agents get the same settings.

Plain `http://` proxies are supported, with or without
`user:password@`. The proxy only sees which host a connection goes to; the
content stays encrypted end to end. A machine never reaches itself through
the proxy.

## Updates

**Settings → Updates** shows the running version, whether a newer release
exists, and what changed in it ("What's new" shows the whole
[changelog](../CHANGELOG.md)).

- A personal install updates itself: **Update now**, or `shepherd update` in
  a terminal (`sudo shepherd update` for a `--system` install). Both run the
  release's installer, which verifies checksums, swaps the binaries and
  restarts the service; settings and data are kept.
- **Workers follow the server.** Each time a worker connects it asks its
  server for the current worker build and installs it if it is newer, as
  soon as no session is mid-turn. The build is vouched for with the server's
  identity key, which the worker pinned when it joined.

Releases are read from a *release feed*: by default the latest GitHub
release. `SHEPHERD_UPDATE_URL` in `shepherd.env` points at a mirror (any URL
or directory that holds the release files), or turns the check `off`.
`shepherd update --from <dir>` installs release files from a directory.
