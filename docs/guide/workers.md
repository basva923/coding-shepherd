# Workers

A worker is the small program that runs agents on a machine. A machine has
**one worker**, running as a service of the user the agents work as; it
connects to the server by itself, so the machine needs no open port. The
server has a worker of its own, **This server**. Workers run on Linux
(x86_64 and aarch64).

## Adding a machine

1. In the app: **Workers → Add worker** (or `shepherd enroll` on the
   server). It shows a command with a one-time code:

   ```sh
   curl -fsSL https://shepherd.example.com/join.sh | sh -s -- --code <code>
   ```

2. Run that exact command on the machine, as the user the agents should
   work as. It downloads the worker from the server (checksum verified),
   creates the machine's key pair, registers it with the code and starts
   the service `shepherd-worker.service` (a background process where
   systemd is not available). Either way, a worker that falls over is
   started again.
3. The worker appears on the Workers page. Add its projects (see
   [projects](projects.md)) and sign its agent in (below).

The code works once and expires after 15 minutes. It is an argument of the
script, never part of the address. Running the command again is safe: a
machine that already joined just makes sure its worker runs.

Options, after the code:

- `--name <name>`: the name to show (default: the host name).
- `--project <dir>`: add a folder as a project right away (repeatable).
- `--root <dir>`: only allow projects inside this folder (repeatable).
- `--proxy <url>`, `--no-proxy <hosts>`: reach the server and the models
  through an HTTP proxy (default: `HTTPS_PROXY`, `NO_PROXY`).
- `--env-file <file>`: read `SHEPHERD_JOIN_KEY`, agent tokens and proxy
  settings from a `KEY=VALUE` file.
- `--dir <dir>`: a second worker with its own identity, for another server.
- `--mock`: add the scripted test agent; `--no-auto-update`: do not follow
  the server's version; `--insecure`: allow a plain `http://` server that is
  not on the same machine.

Machines that should add themselves at every start, such as dev containers,
use a join key instead of a code: see [dev-containers](dev-containers.md).

## Signing the agent in

An agent that is not signed in shows a **Sign in** button on the worker's
card: GitHub Copilot gives a code to enter at GitHub. Otherwise, on the
machine:

- GitHub Copilot: `copilot login`, or `COPILOT_GITHUB_TOKEN` in the
  worker's environment.
- Claude Code: `claude auth login`, or `CLAUDE_CODE_OAUTH_TOKEN` (from
  `claude setup-token`) or `ANTHROPIC_API_KEY`.

The agent's CLI must be installed on the machine (`npm install -g
@github/copilot`, or Claude Code). The worker's card shows each agent's
version and offers to update it.

## Looking after a worker

- On the machine: `shepherd-worker status`, `shepherd-worker update`.
  Settings are in `~/.config/shepherd-worker/config.json`, session records
  in `~/.local/state/shepherd-worker`.
- A worker reconnects by itself and updates itself to the server's version.
- **Uninstall:** the bin on its card, or `shepherd-worker uninstall` on the
  machine. It removes its service, identity, session records and program;
  worktrees stay, as they may hold uncommitted work. Its projects go with
  it and its sessions are archived. An offline worker is removed at once
  and uninstalls itself when it next connects.
