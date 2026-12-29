# Security model

What protects your machines, and what does not. To report a problem, see
[SECURITY.md](../SECURITY.md).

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
- **Terminal:** a session's terminal is your shell on its worker, as the user
  the worker runs as — what an agent there can do, you can do by hand. It is
  opened by a button only, belongs to the sign-in that opened it, and ends
  with it, along with what runs in it. Another site cannot type into it:
  there is no WebSocket, and every request is checked like any other change.
  What programs print is drawn as text and cannot reach the clipboard, the
  page or the shell's input. The security log records that a terminal was
  opened and ended, never what was in it; the server holds the last 512 kB in
  memory while it is open, and can read it, as it can everything that passes
  it. Agents run as the same user and could read along on the machine
  itself: on a worker with code you do not trust, do not type secrets.
- **Agent sign-in:** signing GitHub Copilot in from the Workers page relays
  only the one-time code; the resulting credentials stay with the Copilot
  CLI on that machine and never reach the server. Claude Code signs in on
  its own machine; its instructions reach it over its standard input, never
  on a command line other users could read.
- **Updates:** the installer verifies SHA-256 checksums; a worker only
  installs a build its own server signed, and never an older one.
- **Sessions of the UI:** removing a passkey signs out the device that used
  it, and **Sign out everywhere else** ends every other sign-in. A sign-in
  that ends takes its open live updates, voice conversation and terminals
  with it.
- **Audit log:** sign-ins, rejected attempts, passkey changes, enrollments,
  join keys, agent sign-ins, terminals, settings, skills and updates are recorded under
  **Settings**.
- **Data at rest:** the data directory (`~/.local/share/coding-shepherd` by
  default, `/var/lib/coding-shepherd` for a `--system` install) and the
  settings file are owner-only. Worker keys are stored with mode `0600`.
