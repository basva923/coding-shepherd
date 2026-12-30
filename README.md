<div align="center">

<img src="web/public/favicon.svg" width="72" alt="">

# Coding Shepherd

**Run a flock of AI coding agents on all your machines, from one browser tab.**

Say what you want done. Shepherd starts the coding agents, keeps an eye on
them, and comes back to you when one is finished or needs an answer.

[![CI](https://github.com/basva923/coding-shepherd/actions/workflows/ci.yml/badge.svg)](https://github.com/basva923/coding-shepherd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/basva923/coding-shepherd?sort=semver)](https://github.com/basva923/coding-shepherd/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[**Install**](#install) · [What it does](#what-it-does) · [Quick start](#quick-start) · [Documentation](#documentation)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/shepherd-dark.webp">
  <img src="docs/images/shepherd.webp" alt="A conversation with Shepherd: one request became three coding sessions, and Shepherd reports that the first is done. The navigation lists the sessions that need you, those that are working and those that are done.">
</picture>

</div>

Works with **GitHub Copilot CLI** and **Claude Code**, with the accounts you
already have. Self-hosted, open source, and a single binary to install.

## Why

One coding agent in a terminal is easy. Five of them, over a server, a
laptop and two dev containers, is a day of switching between SSH and tmux to
find out which one has been waiting for you since lunch.

| Without | With Coding Shepherd |
| --- | --- |
| Connect, enter the container, open tmux, start the agent, type the task | Tell Shepherd, or press **New session** |
| Look through terminals to see who is stuck | One list: **Needs you**, **Working**, **Done** |
| Read a diff in one window, explain it in another | Comment on the lines and send the review to the agent |
| Tied to the machine the agent runs on | Any browser, your phone included, or your voice |

## Install

On Linux, as yourself; no root needed:

```sh
curl -fsSL https://github.com/basva923/coding-shepherd/releases/latest/download/install.sh | sh
```

It checks the download, starts Coding Shepherd as a service of your account,
and prints the address to open and a one-time token to sign in with.

You need `git`, `curl` and at least one agent, installed and signed in:
[GitHub Copilot CLI](https://docs.github.com/copilot/how-tos/set-up/install-copilot-cli)
or [Claude Code](https://code.claude.com/docs). That goes for the server,
where Shepherd itself runs, and for every machine you add later.

**Only want to look?** This installs the programs without a service, and adds
a scripted *Test agent* that you can choose for a session. It spends no AI
credits:

```sh
curl -fsSL https://github.com/basva923/coding-shepherd/releases/latest/download/install.sh | sh -s -- --no-service
~/.local/bin/shepherd --mock
```

[More about installing](docs/INSTALL.md): HTTPS and other devices, a shared
server, proxies, updates, uninstalling.

## What it does

### See every agent at once

The board shows all sessions side by side, those that wait for you first.
Approve a command, answer a question or steer the work without leaving it.

![The board: one session asks to approve a command, another asks a question with three answers to choose from, and others are working](docs/images/board.webp)

### Review like a colleague

See what a session changed, comment on the lines, and send your comments to
the agent as one review.

![The changes of a session as a diff, with a review comment under a line](docs/images/changes.webp)

### Answer from anywhere

<img align="right" width="250" src="docs/images/phone.webp" alt="A session on a phone: the agent asks a question and offers three answers">

An agent that waits for an answer costs you nothing but a tap.

- **On your phone.** The whole app works in a mobile browser.
- **By voice.** Talk with Shepherd hands-free, and interrupt it as you would
  a person. Speech is recognised on your own server, not in a cloud.
- **With passkeys.** No passwords, for you or for anyone to steal.

And while you are away:

- **Nothing is lost.** Every message, step and approval is stored and can be
  searched, also after a restart or a lost connection.
- **Machines add themselves.** One command adds a server; a join key lets a
  dev container return by itself each time it is rebuilt.
- **Work stays apart.** Give a session its own git worktree, and several
  agents can work in one repository.

<br clear="right">

### Let it run by itself, and know what it costs

| Routines: prompts on a schedule | Spending: per project, per day |
| --- | --- |
| ![Routines: a triage every weekday morning, a dependency check every night, and a prompt to use by hand](docs/images/routines.webp) | ![Spending: a bar for every day, divided by project](docs/images/spending.webp) |

There is more: fork a conversation, edit files, open a terminal, forward a
port to your own computer, teach Shepherd how you work. [The full list](docs/FEATURES.md).

<sub>The pictures show the real app with made-up projects.</sub>

## Quick start

1. Open the address the installer printed (http://localhost:7700 unless you
   chose another), enter the token and create a passkey.
2. Under **Projects**, add the folder of a project.
3. Click **Shepherd** and say what you want done, for example:

   > Start a session in webshop that adds input validation to the checkout
   > form, and another one that writes tests for the cart.

The sessions appear in the navigation. Open one to follow it, or leave it to
Shepherd. To use another machine, add it under **Workers** with one command.

## How it works

```mermaid
flowchart LR
    you["You<br/>browser, phone, voice"] <--> server["Coding Shepherd<br/>server, with Shepherd"]
    server <--> a["Worker<br/>your server"]
    server <--> b["Worker<br/>your laptop"]
    server <--> c["Worker<br/>a dev container"]
    a --- agents["Copilot CLI, Claude Code<br/>in your project folders"]
    b --- agents
    c --- agents
```

Every machine runs a small **worker** that connects to your server by
itself, so no machine has to open a port. Sessions run in the folders of your
**projects**, and what they do is mirrored to the web UI.

Agents work with the rights of your account, and by default without asking.
Turn on *Ask before running tools* to approve what they do, and read the
[security model](docs/SECURITY-MODEL.md) before you open the server to other
devices.

## Documentation

| | |
| --- | --- |
| [Installing and running](docs/INSTALL.md) | Options, HTTPS, proxies, updates, a lost passkey |
| [Using it](docs/USING.md) | The message box, reviews, skills, voice |
| [Workers](docs/guide/workers.md) and [dev containers](docs/guide/dev-containers.md) | Adding machines |
| [Projects](docs/guide/projects.md), [secrets](docs/guide/secrets.md), [routines](docs/guide/routines.md), [port forwarding](docs/guide/port-forwarding.md) | One guide each; Shepherd knows them too, so you can also ask |
| [Security model](docs/SECURITY-MODEL.md) | What is protected, and how |
| [Features](docs/FEATURES.md), [architecture](docs/ARCHITECTURE.md), [changelog](CHANGELOG.md) | Everything it does, how it is built and why, what is new |

## Contributing

Bug reports, ideas and pull requests are welcome.

- **Found a bug or miss something?** [Open an issue](https://github.com/basva923/coding-shepherd/issues/new/choose).
- **Want to change the code?** For more than a small fix, open an issue
  first. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build, test and
  send a change; no AI credits are needed for any of it.
- **Found a security problem?** Report it privately, as
  [SECURITY.md](SECURITY.md) describes.

## License

[MIT](LICENSE)
