<div align="center">

# Coding Shepherd

**One place to run, follow and steer AI coding agents on all your machines
and dev containers — in the browser, or by talking to Shepherd, the
orchestrator that manages them for you.**

[![CI](https://github.com/basva923/coding-shepherd/actions/workflows/ci.yml/badge.svg)](https://github.com/basva923/coding-shepherd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/basva923/coding-shepherd?sort=semver)](https://github.com/basva923/coding-shepherd/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[Install](#install) · [Quick start](#quick-start) · [Workers](docs/guide/workers.md) · [Projects](docs/guide/projects.md) · [Routines](docs/guide/routines.md) · [Dev containers](docs/guide/dev-containers.md) · [Port forwarding](docs/guide/port-forwarding.md) · [HTTPS](#https-and-other-devices) · [Proxies](#proxies) · [Updates](#updates) · [Voice](#voice) · [Security](#security-model) · [Development](#development)

</div>

Instead of connecting to a server, entering a container, opening tmux,
starting an agent, signing in and typing the task — you tell Shepherd what
you want done. Each machine or dev container runs a small **worker** that
connects to your server by itself; your **projects** are folders on those
machines; sessions run there and everything they do is mirrored to one web
UI.

## Features

- **Shepherd, the orchestrator.** A built-in agent with tools to start, list,
  read, search, message, steer and stop sessions in any project. It passes on
  what you ask — what and why, not how — is told when a session finishes or
  needs you, and reports back, by text or voice. Its **skills** and standing
  instructions are yours to change.
- **One server, many machines.** A machine has one worker, which runs
  coding agents (GitHub Copilot CLI and Claude Code); Shepherd itself can
  run on either. Add a machine with a one-line command, or give dev
  containers a join key so they add themselves every time they start.
  Uninstalling a worker is a click in the UI.
- **Projects.** A project is a name, a folder and the worker it is on.
  Sessions start in a project, and the lists show every project or one.
- **Routines.** A prompt you keep. A slash and its name puts it in any
  message box (`/review-pr`); with a schedule it also starts a session in a
  project by itself — every weekday at nine, every hour — in your time zone,
  with a model of its own if you like.
- **Full trace, live.** Every message, reasoning block, tool call, approval,
  model switch and usage record is stored in SQLite and streamed live.
  The pictures an agent looks at — an image it reads, a screenshot a tool
  takes — are in the conversation.
- **Steer while it works.** Reply, queue a follow-up, inject a correction
  into the running turn, stop it, change the model, approve or deny tool
  requests, answer the agent's questions.
- **Fork and edit.** Fork a conversation above any message you sent, or
  edit the message: it is sent again in a fork, and the agent there
  remembers only what came before it. The original stays as it was.
- **Side questions.** `/ask` gets an answer from the conversation without
  adding to it: handy for follow-ups that the agent need not remember.
- **Your own commands.** `!npm test` runs in the session's folder without
  asking the agent; it is told what was printed with your next message.
- **Screenshots.** Paste a picture into the message box and the agent sees
  it.
- **Spending.** Under Settings: what every project used and cost — today,
  this week, the last thirty days and ever — with a bar per day or per week.
- **Slash commands and shortcuts.** `/model`, `/stop`, `/files`, `/new`, …
  and the agent's own (`/compact`, `/review`, `/usage`, …) from one menu; a
  command palette (Ctrl/⌘ K) and keys for everything frequent (`?` lists
  them).
- **Files.** Browse a session's folder, edit text with syntax colours, view
  pictures, upload and download.
- **Changes and reviews.** Uncommitted diff, diff since the session started,
  and branch versus base, with pictures shown before and after; optional
  per-session git worktrees. Comment on lines of the diff or of a file and
  send the comments as one review.
- **Voice.** Dictate messages, have replies read aloud, or hold a hands-free
  conversation with Shepherd that you can interrupt as you would a person.
  Speech runs on the server's own CPU.
- **Updates.** The server tells you when a release is out and what changed;
  one click or `shepherd update` installs it, and workers follow by themselves.
- **Passkey sign-in.** No passwords.
- **Single static binaries.** One file for the server (web UI included), one
  for the worker. They run on any Linux distribution, x86_64 or aarch64.

[docs/FEATURES.md](docs/FEATURES.md) has the full list;
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how it is built and why.

## Install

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
check them with `sha256sum -c SHA256SUMS`, or [build from source](#development).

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

## Quick start

After installing, open the address the installer printed (by default
http://localhost:7700), enter the registration token and create a passkey.
(Without the service, start the server with `shepherd`; it prints the token.)
Then:

1. Under **Projects**, add the folder of a project (on the server itself, or
   on a machine you added under **Workers**).
2. Click **Shepherd** and tell it what you want done, for example *"Start a
   session in webshop that adds input validation to the checkout form, and
   another one that writes tests for the cart."*
3. Its sessions appear next to the conversation. Open one to read its trace,
   browse its files or see its changes, and reply or steer whenever you like
   — or let Shepherd do it.

**New session** starts one yourself: say what to do and pick the project.
The **Board** shows all sessions side by side — of every project, or of the
one you choose in the navigation.

Try it without spending AI credits: `shepherd --mock` adds a scripted test agent.

### The message box

Enter sends, Shift+Enter starts a new line (Settings can swap that). While
the agent works, a message steers the running turn; **Queue** saves it for
afterwards (Alt+Enter). Type `/` for commands: the app's own (`/ask`,
`/model`, `/effort`, `/stop`, `/steer`, `/queue`, `/rename`, `/files`,
`/changes`, `/new`, `/trace`, `/voice`, `/help`, …) and those of the agent
(for GitHub Copilot: `/compact`, `/review`, `/usage`, `/context`, `/plan`,
…). `/ask <question>` is a side question: it is answered from the
conversation but does not become part of it. The up arrow brings back
earlier messages; `?` lists the keyboard shortcuts and Ctrl/⌘ K jumps to
any session or action.

Your [routines](docs/guide/routines.md) are in the same menu: `/` and the
name of one puts its prompt in the box.

A line that starts with `!` is not for the agent: `!git status` runs in the
session's folder, in your shell on that machine, and shows what it printed.
It needs no turn and can run while the agent works. The agent is told what
you ran and what it printed with your next message.

Paste a screenshot into the box (or drop a picture on it, or use the picture
button) to send it with your message.

### Reviewing what a session did

In **Changes**, point at a line and press the plus next to its number; in
**Files**, click a line number (or select lines and press Ctrl+Shift+M).
Write what should change. **Review** shows the comments collected so far
and sends them to the agent as one message that names the file and line of
each.

### Teaching Shepherd how you work

**Skills** holds the instructions Shepherd reads for particular kinds of
work — handing over work, reviewing, shipping. Change them or add your own;
Shepherd only reads a skill when a request calls for it, so they cost its
conversation nothing until then. Instructions that always apply go under
**Settings → Shepherd**, next to the default models.

### New device, or lost passkey

Run `shepherd token` on the server (for a `--system` install:
`sudo -u shepherd shepherd token --data-dir /var/lib/coding-shepherd`) and use the
printed token under **New device? Use a registration token** on the sign-in
page. Signed-in devices can add passkeys under **Settings**.

## Guides

How to set things up is in [`docs/guide/`](docs/guide/). Shepherd ships
with the same pages as skills, so it can answer these questions and walk
you through them too.

- [Workers](docs/guide/workers.md): add a machine with one command, sign
  its agent in, look after it and uninstall it.
- [Dev containers](docs/guide/dev-containers.md): containers that add
  themselves at every start, with a join key.
- [Port forwarding](docs/guide/port-forwarding.md): open what an agent
  runs on a worker as `localhost` on your own computer, with a worker there
  or a small Python script.
- [Projects](docs/guide/projects.md): the folders sessions run in.
- [Routines](docs/guide/routines.md): prompts you keep, by hand or on a
  schedule.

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
[changelog](CHANGELOG.md)).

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

## Voice

**Settings → Voice → Enable voice** downloads the speech models once (about
400 MB with the default models, into `<data-dir>/voice`) and loads them. After that, every
conversation has two extra buttons:

- the **microphone** dictates a message into the message box; assistant
  messages get a **read aloud** button;
- the **waveform** starts a hands-free conversation: just talk, and the reply
  is spoken sentence by sentence while it is still being written. Use it
  with Shepherd to start, check and steer sessions by voice. It goes on
  while you look at other sessions or pages; the navigation shows it and
  leads back.

In a conversation you interrupt as you would a person: talk over the reply
and it stops; the agent is told how far you heard it. A cough or a noise
does not cost the reply — it pauses and goes on. Saying "stop", clicking the
pulsing circle or pressing `S` ends the reading without a message; `M` turns
the microphone off. How long a pause ends your turn is a setting. Speaking
over the reply works best with headphones; on speakers it relies on the
browser's echo cancellation. The button always works.

| | Model | Notes |
| --- | --- | --- |
| Speech-to-text (default) | [Parakeet TDT-CTC 110M](https://huggingface.co/nvidia/parakeet-tdt_ctc-110m), int8 (CC-BY-4.0) | English, with punctuation. 10 s of speech in about 0.55 s on one thread (5% of a core). |
| Speech-to-text (choice) | [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), 4-bit encoder (CC-BY-4.0) | 25 European languages, the most accurate. 10 s in about 2 s on one thread. |
| Text-to-speech (default) | [Supertonic 2](https://huggingface.co/Supertone/supertonic-2) (66M parameters, OpenRAIL-M) | 10 voices, 44.1 kHz. Roughly 0.15–0.25 s for a sentence. |
| Text-to-speech (choice) | [Kokoro 82M](https://huggingface.co/hexgrad/Kokoro-82M) v1.0 (Apache-2.0), with the [misaki](https://github.com/hexgrad/misaki) lexicon | More natural. 8 American English voices, 24 kHz. Roughly 1.5 s for a sentence on four threads; about 335 MB to download. |

They run through ONNX Runtime on the CPU (the prebuilt runtime needs AVX2);
loaded, recognition and synthesis together use about 570 MB of memory with
the default models; Parakeet 0.6B v3 adds about 400 MB and Kokoro about
450 MB (both chosen under Settings → Voice). Audio travels only between your browser and your server.
Known limits: the default recogniser understands English only and writes
numbers as digits;
the browser's microphone access needs HTTPS (or localhost). Build with
`scripts/build.sh --no-voice` to leave voice out entirely.

## Security model

- **Sign-in:** passkeys only (WebAuthn, user verification required). Session
  cookies are `HttpOnly`, `SameSite=Strict`, `Secure` over HTTPS, and only
  their SHA-256 is stored. State-changing requests must carry the server's
  own `Origin`.
- **First account:** needs the registration token from the server's terminal
  (single use, 80 random bits). The system has one owner; later tokens add
  passkeys to that owner. Adding a passkey while signed in can only be
  finished by the sign-in that began it.
- **Strangers:** the port is open to anyone who can reach it, so nothing
  waits for a stranger without a deadline, connections are bounded well
  below what the process may open, and neither wrong tokens nor started
  sign-ins nor idle sockets on the worker link use anything up that the
  owner or a worker then lacks. This bounds what can be held, not how much
  is sent: limits per client address belong in the TLS proxy, which is
  where the clients' addresses are known. The proxy's own connections to
  clients are also the proxy's to time out — when the server ends a request
  that stalled, the proxy may still keep the client that sent it.
- **Workers:** join with a single-use, 15-minute code, or with a join key you
  created, and their own Ed25519 key pair. Every connection is a mutual
  challenge–response: the server verifies the worker's key, and the worker
  verifies the server's identity key that it pinned when it joined. A worker
  can only write to its own sessions. Removing a worker ends its access and
  uninstalls it; the order to uninstall is only taken from the server the
  worker pinned, after that server proved its identity.
  The handshake proves identities; privacy and integrity of the link come
  from TLS, so a worker refuses a plain `http://` server that is not on its
  own machine unless started with `--insecure`. The link turns browsers
  away and bounds what anyone can send before signing in.
- **Port forwarding:** a port of a worker's machine becomes `localhost` on
  another worker, or on a computer that runs the forwarding script. Only
  you make a forward (or Shepherd, when you ask). The bytes travel over
  the links that exist already, through the server, so no port is opened
  to a network anywhere: the far end connects to its own machine only,
  never to another host, and the near end listens on `127.0.0.1` only.
  The script joins with a single-use, 15-minute code and gets a token of
  which the server keeps the hash; that token can open connections for
  the ports you forwarded to that computer and nothing else, and removing
  the computer ends it. What is forwarded is readable by the server, as
  everything is that passes it, and reachable by every program and user
  of the machine that listens.
- **Join keys** are stored as hashes, shown once, never part of a URL, and
  revocable. A holder can add a worker under any name, and take the place of
  an *offline* worker that joined with the same key — that is what lets a
  rebuilt container come back. Sessions only reach such a worker if you (or
  Shepherd) start them there. The key is kept out of the environment of the
  agents a worker starts.
- **What a worker can do:** it runs coding agents as its user, in the
  folders of its projects. A project is never `/` or a home directory, and
  `--root` limits where projects may be; neither is a sandbox for the agent. By default agents act autonomously; turn on *Ask
  before running tools* to approve each command and edit. Treat Shepherd
  like a shell on your workers, and keep the server reachable only over
  HTTPS by people you trust.
- **Shepherd and what sessions write:** Shepherd reads the output of coding
  sessions, and a hostile repository can try to talk to it through that
  output. What sessions and workers report is reduced to plain single
  lines before Shepherd sees it; while it answers a session update without
  you, it can only act on the session the update came from; and it cannot
  approve tool requests unless you allow that in Settings. This narrows the
  risk and does not remove it: run agents on code you do not trust on a
  worker of their own (a container), not on the server itself.
- **Files:** the file browser is confined to the session's folder on the
  worker (no `..`, no links leading out, no `.git`). Downloads are always
  served as attachments under a sandbox policy, so a file from a repository
  can never run as a page of the site.
- **Agent sign-in:** signing GitHub Copilot in from the Workers page relays
  only the one-time code; the resulting credentials stay with the Copilot
  CLI on that machine and never reach the server. Claude Code signs in on
  its own machine; its instructions reach it over its standard input, never
  on a command line other users could read.
- **Updates:** the installer verifies SHA-256 checksums; a worker only
  installs a build its own server signed, and never an older one.
- **Sessions of the UI:** removing a passkey signs out the device that used
  it, and **Sign out everywhere else** ends every other sign-in. A sign-in
  that ends takes its open live updates and voice conversation with it.
- **Audit log:** sign-ins, rejected attempts, passkey changes, enrollments,
  join keys, agent sign-ins, settings, skills and updates are recorded under
  **Settings**.
- **Data at rest:** the data directory (`~/.local/share/coding-shepherd` by
  default, `/var/lib/coding-shepherd` for a `--system` install) and the
  settings file are owner-only. Worker keys are stored with mode `0600`.

## Development

Requirements: Rust 1.100+ and Node 26+ (LTS).

```sh
cd web && npm ci && npm run build && cd ..   # the web UI (the server embeds web/dist)
cargo run -p shepherd-server -- --mock       # server with a scripted agent that spends no credits
cargo test --workspace                       # unit and integration tests
scripts/e2e.sh                               # end-to-end tests: API and browser, mock agent
scripts/build.sh                             # static release binaries in ./dist
scripts/deploy.sh me@testbox                 # build and install on a test machine over SSH
```

For UI work, run `npm run dev` in `web/` and start the server with
`--public-url http://localhost:5173` so passkeys match the dev origin.

`scripts/e2e.sh` runs two suites against throwaway servers with the scripted
agent:

- `scripts/smoke.mjs` drives the public API with its own software passkey
  and real worker processes: registration, sessions, steering, permissions,
  the live stream, files, slash commands, the orchestrator, worktrees,
  search, enrollment, join keys, agent sign-in, worker self-update.
- `e2e/` holds the [Playwright](https://playwright.dev) tests of the web UI,
  one file per feature. They need a browser: `npx playwright install chromium`
  in `e2e/`, or `SHEPHERD_E2E_CHANNEL=chrome` to use an installed Chrome.
  With `SHEPHERD_VOICE_MODELS` set they also cover dictation and read-aloud.
  What only computes (what a `/` or a `!` means, how spending is put into
  days and bars) is tested there without a browser, in `logic.spec.ts`.

The voice crate has its own tests against the real models when
`SHEPHERD_VOICE_MODELS` points at a directory (missing models are downloaded
into it, about 520 MB):

```sh
SHEPHERD_VOICE_MODELS=/tmp/voice-models cargo test -p shepherd-voice
```

`scripts/build.sh --target aarch64-unknown-linux-gnu` cross-compiles (with
`gcc-aarch64-linux-gnu` and `g++-aarch64-linux-gnu` installed). The binaries
link glibc statically (`crt-static`), which is what lets the server carry the
ONNX Runtime used for voice and still be a single portable file.

### Continuous integration and releases

Every push and pull request runs formatting, clippy, the TypeScript checks,
shellcheck, all Rust tests, the voice model tests and the end-to-end tests,
then builds the static binaries for x86_64 and aarch64 and tests the
installer against them: binaries only, the personal user service, updating,
taking over a Code Orchestrator install, and the system-wide service.

To release, bump `version` in `Cargo.toml`, move the `Unreleased` notes in
[CHANGELOG.md](CHANGELOG.md) under the new version, and push a tag:

```sh
git tag v0.3.0 && git push origin v0.3.0
```

The same pipeline then publishes the binaries, `install.sh`, `release.json`
(the version and its notes, which running servers read) and `SHA256SUMS` as
a GitHub release.

## Contributing

Issues and pull requests are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md).
Please report security problems privately as described in
[SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
