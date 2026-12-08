# Port forwarding

A program that listens on a worker's machine — the application an agent
just started on port 3000 — can be opened in the browser on another of your
machines as `http://localhost:3000`. Nothing is exposed: the connection
travels over the links the machines already have with the server, and both
ends only touch their own `localhost`.

A forward says: this port of this worker, on that port of that machine.
The machine that listens is one of two things:

- **another worker**, such as the one on your laptop (see
  [workers](workers.md));
- **a computer with the forwarding script**, for a laptop on which a worker
  cannot be installed.

## Forwarding a port

**Workers → Port forwarding → Forward a port**: choose the worker the
program runs on, its port, the machine to forward to, and the port there
(the same one unless you say otherwise; 1024 or higher). Then open
`http://localhost:<port>` on that machine. Shepherd does the same when
asked: "forward port 3000 of the build box to my laptop".

The list shows each forward and whether its machine listens. *The port is
in use* means another program has it on that machine: choose another port
there. A forward stays until you remove it, also across restarts. Removing
it closes the port.

## A computer without a worker

1. **Workers → Port forwarding → Add a computer without a worker**, and
   give it a name. You get a download and a command with a one-time code
   (valid for 15 minutes).
2. On that computer, save `shepherd-forward.py` and run the command:

   ```sh
   python3 shepherd-forward.py https://shepherd.example.com --code <code>
   ```

3. From then on, start it with `python3 shepherd-forward.py` whenever you
   want the forwarded ports; stop it with Ctrl-C.

The script is one file and needs Python 3.8 or later, nothing else. It
makes one outgoing HTTPS connection to the server,
through the system's proxy when there is one, and listens on that
computer's `127.0.0.1` only. It runs no agents and no commands. Its token
is kept in `~/.config/shepherd-forward/config.json`, readable by you alone
(`--config <file>` for another place or a second server; `--cafile <pem>`
when the server's certificate is from an authority of your own).

**Remove** on the computer's row makes its token worthless and stops what
was forwarded to it.

## What to know

- A forwarded port is reachable by every program and user on the machine
  that listens, as any local port is.
- Only ports of the worker's own machine can be forwarded, not other hosts
  on its network.
- Forwarding to **This server** makes the port `localhost` on the server.
