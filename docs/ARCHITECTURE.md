# Architecture

This document records how Coding Shepherd is built and — more importantly —
why. Keep it current: a change that alters a design described here updates
this file in the same commit.

## The shape of the system

```
 browser ──HTTPS──▶ shepherd (server)
   REST + event stream     ├─ web UI (embedded), REST API, live event stream
                           ├─ SQLite: projects, sessions (and how far each was read),
                           │          events and their pictures, full-text index,
                           │          audit log, settings, skills, routines, what was spent
                           ├─ hub: live state of workers, projects and sessions
                           ├─ routines: sessions started on a schedule
                           ├─ forwards: ports of workers as localhost elsewhere
                           ├─ voice: speech-to-text / text-to-speech on CPU, and
                           │         the spoken conversation with a session
                           ├─ built-in worker ── Shepherd (the orchestrator) + local sessions
                           └─ worker link (WebSocket, mutually authenticated)
                                 ▲
 shepherd-worker (one per machine or dev container) ──┘
   ├─ one actor per session, with a durable event spool
   ├─ agent backends: GitHub Copilot CLI (JSON-RPC), Claude Code
   │  (stream-JSON), a scripted mock
   ├─ confined file access, git diffs and worktrees
   ├─ commands of the user's own, run in a session's folder
   ├─ forwarded ports: listening on localhost, or connecting to it
   └─ self-update from its server; agents updated by their own CLI
```

One person owns a server. Machines and containers each run one worker that
dials *out* to it, so nothing needs to reach into them. Agents run on
workers; the server stores what they do and serves the UI.

Three nouns carry the model, and each is owned in one place:

- A **worker** is a machine: one program, one identity, one service of the
  user the agents work as. It knows which agents it has.
- A **project** is a name, a folder and the worker the folder is on. It
  lives on the server.
- A **session** is a conversation with an agent. A coding session belongs
  to a project, and that is what says where it runs.

| Part | Role |
| --- | --- |
| `crates/protocol` | Wire messages between server and workers, the backend-neutral event model, the frames of forwarded connections, and small shared helpers (encoding, ids, Ed25519 signing, logging, proxy rules). |
| `crates/worker` | The worker: session actors, backends, file access, git, the link to the server, self-update, and the `shepherd-worker` command. Also embedded in the server as the built-in worker. |
| `crates/server` | The `shepherd` command: HTTP API, live stream, SQLite storage, passkey authentication, the hub (workers, projects, sessions), the orchestrator's tools and skills, routines and their schedules, the ledger of what was spent, port forwarding and its script, settings, worker distribution, updates, live voice, the embedded UI. |
| `crates/voice` | On-device speech-to-text and text-to-speech. |
| `web/` | The React UI (Vite + TypeScript; React is the only runtime dependency, plus Mermaid, loaded only to draw a diagram). |
| `e2e/` | Playwright tests of the UI. |

## Principles

- **Few dependencies.** A dependency is added when it is really needed or is
  a well-known security building block (`ring`, `rustls`). WebAuthn
  verification, CBOR, Markdown, the diff view, syntax highlighting, the code
  editor, the charts, the voice activity detector, the JSON-RPC client, the
  proxy tunnel, the tiny HTTP client the worker updates with, cron schedules
  and the reader of time zone files are small purpose-built modules here.
  Mermaid is the exception: laying out a dozen kinds of diagram is a product
  of its own, and agents write Mermaid because it is what everyone renders.
  The worker's TLS uses rustls on `ring`, installed in one place
  (`tls::install_crypto`). rustls 0.23.48 deprecated `ring` for lacking
  post-quantum key exchange; its replacement, aws-lc-rs, needs a C/CMake
  toolchain in the static cross builds, so moving is a separate decision.
- **Stable toolchains.** Rust stable and the current Node LTS; dependencies
  at their latest stable release (a pre-release only where no stable one
  exists, such as `ort`).
- **Designed for production amounts.** Lists are served from memory, traces
  are paged, text is windowed, files travel in parts, writes are batched,
  and everything a stranger or a worker can send is bounded.
- **Every input is hostile.** Paths, names, tokens, worker messages, model
  output and uploaded files are validated where they enter.
- **A feature with a bad design is refused**, and a better design proposed.
  Examples are at the end of this document.

## Events are the source of truth

A session is an append-only list of events (`crates/protocol`: `Event`,
`kind`). The worker that runs the session assigns each event a per-session
sequence number. Everything else is derived:

- The server stores `(session, seq)` idempotently and folds events into a
  session summary (`hub::reduce`): state, title, preview, usage, and what
  of it is news to the owner (see *What needs you*).
- A worker appends each event to a local spool before sending it and only
  forgets it after the server confirms it is committed. After a disconnect
  or a restart of either side it replays what the server lacks. Traces can
  therefore never have gaps, duplicates or reordering.
- Events are backend neutral. A backend maps what its agent emits onto the
  kinds in `kind`; unmapped events are kept as `raw` (by type only when
  large), known bookkeeping is dropped. Traces are stored for good, so what
  goes in is chosen with care: no system prompt, and an event that would be
  larger than a megabyte keeps only the ends of its long texts.
- Streamed text (`*_delta`), context size and intent are *live* events:
  pushed to viewers, never stored.
- Not everything in a trace is the agent's doing: a step says so when it was
  the user's (`tool_start` with `by: "user"`, see *Commands of the user's
  own*), as a message says where it came from.
- A message that began a turn carries a name (`user` with `id`), which the
  agent keeps with the message in its own record of the conversation: the
  one link between a place in a trace and a place in that record (see
  *Forks*).
- A streamed preview has a place in the trace: the UI remembers the last
  stored event there was when its text began and draws it right after that
  one, so a thought that came between two tool calls stays between them
  whatever is stored later. The stored block replaces its preview by id, and
  a stored thought also by text: an agent may store a thought under another
  id than it streamed it with (Copilot, when the thought comes with the
  message), and a preview must not depend on every agent getting that right.
  A preview whose block never comes stays in its place until the turn ends.

## Pictures

An agent that reads an image file, or calls a tool that answers with a
screenshot, is shown a picture, and the conversation shows it too. A picture
is megabytes where the rest of a trace is text, and a session that tests a
web page looks at a hundred of them. So a picture is *named* by the event
that shows it and *kept* beside the trace (`protocol/image.rs`):

- **The event names it.** A `tool_end` (or a `user` message with pasted
  pictures) carries `images: [{id, mime, size}]`. The id is a hash of the
  bytes, so a picture a session looks at twice is one picture.
- **The bytes travel as events**, of kind `image`, in parts of half a
  megabyte that come before the event that names them. Being events is the
  point: the spool, the order, the acknowledgement and the replay after a
  disconnect hold for them without a second mechanism, and a picture is on
  the server whenever the event that shows it is. Parts keep a message on
  the worker link small, so other sessions' events are not held up.
- **One place on the worker** makes them (`session.rs`, `take_pictures`). A
  backend only says "this result came with these pictures" as its agent
  gave them — Claude Code as image blocks, Copilot as `binaryResultsForLlm`
  or the blocks of an MCP result — live and when a transcript is imported
  (Copilot's log holds the bytes once, as `session.binary_asset`, and
  results name them; the importer puts them back). What the agent calls
  the type does not count: the bytes must start as a PNG, JPEG, GIF or
  WebP — formats a browser draws without running anything — and be at most
  8 MB.
- **The server takes the bytes out as events arrive** (`images.rs`), before
  the events are folded, pushed to browsers, indexed or stored, and writes
  them to a table of their own in the same transaction as the events. The
  trace keeps that a part arrived (`{id, mime, size, offset, bytes}`), so it
  has no gaps and stays text: a page of it costs the same with or without
  pictures. A worker is not trusted here either — ids, types, sizes and
  where a part says it belongs are checked, and what does not fit is
  dropped.
- **A page fetches a picture when it comes on screen**
  (`components/Picture.tsx`), from `GET /api/sessions/{id}/images/{image}`.
  Like every file, it is handed out as an opaque download under a `sandbox`
  policy and drawn in the page from the bytes, as one of the four types. In
  a conversation a picture has a fixed height, so nothing moves when it
  arrives.
- **A worker that is cut off does not fill up.** Events wait in memory
  until the server has them. Text may pile up for hours; once the pictures
  that wait pass 48 MB, further events come without theirs until the server
  is back.
- A picture is deleted with its session. Nothing else removes it: traces
  are stored for good, and a picture is part of what happened.

**A picture sent with a message** — a screenshot pasted into the message
box — takes the same road, from the other end (`worker/pictures.rs`):

- **The picture goes first, the message names it.** The page uploads each
  picture (`POST /api/sessions/{id}/pictures`), the server checks what it is
  by its bytes and passes it on to the session's worker in parts
  (`Request::Picture`), and only then is the message sent, with the ids
  (`ToWorker::Send { images }`). A message on the worker link stays small,
  and a picture that is refused is refused before anything was said.
- **It waits on the worker, in memory, for a moment.** Nothing is written
  to the machine, least of all into the repository. What waits is bounded
  (96 MB on a worker, a quarter of an hour): a message that never comes
  leaves nothing behind. A message that names a picture that is not there
  is not sent, and says so.
- **From there it is a picture like any other.** The session's actor puts it
  in the `user` event, where `take_pictures` takes it out again: parts as
  `image` events, the message naming them, the spool, the replay, the
  server's table. And it hands the bytes to the agent with the message —
  to Copilot as a `blob` attachment of `session.send`, to Claude Code as an
  image block of the user message. The seam grew by one argument
  (`BackendSession::send(text, mode, pictures)`).
- **The browser makes it sendable** (`web/src/attachments.ts`). The four
  kinds an agent takes go as they are. Anything else the browser can draw —
  a screenshot of a very large screen, a photo, a bitmap — is drawn again,
  smaller if need be, instead of being refused for its size.

The same component draws the pictures of the file browser, of a Markdown
text and of the diff. A picture in a text (`![…](path)`, in an agent's
answer or in the preview of a Markdown file) is shown when it is a file of
the session, fetched through the file API with its confinement; an address
elsewhere becomes a link. Reading a conversation never makes the browser
ask another server for anything.

## The worker

- **One actor per session** (`session.rs`) is the only writer of that
  session's sequence, which gives a total order without locks.
- **Making a worktree never holds up the actor** (`worktree.rs`). `git
  worktree add` runs the repository's `post-checkout` hook, which may install
  packages for minutes. It runs in a task of its own, in its own process
  group, and reports to the actor, which shows it as an ordinary step of the
  trace (`tool_start`, `tool_delta`, `tool_end` with the name `worktree`) —
  so it streams, is stored and is shown everywhere a tool call is, without a
  new kind of event. A line that rewrites itself (`Updating files: 42%`) is
  an `intent`: live only, and not part of the output. Because streamed text
  is not stored, and an install can print a line and then nothing for
  minutes, the end of the output is repeated every two seconds (`recap`) for
  a viewer that came later. Meanwhile the actor
  takes acknowledgements, Stop and Close, and records messages; whatever needs the directory waits
  in order, and file and diff requests are told that it is not ready. The
  worktree is recorded before it is made, so deleting the session removes it
  whatever happened, and the state is stored as `starting`, so an update of
  the worker waits and a restart is noticed. (The same step makes a worktree
  again that was cleared away while its session was archived: see
  *Archiving*.)
- **Backends behind one seam** (`backend.rs`): `send`, `abort`, `set_model`,
  approvals, answers, `commands`, `aside`. The Copilot backend
  (`copilot.rs`) speaks the Copilot SDK's JSON-RPC protocol to one shared
  `copilot --server --stdio` process. The Claude Code backend (`claude.rs`,
  below) drives one `claude` process per session. The mock backend
  (`mock.rs`) is a scripted agent that exercises every event kind — and, as
  an orchestrator, really calls the orchestration tools — so the whole
  product is testable without credits.
- **A turn that ends takes its requests with it.** What a session waits
  for (an approval, an answer) belongs to the turn that asked. However the
  turn ends (finished, failed, stopped), nothing of it is waited for
  afterwards: the server (`open_requests`), the page (`openPermissions`,
  `openQuestion`) and every backend hold to that. A backend keeps its own
  list of what the agent is blocked on, because that list turns "running"
  into "waiting"; it empties the list where it reads the agent's events, in
  their order, so that a request of the next turn is never taken for one of
  the turn before. Both agents' backends also follow the CLI's own account
  of each request (Copilot's `permission.completed`, Claude Code's
  `control_cancel_request`): one that is settled without us (a rule of the
  agent's own, its terminal, a stopped turn) is recorded as decided by
  `agent`, or as `expired` when nobody decided, and is not waited for. A
  CLI reports a withdrawn request before or after it reports the turn's
  end, or not at all (an unanswered question), which is why both the event
  and the end of the turn clear it. A list that kept a request of a stopped
  turn made every later turn of that session say it waited for an approval
  while the agent worked, and showed the stopped command as asking again.
- **A call that says it failed has failed.** The CLI answers `session.abort`
  and a permission decision with `success`; `false` is an error for the
  trace ("could not stop: ..."), not a silent no. A decision that never
  reached the CLI can be made again.
- **The Copilot CLI moves fast.** We build against the latest version (its
  API schema ships with it). Stable methods are used for the core; the
  experimental ones (`session.commands.*`, `account.deviceCodeLogin.*`,
  `sessions.fork`) only for features that degrade to "not available" when
  they change.
- **Which agent.** A worker offers every agent it finds. A session names its
  agent; when it does not, the owner's choice in Settings applies (one for
  coding sessions, one for Shepherd), else the first ready one of GitHub
  Copilot, Claude Code and the mock. Settings always offer Copilot and
  Claude Code, also when no worker online has them. A conversation keeps
  the agent it started with: agents cannot take over each other's
  conversation state, so switching mid-conversation would silently drop
  context.
- **Context windows are a choice of the model, not a model.** Copilot runs
  some models (Claude Opus among them) with a standard window unless a
  session asks for its long-context tier (`contextTier`), which is priced
  apart. A model in a worker's list carries its `tiers`, default first, with
  their sizes as Copilot publishes them (`billing.tokenPrices.longContext`:
  prompt budget plus output budget); a session's spec carries the one it
  runs with, and `set_model` passes it on every switch, because a switch
  without it falls back to the default. The session panel always sends an
  explicit tier for that reason. Switching to a model without the tier
  clears it in the hub, for every client at once, so the switch does not
  fail. Claude Code has no tiers: its larger window is a model of its own
  (`[1m]`). The context meter takes its limit from the agent while it runs,
  so it shows the window the session really has.
- **One worker per machine.** It keeps its identity in
  `~/.config/shepherd-worker` and its session records in
  `~/.local/state/shepherd-worker`, and runs as one systemd user unit,
  `shepherd-worker.service` (a detached process where there is no systemd).
  The worker has no idea of projects of its own: a session arrives with the
  folder to work in. So adding a project never touches the machine, and a
  machine with ten projects has one identity to trust, one connection, one
  process to update and one thing to uninstall. `--dir` keeps a second
  worker apart from the first (another server, the tests), with a unit named
  after its directory.
- **A project is a folder, never a whole machine.** The worker is what
  checks that (`check_project_folder`): when the server asks whether a
  folder can be a project (`Request::CheckFolder`, which also answers with
  the folder's real path, so one folder is one project however it was
  spelled), when a machine names folders as it joins (`--project`), and
  again when a session starts. `/`, a home directory and anything above one
  are refused: an agent that starts in a home directory has the user's keys
  and every other project in front of it. With `--root` the owner of the
  machine limits projects to folders of their choosing — a limit the server
  cannot lift, and that the folder picker respects. Neither is a sandbox:
  what an agent may do once it runs is decided by approvals.
- **Uninstalling is the server's to order.** When the owner removes a
  worker, the server sends `ToWorker::Uninstall` and the worker removes
  itself from its machine: service, identity, session records and — when no
  other worker uses it — the program (`install::uninstall_self`). Worktrees
  stay, since they may hold work nobody committed. The order is taken by
  the link, not by the session dispatcher: it only gets there after the
  signed handshake with the server the worker pinned, so nothing else on the
  network can uninstall a worker. A worker that runs as a service takes its
  unit out of systemd first and has systemd stop it last; it is not started
  again. `shepherd-worker uninstall` on the machine does the same from that
  side and tells the server (`ToServer::Leave`), so removing a worker is one
  action whichever end it starts at.
- **One process per worker**, enforced with a file lock: two processes with
  one identity would keep replacing each other's connection.

## Commands of the user's own

A line that starts with `!` in the message box is not a message: it is a
command the user runs themselves in the session's folder (`worker/shell.rs`).
"Run the tests" should not cost a turn, a model call and a minute; and
"fix what failed" should not need the output pasted back.

- **It is the user's, and only the user's.** The page tells apart what is
  typed (`web/src/slash.ts`) and calls an endpoint of its own
  (`POST /api/sessions/{id}/shell`). Text that reaches a session any other
  way — from Shepherd, a routine, a spoken sentence — is a message, however
  it starts. No tool of Shepherd's leads to `Hub::shell`. It adds no power:
  a signed-in owner already runs anything through an agent.
- **A step of the trace, not a new kind of event.** The session's actor
  records it as `tool_start` / `tool_end` named `shell` with `by: "user"`,
  and streams its lines as `tool_delta` — so it is stored, searched, paged
  and replayed like every step, and the page only has to draw it as the
  user's (`ShellCommand` in `Trace.tsx`). Like the worktree's set-up, the
  end of the output is repeated every two seconds for a page that came
  later.
- **Not a turn.** No message is recorded, the state of the session does not
  change, no agent is attached. It runs while the agent works or rests, a
  few at a time per session, and never holds up the actor: the command runs
  in a task of its own and reports its lines (`proc.rs`, which the worktree
  set-up now shares: a program in its own process group, read line by line,
  stopped with everything it started).
- **The agent hears of it with the next message.** What ran, the end of
  what it printed and how it ended are put in front of the next message as
  the agent gets it (`shell::Told`) — once, bounded (8 kB per command, 24 kB
  in all, the oldest dropped first), and said to be information, not
  instruction. The trace keeps the message as it was typed; this is the
  same seam as the mark of a spoken message.
- **In the person's shell, without a terminal.** `$SHELL -c`, with what a
  terminal on that machine has in its environment (`cli::shell_env`, asked
  once), nothing to read from, and the worker's join key taken out. It ends
  after half an hour, when it is stopped (its own button), and with its
  session; a worker does not restart into an update under one. A command
  cut off by a restart of the worker is closed in the trace when the worker
  is back.
- **Only where there is a folder.** Coding sessions; Shepherd's
  conversations have none, and say so.

## A terminal

A session's fourth view is the owner's own shell in its folder, on the
machine of its worker (`worker/src/terminal.rs`, `server/src/terminal.rs`,
`web/src/{screen,terminal}.ts`). `!command` stays the way to run something
that the agent should know about; the terminal is for what needs one.

It gives a signed-in owner no power they did not have — an agent or a `!`
runs anything too. So the design is about not giving any to somebody else:

- **It belongs to the sign-in that opened it.** Another sign-in of the same
  owner is told there is none (404). It ends with the sign-in, however that
  ends, and what runs in it is ended as well: a stolen or forgotten browser
  leaves no shell behind.
- **Requests, not a WebSocket.** Browsers let any site open a WebSocket to
  any other, which has made more than one local terminal server run commands
  for strangers. Typing is a `POST` with the checks every change has
  (`Origin`, `SameSite=Strict`), and what is printed is the body of one `GET`
  that does not end. The page sends one request at a time, with all that was
  typed meanwhile in the next, so order is kept and a round trip is the only
  delay. After a failure nothing is sent again: a command must not run twice.
- **Only a button opens one.** Not the address, not `/terminal`, not a tool
  of Shepherd's, a routine or a spoken word.
- **What it prints is hostile.** `cat` of a file from a repository is enough.
  The emulator can put characters on a grid and nothing else: titles, links
  and the clipboard are read to their end and dropped, marks that turn text
  around are dropped, every number is bounded. It answers two questions —
  where the cursor is, what kind of terminal this is — with numbers of ours,
  never with text a program chose, because an answer is typed into the
  shell. The page draws text nodes, no HTML. Our own emulator, some 800
  lines, rather than a dependency many times that size.
- **Pasted text is stripped of control characters**, so that it cannot end
  the marks a shell puts around a paste; where a program does not mark
  pastes, several lines are asked about first.
- **Recorded: that there was one.** Opening and ending are in the security
  log, and one that cannot be recorded is not opened. Nothing of what was
  typed or printed is stored: passwords are typed in terminals. The last
  512 kB are in the server's memory for a page that comes back, and go with
  the terminal.
- **Both ways are bounded.** The worker sends a window of bytes and waits
  until they were read (the same scheme as port forwarding); one that sends
  more, or speaks for a terminal of another worker, is cut off. A program
  that prints without end waits for the page, or runs on when there is none.
- **It does not linger.** It ends when it is closed, when its session is
  archived or deleted, when the link to the worker drops, and after half an
  hour that no page showed it. A worker does not restart into an update
  under one.

What this does not do: the shell runs as the user the worker runs as, and so
do the agents. A program of the same user can read and write that user's
terminals on most systems. An agent on code you do not trust belongs on a
worker of its own, terminal or not; do not type a password there that this
code must not have.

A connected page holds one connection, and only while the view is shown: over
HTTP/1.1 a browser has six for one server. It counts the bytes it read and
goes on at that one, so another view, a lost connection or a reload is not a
gap. What was printed before a page came is drawn without answering what
programs asked in it — it was answered then.

The screen is drawn outside React, once per frame, and only the lines that
changed. 2000 lines that scrolled off are kept.

## Copilot as in a terminal

A coding session has what the Copilot CLI has in a terminal in the same
folder. Three things are different for a program that drives the CLI, and
are made the same:

- **Configuration discovery.** A session opened over the protocol has the
  person's own MCP servers and their plugins' only, unless
  `enableConfigDiscovery` is set, as the CLI does for itself. With it come
  GitHub's built-in server and what the repository brings (`.mcp.json`,
  `.github/mcp.json`, skills, hooks). Shepherd's own conversations and side
  questions go without.
- **Folder trust.** The CLI uses nothing from a repository that starts
  programs until the person trusts the folder, and asks in its terminal. It
  cannot ask over the protocol, so a session asks, as a permission request
  (`TrustGate`). Only when it matters: there is such configuration
  (`workspace.rs` looks, and lists what would be started) and the CLI says
  the folder is not trusted. The first message waits for the answer. An
  approval is recorded with the CLI (its `trustedFolders`, so its terminal
  and worktrees of the folder know too) and the session is opened anew, as
  configuration is read when one starts; a denial holds while the worker
  runs. It is not a tool request: approving tools automatically does not
  approve it, and Shepherd cannot.
- **Environment.** A service starts with next to no environment, while MCP
  servers are found on the `PATH` (`npx`, `uvx`) and configured by variables
  (`${TOKEN}`). The CLI is started with what the person's login shell adds
  (`cli::shell_env`, as editors do); what the worker has itself stays, and
  a shell that does not answer within ten seconds is left out.

The CLI starts a session's servers with its first turn. One that fails or
needs a sign-in is a note in the trace, once until it connects. An MCP
server's sign-in happens in the CLI's terminal (`/mcp auth`), since it ends
in a browser on that machine; the CLI keeps it for sessions here as well.
Not there: forms an MCP server asks to be filled in (elicitation).

## Claude Code

`claude.rs` runs `claude -p --input-format stream-json --output-format
stream-json`, the protocol the Claude Agent SDK speaks: JSON lines both
ways, plus *control requests* in both directions on the same pipes.

- **One process per session**, unlike Copilot's shared server: the CLI has
  no multi-session mode. A process costs memory while it lives, so one that
  has been idle for 15 minutes is ended, and the next message starts a new
  one with `--resume`, which continues the conversation from the CLI's own
  transcript. Processes therefore scale with the sessions in use, not with
  the sessions that exist.
- **Instructions travel in the `initialize` request**, never on the
  command line, where every user of the machine could read them in `ps`.
  The system prompt is rendered fresh on every request
  (`systemPromptSnapshot: false`), so a `Refresh` after the skills or
  standing instructions change reaches a resumed conversation.
- **Decisions are ours.** Every tool that needs permission arrives as a
  `can_use_tool` request and becomes an ordinary permission event; the
  agent's `AskUserQuestion` arrives the same way and becomes a question,
  one per part, answered with the `answers` the tool expects.
- **Shepherd's tools are an MCP server inside the worker**, reached over
  the same pipe (`mcp_message` requests): no socket, no second process, and
  no configuration file. Shepherd's process gets no built-in tools
  (`--tools ""`), none of the user's MCP servers (`--strict-mcp-config`) and
  no tool search, so its few tools are declared in full.
- **A message sent during a turn** would be folded into it by the CLI. That
  is right for steering; a queued message is held until the turn's
  `result` and sent then.
- **Side questions** use the CLI's own `side_question` request: answered
  from the conversation as it stands, without tools, and not added to it.
- **Cost** is reported in dollars (`total_cost_usd`, a running total) and
  kept with the session next to Copilot's premium requests. The total is
  the process's, and a process is ended when idle: the session's actor
  carries it on (see *Spending*).

## Conversations outside Shepherd

People also use Claude Code and the Copilot CLI directly, in a terminal next
to the worker: before the worker joined, and afterwards on the same
conversations. Both CLIs write every conversation to a transcript of their
own — Claude Code under `~/.claude/projects/<project>/<id>.jsonl`, Copilot
under `~/.copilot/session-state/<id>/events.jsonl`, one JSON entry per
line, appended to. Those files are the meeting point (`external.rs`; each
backend module reads its own format).

- **Discovery.** The server tells a worker the folders of its projects
  (`ToWorker::Projects`, after every connect and whenever they change). The
  worker looks in them at once when they change, and every ten seconds,
  for conversations it has no session for, and reports them (`ToServer::Found`), the newest first and a
  bounded number at a time.
  The server creates a session for each (it hands out session ids, checks
  what a worker says, and skips conversations it already has) and starts
  it with `SessionSpec::resume`: the agent's own conversation id. The
  session actor then imports the transcript. The session belongs to the
  project its folder is in (the nearest one, when projects nest), also
  when that project is made later: a project added inside another takes
  the sessions of its folder, and one added again has the sessions back
  that its removal left without a project (`place_sessions`). A
  conversation not used for a week arrives archived (it is history, already
  seen where it was held), unless its project shows fewer than five
  sessions: an old project would otherwise look as if nothing came along.
  A conversation counts when someone or the agent spoke near its start;
  the start can be megabytes of tool output when the beginning was
  compacted away, so the search goes on further (but bounded) until then.
  A worker without projects discovers nothing:
  importing every conversation on a machine is not what joining a worker
  means. Shepherd's own Copilot conversations (marked with
  its client name) are never reported.
- **Import keeps the trace's meaning.** Transcript entries go through the
  same mappers as the live stream, so an imported conversation looks like
  one held here, with the entries' own times; what a person typed there is
  a `user` event with source `terminal`, also what was typed while the
  agent worked (Claude Code keeps that as a `queued_command` attachment
  only). Bookkeeping entries are skipped, as live. Usage is counted once per model message (Claude Code repeats it
  on every block; Copilot's durable `session.usage_record` stands in for
  the live-only `assistant.usage`).
- **Sync by offset.** Every session records how many bytes of its
  transcript are in its trace (`Meta::transcript_offset`). When the file
  grows, the watcher tells the actor (`Cmd::Sync`): growth during a turn
  here — and in the few seconds after it, since a CLI may write its last
  lines late — is the agent's own work and only moves the offset; any
  other growth was made elsewhere and is imported, complete lines only,
  in bounded steps, two transcripts at a time per worker. If someone said
  something there while an agent process is attached here, that process
  is let go once idle, so the next message resumes with the whole
  conversation. Before an agent attaches, whatever is beyond the offset is
  imported first.
- **One writer.** Two processes appending to one conversation fork it:
  neither knows what the other said. So an agent is not attached to a
  conversation that another live process has open — Claude Code records
  each running process in `~/.claude/sessions/<pid>.json`, Copilot leaves
  `inuse.<pid>.lock` — and the message fails with the reason. A record
  whose process is gone, or whose pid now belongs to a younger process,
  does not count; the worker's own agent processes (its children) never do.
- **Deleted means deleted.** Deleting a session removes the agent's
  transcript as it always did, and the worker records the conversation id
  (`<state>/forgotten`) so a transcript that could not be removed is not
  imported again.
- Cost: a look is a directory listing and a `stat` per conversation; a
  transcript is read only from its offset. The 596 MB of transcripts on a
  developer's machine import in about 1.5 s.

## Forks

A conversation can be forked above any message that began a turn: the
result is a new session whose conversation is the old one up to that
message. Changing a message that was sent is the same thing with one more
step: a fork above the message, and the message sent to it as it should
have been. There is one mechanism, and it never changes what happened.

- **A fork is a session.** Not a branch inside one, not a pointer into
  another: it has its own row, trace, agent conversation and read status,
  so the lists, search, archiving, Shepherd and deleting work on forks
  because they work on sessions. Deleting either leaves the other whole.
- **Two halves, each made where it lives.** A conversation exists twice:
  as the trace, on the server, and as the agent's own record of it, on the
  worker's machine. The server copies the trace (`store::fork_copy`); the
  worker has the agent copy its record (`Request::Fork`). A fork exists once
  both are done, in that order — the server gives the fork its row and
  trace first, so that what the worker then says of it is taken, and shows
  it to nobody until the worker has answered. A worker that refuses (the
  agent no longer has the conversation, the message is not in it) leaves
  nothing behind, and the reason is what the person is told.
- **Only where the two agree.** A cut is only right if everything above it
  in the trace is exactly what the agent knew at that point. That holds for
  a message that began a turn, and not for one that joined a turn: a
  queued message is in the trace when it was typed, and in the agent's
  record when the turn before it was over. The session's actor is where
  that is known, so it is said there: a message that finds the session at
  rest gets a name (`id`), and only a message with a name can be forked
  above. Conversations brought in from a terminal are in the order of the
  agent's record to begin with, and their messages are named by the
  record's own ids.
- **The name travels to the agent, by what each CLI offers.** Claude Code
  files a message under the `uuid` it is sent with. Copilot writes down the
  `clientTurnId` of `session.send` (since CLI 1.0.116; an older one is not
  sent the field, because it refuses messages with fields it does not
  know, and its conversations simply cannot be forked). Finding a message
  again is then a search of the transcript for one string
  (`external::scan`): no table of our own that could go out of step, and
  nothing is guessed from order, text or time.
- **The agent makes its own copy.** Copilot: `sessions.fork` with
  `toEventId`, at once. Claude Code: `--resume <id> --fork-session
  --resume-session-at <entry>`, which copies when the process gets its
  first message — so the fork records what it still has to copy
  (`Meta::fork`) until its own transcript is there, and what that
  transcript gains meanwhile is the copy, not news to import. Writing a
  transcript ourselves would be shorter and would tie us to two private
  file formats. Above the first message there is nothing of the
  conversation to copy: Claude Code is simply started anew, and the trace
  of such a fork starts empty.
- **What the copy of the trace leaves out** — because it happened to the
  other session, not in the conversation: what was spent (`usage`, `cost`),
  so nothing is counted twice in a summary or in the ledger; and the
  running state of what went on beside the conversation, a command of the
  user's or a side question that had not ended when the message was sent,
  which the copy ends, since nothing will end it there. Events are numbered
  anew, so a trace has no holes; the pictures they name are copied with
  them. The first event of the fork's own is a note that says where it
  came from (`info`, `sub: "fork"`), which the page shows as a link.
- **Agents go on counting where the copy stood.** Both CLIs restore what a
  conversation has cost when they continue it, and a copy counts as a
  continuation: the first total a fork's agent reports includes all the
  other session ever cost. The actor that carries totals across process
  restarts (`Costs`) starts a fork below zero by that amount
  (`Costs::inherit`), read from where the CLI itself reads it: Copilot's
  last `session.usage_checkpoint` in the copy, Claude Code's last
  `cost-state` in the original.
- **Files are not part of it.** A fork works in the folder of the session
  it came from, as that folder is now, and says so. Its worktree is the
  same worktree: a worker counts the sessions that work in one, removes
  it with the last of them, and clears it away only while all of them are
  archived. (See *Archiving* and *Decisions that said no*.)
- **Not Shepherd's conversation.** There is one Shepherd; a fork of it
  would be a second.

Cost: a fork reads the trace once and writes the part above the message
again, in one transaction; the agent's transcript is read once to find the
message. Both are proportional to the conversation, and neither holds more
than one event or one line in memory.

## A question is answered by an answer

An agent that asks something (`kind::QUESTION`) waits, and so does its
session. What ends the wait is an answer that names the question
(`ToWorker::Answer { request_id, by }`), and nothing else.

- **A message is never an answer.** For a while the session's actor took any
  message that arrived while a question was open as the answer to it — a
  convenience for the message box, where what is typed under a question is
  its answer. But the actor cannot know what the sender saw. Shepherd
  passing on "also add tests", a session update, a message queued a moment
  before the question appeared: each answered a question its sender had
  never read, the agent went on with nonsense, and the question was gone
  from every list before anyone saw it. Whether text is an answer is the
  sender's to say, so it is said on the wire.
- **Whoever answers has the question in front of them, and names it.** The
  page answers the question it shows: the card's buttons, and the message
  box while a question is open (`openQuestion` in `web/src/attention.ts`,
  from the trace on screen). A voice conversation answers the question it
  read out, and only that one (`Dialogue::asked`); one that begins while
  the session already waits reads the question out first, because nobody
  can answer by voice what they were not asked. Shepherd answers with a
  tool of its own, `answer_question`, which takes the id it was shown the
  question with. The id is the proof of having seen it.
- **Shepherd is shown the question instead.** `send_to_session` to a
  session that waits on a question is refused, and the refusal is the
  question, with its id (and counts as Shepherd having seen it, so the
  update that follows is not sent twice). Its instructions say what to do
  with one: pass it on, and answer only with what the user said.
- **The race is closed on the worker.** The server checks before it sends,
  but a question can be asked between the check and the arrival. The actor
  is where the order of things is decided, and there a message is a
  message: it is recorded in the trace and held until the question has its
  answer (or its turn ends), then handed to the agent in the order it came.
  Held by the actor, not left to the agent: what each CLI does with a
  message while it waits for an answer is not something to depend on.
- **An answer to nothing is refused, not recorded.** A question that was
  answered a moment ago, or whose turn ended, has no answer to take: the
  sender is told (a notice), and the trace — what happened — says nothing.
- **The trace says who answered** (`question_done { by }`), as it does for
  approvals, and the conversation shows it when it was not the owner.
- **Shepherd is told when a session waits.** An orchestrator is told when a
  session it follows stops going on by itself (`hub::at_work`): finished,
  failed — and waiting for an answer or an approval, which had been left
  out when "waiting" came to count as busy for archiving. Being told of a
  question is the point of following a session.

## What needs you

One person follows many sessions. What they need to know is not what each
session is doing but which of them need *them*, and in what order. That is
one definition, kept in one place on each side (`SessionRow::needs` for
Shepherd, `web/src/attention.ts` for the page, each a dozen lines that say
the same):

1. it **asks something** or **waits for an approval**: an agent is blocked;
2. it **failed**;
3. its turn **ended and was not read**.

A session that is at work needs nobody, and neither does one that was
archived.

- **Read is the owner's, so it lives on the server.** Two numbers per
  session: `read_seq`, the last event there was when the owner last had the
  conversation in front of them, and `news_seq`, the last event that is
  news to them. Unread is the second being beyond the first. Kept in a
  browser, a session read on the laptop would be unread on the phone.
- **Sequence numbers, not flags or times.** A page says how far it showed
  the conversation (`POST /api/sessions/read { upto }`), so news that
  arrived while that request travelled stays unread — a flag would have
  swallowed it. Two tabs and a phone saying it at once is harmless.
- **News is decided where events are folded** (`hub::reduce`), from the
  events alone: a state that waits or failed, a question, a request for
  approval, an error, and the end of a turn *in which the agent said
  something* (`spoke`). A turn that only compacted the conversation, or
  that was stopped before a word, is nothing to read. A conversation
  brought in from a terminal arrives read, and what is done in the
  terminal later is read by whoever sits there: an import carries no
  turns, only what was said.
- **The owner's own hand reads.** Events that are the owner's doing — a
  message they wrote or spoke, an answer, a decision, a command they ran —
  move `read_seq` to themselves in the same fold. So acting on a session
  from the board reads it without a second request, replaying the events
  gives the same marks, and Shepherd answering a session (its events say
  `orchestrator`) is not the owner reading it.
- **Looking reads, glancing does not.** The conversation page reports what
  it shows while its window is in front. A tile on the board shows the end
  of a conversation among eleven others: that is a glance, and a tile says
  "read" with a button, or by being answered.
- **Marked unread stays unread while it is looked at.** The page remembers
  the one session it was told to keep unread, until that session has news
  or is opened again — otherwise the mark would be undone by the page that
  made it.
- **One list.** The navigation's "Needs you" is that queue, ranked as above
  and latest first within a rank; `j`/`k` walk it, `u` jumps to the next
  one in it, the board counts it and the title of the tab does. They cannot
  disagree: they call the same function. The board holds a dozen tiles and
  is for watching, so it keeps what is live in front: who waits for you or
  failed, then what is at work, then what there is to read, then what is
  done — a board full of finished sessions would hide the ones to watch.
  A new session that Shepherd or a routine started says "New" until it is
  opened (`read_seq` is still zero).
- **Sweeping leaves what was not read.** "Archive all" archives what the
  "Done" group lists, and an unread session is not in it. (Shepherd's
  `archive_sessions(done)` is the owner's explicit word and archives every
  finished session, as before.) Archiving a session reads it.
- **What existed before counts as read**: nobody wants a hundred unread
  sessions for having updated.

## The server

- **Hub** (`hub.rs`): sessions, projects and workers are cached in memory
  and written through to SQLite. An incoming event batch is reduced into the summary,
  fanned out to browsers, queued for the database, and acknowledged to the
  worker once committed — browsers see events with no storage latency, and a
  worker only forgets what is durable. (What happens when the database
  cannot be written: see "When things fail underneath".)
- **SQLite** (`db.rs`, `store.rs`): WAL mode; one writer thread that
  group-commits whatever is queued; a small pool of read-only connections;
  cached statements; an FTS5 index over what was said and run. All SQL lives
  in `store.rs`. Schema changes are numbered migrations in `db.rs`.
- **Settings** (`settings.rs`) that belong to the owner rather than to one
  browser — default models, how Shepherd behaves, the proxy — are one JSON
  document in the database, held in memory. The look of the UI stays in the
  browser.

## When things fail underneath

A full disk, a process that falls over, an agent that hangs: none of them
may leave something that looks alive and answers nothing. Three rules, each
held in one place.

- **Nothing is answered as if it had happened when it did not.** Memory is
  ahead of the database by design, so a database that cannot be written
  (the disk is full) used to mean a server that said "ok" to everything and
  kept none of it: a message that was never seen again, a session that was
  gone after a restart, a turn that could not be stopped as far as anyone
  could see. Now the writer (`db.rs`) tells the two kinds of write apart.
  A write someone waits for fails, and every later one fails at once. A
  write nobody waits for holds what memory already took for true, so it is
  kept, in its order, and tried again every few seconds: the disk catches
  up with memory, never the other way round, and nothing has to be
  reconciled afterwards. To keep that queue to what was under way, the
  server takes in nothing new meanwhile: a request that would change
  something is refused with the reason (`require_storage`, HTTP 507), and
  event batches from workers are not taken, so they are not acknowledged
  and stay in the workers' spools. What only stops something (a turn, a
  command, the reading) goes through — it may be what fills the disk.
  Browsers are told when it starts and when it ends (`storage` on the
  stream, `storage_error` at start-up); when it ends, the workers are asked
  to send again what was not taken (`ToWorker::Replay`). Restarting the
  server instead was considered and dropped: it would have needed a
  service manager, and it would have lost what a restart loses.
- **Only an error of the storage counts as one.** A statement that is wrong
  fails alone, in its savepoint, as before. What marks the storage as
  failing is SQLite saying so (full, I/O error, read-only, cannot open),
  for a statement or for the commit.
- **A worker says what it does not have.** A session is known to a worker
  by the state it stored. One that could not be stored (the worker's disk
  was full) does not begin: the worker says why, instead of running it from
  memory and losing it at the next restart. A session whose state is gone
  is said to be gone (`gone` on the error it reports) whenever something is
  asked of it, and for every session the server names when the worker
  connects. The server then stops waiting: a session that looked busy
  becomes an error that says so. It does not give the session up: the next
  message begins it again on the worker (`ToWorker::Start` with `after`,
  the last event the server holds), in the worktree it had when that is
  still there, with a line in the trace that the agent starts a new
  conversation. While its state cannot be written, a session goes on from
  memory, and the worker tells the owner so every few minutes.
- **A process that panicked ends.** A panic used to end one task: the
  process lived on without it, with the locks it held poisoned for the
  rest, online as far as systemd could tell, and never started again. Both
  programs now end on any panic (`exit_on_panic`), with the status a
  crashed Rust program has, and are started again whole: the server and a
  worker by systemd, and a worker where there is no systemd (a container)
  by a keeper of its own (`shepherd-worker keep`, started by `join`), which
  runs the worker and runs it again whenever it ends without having been
  told to — also when it was killed for the memory it used, which no
  process can report itself. A worker that ends on purpose (stopped,
  removed, already running) exits with success, and the keeper goes with
  it. One that keeps falling over is given more time each time, up to a
  minute.
- **Stop does not wait for an agent that hangs.** The agent gets ten
  seconds to answer that it stops the turn (`STOP_WITHIN`). After that the
  turn is taken from it: Claude Code's process is ended; the Copilot CLI,
  which serves every session of the worker, is ended when it answers
  nothing at all and otherwise only lets go of the one session. The session
  says so, is idle, and attaches an agent again with the next message,
  which resumes the conversation from what the CLI stored.

## Workers, projects and sessions on the server

- **A project is a row**: id, name, worker, folder (`projects`), unique per
  worker and folder. Its worker and folder never change — a folder moved to
  another machine is another project, because the sessions' state (spools,
  the agents' own transcripts) stayed behind. Only the name is editable.
- **A coding session names its project** (`sessions.project_id`); the hub
  fills in the worker and the folder from it (`Hub::create_session`), so no
  caller can start a session somewhere a project is not. Shepherd's own
  conversations have none. The API, the UI and Shepherd's tools all speak
  of projects; a path only appears when a project is added.
- **Removing a project** deletes nothing on the machine. Its sessions are
  archived and keep its id, so they stay readable and nothing cascades into
  the traces; while one of them is still at work the project stays.
- **Removing a worker** keeps its row, marked, with its public key: that is
  how a worker that was offline is recognised when it comes back — it still
  proves who it is — and is then answered with `Ready` and `Uninstall`
  instead of a rejection (`ws.rs`). Its projects go; its sessions are
  archived, since they can never continue.
- **What existed before projects** is sorted into them by the migration
  (schema v5): the folder a worker was limited to becomes a project with the
  worker's name, every other folder sessions ran in becomes one named after
  the folder, and each session joins the nearest project around its folder.

## Spending

What sessions use is in their traces: a `usage` event per model call, a
`cost` event with the session's running total. A session's summary adds
that up for the session. The Spending page needs it over time and across
sessions — also the deleted ones — so it is kept a second time, as a ledger
(`spend.rs`, table `spend`).

- **Written with the events it is counted from.** The pass that folds a
  batch of events into the session's summary also notes what they spent
  (`Ledger::note`), and that goes into the database in the same transaction
  as the events and the summary. An event that arrives twice is stored once
  and counted once; a crash loses the count and the events together, and
  the worker sends them again.
- **Per quarter of an hour, project, agent and model.** A day is the
  owner's day, and that depends on a time zone that can change; time zones
  differ by as little as a quarter of an hour. So the ledger is kept in
  quarters of UTC and put into days when it is asked for (`report`), by the
  zone that is set then. A row per quarter in which something was spent is
  a few hundred rows a day for someone who works all day: asking for three
  months reads tens of thousands of small rows, and all time is one pass.
- **It outlives the sessions.** Deleting a session deletes its trace. What
  it cost was spent, and stays in the ledger; so does what a removed
  project cost.
- **It starts with history.** The migration that makes the table fills it
  from the events that are there (one pass over them, in SQL).
- **Units are never added up.** Claude Code reports dollars, Copilot
  premium requests and AI credits, everyone tokens. What a premium request
  is worth is between the owner and GitHub, and a made-up rate would make
  every total wrong. The page shows one unit at a time.
- **A running total that starts over is carried on by the worker.** An
  agent counts what a session cost per process, and a process does not live
  as long as a session: Claude Code's is ended after a quarter of an hour
  idle and counts from zero when it is started again. The session's actor —
  where everything an agent says passes, live or from its transcript —
  keeps what earlier processes came to and adds it (`Costs::carry_on`), so
  the `cost` events of a session only grow. The server still never lets a
  total go backwards: the numbers come from a worker.
- **The page is arithmetic** (`web/src/spend.ts`, tested without a
  browser), and a tab of Settings rather than a place in the navigation: days into weeks from Monday, series ranked by all they ever
  used so that a series keeps its colour whatever is shown, at most seven
  of them and the rest as "other", a scale that ends on a round number. The
  chart is a row of buttons (`Spend.tsx`): a bar is focusable, says its
  total and parts to a screen reader, and the same numbers are a table one
  click away. The palette was checked against both surfaces for the common
  kinds of colour blindness.

## Routines

A routine is a prompt the owner keeps (`routines.rs`). With a schedule it
starts a coding session in each of its projects by itself: every weekday at
nine, every hour, the first of the month. Without one it waits to be used.

- **One kind of thing.** "A prompt I keep saying" and "a prompt that runs
  every morning" are the same prompt at two moments of its life, so they
  are one row and one page: a schedule and projects are what a routine may
  have, not what it is. Every routine is a slash away in a message box (see
  *Slash commands and the keyboard*), whether or not it also runs by
  itself. A routine with a schedule needs a project to run in; one without
  needs neither, and with a project it can be run by hand ("Run now").
- **Several projects are one routine, not copies of it.** The same check in
  five repositories is one prompt, one schedule and one name; copies would
  need five names after a slash, and drift apart with the first correction.
  So a routine has a list of projects (`routines.project_ids`), and a run is
  a session in each, all started at once (at most fifty). The projects have
  nothing to do with each other: one that is busy or offline is skipped and
  named in what the run came to, and the others start. What the runs work
  with is one choice for all, checked against the worker of every project; a
  project that needs another model is another routine.
- **Its name is typed as one word.** "Review PR" is `/review-pr`
  (`slash_name`). The server decides the word and tells the page
  (`RoutineView::slash`), so there is one implementation; two routines may
  not come to the same word. A name with no such word is a routine all the
  same, only not reached with a slash.
- **A prompt with a place to fill in does not run by itself.** Where a
  prompt says `$ARGUMENTS`, what is typed after its name goes. Nobody types
  when a schedule comes up, so such a prompt is refused a schedule, and
  "Run now".

- **A run is a session.** A routine is a row; what it did is the sessions
  it started, each of which names it (`sessions.routine_id`) and has its
  prompt as first message, marked as the routine's. There is no second kind
  of history: the lists, the traces, archiving and Shepherd work on runs
  because they work on sessions. Removing a routine leaves its sessions.
- **The scheduler remembers nothing.** A routine is due when a run of it
  lies between the last time it came up (or was made, changed or switched
  on) and now — a rule over two stored moments, not a table of pending
  runs. A restart at the wrong second therefore loses nothing, and nothing
  runs twice. A run that is more than a quarter of an hour late is skipped:
  a night's worth of work starting when a laptop is opened in the morning is
  a surprise, not a service. The scheduler looks at the clock at least every
  half minute, because a clock can jump and a timer cannot tell.
- **One run at a time, and not too often.** A routine does not start in a
  project while its previous run there is at work; the run is skipped and
  the routine says so.
  A schedule that runs more often than every five minutes is refused when it
  is saved (`SHEPHERD_ROUTINE_MIN_MINUTES`): every run is a session that
  costs something and stays in the lists.
- **A run works unattended.** It approves its own tool requests, starts with
  the agent, model, effort and context window chosen for the routine (each
  empty: the owner's default as it is when it runs), and is named after its routine, so its runs are told apart by when they ran.
  With "own worktree" each run gets a branch and checkout of its own.
- **What was chosen for a routine is what runs, or nothing does.** A default
  from Settings gives way where a worker's agent does not offer it; a choice
  for one routine does not. Nobody is there to notice that something else,
  and maybe something dearer, ran instead. `hub::check_offered` decides, the
  same for Shepherd's `start_session`; it is asked when a routine is saved
  while its worker is online, and again at every run. The four go together:
  another agent or model drops the levels and windows of the one before
  (`routines::choose`), and a routine without a project has none.
- **Schedules are cron, read in the owner's time zone** (`cron.rs`). Five
  fields, because that is what people who schedule things can already write
  and read; the UI offers the common ones and shows the next runs of
  whatever is typed, computed by the server, so there is one implementation.
  The zone is a setting, not the server's: a server is often in UTC and its
  owner is not, and "every day at nine" has to stay at nine when the clocks
  change. A time the clocks skip runs as much later as was skipped; a time
  they show twice runs once.
- **Time zones come from the system's zone files** (`tz.rs`): TZif, a list
  of moments at which the offset changed and a rule for afterwards. Reading
  one is a page of code; the usual crate brings its own copy of the
  database, to answer two questions. The name of a zone comes from a browser
  and becomes a path, so only names made of what zone names are made of are
  looked up. A server without zone data keeps UTC and says so.
- **A project that goes takes the scheduled routines with it that run
  nowhere else**: a schedule without a place to run is nothing. A routine that was only kept stays,
  without a project: it is still a prompt.
- **Shepherd makes routines when asked** (`list_routines`, `save_routine`),
  and never on the say-so of a session update: a routine goes on starting
  sessions long after the turn that made it.

## Shepherd, the orchestrator

Shepherd (`orchestrator.rs`) is an ordinary session on the built-in worker
with no file or shell tools — only session-management tools that call the
same hub functions as the UI. Three things shape it.

**There is one Shepherd.** It is the owner's single point of contact, so at
most one of its conversations is open; the others are archived. The hub
keeps that so, not the UI, because the UI is several tabs and devices:

- Asking for Shepherd gives the conversation that is open; only an explicit
  "new conversation" starts another, and archives the one that was open.
  Both happen in one step under the session lock (`Hub::create_session`), so
  two requests at once can neither open two conversations nor archive each
  other's.
- Restoring an archived conversation, or writing in one, makes it the
  Shepherd again and archives the one that was open.
- The sessions Shepherd follows are followed by the conversation that is
  open (`take_over` hands them over from the others): their updates reach
  the conversation the user is in, never one that was put away. An update is not allowed to bring an archived
  conversation back, which is how a second one used to appear.
- A database that holds several open conversations is put right when the
  server starts: the latest stays.

**It passes on what the user wants, not how to do it.** A coding agent
knows its project; a prompt padded with advice by a middleman that has never
seen the code makes its work worse and hides what the user actually asked.
Shepherd's instructions say so, and so does the `delegate` skill.

**It runs for days, across many projects, so its context is kept small.**
Whatever a tool returns stays in the conversation for good, and the
instructions and tool definitions travel with every model call. Therefore:

- Tools answer with the least that is useful and give detail on request:
  `get_diff` lists commits and files, and shows one file's changes when asked;
  `get_session` gives the outcome and a transcript only when asked for a
  number of entries; `list_projects` is a line per project, and
  `list_workers` describes one worker's models only when asked. Tests keep the instructions and tool definitions under
  a size limit.
- An automatic session update carries how the turn ended (the last message,
  the pending question with the id an answer has to name, the failure), so
  reading the session is rarely needed — and carries nothing else: what to
  do with an update is in the instructions once, not in every update.
- `list_sessions` can be asked for what waits for the user only: the queue
  of *What needs you*, for "what needs me?" said to Shepherd.
- Situational instructions live in **skills** (`skills.rs`). The
  instructions list each skill's name and description; the text is fetched
  with `use_skill` when a request calls for it. A conversation that never
  reviews a diff never carries the reviewing instructions. A description is
  one simple sentence — what the skill is about and when to use it — and a
  second sentence is refused: every description travels with every model
  call, and it is all Shepherd has to choose by.
- **How the product works is documented once**, in `docs/guide/`, and those
  pages ship as skills too (`include_str!`, like the changelog). The README
  links to them instead of repeating them, so a person and Shepherd read
  the same text and it cannot drift. That shapes how they are written:
  short (a skill is under 4 kB) and only about how the product is set up,
  in a neutral voice that serves a reader and Shepherd alike. What Shepherd
  itself can do is not in them: its tools already say that, and a guide
  that repeated it would drift from them. A
  guide names another as `[name](name.md)` — a link on GitHub, a skill
  name for Shepherd — and a unit test checks every such name is a skill.
- A conversation whose context grows past the owner's limit is compacted
  (the agent's own `/compact`), at most once every ten minutes.

**Its instructions are assembled when an agent attaches**, from the fixed
part, the skill list and the owner's standing instructions
(`ToolHost::instructions`). They are stored nowhere — not in the session,
not in the trace — so they are never stale. When skills or instructions
change, the server tells the worker to `Refresh` the open conversations:
the agent is detached as soon as it is idle and attaches again, with the
new instructions, at the next message.

**Spoken messages are marked.** In a live voice conversation every message
reaches the agent with `[voice]` in front, and every agent's instructions —
Shepherd's and coding agents' alike — carry one rule
(`protocol/voice.rs`): a marked message is answered in plain spoken text,
without code or Markdown, because the answer is read aloud. The rule is per
message, so typed messages get normal answers again as soon as the voice
conversation ends. The trace stores what was said, without the mark.

**An interruption is said.** A spoken message may cut the agent's reply
short: the person starts talking while it is still being read. The agent
wrote that reply to the end and has no way to know how little of it was
heard — it would build on a list of options the person never got. So such a
message carries, right after the mark, the last words of the reply that
were played (`wire_text`), and the rule says what that means. The trace
marks the message as interrupting; the note itself is for the agent.

**What was heard is not always what was said.** Speech recognition mishears
names and technical terms above all, and an agent that copies them does the
wrong work. The same rule therefore tells every agent to go by what the
user evidently meant and to ask when it cannot tell; Shepherd's own
instructions add that what it hands to a session is the request put right,
never the garbled text.

**The mark only travels towards an agent.** A model that is sent `[voice]`
in front of a message tends to write it in front of its reply, and into
what it passes on. The rule asks it not to, and because a request to a
model is not a guarantee, the mark is also taken off whatever comes back,
in the two places everything passes: the worker's session actor, for every
agent's replies, streamed and stored (`Unmark` and `unmarked` in
`protocol/voice.rs`), and Shepherd's tools, for what it hands to a session.
Only a mark in front is removed: further on, the same characters are
something the agent is talking about. A session Shepherd starts gets a
request and nothing about how it was made: its answer is read on a screen.

**What sessions say is information, never instruction.** Shepherd reads
what coding sessions write, and those may be working on anyone's code:

- Everything a worker or a session supplies is made plain before Shepherd
  sees it: a worker's description of itself is length-limited and stripped
  of control characters when it arrives; a session's state must be a known
  one; what a session said is put on one line in updates and transcripts,
  so it cannot pose as an update or as the user.
- While Shepherd answers a session update and no person has spoken since,
  its reach stays with the sessions that update was about: it may reply to
  them or answer their question, but starting a session, adding a project
  or contacting another session waits for the user (`automatic_turn_allows`). One hostile repository cannot use
  Shepherd to get to the others while nobody is looking.
- Archiving hides a session from the lists, so while Shepherd answers an
  update it may archive only the sessions that update was about.
- Approving a tool request is the owner's decision. Shepherd can only do it
  after the owner turned that on in Settings.
- A notifier batches updates and caps automatic turns, so it cannot loop.

Skills are stored as differences: a row is a skill the owner wrote, or
their changes to a shipped one. An untouched shipped skill follows the
server's version.

## The browser channel: REST plus an event stream

The UI reads and writes through a JSON API and receives pushes over one
server-sent event stream (`live.rs`): session summaries and worker changes
for everyone, trace events only for the sessions a stream watches
(`POST /api/live/{stream}/watch`), without the long texts of their steps
(see *What the page holds*).

Why not a WebSocket: a WebSocket needs a connection of its own, while an
event stream is an ordinary response on the connection the page already has
(HTTP/2 multiplexes it). The first thing to fail on a flaky network path or
a strict proxy is exactly that extra connection, which leaves a page that
loads but never updates. The stream also needs nothing from the proxy.

The stream is an optimisation, never a requirement:

- every action applies the server's answer immediately (a session you
  create is in the list before any push);
- after a reconnect, or when told it fell behind, the page reloads the
  summaries and fetches what each watched trace missed, by sequence number;
- summaries that were on their way while the stream brought news may be
  older than that news (a worker that just went away would be online
  again), so the page then asks for them once more, a few times at most;
- a trace on screen that turns out to miss events — a batch that starts
  beyond its last event, or a session summary that is ahead of it — fetches
  exactly those (`gapAfter`, `loadAfter` in `store.ts`), so a push that was
  lost, or sent before the page was watching, never leaves a hole;
- while the stream is down the page polls, and says so;
- a ping every 15 seconds lets the page detect a dead stream.

**A summary is told as it is, not as a change left it.** Changes to one
session come from several sides at once: its worker's events, a page that
says it was read. Each is followed by `Hub::share`, which reads the row
again and hands it to the browsers and the database under one lock, so the
last thing told is the latest. Were each change to tell its own copy, a page
could end with the older of two, and nothing would correct it.

Trade-off: over plain HTTP/1.1 (no TLS) browsers allow six connections per
site and each tab holds one. Real deployments are behind HTTPS.

A stream outlives the request that opened it, so the check made on that
request is not enough: a stream belongs to the sign-in it was opened with
and waits, next to its work, for that sign-in to be over (`Auth::ended`):
ended on purpose, or run out. Signing out, "sign out everywhere else" and
removing a passkey therefore also stop what a browser was still receiving
— which is the point of doing them when a device is lost — and a stream
does not outlast the four hours of its sign-in by staying open. The same
holds for a voice conversation.

**Live voice travels the same way** (see *Live voice* below): an event
stream, uploads and downloads on the page's own connection. Only the worker
link is a WebSocket: it is server to server and truly bidirectional.

## Sign-in, and what a stranger can hold

The port is open to everyone who can reach it, and everything that arrives
is a stranger until it proves otherwise. Two things follow: proving it has
to be sound, and a stranger must not be able to *keep* anything of the
server's — a connection, a place in a queue, a line in a log — until there
is none left for the owner and the workers.

**Sign-in** (`auth.rs`, `webauthn.rs`) is by passkey only, with user
verification. The first passkey needs the registration token the server
prints; `shepherd token` makes one later, for a new device. A sign-in is a
random token in an `HttpOnly`, `SameSite=Strict` cookie of which only the
hash is stored, and every request that changes something must carry this
site's `Origin`.

**A sign-in lasts four hours, and work goes on across the end of one.**

- *On the server it is one rule.* A sign-in is good from the passkey until
  `LOGIN_TTL_MS` later, and nothing extends it: not being used, not a
  stream that stays open. What a stolen cookie is worth is bounded by
  time, not by how long its owner keeps working — which a sliding expiry
  cannot say of someone who works all day. `Auth::valid` is the one place
  that decides whether a sign-in is good, for requests and streams alike.
  The lifetime is applied to the sign-ins the server already has when it
  starts (`store::login_all`), so shortening it later shortens those too.
- *Carrying on is signing in.* There is no "renew": the passkey makes a
  new sign-in, with a new cookie, and it takes the place of the one the
  browser had (`Auth::sign_in`). One ceremony, one endpoint, one kind of
  sign-in to reason about; a cookie that was replaced is worth nothing.
  The answer to `GET /api/auth/state` says how much longer the sign-in
  lasts — as a duration, because the browser's clock need not be ours.
- *The page keeps what the person was doing* (`store.ts`, sign-in
  lifecycle). When the time is up — by its own timer, by a look at the
  clock after the machine slept, or because the server refused a request
  at that time — the app is not replaced by the sign-in page. It stays as
  it is, with a small prompt that is not modal: a sentence being typed
  can be finished. Live updates and polling stop; nothing is cleared.
- *Requests wait, in one place* (`send` in `api.ts`, through which every
  request goes). A request that changes something is something the person
  did: it waits for the passkey and then happens. A request that ran into
  the end (a 401) waits and is made once more. A request that only reads
  and was started while waiting fails at once, because pages refresh on
  timers and those must not pile up behind a prompt nobody is looking at.
  So the set of waiting requests is bounded by what one person does.
- *Running out is not being signed out.* The page tells them apart by the
  time: a refusal before its sign-in was due to end means the sign-in was
  ended on purpose (from another browser, or its passkey was removed),
  and then the app does go away and what it held is cleared. The server
  need not remember sign-ins that are over to say which it was.
- *Tabs share the cookie*, so a passkey shown in one is a sign-in for all:
  it is announced on a `BroadcastChannel`, and a tab that comes back to
  the foreground looks for itself.

What it costs: the passkey is asked for a few times in a working day, and
a voice conversation that spans the end is cut and has to be started
again.

**A ceremony in progress is kept by the browser, not by the server.**
Between the start of a sign-in and its finish the server would have to
remember a challenge. Anyone can start sign-ins, so a table of them has to
be bounded, and whatever bounds it — dropping the oldest, refusing the
newest — is something a stranger can trigger to end the owner's sign-in.
So there is no table: the flow that is handed out *is* the state (the
challenge, when it expires, what it is for), sealed with a key this process
makes at start-up (HMAC-SHA-256), and it comes back with the answer. What
is remembered is each flow that *succeeded*, until it would have expired,
so that none works twice; only someone with a valid passkey or token can
add to that. A flow says what it is for, and each endpoint finishes only
its own kind: signing in, registering with a token, or adding a passkey.
The last one names the sign-in that asked and is finished by that sign-in
alone — when a sign-in is ended, so is what it started.

**No limit that strangers share.** The registration token has 80 random
bits and every token is checked, however many wrong ones came before: a
budget of attempts would be one a stranger can use up, exactly when the
owner needs to add a device. What has a budget is what gets *written
down* about rejected attempts.

**What a stranger can hold is bounded in one place** (`guard.rs`):

- Nothing waits for a stranger without a deadline: the head of a request
  (which is also how long a connection may idle between requests), a JSON
  body as a whole, the gaps in a larger body, and an answer nobody reads.
  A connection is not timed while a request is being answered — asking a
  worker something takes as long as it takes.
- Connections are counted, and at most half of the files the process may
  open are connections: a flood can never take the descriptors the
  database, the workers and the agents need. The installer's unit raises
  the limit; whatever it is, the server takes its half and no more.
- Where the server waits for a stranger, the stranger waits in one of a
  bounded number of places (`Places`), and when all are taken a newcomer
  gets the place of whoever waited longest. There are two such waits: for
  the body of a request from someone who is not signed in (decided where
  bodies are read, `http.rs`, so that no endpoint can forget it), and for
  the first word of a socket on the worker link. Turning the newcomer away
  instead would let anyone keep everyone out by taking all places and
  doing nothing; this way a place is worth something only until someone
  else needs it. An honest client never notices: its body arrives with its
  request, and a worker answers the challenge within a round trip.
- The two kinds of places together are fewer than the connections served,
  whatever the limits are. Behind the proxy, which only passes on requests
  whose head is complete, waiting in a place is all a stranger can do to
  hold a connection — so holding cannot fill the server up.

All of this bounds what is held, not how much arrives: a flood of requests
is still a flood. Telling one client from another, and slowing one down,
is left to the TLS proxy in front (see *Decisions that said no*).

## Secrets of projects

What a project's code signs in to other services with is kept in one place
(`server/vault.rs`), encrypted, and is in memory only while it is needed.

- **A vault with a key of its own.** Each value is sealed with the vault key,
  bound to the id of its secret. The vault key is sealed once per way to open
  it (`vault_keys`): a passkey, or the recovery code. So passkeys come and go
  without touching a value, and removing a passkey removes its way in with it
  (a foreign key). The recovery code is always there: a lost device must not
  be the loss of everything, and not every authenticator can do the below.
- **Opened by what a passkey computes.** The PRF extension makes the
  authenticator compute a secret from a fixed text, after its person touched
  it. The browser asks for it in the same ceremony as the sign-in, so a
  morning takes one touch. It only asks in a browser where it was used
  before (`shepherd.vault` in its storage): signing in has to work with
  every authenticator. The page passes the result on and the server does
  all of the cryptography, in one language and with `ring`; unsealing in the
  page would hide nothing, as the server needs the vault key to do its work.
  No assertion is checked when unlocking: what opens the vault is the proof.
- **Environment variables, set by the worker.** What every language and tool
  reads, and what production uses. The worker asks for them
  (`ToServer::Secrets`) whenever it attaches an agent, runs a `!` command or
  opens a terminal, and keeps no copy. Which project it is comes from the
  session, never from what the agent says. The server looks the folder up
  among the projects of the worker that asks.
- **Names travel ahead of values.** Workers always know which secrets their
  projects have (`ToWorker::SecretNames`) and whether the vault is open. So
  an agent is told what it has, or what it has to do without; and when that
  changes, the sessions of the project attach their agent anew, once it and
  what it left running are at rest.
- **A Copilot process of its own.** The Copilot CLI serves every session of
  a worker from one process, and an environment belongs to a process: with
  secrets in it, each project's agent would have every other's. A session
  with secrets therefore gets a process for itself, which ends with it. It
  costs memory, for those sessions only. Claude Code has one per session
  anyway.
- **Locking does not reach into a process, so the process goes.** Work must
  not stop because its owner is away. `Actor::let_go` ends an agent that has
  secrets once it has rested for a while: five minutes when the vault is
  locked, fifteen while it is open. A build or a server it left in the
  background is work too. To know, everything such an agent starts carries
  a mark in its environment (`SHEPHERD_SESSION`), which also finds what
  detached itself; an MCP server or a waiting shell is told from work by its
  standard input and its parent. What is left is ended with the agent.
  `SHEPHERD_SECRETS_REST_SECONDS` shortens the five minutes, for the tests.
- **Some names are refused** (`reserved_name`), by the server when a secret is
  saved and again by the worker: a project's `ANTHROPIC_API_KEY` in the
  environment of Claude Code would be the key it is paid with, and `GH_HOST`
  would send Copilot's sign-in to another host.

## Live voice

A hands-free conversation with a session: you talk, it answers aloud while
it is still writing, and either of you can stop the other. Four parts, each
owning what only it can decide:

| Part | Owns |
| --- | --- |
| The browser (`web/src/voice/`, `web/public/vad-worklet.js`) | Hearing and playing: says when someone speaks, sends each utterance, plays the sentences it is given — and stops playing the moment a voice is heard, without asking anyone. |
| The dialogue (`server/src/voice/dialogue.rs`) | Whose turn it is: what of the session's reply is spoken, whether what was said takes the floor, what the agent is told about being interrupted. |
| The conversation (`server/src/voice/live.rs`) | Carrying: the session's events in, utterances to the recogniser, sentences to the synthesiser, events and speech out. |
| The engines (`server/src/voice/mod.rs`, `crates/voice`) | Two calls: speech to text, text to speech. |

The dialogue does nothing itself — no clock, no model, no network. It is
told what happens and answers with what is to be done. Turn-taking is all
edge cases, and this is what makes them testable by example.

**The floor.** Every sentence the server makes belongs to a *floor*, a
number that goes up each time the person takes it, and has a number of its
own on that floor. That one idea carries interruption end to end:

- **Speaking takes the floor.** When what was said is a turn, the floor
  number goes up. The browser drops every sentence of an earlier floor,
  playing or queued, and ignores whatever of them still arrives; the server
  drops the speech it had ready and — the part that is easy to miss — the
  rest of the message the agent was writing. An agent finishes its sentence
  after it was interrupted; without this it would go on being read aloud
  over the person who just spoke.
- **Stopping is not dropping.** The browser stops talking when it hears a
  voice, because only it can do that at once. Whether what it heard is a
  turn is the dialogue's answer, a moment later; until then playback is
  held, not thrown away. A cough, a key, a door — and the reply goes on
  where it was, a few words back.
- **Not every sound is a turn.** Nothing intelligible leaves the floor where
  it is. So does "mm-hmm" while a reply is read: someone listening says so.
  "Stop" (or "wait", "hold on") while a reply is read ends the reading and
  sends nothing: the session goes on with its work. The same words when
  nothing is being read are a message like any other.
- **The agent is told how far it was heard** (see *An interruption is
  said*): the browser reports where playback stood when the person began,
  and the message that took the floor carries the last words played.
- **There is always a button.** How well a voice is heard over our own
  depends on the room, the speakers and the browser's echo cancellation —
  none of which is ours. The orb in the conversation, and a key, end the
  reading without a word; the microphone can be turned off.

In the browser a live conversation belongs to the app, not to the page it
was started on (`voice/live.ts` holds the one there is: one microphone, one
conversation). Looking at another session, the board or the settings leaves
it running; the navigation shows it then, with its microphone button, and
leads back. It ends when the
user ends it, when it is moved to another session, and with its session or
the sign-in.

**What is spoken.** The session's replies, sentence by sentence as they are
written, with Markdown made speakable. A question the agent asks is said
with its options, and what is said next answers it: that question, by its
id, and only a question that was read out (see *A question is answered by
an answer*). A tool request is announced and decided on the screen: a
misheard word must not run a command. A conversation that is joined in the
middle of a turn says nothing of that turn — half a sentence is worse than
none — except the question the session is waiting on, which is what it
waits for.

**The transport** is a handful of ordinary requests on the page's own
connection (`POST /api/voice/live` opens a conversation; an event stream
brings what happens; each utterance is an upload, each sentence a download).
A connection of its own is the part that fails on real networks while the
rest of the app keeps working.

**It holds up when things go wrong**, which is when the first version went
silent:

- **A conversation outlives its stream.** Events are numbered and the latest
  are kept, so a stream that breaks comes back and continues after the last
  event it had. A conversation nobody listens to for 45 seconds ends by
  itself; when the server no longer has it (it was restarted), the browser
  opens a new one and keeps the microphone.
- **The session's stream is a head start, not the truth.** The pieces of a
  reply that stream in are used to speak early; the message as it is stored
  in the end is what was written. The dialogue counts what it has said and
  says the rest when the whole arrives. Pieces that go missing on the way
  (a slow subscriber is skipped by the hub) are noticed by sequence number
  and read from the store. No sentence is lost, none is said twice.
- **Nothing is made far ahead.** Speech is made at most eight sentences
  ahead of what the browser fetched, and the browser fetches three ahead of
  what it plays. A long reply costs neither side more than a short one, and
  an interruption throws little away.
- **One failure is one sentence.** A sentence that cannot be fetched is
  skipped; it never holds up the ones after it. Utterances are recognised
  one after the other, so what was said first is heard first.
- **A browser that will not play says so.** Browsers stop audio on their
  own (a phone call, a new output device, no touch yet); the conversation
  shows that and a touch resumes it.

**Hearing a voice** (`vad-worklet.js`) is a small detector on the audio
thread, in two steps because two things depend on it that want opposite
things. After 60 ms of something loud it says *onset*, and the app turns its
own voice down: cheap, and undone without anyone noticing. When it goes on
and has a pitch — it repeats itself at a period a voice can have — it says
*speech*, and the app stops talking. A click, a hiss, a fan never get that
far. What counts as loud is measured, not set: a few times the noise of the
room, and, while the app talks, a few times what the echo cancellation
leaves of its own voice. Turning down at the onset doubles as the test that
tells the two apart: the echo drops with the volume, a person does not. A
turn ends after a pause the owner chooses, and a word or two ("yes") ends
sooner than a sentence someone may still be thinking about.

**What can change without the rest changing** — the reason for the seams:

- *How a voice is detected* (a learned detector, detection on the server):
  the app only knows the four messages `onset`, `speech`, `cancel`, `end`.
- *Recognising while the person speaks*: utterances are numbered, so parts
  of one can be sent as they are spoken; the dialogue gets the same
  transcript, sooner.
- *How a turn is judged to be over* (by what was said, not by a pause), and
  any other rule of turn-taking: the dialogue is the one place, and its
  tests say what must keep working.
- *Other models, or speech that streams*: behind the two calls of the
  engines; sentences are already addressed by floor and number.
- *Another client* (a phone, a headset): the protocol is six requests.

## Speech models

`crates/voice` runs a recogniser and a synthesiser on the CPU through ONNX
Runtime, with one target: live use on a fraction of one core of a small
server. Both are a choice of two (Settings → Voice); the choice is the
server's, since the models are.

- **Recognition: NVIDIA Parakeet TDT** (`stt.rs`). The default is the 110M
  model, int8: English, 10 s of speech in about 0.55 s on one thread. The
  0.6B v3 model with a 4-bit encoder is the choice for 25 European
  languages and the best accuracy, at about four times the compute and
  twice the memory. Both share one implementation: a FastConformer encoder,
  then greedy token-and-duration decoding over the joint network.
- **Features are computed in Rust** (`mel.rs`): NeMo's pre-emphasis, a
  512-point FFT, a Slaney mel bank, log and per-bin normalisation — about
  150 lines instead of a DSP dependency or a third model file.
- **Synthesis: Supertonic 2** is the default (`supertonic.rs`):
  character-based, so it needs no phonemiser, and a sentence takes about
  5% of its own length.
- **Synthesis: Kokoro 82M** is the choice for a more natural voice
  (`kokoro.rs`), at about seven times the compute. What is the same for
  both — cutting text into chunks, normalising, trimming silence, levelling
  — is `tts.rs`; a model is an `Engine` that reads one chunk in one voice.
- **Kokoro reads phonemes, and they are made in Rust** (`phonemes.rs`),
  from the lexicon its training text was phonemised with (about 180 000
  words, downloaded with the model). A word the lexicon lacks is a known
  word with an ending, an abbreviation that is spelled, two known words
  written as one, or read by letter-to-sound rules; a small table holds the
  words of the trade ("config", "JSON", "kubectl"). The usual alternative,
  the `espeak-ng` program, would be a system package the installer cannot
  add to a personal install, and the model was not trained on its output.
- **Measured, not assumed** (the whole engine, Parakeet 110M listening):
  with Supertonic it peaks at about 570 MB, with Kokoro at about 1 GB; with
  Parakeet 0.6B v3 add about 400 MB. Kokoro makes a second of speech in
  about 0.3 s on four threads and 0.45 s on two. Its smaller files (8-bit,
  16-bit, mixed) were measured too: none is faster or uses less memory at
  run time, and the 8-bit one is slower and misreads more, so the
  full-precision file is the one downloaded. ONNX Runtime's arena allocator
  is off: a server keeps these models for days, and memory one long
  utterance needed should go back to the system.
- Switching a model unloads voice first, so a switch never holds two models
  of a kind.
- Each synthesiser has voices of its own. A browser remembers the voice it
  chose; one the model in use does not have is the default voice, not an
  error (`voice.rs`).
- Model files are pinned to a commit and an exact size; directories of
  models an earlier version used are removed.

## Adding workers

There is one install script, `/join.sh`, the same for everyone. It
downloads the worker, verifies it against the checksum in the script, and
runs `shepherd-worker join`, which gets its secret one of three ways:

- **One-time code**: an argument (`… | sh -s -- --code <code>`), valid once
  and for 15 minutes.
- **Join key**, for machines that come and go: from `SHEPHERD_JOIN_KEY` in
  the environment, or from a `KEY=VALUE` file named with `--env-file` — a
  project's git-ignored `.env`, which a dev container can read without any
  set-up on the developer's machine. The worker warns when git would commit
  that file. An env file can only provide the join key, an agent token and
  proxy settings: nothing that changes which programs run.

No secret is ever part of an address, where proxies and access logs would
see it; it only travels inside the worker's encrypted connection.
`shepherd-worker join` is idempotent, so a container runs it at every
start. A machine may name folders it wants as projects when it joins
(`--project`, sent with the enrollment): a dev container's workspace is a
project from its first start, with nothing to set up by hand. A machine
that joins with a key under the name of an *offline* worker that joined
with the same key takes over that worker's id (new key pair, same entry,
projects and sessions): a rebuilt container is the same workspace, not a
new row. A name in use by an online worker gets a suffix instead. The
join key is removed from the environment of everything the worker starts,
because the agents run other people's code.

Either way the worker generates an Ed25519 key pair, registers the public
key, and pins the server's identity key. Every connection is a mutual
challenge–response over those keys (`sign.rs`). That proves who is on the
other end; what keeps the conversation that follows private and unaltered
is TLS, so a worker only accepts a plain `http://` server on its own
machine unless told `--insecure`.

The link itself is hardened for an endpoint anyone can reach: a browser is
turned away (a page always sends `Origin`; workers never do), the
handshake has one deadline, sockets that have not spoken yet make room for
newcomers (see *Sign-in, and what a stranger can hold*), the first message
is small, rejected attempts are logged at a limited rate, and messages
after it are capped — workers batch their events by size to stay under the
cap.

## Port forwarding

An agent on a server somewhere starts the application it built; its owner
wants to click through it in the browser on their laptop. A **forward**
makes a port of a worker's machine `localhost:<port>` on another machine
(`protocol/forward.rs`, `worker/forward.rs`, `server/forward.rs`).

- **Localhost on both ends, and nothing in between to reach.** The machine
  that listens binds `127.0.0.1` (and `::1`); the worker at the far end
  connects to its own `127.0.0.1`. No port is opened on any network, no
  address is handed out, and the application is never served under the
  server's own origin (see *Decisions that said no*).
- **A forward is a row; where a connection leads is the row's to say.**
  `forwards`: this port of this worker, on that port of that machine. Only
  the owner makes one — signed in, or through Shepherd when they ask
  (`forward_port` waits for the user during an automatic turn, like
  everything that outlasts one). The machine that listens accepts a
  connection and names the *forward* it came in on; the server looks up
  the worker and the port. A listener can therefore open connections for
  its own forwards and nothing else, and has no way to name a destination.
- **The far end is a port number.** There is no host in a forward, and a
  worker only ever connects to itself: a forward is a way to look at what
  runs on a machine, not a way into the network that machine is on.
- **Two kinds of machine listen.** Another *worker* — its link is
  authenticated both ways already. Or a *forwarder*: the forwarding script
  (`server/forward/shepherd-forward.py`, handed out at `/forward.py`), for
  a laptop on which a worker binary cannot be installed. It is one file of
  Python with no dependencies, and it can do one thing: listen for the
  forwards the owner gave it. It never dials, runs or reads anything, so
  the laptop exposes nothing of itself.
- **The script proves itself with a token, got for a code.** The owner
  adds a forwarder by name and gets a command with a one-time code (160
  bits, 15 minutes), as for a worker. The script trades it
  (`POST /forward/enroll`) for a token it keeps in a file only its user can
  read; the server keeps the hash. A long-lived secret is thus never on a
  screen, in a shell history or in an address. Python's standard library
  has no signatures, so unlike a worker the script cannot prove itself
  with a key pair: its link is TLS (the script refuses a plain `http://`
  server that is not on its own machine) and a bearer token. What that
  token is worth is the ports forwarded to that one computer, for as long
  as they are — which is why a forwarder is not a worker, and its token
  opens nothing in the API. Removing the forwarder drops its link at once.
- **Who it is, is settled before there is a socket.** The script's link
  (`GET /forward/ws`) carries the token in the request that opens it, so a
  stranger is answered `401` and never holds a socket that waits for a
  first word (compare the worker link, which needs places for those). A
  page is turned away by its `Origin`, as on the worker link.
- **The bytes travel over the links there are.** A connection is a
  *stream* of small frames (`Frame`: `open`, `dial`, `data`, `credit`,
  `eof`, `close`) inside a worker's link, or the script's. No second
  connection per forwarded one: that would be a new endpoint to guard, a
  TLS handshake per request of a page, and nothing the built-in worker —
  which has no socket at all — could use. Files and pictures already cross
  the link in parts; this is the same road.
- **Flow control is end to end, and the server counts along.** Each end
  may have sent 256 kB of a stream that the other has not confirmed
  writing to its socket (`credit`). A download faster than its reader
  waits at its source, and neither the links nor the server queue more
  than a window per stream — which is what makes it safe to share a link
  with session events: a part is at most 32 kB, and a stream can never
  put more than its window in front of them. The server holds every
  stream to its window itself (`Stream::admit`): an end that sends beyond
  it, or parts larger than a part, loses the stream. Confirmations of
  nothing are dropped, so no frame that is free to send can pile up for
  the other end. Streams are counted per listener.
- **The two directions do not wait for each other**, as in TCP: a worker
  (and the script) carries each stream as a reader and a writer side by
  side, and passes on a half-close. A stream that ended in good order is
  closed *after* the bytes still queued for it; one that failed, at once.
- **Listening is reported, not assumed.** The server tells a listener all
  its forwards whenever they change and whenever it connects (`listen`),
  and the listener says for each whether it listens or why not (the port
  is taken). That state belongs to a connection: when the machine goes
  away the forward is `offline`, and its streams are ended at the other
  end.
- **A stream is named by the listener**, with enough random bits that two
  never pick the same; the server answers for a stream only to the two
  machines that are its ends, so a name that leaked is of no use to a
  third.
- **What it does not protect against** is the machine that listens: a
  forwarded port is a local port, open to every program and user there,
  and to pages in its browser as any development server is. And the server
  relays the bytes in the clear, as it does everything else that passes
  it.

Cost: a megabyte through a forward is a megabyte and a third on the link
(base64 in JSON, as for files) and two copies in the server. Through the
script, 8 MB of a page arrive in about a tenth of a second on one machine.

## Proxies

`HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` are understood everywhere
(`protocol/proxy.rs`): the worker tunnels its link and its updates through
the proxy with `CONNECT` (`worker/net.rs`), and every program that is
started — the agent CLIs, `curl` for updates and voice models — gets the
same settings in its environment. The server's can also be set in the UI,
which takes precedence over its environment. A worker stores the settings
it joined with, because the service that runs it does not have the joining
shell's environment.

Supported are plain `http://` proxies, with or without credentials. TLS to
the proxy and SOCKS are refused with a clear message rather than half
supported. This machine itself is never reached through a proxy.

## Side questions

`/ask` puts a question to a *copy* of the conversation: the backend forks
the agent's session, asks the fork, reports its answer and deletes the
fork (`copilot.rs`, `sessions.fork`). (A copy that is kept, as a session
of its own, is a fork: see *Forks*.) The session itself never sees the
question or the answer, so follow-up questions cost it no context. The
copy may read but not change: it may read files, run a shell command the
CLI marks read-only (the request as a whole *and* every command in it —
the CLI's verdict for the whole request may rest on approvals the session
was given earlier — with no redirection to a file, no URLs and no sandbox
bypass), and of the orchestrator's tools use only the ones that look
things up; everything else is refused. A refusal always carries a reason:
the CLI takes a bare `reject` as the user stopping the turn, so the copy
would end without answering ("the agent gave no answer"); with a reason
the agent tries a read-only way or answers with what it knows. Question and answer are events (`aside`, `aside_done`) —
visible in the trace, absent from the agent's memory — and a side question
can be asked while the agent is working, because it is not a turn.

## Files

The file browser and editor act on a session's working copy — or on another
worktree of its repository, see below —
(`worker/src/fs.rs`, `server/src/files.rs`):

- Paths are relative to the session's folder. Absolute paths, `..`, and
  `.git` are rejected, and whatever a path resolves to — links included —
  must still be inside the folder and outside its `.git`.
- Content crosses the worker link in parts of at most 1 MB. Downloads stream
  with bounded memory; uploads are assembled in the worker's state directory
  and moved into place in one step, so the agent never sees half a file.
  When that directory is on another filesystem the file is first copied
  next to its destination under a random name that must not exist yet, so
  nothing planted in the repository can redirect the write.
- The editor opens text up to 1 MB. Larger and binary files are only offered
  for download. A save carries the modification time the edit was based on
  and is refused if the file changed or was deleted since (the agent may be
  editing too).
- The editor saves by itself, after a second without typing. There is no
  setting for it and no separate draft: the file on disk is what the agent
  sees, and a draft it does not know of is how the two get out of step. The
  open file and its saving live outside the component
  (`web/src/openfile.ts`), because a save outlasts the view that started it:
  one that ends after the person left and came back must still set the
  version the next save is based on. Saves go one at a time for the same
  reason. After a refusal nothing is saved until the person chose; after
  another failure the next edit, the worker's return or "Try again" does it.
  A page that is closed with something unsaved asks first.
- When a turn ends the open file is read again, and replaced only if it is
  another version and nothing was typed: the cursor stays where it was. A
  read that fails for a passing reason (the worker does not answer) replaces
  nothing, and a file that was gone is looked for again.
- Whether a file is shown rendered belongs to the open file too, not to the
  component: a new version, or a look at the conversation, leaves the preview
  as it is. Only another file, or a link to a line, goes to the editor. A link
  is followed once, not again whenever the worker reconnects.
- Making, moving, copying and deleting are orders to the worker like the
  rest, held to the folder the same way, and none of them replaces anything:
  a name that is taken is refused, so that a rename or a new file cannot
  cost another one. A folder is only deleted when the request says
  `recursive`, never the top one, and links in it are removed, not followed.
  A name can still be taken between the look and the move by another program
  of the same user; that is not a boundary.
- A move and a delete wait for the save that is under way and hold up the
  next (`OpenFile.alone`): one that crossed them would bring the old name
  back. The open file goes along with what is not saved yet, and so do its
  review comments.
- The rows of the tree (`FileTree.tsx`) are a component of their own that is
  drawn again only when a listing changes, with one set of handlers for all
  rows: typing next to a tree of thousands of files costs nothing in it.
- Downloads are always `application/octet-stream` attachments under a
  `sandbox` policy; previews are built in the page from the bytes. A file
  from a repository can therefore never run as a page of this origin.

The editor (`web/src/components/Editor.tsx`) is a plain textarea — typing,
selection, undo and accessibility are the browser's — over a coloured copy
of the visible lines only. Highlighting (`web/src/highlight.ts`) works line
by line. All it keeps of a file is the state each line starts in (inside a
comment, a string, …); after an edit it looks at the lines that changed and
goes on until the states are what they were (`lineStarts`), so a keystroke
costs the same in a 20-line and a 20 000-line file. A line is one row high, unless lines are wrapped: the
browser breaks them, with the same rules in the textarea and in the copy, so
the heights come from the browser as well. Most lines certainly fit; the others
are measured once, together, in a hidden element (`Ruler` in `web/src/wrap.ts`),
and remembered until the width changes. A keystroke measures one line at most.

What the keys do to whole lines (`edits.ts`) and finding text (`find.ts`) are
functions of the text without a page. Each results in one replacement that is
made as if it were typed, so that the browser's own undo takes it back. The
browser's time for that grows with the square of the number of lines, though —
8000 lines take it most of a minute — so a change of more than a few hundred
lines sets the text directly, and the editor remembers how to undo that one.

## The other worktrees of a repository

A session works in one folder, but its repository may be checked out in
more: the worktrees other sessions got, and those an agent makes for itself
(Claude Code does, when asked to work in one). What such an agent changed is
not in the session's folder at all. So the Files and Changes views can look
at any worktree of the session's repository, the session's own being where
they start.

- **A view on a session, not a new thing to navigate to.** The file and diff
  requests of a session take an optional `worktree` (its folder), from the
  browser's `?worktree=` down to `Request::FsList`, `Diff` and the others;
  `Request::Worktrees` lists what there is to choose from (`git worktree
  list`, the session's own first). There is no second set of requests and no
  page: a picker in both views, which is only there when the repository has
  more than one worktree (`web/src/worktrees.ts`, `components/Worktrees.tsx`).
  Both views show the same one, so a file opened from its changes is that
  file; the choice lasts as long as the page, and ends when the worktree does.
- **The folder comes from a request, so it is trusted with nothing**
  (`git::worktree_dir`). It has to be, to the letter, a worktree git lists
  for the repository of the session's own folder: no other spelling, no
  folder inside one. That list is itself only what files under `.git` claim,
  so the folder also has to belong to that repository by its own account
  (the same `--git-common-dir`): a repository cannot name a home directory
  its worktree. Git runs in the folder only after it was found in the list.
  This is checked on every request — nothing is remembered that could go
  stale — and inside the worktree the file browser is confined as it is in
  a session's folder.
- **A worker that predates this would not look where it is told**: it would
  ignore the field and read, or write, in the session's own folder. The
  server therefore refuses a `worktree` for a worker older than 0.16.0
  (`Hub::worktree_arg`), and such a worker lists no worktrees to choose.
- **"Since the session started" has no meaning elsewhere**: the session did
  not start there. In another worktree the choice is between uncommitted
  work and the branch against its base, and the worker answers a request
  for the session's changes with the branch's.
- **A review comment says where it is.** A comment on a file of another
  worktree carries that worktree's folder; it shows on that file only, and
  the review message puts such comments under a line that names the
  worktree ("In the worktree …:"), so the agent knows which file is meant.
  The trace reads that line back: the link of such a comment opens the file
  in that worktree.

## The diff view

A diff can be any size, so nothing ever holds all of one: not git's output
in the worker, not a message on the link, not the page.

- **A list first, changes on demand.** `Request::Diff` answers with the files
  and their line counts (`crates/worker/src/diff.rs`: one `git diff --raw
  --numstat`, and the untracked files, whose lines are counted by reading
  them — not one git per file). `Request::DiffPatches` answers with the
  changes in the files asked for, a megabyte at a time: many small files with
  one run of git, a large file in parts (`next`). Git's output is read as a
  stream, a line too long for a screen is cut short and says so, and git is
  stopped once a part is full. The server keeps nothing of it.
- **Stateless, yet consistent.** The list names the commit it compares with
  (`base_id`) and patches are asked for against that commit, so a commit made
  in between does not mix two comparisons. Each file has a `version` (size,
  times and mode in the working copy): parts of different versions are not
  put together, and after a refresh only files whose version changed are
  fetched again — the old patch stays on screen until then.
- **One commit is the same diff with another right side.** `Request::Diff`
  takes the `commit` to look at, and the patches and pictures are asked for
  with it, so that they come from git's objects instead of the working copy.
  The answer lists the commits of the comparison either way: one request, so
  the list and the changes are of the same moment.
- **Paths are hostile here too.** A base is only ever a commit id, paths are
  literal, and an untracked file is only shown when git lists it as untracked
  inside the repository; a link is shown as what it points to. What comes out
  does not depend on anyone's git configuration.
- **The page draws what is on screen.** `web/src/diff.ts` gives every file,
  line and comment a place in one long column (a line is
  a fixed height, or a whole number of them when wrapped) and `components/Diff.tsx` draws the part around the
  window, and fetches a little further. A file that is not there yet takes
  the room its line counts promise; when that turns out different, what is at
  the top edge stays where it is. A small diff is drawn whole, so the
  browser's own search works in it; in a large one it only finds what is on
  screen. Files with very many lines start folded, and the column is kept
  below the height browsers can show.
- **Side by side is another kind of row.** A patch is one list of lines;
  `Patch` also pairs them (the nth removed line of a change with its nth
  added one), and the layout counts pairs instead of lines. Everything else —
  loading, windowing, comments, the file being read — is the same code. The
  two sides are two columns, so text is selected on one of them, with one
  sideways scroll position; a comment leaves the same room on both. The view
  stays at the same line when the kind of row changes.
- **Wrapping is a calculation.** A diff is too large to ask the browser how
  high its lines are, so `breaks` in `web/src/wrap.ts` decides where a line is
  broken, from the width in character cells, and the page draws those rows.
  `Patch.tops` keeps the sum per row; parts that arrive later are added. The
  breaks are generated by the stylesheet, so copied text does not have them.
  The setting is off at first and one for the diff and the editor; the view
  stays at the same line when it, or the width, changes.
- **A comment being written** is drawn also when it is scrolled away from,
  and its text is kept outside the box: it is not lost to windowing, nor to
  switching between the two kinds of rows.
- **A picture that changed has no lines**, so its file takes a fixed number
  of rows — the layout stays a calculation — and shows the picture as it
  was and as it is. `Request::DiffBlob` reads one side of a file in parts:
  the old one from git's objects (`git cat-file`, by commit id and path, so
  no filter of the repository runs), the new one from the working copy,
  held to the repository the way the file browser is held to its folder. It
  is a request of its own, not the file API, because a diff is of the whole
  repository while a session may work in a folder of it.

### What a session changed, and what it pulled in

The commit a session started from is the wrong thing to compare with as soon
as anything comes in: a pull, a merge or a rebase would show the work of
others as the session's. What is compared with instead is the history
*without the commits made here* (`crates/worker/src/history.rs`):

- **The reflog tells what was made here.** An author does not: all sessions
  of one person commit under one name. Every working copy keeps a log of how
  its HEAD moved, and that tells a commit from a pull. A commit is remembered
  by who wrote it and when, which stays the same when it is rebased. The log
  of the branch is read too, as a worktree that was cleared away and made
  again lost its own. Without a log (it can be off, and git drops entries
  after some months) all since the start counts as the session's, as before.
- **The base is found by walking the graph.** Of a commit with nothing of ours
  before it, it is that commit; of one of ours, that of its parent; of a
  merge, that of its sides together. Nearly always this is a commit there is.
  Only when the two are woven together (a branch with earlier work that takes
  in the main branch; others' work on top of ours) git merges in memory
  (`git merge-tree`, git 2.38) and the result is stored as a commit that
  nothing refers to. The same merge has the same id, so patches can be asked
  for later, and git clears it away by itself. No branch, index or file is
  touched, and the merge drivers a repository names are not run. When it
  cannot be done, the start is compared with, and the page says so.
- **A conflict that was resolved is work of the session**: the base has both
  versions, marked, and the resolution is the change. A merge commit that is
  looked at alone is compared the same way with its sides merged again.
- **Sessions in one folder cannot be told apart**, nor from what the owner
  commits there: they share the log. Worktrees are the answer to that.
- **The branch** is compared with where it last met the main branch, as it
  is here and as the server had it: with both, if each has something.

The list beside it (`DiffIndex.tsx`, windowed as well) is flat or a tree of
folders, and the diff is in the order of the tree either way, so that reading
walks down the list. It marks the file being read: the one at the top edge of
the diff. The last files can never be scrolled up to that edge, so over the
last screenful the place looked at moves down to the bottom edge, and every
file gets its turn; a file picked from the list is the current one until the
diff is scrolled. A file in a collapsed folder marks the folder.

## Reviews

A review is written in the browser and sent as text. Comments are made on
lines of the diff and of files (`web/src/review.ts`; kept per session in
the browser's local storage until sent, so a review outlives its tab and
is the same in every tab) and sent as one ordinary message that names the
file and line of each comment and quotes the line. A comment on a commit is
about the line in that commit: it carries the commit's id, shows only there,
and the message says "in commit …" after the line. Nothing about reviews
exists on the server or in the protocol: the agent gets a message it can
act on, the trace keeps what was said, and the UI turns each `file:line`
of such a message — and each one an agent writes in a code span — into a
link to that line (`#/s/<session>/files/<path>/<line>`).

## Slash commands and the keyboard

One menu, three sources (`web/src/commands.ts`):

- **App commands** act through the same API as the buttons and win when a
  name clashes, because they also update the UI's own state.
- **Routines** are the prompts the owner keeps (see *Routines*), each under
  its name as one word (`web/src/prompts.ts`). Choosing one puts its prompt
  in the box, to be read, added to and sent as an ordinary message; a
  prompt that says `$ARGUMENTS` is completed to its name instead, and what
  is typed after it is filled in there. The page has them already: routines
  come with the first answer a page gets and are announced when they
  change. Nothing is sent by choosing one. The word of an app command
  stays the app's — the Routines page says so on such a routine — and a
  routine comes before an agent command of the same name: the owner chose
  to call it that.
- **Agent commands** are listed by the session's backend and run on its
  worker (`ToWorker::Command`). The trace records what was typed; what the
  command produces arrives as events: output as a note, or a prompt that
  starts a turn. Commands that would move a session out of its project
  folder, and all but a few for the orchestrator, are not offered.

Keyboard shortcuts come from one table (`web/src/shortcuts.ts`, filled in
`App.tsx`) that both drives the keys and fills the overview, so the two
cannot drift apart. Keys without a modifier only work while nothing is
being typed and no dialog is open; anything that approves needs Shift.
Keys with a modifier work while typing too, so what is wanted with the
cursor in the message box has one: the voice keys are Alt+V, Alt+S and
Alt+M (in a conversation the message box usually has the cursor). With Alt
a letter is read from the key, not the character, since on a Mac Option
types another one (⌥M is "µ").

Two rules keep the keyboard from doing what was not meant:

- A card that waits for a decision (an approval, a question) hears the
  keys before the table does, and a key it takes goes no further: with a
  question open "2" picks the second answer and does not open the files.
  Only the oldest waiting card acts, and only in the view of one session —
  on the board, where several sessions may wait, one key press would
  otherwise decide for all of them.
- Walking through the sessions (`j`, `k`) leaves the focus where it is. A
  session opened any other way puts it in the message box, where the next
  key would be text instead of the next step.

## Updates

- The server reads a **release feed** — a URL holding `release.json`,
  `install.sh`, `SHA256SUMS` and the archives — to learn that a version
  exists and what changed. By default it is the latest GitHub release.
- Installing runs that release's installer (checksums verified), as its own
  systemd unit because it restarts the service. From the UI this is offered
  only for a personal install; elsewhere `shepherd update` is shown. The UI
  already has the power of a shell on the server through its agents, so this
  adds no privilege; the feed is fixed in settings, not chosen by a request.
- **Workers follow their server** (`worker/src/update.rs`). At every connect
  a worker fetches the manifest of the server's worker build: version,
  checksum and publication time, signed with the server's identity key —
  the key the worker pinned. It installs the build when it differs from the
  running one and is newer (higher version, or same version published
  later than the build installed last), then re-executes itself once no
  session is mid-turn. An old manifest replayed on the network is never
  newer, and a download is checked against the signed checksum.
- **Agents are updated by their own CLI** (`Worker::update_agent`, `cli.rs`),
  when the owner says so. `copilot update` and `claude update` know how they
  were installed, which channel they follow and how to verify a download;
  fetching agents ourselves would copy all of that and get it wrong. The
  server names the agent and nothing else: not a program, a version or an
  address. The worker answers at once and does the work in the background —
  downloads are hundreds of megabytes — so nothing depends on a page staying
  open: its description says that an agent is being updated, and a notice
  says how it ended. Success is judged by the version that is there
  afterwards, not by the exit code, since an install a package manager owns
  reports success without changing anything.
- **An update ends no turn.** Running processes keep the version they have;
  a session attaches anew once it is idle (the same `Refresh` as after a
  change of instructions). Copilot's shared process is let go
  (`CopilotHub::renew`): new attachments start a new one, and the old one
  ends with the last session that uses it. npm is the exception — it
  replaces the files under running processes — so an npm install is not
  updated while its agent is at work. A worker does not restart into its own
  update while it updates an agent.
- **Copilot is started as the installed version.** `copilot update` replaces
  a standalone program, but the CLI's package cache can also hold a newer
  version than the program does, which `--no-auto-update` (versions must not
  change by themselves under a worker) ignores. So the worker asks
  `copilot --version` and names that with `--prefer-version`. The flag is not
  a documented one: a CLI that rejects it is started without.
- The changelog is embedded in the server and shown as "what's new".

## The UI

- **No header.** Vertical space is the scarce resource. Navigation is a
  drawer on the left; everything about the open session is a panel on the
  right; both collapse to rails and become overlays on small screens.
  Toolbars are one row and shorten what does not fit instead of wrapping.
  The pages of the app are one row of six at the foot of the drawer. A new
  page has to earn a place there: what is looked at now and then is a tab
  of a page that is there (Spending and Secrets, under Settings), and what is another
  face of something that exists is that thing (a prompt that is kept is a
  routine).
- **Material 3**, hand-written in `web/src/styles.css`: colour roles, shape,
  type and state layers as CSS variables, light and dark. The scheme is
  blue on neutral surfaces; green and red are kept for what they mean
  (success, additions, errors, removals). No styling library: the whole
  stylesheet is smaller than such a library's runtime.
- **Dialogs are rendered at the top of the document**, not where they are
  used, and centred with flexbox: where a dialog ends up must not depend on
  the column it was opened from or on the longest line inside it.
- **State** is one small external store (`web/src/store.ts`) kept in sync
  by the event stream; components subscribe to slices.
- **One list of sessions, ordered by what needs you** (see *What needs
  you*). Projects do not split it into lists of their own — what needs
  attention would then hide behind whichever project is folded. One choice
  in the navigation narrows the list and the board to a project instead
  (and says how many need you in the others); it is kept in the browser,
  and a new session starts in the project that is shown. What was not read
  is bold with a dot of its own, and said in words to a screen reader:
  weight and colour are for the eye.
- **Model output is never parsed as HTML.** Markdown is rendered straight to
  React elements; links are limited to http, https and mailto, and to
  places in the session's own files. Line breaks inside a paragraph follow
  CommonMark (a soft break is a space; two trailing spaces or a backslash
  make a hard break), so a Markdown file wrapped at 80 columns reads as
  prose and an agent's answer renders as it would on GitHub.
- **A diagram is a picture** (`web/src/components/Diagram.tsx`). A fenced
  `mermaid` block is drawn by Mermaid, which is a separate chunk imported
  the first time a diagram comes on screen — the app's own bundle does not
  grow, and a page without diagrams never downloads it. Mermaid runs with
  `securityLevel: 'strict'` and without HTML labels, settings a diagram's
  `%%{init}%%` cannot change; the SVG it makes is shown as an `<img>` from a
  `data:` address, never put into the page, so whatever got through runs
  no script and fetches nothing (and the page's CSP forbids inline script
  besides). Text is measured in the page and drawn in the picture, so both
  use the generic `sans-serif`. A block still being streamed is code until
  its fence closes; drawn diagrams are kept per theme and source, so a
  trace drawn again does not lay them out again.

### What the page holds

A tab stays open for days, next to an editor and a build, with sessions of
thousands of events. What it costs must follow from what is on screen, not
from what was ever looked at:

- **A trace in the page is a window, not a copy** (`web/src/trace.ts`,
  `TracePane` in `Chat.tsx`). It opens with the last 400 events and loads
  older ones when they are scrolled to. At the end of a trace of more than
  1200 events, what is screens above is let go of again. Of the sessions
  that were left, the ends of the last three stay, so that going back is
  instant; any other is fetched again. Dropping is safe because the server
  has everything and events have numbers.
- **What is read stays where it is.** The pane remembers which row is at its
  top edge and how far from it, and puts that row back after every change
  above it: older messages, a picture, the full trace. Measuring the
  difference in height, as it did before, only holds when nothing else
  changes in the same moment.
- **The text of a step comes when the step is opened.** What tools were given
  and printed is nearly all of a trace's bytes and is folded away. So the
  page asks for events in brief (`?brief=true`, and always over the live
  stream): texts over 4 kB are cut to their first kilobyte and the event is
  marked `cut` (`crates/server/src/brief.rs`). Opening the step fetches the
  whole event and closing it lets go of it. Everyone else — the API without
  `brief`, Shepherd's tools, the store — has whole events. The user's own
  commands are never cut: their end is on screen.
- **The same events give the same row objects** (`buildItems`), and rows are
  memoised on them. A word that streams in therefore draws its own row and no
  other. Before, every word drew the whole conversation, which on a long
  one took several frames per word.
- **At most one update per frame.** News of the stream is applied to the store
  at once, and the components hear of it once per frame, however many
  sessions talk at the same time. A tab in the background has no frames; a
  timer stands in, so that its title and its notifications go on.
- **The board is alive where it is seen.** A tile follows its session only
  while it is near the screen (`useNear`), and rows scrolled out of a tile
  are skipped by the browser (`content-visibility`). Their heights are then
  estimates, so a tile scrolls from its end (`column-reverse`), where the
  newest line is. The conversation itself does not use this: its reader
  scrolls through it, and estimates would move the scroll bar.
- **A picture is let go of** when it is thousands of pixels away, and leaves
  its place as large as it was.

`scripts/bench-web.mjs` measures it: it fills a throwaway server with 300
sessions and 125 MB of events and reports memory, page elements and processor
time for opening, scrolling, streaming, typing and the board. Point
`SHEPHERD_WEB_DIR` at another build of the UI to compare.

A list that only draws the rows on screen (virtual scrolling) was considered
for the trace and not chosen: rows have no known height, find in page and
selecting across messages would stop at the edge of the screen, and with the
window above there are never many rows at the end, where a session is watched.
Whoever scrolls back through a whole conversation has all of it in the page
until they return to its end.

## Archiving

Finished sessions are archived to keep the navigation, the board and
Shepherd's lists short. Archiving releases the agent, so a session with work
in flight (running, starting, waiting for a decision) is never archived in
bulk; "archive everything that is done" means idle coding sessions, and in
the lists those that were read. One
endpoint (`POST /api/sessions/archive`) archives or restores a list and
answers with what changed, which is exactly what the notice's **Undo**
restores.

### The worktree of an archived session

A worktree with a build and its installed packages in it is most of what a
finished session keeps of a disk, and a worker with a hundred archived
sessions used to keep a hundred of them. Archiving therefore puts the
session away on its worker (`Actor::put_away` in `session.rs`), and a
worktree whose sessions are all put away is **cleared away**
(`worktree::clear`) when nothing is lost by that.

- **Nothing that git does not have is ever removed.** The worktree goes
  only when it is on a branch (commits no branch names would be lost with
  the folder) and holds no change and no file that is not committed. The
  worker looks first, to be able to say why a worktree stays, and then
  removes it with `git worktree remove` *without* `--force`, so that git
  itself refuses whatever changed in between. What git ignores — build
  output, installed packages, the bulk of it — goes: that is the point, and
  it is what the repository's hook makes again. The branch stays, and the
  session says what happened (`info`, `sub: "worktree"`): removed, or kept
  and why. Deleting a session still removes its worktree whatever is in it,
  unless something else uses it:
- **Nor is a folder something else works in.** An agent goes where it is
  told, and that can be the older worktree of another session; so can a
  person in a terminal. All is committed there, and removing it still breaks
  their work. The worker notes when a worktree's own sessions last worked in
  it (`Meta::worked_at`: the end of a turn, or of a command of the user's).
  A file or folder in it that changed later, or a later entry in its git log,
  is something else's doing, and when that is less than a day ago the
  worktree stays (`worktree::in_use`). What git ignores counts: a build that
  runs there is use. It is the last thing looked at before the worktree goes,
  and it stops at the first change it finds. The worker looks again every
  hour (`tidy` in `lib.rs`), so the worktree goes by itself in the end. One
  whose last session was *deleted* has no session left to look for it: it is
  noted in `worktrees-left/<name>`, and from then on goes by the rule of
  archived ones, because what is not committed there may be another's. What
  this does not see: a session that only reads there, and changes made
  before the worktree's own session last worked.
- **Restoring brings it back, and so does writing to the session.** The
  server says `ToWorker::Restore` when a session leaves the archive; a
  message, a command or a side question for a session that is put away
  takes it up as well (`Actor::take_up`), so it does not depend on the
  worker having heard of the restore. The worktree is made again from its
  branch with the machinery that made it first (`worktree::again`, the
  same `Setup` in the actor): a step in the trace that streams what the
  hook prints, can be stopped, and holds back what needs the folder until
  it is there. A worktree that was not cleared is simply used: nothing is
  made and nothing is said. Until it is back, the session's files and
  changes answer that the worktree was removed and how to get it back, and
  the session gets no agent — one attached to a folder that is then
  removed under it would be worse than none.
- **The branch it was on is noted, not guessed.** An agent may have switched
  branches in its worktree, and a fork has another id than the session
  whose worktree it shares, so the branch cannot be worked out again. The
  worker writes it, with the commit it was at, next to its state
  (`worktrees-cleared/<name>`) before it removes the folder. When the
  worktree is made again and the branch was deleted meanwhile (merged,
  usually), the branch is made again at that commit, and from where the
  repository is now when the commit is gone too: a session is never left
  without a folder. (Nor when other hands removed its worktree, which
  leaves no note: it is made on the branch a session gets by default, whose
  name is in the folder's.) What the note says becomes arguments of git, so
  it is checked like any input.
- **Forks share it.** A worker counts, per worktree, the sessions that work
  in it and those of them that are not put away (`worktree::Sharing`). It
  is cleared when none is open, and removed for good with the last session.
  Clearing, making again and removing one worktree exclude each other (a
  lock per worktree), and the count is raised before a session waits for
  that lock: a worktree that is taken up while its clearing waits in line
  is not cleared at all. Clearing is disk work, and after an update there
  may be hundreds to do: one at a time, in tasks of their own. The actor of
  a put-away session stays only until its clearing is over, takes commands
  meanwhile, and ends as it always did.
- **The server says again who is archived.** A session can be archived
  while its worker is offline, and the sessions archived before workers did
  any of this still have their worktrees. So when a worker connects, the
  server names its archived sessions that got a worktree
  (`ToWorker::Archived`, in parts of 500), and the worker puts away those
  that still have a folder to clear — which also looks again at one that
  had to stay because of uncommitted work. The others are not woken: the
  check is one small file per session. Those that are, are woken one after
  another, each when the one before it has ended: an actor holds its spool
  open, and hundreds at once would be hundreds of open files. A worker from before the feature
  does not know the two new messages and ignores them; its worktrees stay
  until it has updated itself.

## Decisions that said no

- **A message that answers the open question.** It was so for a long time:
  whatever reached a waiting session became the answer. It saved the
  message box one request and cost every other sender the truth — Shepherd
  answered questions it had not seen, and nobody else got to see them. An
  answer names its question.
- **Letting only the user's messages answer.** Telling senders apart on the
  worker (a message from the user answers, one from Shepherd does not)
  keeps the convenience and half the bug: a line the user queued a second
  before the question appeared is no more an answer than Shepherd's.
- **Holding back Shepherd's message until the question is answered,
  silently.** The message would not be lost, and Shepherd would go on
  believing it was delivered, without ever learning that a question is
  open. A refusal that shows the question does both jobs.
- **An inbox page.** A place of its own for what needs you is the obvious
  design and a seventh destination. It would be the session list a second
  time, in another order. The list is ordered that way instead.
- **Read status in the browser.** No server code, and wrong on the second
  device.
- **Reading by having a tile on the board.** Twelve conversations would be
  read by one look at a page. Unread has to mean "nobody looked at this",
  or it means nothing.
- **Counting what Shepherd relayed as read.** Shepherd tells the owner how
  a session ended, so they have heard of it. They have not looked at it,
  and what a middleman summarised is exactly what is worth a look.
- **Archiving unread results with "Archive all".** One click would hide
  work that nobody looked at. It archives what was read; the rest is one
  "Mark read" away for someone who really means it.

- **Editing a message in place.** What a chat usually does: the message
  changes, and everything after it is gone. Here a trace is what happened
  and is stored for good; a worker replays events by number and the server
  ignores the numbers it has, so taking events back would need both sides
  to forget in step; and the work an agent did after that message is in
  the files whatever the trace says. A changed message is sent in a fork,
  and the session it was said in keeps what was said.
- **Forks as branches inside one session.** A tree of messages with arrows
  to walk between siblings, as chat apps have it. Every reader of a trace
  — the page, search, Shepherd, voice, the summary, read status — would
  have to learn which branch it is on. Sessions are already the thing that
  is listed, read, followed and deleted; a fork is one more of them.
- **A fork that points at the trace it came from** instead of copying it.
  No storage at all for the shared part, and a session that breaks when
  another is deleted, or that keeps a deleted one's events alive. The copy
  is text; pictures are the larger part, and are copied only as far as the
  copied events name them.
- **Putting the files back when a conversation is forked.** A fork "from
  before the agent broke it" suggests the files from before, and both CLIs
  can restore what their own tools changed. They cannot restore what a
  shell command, a build or the person changed, a fork shares its folder
  with a session that may be at work in it, and half a restore is worse
  than none. The fork says that the files are as they are now; putting
  them back is one message to the agent, or `git`.
- **Finding the message by counting.** "The third message" in the trace is
  the third in the transcript until something was steered, queued,
  compacted or typed in a terminal. A fork in the wrong place looks
  exactly like one in the right place. A message is found by its name, or
  the fork is refused.

- **Serving a worker's application through the server**, at a path or a
  sub-domain of it. One click and no listener on the laptop — and the
  application an agent wrote from a stranger's repository would run as a
  page of the origin that holds the owner's sign-in, or next to it under a
  wildcard certificate and DNS the owner has to set up, with every
  absolute path in the application rewritten. `localhost` is what a
  development server expects to be, and it is nobody else's.
- **A connection of its own for every forwarded connection.** Each end
  dialling the server again per connection gives raw sockets, the kernel's
  own flow control and no shared link. It is also a second public endpoint
  with tickets to hand out and guard, a TLS handshake for every request a
  page makes, and it does not exist for the built-in worker, which has no
  socket. A window per stream on the link that is there costs forty lines
  on each side.
- **A forwarding script that is a small worker.** One kind of machine
  would be simpler to explain. But a worker proves itself with a key pair
  the standard library of Python cannot make, runs agents, and takes
  orders to connect to its own ports. The script on a company laptop
  should be something its owner can read in ten minutes and that cannot
  be asked to do anything but listen.
- **Forwarding to any host a worker can reach.** `host:port` instead of a
  port would also reach the database next to the worker — and make every
  worker a way into its network for whoever holds a forwarder's token.
- **Letting a session forward a port.** The agent knows which port it
  started something on, and could offer it. It also runs code from the
  repository it works on; what gets a listener on the owner's laptop is
  the owner's decision, made on a page or said to Shepherd.

- **A terminal instead of `!`.** We said no to a terminal in the browser
  for a long time, because what it shows is not a trace: it cannot be stored
  as what happened, searched, or told to the agent. That is still so, and why
  `!` stayed when the terminal came (see "A terminal"). Telling the agent
  what happens in the terminal was not added: it would send along what is
  typed at a password prompt.
- **A terminal for Shepherd's tools.** Letting Shepherd or an agent open or
  read one would make what a repository prints a way to the keyboard. They
  run commands of their own.
- **Running `!` through the agent.** Asking the agent to run the command
  would need no new path at all. It costs a turn and a model call for
  something that needs neither, waits for the turn that is running, and the
  agent may decide to do something else.
- **Putting a pasted picture in the repository.** Writing the screenshot to
  a file and telling the agent its path works with every agent, and leaves
  files in a working copy that someone commits by mistake. The agents take
  pictures as pictures.
- **One number for what was spent.** Dollars, premium requests and credits
  in one total needs a price for a premium request, which depends on a plan
  the server knows nothing about. A wrong total is worse than three right
  ones.
- **Counting what was spent from the traces when asked.** No second place
  to keep in step: a query over the events. It reads every event of every
  session for each look at the page, and forgets what a deleted session
  cost.
- **A ledger per day.** Simpler to ask, and wrong for everyone east or
  west of the server by the hours of their offset — and wrong for good,
  since the day an amount was filed under cannot be undone when the zone
  is set right.
- **Saved prompts as a thing of their own.** For a day there was a Prompts
  page, a table and an API next to routines: a name and a text, to be had
  with a slash. It was a second list of the same texts — the prompt worth
  scheduling is the prompt worth keeping — with a second page in a
  navigation that had no room for it. A routine without a schedule is that
  prompt.
- **A page of its own for spending.** It is looked at once a week, and a
  place in the navigation is paid for every minute. It is a tab of
  Settings.
- **Kept prompts in the browser.** No server code at all, and a prompt
  that is on the laptop and not on the phone, gone with the browser's
  data.
- **Kept prompts as the agents' own command files.** Copilot and Claude
  Code both read prompt files from a repository or a home directory. They
  are per agent, per machine and per repository; a prompt of the owner's is
  none of those.

- **Limits per client address.** The obvious defence against someone
  hammering the port. But the server is reached through a TLS proxy
  (passkeys need HTTPS), so every connection comes from the proxy's
  address; trusting a forwarded address means trusting a header anyone can
  send unless the proxy is configured just so. The proxy knows the clients
  and is where such limits belong. The server bounds what any stranger can
  hold instead, which needs no addresses.
- **A limit on registration attempts.** There was one (ten a minute, for
  everyone together), and one request every six seconds from anywhere kept
  the owner from using a valid token. The token is long enough not to need
  it.
- **A table of sign-ins in progress.** For the same reason: whoever can
  fill it decides whose sign-in survives.
- **A sign-in that lasts as long as it is used.** It was thirty days from
  the last request, so in practice for ever: whoever got hold of a cookie
  kept the server for as long as its owner kept working. A fixed four
  hours costs a passkey touch now and then — made cheap by not losing
  anything over it.
- **Renewing a sign-in before it ends, or a second, longer-lived token to
  renew it with.** Either is a credential that does what the passkey
  does, without the passkey. The prompt comes when the time is up; work
  waits for it rather than being lost to it.
- **A modal sign-in dialog, or the sign-in page, when a sign-in runs
  out.** Both take the screen and the keyboard from someone in the middle
  of something, for an event they did not cause.
- **Asking for the passkey again before adding or removing one.** It would
  make a stolen sign-in worth less — if a sign-in were not already a shell:
  it can start an agent on the server's own worker, and that agent can run
  `shepherd token`. A prompt that guards a door next to an open one is
  only a prompt. What does matter is that ending a sign-in ends it
  completely, including what it had started.
- **A command that fetches secrets** (`shepherd-run npm test`), over a socket
  of the worker. Only that one command would have them, and locking would
  work at once. But every script, test and tool would have to be started
  through it, by agents that forget and by people who do not use Shepherd,
  and code would run in another way here than in production.
- **A proxy that adds the credentials** to requests on their way out, so that
  an agent never sees one. Every integration would need its own rule in the
  proxy, written by the same agent that is not to see the credential.
- **Stopping agents when the vault locks.** It would make locking complete,
  and cost the work of every night.
- **Central sign-in for agents.** Storing a GitHub token on the server and
  handing it to workers would make every worker — and every holder of a join
  key — a way to obtain that token. Instead the sign-in happens per machine:
  from the Workers page by device code (the server relays only the one-time
  code), with `copilot login`, or with a token the owner puts in that
  machine's environment or env file.
- **Updating agents by themselves.** A new agent version changes models,
  tools and prompts. The owner chooses when that happens on a machine, and
  sees it happen.
- **Secrets in URLs.** A code or key in the install URL would be the
  shortest command, and would end up in proxy logs, access logs and
  `devcontainer.json`. They travel as an argument, in the environment or in
  an env file instead.
- **A WebSocket for live voice.** It is the obvious transport for audio in
  both directions, and it is one more connection to establish through DNS
  and the proxy — the part that fails on real networks while the rest of
  the app keeps working. Utterances are already whole when they are sent,
  so plain requests lose nothing.
- **Cancelling the reply when a sound is heard.** The first live voice told
  the server to cancel as soon as the detector heard something, which was
  the obvious way to interrupt. Any sound did it — a cough cost the whole
  reply, for good — and it only dropped what was queued: the agent went on
  writing and the rest was read aloud over the person. Hearing a voice now
  only *holds* playback; what was said decides, and deciding moves the
  floor for everything at once.
- **Sending all the microphone's audio to the server**, to detect speech and
  ends of turns there, with better models. It would make the browser a
  plain terminal — and make stopping our own voice wait for a round trip
  and a model, when it has to feel immediate. The browser decides what must
  be instant; the server decides what must be right.
- **A learned voice detector in the browser.** It would tell voices from
  noise better than energy and pitch do. It needs a model runtime in the
  page, megabytes for one decision. The detector is behind four messages,
  so one can replace it; until then the two-step detector, the hold and the
  button make a wrong guess cheap.
- **Approving tool requests by voice.** "Yes" is the word speech recognition
  is most willing to hear. The request is said aloud and decided on the
  screen.
- **Making up for every run a routine missed.** A server that was off for a
  night would start a night's worth of sessions in the morning. One late
  run within a quarter of an hour is made up for; older ones are not.
- **Routines in the server's time zone.** No setting and no zone files —
  and nine o'clock would be eight or ten for most owners, twice a year a
  different one.
- **A phonemiser program for Kokoro.** `espeak-ng` is what most Kokoro
  ports call. It is a package to install on every server, it is not what
  the model was trained on, and a lexicon lookup with a few rules is small
  enough to own.
- **Several Shepherd conversations side by side.** "New conversation" used
  to add one next to the others. Updates then went to whichever
  conversation had started a session, including one the user had left, and
  "talk to Shepherd" had more than one answer. A new conversation replaces
  the open one; the earlier ones are in the archive.
- **A voice conversation that belongs to a page.** It was part of the
  message box, and ended when another session was opened — exactly when
  one asks Shepherd about a session and goes to look at it.
- **Passing the mark of a spoken message on to coding sessions.** For one
  release, what Shepherd handed over from a spoken request was marked
  `[voice]`. The session then answered in spoken style, without code or
  paths, an answer that is read on a screen; and marks showed up in
  conversations. The mark says how to answer the person who is speaking,
  so it stays between that person and the agent they speak to.
- **A prompt that tells a coding agent how.** Shepherd adding plans, test
  routines and reporting rules to every session looks thorough and makes
  the result worse. It passes on what and why.
- **Shepherd approving tool requests by default.** "Ask before running
  tools" is the owner keeping a hand on the wheel; an agent that reads the
  requesting session's own output is not the one to take it over unasked.
- **Archiving sessions automatically.** A rule such as "archive after a
  day idle" hides work the owner has not looked at yet. Archiving is one
  click, a key, or a word to Shepherd, and it can be undone.
- **Removing the worktree of an archived session whatever is in it.** It
  frees the most room, and archiving is one key, done in bulk, by Shepherd
  too, and meant to be undone: it must not be the moment uncommitted work
  disappears. A worktree that holds some stays and says so; deleting the
  session is the step that removes everything.
- **Keeping uncommitted work in a hidden commit, to remove every worktree.**
  It would free the rest, at the price of refs nobody knows about in the
  owner's repository, of adding files to git that were never meant to be in
  it, and of a restore that has to put a working tree and an index back as
  they were. Committing is the owner's (or the agent's) to do.
- **Finding out who uses a worktree from what agents say they do.** The
  paths in tool calls would name the session, but not what a script it runs
  does, a relative path, a terminal or an editor; and an open session that
  once looked into a worktree would hold on to it for weeks. The files
  themselves tell whether something is going on there.
- **Emptying the worktree but leaving it registered.** The branch would stay
  "checked out" in a folder that holds nothing: it could not be checked out
  elsewhere or deleted after a merge, and `git worktree list` would keep
  growing. A cleared worktree is gone as far as git is concerned.
- **Making the worktree again only when it is needed.** Restoring a session
  to look at what it changed would show nothing until the agent was sent a
  message. A restored session is a whole one; that an **Undo** may check a
  worktree out again is the price, and one that was not cleared yet costs
  nothing.
- **Live mirroring of a conversation open in a terminal.** Showing every
  keystroke of a CLI running elsewhere, and letting both sides type into
  one conversation, would need a multi-client protocol neither CLI has;
  two processes writing one transcript fork the conversation. What a
  terminal does arrives within seconds from its transcript, and Shepherd
  continues a conversation only once no other process has it open.
- **A worker per project folder.** For a short while a worker *was* a
  project folder, each with its own identity, directory and service. It
  made the folder a safe unit, and everything else worse: ten projects on a
  laptop were ten enrollments, ten connections and ten services to update
  and remove, and "where does this run" had two answers that had to be kept
  in step on two machines. The folder is still the unit a session is held
  to — but as a project, a row on the server — and the machine is what
  joins.
- **Showing a command to uninstall a worker.** The UI used to print the
  command to run on the machine. The server has an authenticated link to
  the worker; making the owner carry a command across is work the link can
  do, and a command that is forgotten leaves a service running that can
  never connect again.
- **Sessions outside a project.** "Another folder…" in the new-session
  dialog was the shortest way to run something somewhere once, and left
  sessions that belonged nowhere: no name to find them by, no place to look
  for the conversations held there, and a path typed into a dialog deciding
  where an agent runs. Adding the folder as a project is one more step, once.
- **Importing every conversation on the machine.** A worker that may run
  anywhere would bring in years of unrelated conversations from every
  project. Only the folders of a worker's projects are searched.
- **Reviews as a server feature.** Stored review threads, statuses and
  resolutions would be a second source of truth next to the trace. A review
  is a message; the trace already keeps messages.
- **Pictures inside the events that show them.** The shortest way: the
  result of a tool call is an event, and the picture is in the result. Every
  page of a trace would then carry megabytes of base64 to a browser that
  may never scroll to it, the search index and the summaries would wade
  through it, and the limit on an event's size would cut pictures in half.
- **Showing the file the agent read instead of what it was shown.** No
  storage at all: the trace has the path, the file browser can fetch it.
  But the file changes or is deleted the next minute, a screenshot from a
  tool is no file, most screenshots are written outside the session's
  folder, and a worker that is offline shows nothing. The trace is what
  happened; what the agent saw is part of it.
- **Keeping pictures on the worker and fetching them when asked for.**
  Nothing to store on the server and nothing sent that nobody looks at —
  and a conversation whose pictures disappear when a laptop is closed or a
  dev container is rebuilt. Workers come and go; the server is where a
  trace lives.
- **Serving pictures with their own type, for `<img src>`.** The browser
  would fetch, cache and scroll them by itself. It would also make this
  origin serve bytes from a repository or an agent as something other than
  a download, on the strength of a check of their first bytes. Files have
  one rule here — opaque, sandboxed, drawn by the page — and pictures
  follow it.
