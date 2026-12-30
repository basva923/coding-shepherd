# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.23.0] - 2026-12-30

Workers need this version too for secrets; they update by themselves.

### Added

- **Secrets**, under Settings: one place for the keys and passwords your
  projects need. Choose which projects a secret is shared with, or import a
  `.env` file. Agents, `!` commands and terminals in those projects get them
  as environment variables, in memory only, and nothing changes in the
  repository or its dev container.
- **Your passkey unlocks them**: they are stored encrypted, and signing in is
  enough to open them for the hours you choose. When you are away they are
  locked. Work that is under way goes on with what it has, and an agent that
  is done is stopped soon after, so that nothing on the machine holds them.

### Fixed

- A message sent at the very moment a session's agent process ended could be
  refused, as if the conversation was open in another terminal.

## [0.22.0] - 2026-12-30

### Added

- **One routine in several projects**: choose as many projects as you like
  for a routine. Each run starts a session in every one of them, and the
  Routines page shows how the last run went in each. A project where the
  previous run is still at work, or whose worker is offline, is skipped
  without holding up the others. Shepherd can set this up too.

### Changed

- A new routine starts without a project, so that nothing runs in one you
  did not choose.
- Removing a project only removes the scheduled routines that run nowhere
  else, and says how many those are. The others go on in their other
  projects.
- For scripts that use the API: a routine has `project_ids` (a list) instead
  of `project_id`, and running one answers with `sessions` and `missed`.

## [0.21.0] - 2026-12-29

Workers need this version too for the new things below; they update by
themselves.

### Added

- **A terminal**: your own shell in the folder of a session, as a view next to
  Files and Changes. A button opens it, only the sign-in that opened it can
  see it, and it ends when you close it or sign out. The agent is not told
  what happens in it and nothing of it is stored.
- **Right-click a file or folder** (or press it long) to open, rename or move,
  duplicate, download or delete it, copy its path, or make something new next
  to it. F2 and Delete work too, and files can be dragged to another folder.
- **Folders** can be made, renamed, moved and deleted with all that is in them.
- **Find and replace** in the editor (Ctrl/⌘ F and H), go to a line (Ctrl+G),
  indent several lines at once, and make lines a comment (Ctrl/⌘ /).

### Changed

- An upload that would replace a file asks first.

### Fixed

- **"New file" with the name of a file that exists** opened it as an empty
  file. It is refused now, and the file stays as it is.
- **The preview of a Markdown file stays open** while you talk with the agent.
  It went back to the editor after a look at the conversation or when you
  loaded a newer version, and was replaced by an error when the file could not
  be read for a moment. A file the agent removes and writes again comes back
  by itself.
- A worker that reconnected no longer brings back the file a link had opened
  when you had gone on to another one.

## [0.20.0] - 2026-12-24

### Added

- **A routine can have its own model, reasoning effort and context window**,
  and its own agent. What you leave alone follows your defaults, as before. A
  run does not start, and says why, when its worker no longer offers what you
  chose. Shepherd can set them too.
- **The file editor saves by itself**: a second after you stop typing, and at
  once when you go to another file or view. When the agent changed or deleted
  the file meanwhile, nothing is overwritten and you choose, as before. A
  save that fails is shown until it succeeds.

### Fixed

- A session could stay marked as new, or show an earlier state, although you
  had opened it: two changes to it at the same moment reached the page in the
  wrong order.
- Right after the time zone or the default models were set, a page could go
  back to showing the earlier ones until it was reloaded.
- **A worktree that is still being used is no longer removed.** Archiving or
  deleting a session removed its worktree also when another session (or you)
  was working in that folder. It now stays when anything in it changed after
  its own session last worked there, and goes once nothing has changed in it
  for a day.

## [0.19.0] - 2026-12-22

### Added

- **Look at the changes of one commit.** In Changes, a list above the
  files has the commits of the session (or the branch): pick one to see only
  what it changed, as it was committed. For a merge that is what the
  merge itself changed (how conflicts were resolved), not everything it
  brought in. Lines of a commit can be commented on; the review names the
  commit.

### Changed

- **"This session" no longer shows what the session pulled in.** Commits that
  came from elsewhere while it worked — pulled, merged, or rebased onto — are
  left out, also when they touch the same files, and are listed apart so that
  you can still look at them. "Branch" does the same when the main branch here
  and the one on the server have moved on differently.
- **The web app is much lighter, above all with long conversations.** Text
  that streams in redraws only its own message instead of the whole
  conversation, so an agent at work no longer slows down typing and
  scrolling. A tab keeps what you look at and not every conversation you ever
  opened: long outputs of steps are fetched when you open the step, and
  messages far above the end when you scroll to them. The board only follows
  the sessions that are on screen, and the pictures far from it are let go of.
- Archived sessions are listed a hundred at a time.

### Fixed

- When older messages load, what you are reading stays in its place.
- The start of a conversation could not be reached when its last few hundred
  events fitted on one screen: "Show earlier messages" is now a button, and
  the page fills itself.

## [0.18.0] - 2026-12-18

### Changed

- **Archiving a session frees the room its worktree took.** A session that
  works in a worktree of its own leaves a whole checkout behind, with its
  build and installed packages. Archiving now removes that worktree when
  nothing is lost by it: the branch keeps everything that was committed,
  and a worktree that still holds uncommitted changes or files stays (the
  session tells you so; deleting the session removes it). Restore the
  session, or just write to it, and the worktree is made again from its
  branch. Sessions that were archived before are cleared as soon as their
  worker has updated and reconnects.

## [0.17.0] - 2026-12-11

### Added

- **Mute the voice conversation from anywhere.** While you look at another
  session or page, the voice conversation in the navigation has a
  microphone button: turn it off and on without going back.

### Changed

- **The voice keys work while you type.** They are now Alt+V (start or end
  the conversation), Alt+S (stop the reading) and Alt+M (the microphone),
  and work with the cursor in the message box too. The plain V, S and M
  did nothing there, which is where the cursor usually is.

### Fixed

- **A full disk no longer leaves everything stuck without a word.** With
  no room left on the server, it used to answer "ok" to messages, to Stop
  and even to new sessions, and keep none of it: nothing appeared, a turn
  could not be stopped as far as you could see, and a session made
  meanwhile was gone after a restart. Now the server says that its disk is
  full, for as long as it lasts, and refuses what it could not store.
  Stopping a turn or a command still works. When there is room again it
  carries on by itself, and what happened meanwhile is shown.
- **A session its worker lost can be used again.** A session whose state
  was gone on its worker (the worker's disk was full when it began, or its
  folder was removed) looked busy for ever and took no message and no Stop.
  It now says what happened, and your next message begins it again there,
  in the worktree it had; the agent starts a new conversation. A session
  that cannot be stored on a worker does not begin, and says why.
- **A program that fell over is started again.** A fault inside the server
  or a worker could end one part of it and leave the rest running: online,
  never restarted, and answering some things and never others. Both now end
  completely and are started again. A worker without systemd (in a
  container) is kept running by a keeper of its own, also when it was
  killed for the memory it used.
- **Stop does not wait for an agent that hangs.** An agent that does not
  answer within ten seconds is let go of: the session is idle and says so,
  and your next message attaches the agent again.
- **Stop ends what the turn waited for.** Stopping a turn while a command
  waited for your approval left the session believing the agent still
  waited, with GitHub Copilot and with Claude Code: in every later turn the
  stopped command asked for approval again, and the session said "needs
  your approval" while the agent was working. A request of a stopped turn
  has now expired, in the session and on the page, and a request the agent
  settles by its own rules is no longer waited for either.
- GitHub Copilot reporting that it could not stop a turn now says so in the
  conversation, instead of the Stop being lost without a word.
- **Side questions to Copilot that need a lookup are answered.** When the
  agent wanted to run a command to answer an `/ask` question, refusing it
  stopped the agent, and you got "the agent gave no answer". Now it is told
  why the command was refused and carries on, and read-only commands such
  as `git log`, `ls` or `grep` are allowed, so it can actually check what
  you asked. Workers need this version too; they update themselves when
  idle.

## [0.16.0] - 2026-12-08

### Added

- **Look at another worktree.** When a session's repository has more than
  one worktree — one another session works in, or one the agent made for
  itself — **Changes** and **Files** get a picker to choose which one you
  see: its uncommitted work or what its branch changed, and its files, which
  you can open, edit, upload and download as usual. Both views follow the
  same choice. A review comment made there is sent to the agent with the
  worktree it is about. Workers need this version too; they update
  themselves when idle.

## [0.15.0] - 2026-12-08

### Added

- **Port forwarding: open what an agent built, on your own computer.** A
  program that listens on a worker's machine — the app a session just
  started on port 3000 — becomes `http://localhost:3000` on another of
  your machines. Under **Workers → Port forwarding**, choose the worker,
  the port and where to forward it to; or ask Shepherd ("forward port 3000
  of the build box to my laptop"). Nothing is exposed to anyone: the
  connection travels over the links your machines already have with the
  server, and both ends only touch their own localhost.
- **Two ways to receive a port.** A worker on your laptop, or — where you
  cannot install one, such as a company laptop — a small Python script:
  **Add a computer without a worker** gives you one file to download and
  one command to run. It needs Python 3.8 and nothing else, only listens
  on that computer's localhost, and runs no agents or commands. Removing
  the computer on the Workers page cuts it off.
- A new guide, *Port forwarding*, which Shepherd knows too.

## [0.14.0] - 2026-12-07

### Changed

- **A sign-in lasts four hours.** It used to last for as long as it was
  used. When the four hours are over, nothing is lost: the app stays as it
  is and a small prompt asks for your passkey. You can finish what you
  were typing first; what you send or do meanwhile happens as soon as you
  have used the passkey, and other open tabs carry on with it. A browser
  that signed in more than four hours before the update signs in once
  more.
- **Up to date.** Built with the latest stable Rust and dependencies;
  building from source now needs Rust 1.100+ and Node 26 (LTS).

## [0.13.0] - 2026-12-07

### Added

- **Fork a conversation above any of your messages.** Every message that
  began a turn has a fork button: it makes a new session whose conversation
  is this one up to that message, and whose agent remembers exactly that
  much — with GitHub Copilot, Claude Code and conversations brought in from
  a terminal. The session you forked stays as it is. A fork works in the
  same folder (and worktree), with the files as they are now: nothing is
  changed back. It says where it came from and links there, and it counts
  only what it spends itself.
- **Edit a message you sent.** The pencil on a message turns it into a box:
  change it and send, and it is sent in a fork made above it, with the
  pictures it came with. What was said in the original session stays said;
  the fork goes on with the message as it should have been. This works for
  the first message too.

### Changed

- Messages sent before this version have no fork and edit buttons: an
  agent's own record of a conversation only names the messages sent from
  now on. With GitHub Copilot it needs CLI 1.0.116 or newer.

## [0.12.0] - 2026-12-04

### Added

- **Shepherd knows how the app works.** It now ships with skills on
  workers, dev containers, projects and routines, so you can ask it how to
  add a machine or set up a dev container. The same pages are the guides
  in `docs/guide/`, which the README now links to.
- **Choose the context window.** Where GitHub Copilot offers a model with a
  larger context window (Claude Opus beyond its standard 200k tokens), the
  window is chosen with the model: when a session starts, in its panel while
  it runs, with `/window`, and as a default in Settings. Shepherd can start
  a session with the larger window when you ask for it. The larger window
  costs more per request.
- **What needs you.** Sessions now have a read status. A session whose turn
  ended while you were not looking is unread — bold, with a blue dot — and
  one that Shepherd or a routine started and you never opened says **New**.
  "Needs you" in the navigation is the one list of what to do next: the
  sessions that ask you something or wait for an approval first, then what
  failed, then what there is to read. Opening a conversation reads it, and
  so does writing or answering in it; "Mark read" deals with the finished
  ones at once. The board says on every tile what it needs and how many
  need you, and the tab's title counts them — `(3) Coding Shepherd`.
  What you read is kept on the server: the same on every device.
- **`U` goes to the next session that needs you**, and `Shift+U` marks the
  open session unread, to come back to (again: read). Both are in the
  command palette too.
- **Ask Shepherd what needs you.** It can list the sessions that wait for
  an answer, an approval or a look, and the results you have not read.

### Changed

- **A question is answered by an answer, and by nothing else.** A message
  that reached a session while it waited on a question used to be taken as
  the answer — whoever sent it. Shepherd passing something on, or a message
  queued a moment too soon, answered a question its sender had never seen.
  Now only an answer does: yours in the message box or on the question's
  card (the box says "Type your answer…" while one is open), the spoken one
  in a voice conversation that read the question out, or Shepherd's, with
  the question in front of it. Any other message waits its turn.
- **Shepherd is shown a session's question.** A message from Shepherd to a
  session that asked something is refused, with the question, so that it
  asks you instead. When you told it the answer it gives it explicitly, and
  the conversation says "answered by Shepherd".
- **Bigger tiles on the board.** A tile is wide and high enough to read
  what its session is doing — two or three side by side, most of a window
  high, with text at the size of a conversation.
- **"Archive all" and "Archive done" leave what you have not read.**
  Finished sessions that are still unread stay in "Needs you".
- A voice conversation that starts while its session waits on a question
  reads that question out first.

### Fixed

- **Shepherd is told when a session asks something or needs an approval.**
  It was only told when a session finished or failed, so a question could
  sit unseen until you looked at the session yourself.

- **Wrapped Markdown flows on.** A single line break inside a paragraph no
  longer breaks the line in a Markdown preview or an agent's answer; as in
  standard Markdown it is a space. End a line with two spaces or a
  backslash to break it there.

## [0.11.0] - 2026-12-04

### Added

- **Mermaid diagrams.** A ` ```mermaid ` block in an agent's answer or in the
  preview of a Markdown file is drawn as a diagram, in light or dark to
  match the app. "Code" shows what it was drawn from.
- **Spending.** A new tab of Settings shows what your sessions used and what
  their agents say it cost: per project and in all, today, this week, the last
  thirty days and ever, with a bar per day or per week. Split it by project
  or by model, and switch between dollars (Claude Code), premium requests
  and AI credits (GitHub Copilot) and tokens. Days are days in your time
  zone. What was spent before this version is counted from the stored
  conversations, and what a session cost stays when the session is deleted.
- **Routines without a schedule: prompts you keep.** A routine no longer
  needs a schedule, or a project. Keep what you say often as one, and type
  `/` and its name in any message box — "Review PR" is `/review-pr` — to
  have its prompt there, ready to send or to add to. Every routine is
  offered that way, the scheduled ones too. Make one on the Routines page,
  or from a message you sent ("Keep as a routine"). A prompt that says
  `$ARGUMENTS` takes what you type after its name. A routine with a project
  can also be run by hand, and its prompt starts a new session.
- **Paste a screenshot.** Paste a picture into the message box — or drop
  one on it, or use the picture button — and it goes with your message: the
  agent sees it, and so does the conversation. Up to eight a message.
  Pictures the agents do not take as they are (very large ones, other
  formats) are converted by the browser.
- **Run a command yourself with `!`.** A line that starts with `!` runs in
  the session's folder, in your shell on that machine: `!npm test`,
  `!git status`. It needs no turn of the agent, runs while the agent works,
  shows what it prints as it prints it and can be stopped. The agent is
  told what you ran and what it printed with your next message.
- `/spending` and the keys `g $` lead to the spending tab, `/routines` to
  the routines.

### Changed

- Removing a project no longer removes the routines of that project that
  have no schedule: they are prompts, and stay without a project.

### Fixed

- **What a session cost no longer falls behind.** Claude Code counts cost
  per process, and a process that was idle for a quarter of an hour is
  started again and counts from zero: until it passed its earlier total,
  the session's cost stood still. The total now goes on from where it was.
- The mark that says whose command it is ("agent") in the `/` menu no
  longer stretches over the line.

## [0.10.1] - 2026-12-02

### Fixed

- **Thoughts stay where they were thought.** While an agent worked, what it
  was thinking collected at the bottom of the conversation, below the tool
  calls that came after it, and with GitHub Copilot a thought could be there
  twice. A thought now stays between the tool calls it came between.
- A worker that went away just as a page was loading could stay "online" on
  that page until the next reload.

## [0.10.0] - 2026-12-01

### Added

- **Pictures in the conversation.** When an agent reads an image file, or a
  tool answers with a screenshot, the picture is shown in the conversation,
  under the step that got it. Click it for the full size, its dimensions
  and a download. With GitHub Copilot and Claude Code, and for
  conversations held in a terminal (there also the pictures pasted into a
  message).
- A picture an agent names in its answer — `![the page](shots/page.png)` —
  is shown when it is a file of the session.
- **Pictures in Changes.** A picture that changed is shown as it was and as
  it is, next to each other; one that is new or deleted is shown alone.
- **Pictures in Files.** A picture says how large it is and opens at its
  own size, and the preview of a Markdown file shows the pictures it names.
- **Wrap long lines.** A button in Changes and in Files wraps the lines that
  do not fit, instead of scrolling sideways; also side by side. The choice
  holds for both and is remembered.
- **See a worktree being set up.** A session in its own worktree shows what
  git and the repository's `post-checkout` hook (an `npm install`, say) are
  doing: how far the checkout is, what is printed, and for how long it has
  been at it. Stop ends it, and so does deleting the session.
- A tool call that is running shows how long it has been.

### Fixed

- A worktree whose set-up failed was left on the machine. It is removed,
  with its branch unless that has commits of its own.
- A worker that restarted while a worktree was set up left the session
  starting forever, and an update of the worker did not wait for it.

## [0.9.0] - 2026-12-01

### Added

- **Routines.** A prompt that starts a coding session in a project on a
  schedule: every weekday at nine, every hour, the first of the month. The
  new Routines page (`g r`) makes them — with a few common schedules to
  pick from and the next runs shown as you type — runs one now, switches it
  off, and shows what its latest runs came to. Each run is an ordinary
  session; a run can work in a git worktree of its own. A routine does not
  start while its previous run is still at work.
- **Schedules in your time zone.** Nine o'clock stays nine o'clock when the
  clocks change. The zone starts as your browser's and is a setting.
- **Shepherd makes routines.** Ask it to do something every morning; it
  lists, makes, changes and removes routines.
- **Stop the voice without a word.** In a voice conversation the pulsing
  circle, or `S`, ends the reading. `M` turns the microphone off and on,
  `V` starts and ends the conversation.
- **"Stop", "wait", "hold on"** while a reply is read end the reading; the
  agent goes on with its work.
- **Voice settings**: how long a pause ends your turn (quick, normal,
  patient), and a soft tone that says you were heard.
- A question the agent asks is read aloud with its options, and a tool
  request is announced.

### Changed

- **Live voice, rebuilt.** Talking over a reply stops it at once and stays
  stopped; the agent is told that it was interrupted and how far you heard
  it, so its answer does not assume the rest. A cough, a key or a noise in
  the room no longer costs the reply: it pauses for a moment and goes on.
  The detector tells a voice from other sounds and from the app's own
  voice, and a short answer no longer waits as long as a sentence.
- A voice conversation survives a broken connection and a restart of the
  server: it reconnects and continues.

### Fixed

- The voice kept talking after you interrupted it when the agent was still
  writing its reply.
- Replies that arrived as text but were never spoken: a sound in the room
  silenced them for good, one sentence that failed to download held up all
  that followed, and under load parts of a reply were lost on the way.
- A voice conversation in which the browser had stopped the sound stayed
  silent without saying why.

### Security

- **Nobody can keep you from signing in.** Starting many sign-ins no longer
  ends one that is under way, and wrong registration tokens — however many
  — no longer block the right one.
- **Ending a sign-in ends everything it started.** Adding a passkey can
  only be finished by the sign-in that began it; one that was signed out
  can no longer complete it.
- **Requests that stall are ended.** A request whose body never arrives no
  longer keeps its connection: it has a deadline, and when many such
  requests wait at once the oldest make room. Connections are bounded
  below what the server may open, so they cannot take the files it needs
  for its own work.
- **Idle sockets no longer keep workers out.** On the worker link a socket
  that has not said who it is makes room when a newcomer needs its place.

## [0.8.0] - 2026-11-30

### Added

- **Where you are in a big diff.** The file list of the Changes view marks
  the file you are reading and keeps it in sight while you scroll.
- **Changed files as a tree.** The button above the file list shows the
  files as folders that collapse, with the lines added and removed in each.
  The diff itself is in the same order.
- **Side-by-side diffs.** A button in the Changes view shows old and new
  next to each other instead of inline. Comments go on either side, and
  switching keeps your place and what you were typing.
- **Diffs of any size.** Changes are no longer cut off after a megabyte:
  they are fetched as you scroll to them and only what is on screen is
  drawn, so a diff of thousands of files opens at once and scrolls smoothly.
  Files with more than 10 000 changed lines start folded, and very large
  ones are read in parts.

### Changed

- Renames, binary files, changed file types and files with unusual names are
  shown correctly whatever the git configuration of the machine.

### Fixed

- A new link to a folder is shown in the changes as what it points to; git
  was left to look inside that folder, which may be outside the repository.

## [0.7.2] - 2026-11-30

### Fixed

- **Changes that were cut off.** With more changes than fit the window, the
  Changes view squeezed every file so that only its first line or so could be
  seen. A file now takes the room its lines need and the list scrolls.

## [0.7.1] - 2026-11-30

### Changed

- What Shepherd passes on from something you said is no longer marked
  `[voice]`: a session gets the request, and answers as it does any other.

### Fixed

- **`[voice]` in replies.** An agent that was spoken to could put the mark
  of a spoken message in front of what it said, and Shepherd in front of
  what it passed on. Agents are told not to, and the mark is removed from
  whatever comes back, so it no longer needs a standing instruction.

## [0.7.0] - 2026-11-30

### Added

- **Kokoro as a second voice.** Settings → Voice has a **Speech synthesis**
  choice next to speech recognition: Supertonic 2, as before, answers almost
  at once; Kokoro 82M sounds more natural, in American English, and takes
  several times as long per sentence and about 450 MB more memory. Each has
  voices of its own. Kokoro needs nothing installed on the server: its
  pronunciation lexicon is downloaded with the model (about 335 MB).
- **A voice conversation goes on while you look elsewhere.** It used to end
  as soon as you opened another session. Now it keeps running on every
  page; the navigation shows it, leads back to it and can end it, and
  another session's waveform button moves the conversation there.

- **Update a worker's agents from the Workers page.** Press **Update** next
  to GitHub Copilot or Claude Code on a worker's card, and its own CLI
  updates itself on that machine. The card shows that it is under way, and a
  notice says what came of it: the old and the new version, that it was the
  latest already, or why it could not be done. A turn in progress is not cut
  off; open sessions use the new version from their next turn.

### Changed

- **There is one Shepherd conversation.** A new one archives the one that
  was open, and restoring an archived one makes it the Shepherd again. The
  sessions Shepherd follows report to the conversation that is open.
- **What Shepherd passes on from something you said is marked `[voice]`** in
  the session it goes to, so that session knows the request was spoken.
- Every agent is told that a spoken message went through speech recognition,
  which mishears names and technical terms: it goes by what you evidently
  meant, and asks when it cannot tell.

- A worker runs the Copilot CLI version that `copilot` runs in a terminal on
  its machine. It used to run the one the program was shipped with, also
  after the CLI had downloaded a newer one.

### Fixed

- **Two Shepherds at once.** An update from a session could bring back a
  Shepherd conversation that had been archived, next to the one in use.
  Updates now go to the open conversation, and a server that has two open
  keeps the latest.
- **Shepherd copied what speech recognition misheard** into the sessions it
  started. It now passes on what was meant, with such words put right, and
  asks first when a word that matters is unclear.

- **Copilot's MCP servers.** Copilot sessions have the MCP servers the
  Copilot CLI has in a terminal: GitHub's built-in server and the
  repository's own were missing. Before a repository's are
  started, the session asks whether you trust the folder and lists what would
  run; Copilot remembers the answer. Copilot also gets the environment of
  your shell, so servers are found and configured when the worker runs as a
  service, and a server that fails or needs a sign-in says so.
- **Adding a project that already has conversations.** The last five
  conversations of a project are shown however old they are; they all
  arrived archived, so an old project looked empty. A project that has
  only archived sessions shows those when you choose it.
- A project that was removed and added again has its sessions back, and a
  project added inside another one gets the sessions held in its folder.
- Conversations come along within a second of adding a project, instead of
  up to ten, and none are left out any more because their beginning was
  compacted away, their first message had no words, or (Copilot) they were
  seen while being created.
- An imported Claude Code conversation includes the messages typed while
  the agent was working, and its usage is not counted twice when tools ran
  side by side.
- A Copilot process a worker had replaced (after a sign-in or a change of
  the proxy settings) kept running.

## [0.6.0] - 2026-11-30

### Added

- **Projects.** A project is a name, a folder and the worker the folder is
  on. Add them under **Projects** (or from a worker's card, or while
  starting a session), start sessions in them, rename and remove them. The
  navigation and the board show the sessions of every project or of the one
  you choose there, and each session says which project it is in. Sessions
  you already had are sorted into projects made from the folders they ran
  in. Shepherd works with projects too: "start a session in webshop".
- **Uninstall a worker from the Workers page.** Press the bin on its card
  and the worker stops and removes itself from its machine — service,
  identity, session records and program; worktrees stay. One that is
  offline is removed at once and uninstalls itself the next time it
  connects. `shepherd-worker uninstall` on the machine now tells the server
  as well, so the worker disappears from the list by itself.
- **Conversations from the terminal.** A project brings in the Claude Code
  and GitHub Copilot conversations held in its folder: the ones that were
  there when it was added, and the ones started in a terminal later, with
  their history, times and titles. Conversations not used for a week arrive
  archived.
- **Use the agent's CLI next to Shepherd.** Continue a conversation in a
  terminal (`claude --resume`, `copilot --resume`) and what you do there
  shows up in its session within seconds, marked "in the terminal"; the
  next message from Shepherd continues from it. While a conversation is
  open in another process, Shepherd waits for it to be closed there rather
  than fork it.
- `shepherd-worker join --project <folder>` adds folders as projects when a
  machine joins: a dev container's workspace is a project from its first
  start.

### Changed

- **One worker per machine.** A machine joins once and runs one worker, as
  one service of its user (`shepherd-worker.service`), however many
  projects it holds. The join command no longer has to be run in a project
  folder, and a worker is named after its machine unless you name it.
  `--root` now limits where a machine's projects may be. Workers that
  joined earlier keep working, each with a project for the folder it
  served.
- **A session always runs in a project.** "Another folder…" is gone from
  the new-session dialog: add the folder as a project (the dialog offers
  it). A home directory or `/` cannot be a project.
- Dev container instructions use `--project ${containerWorkspaceFolder}`
  instead of `--root`.
- Settings offer GitHub Copilot and Claude Code as the default agent for
  coding sessions and for Shepherd, also when no worker online has one.
- Messages from before today show their date as well as the time.

### Fixed

- A conversation that was open while some of its events were not pushed to
  the browser could stay incomplete until the page was reloaded. It now
  fetches what it misses.
- The CI pipeline: lint with the latest Rust, release files handed between
  jobs as artifacts (pull requests may not write the cache), a race in the
  self-update test, and the voice tests in the end-to-end job run again.

## [0.5.0] - 2026-11-27

### Added

- **Claude Code.** Workers with Claude Code installed offer it as an agent
  next to GitHub Copilot: approvals, the agent's questions, side questions
  (`/ask`), its slash commands, queued and steered messages, model and
  reasoning changes, and what a session cost in dollars. Shepherd can run
  on Claude Code too. Choose the default agent for coding sessions and for
  Shepherd under **Settings → Models**. Sign Claude Code in on the machine
  with `claude auth login`, or give the worker `CLAUDE_CODE_OAUTH_TOKEN`.
- **Archive what is done in one step.** Point at a session in the
  navigation or on the board and press the archive button, press `e` in a
  session (you go on to the next one), or archive every finished session at
  once: **Archive all** next to "Done" in the navigation, **Archive done**
  on the board. Sessions that are still busy are left alone, and the notice
  offers **Undo**. Shepherd can archive sessions too ("archive the finished
  ones").
- **A choice of speech recognition** under **Settings → Voice**: Parakeet
  0.6B v3 understands 25 European languages and is the most accurate.

### Changed

- **Speech recognition is NVIDIA Parakeet.** The default, Parakeet 110M,
  is more accurate than before and runs live on about 5% of one CPU core;
  voice as a whole now needs about 570 MB of memory instead of 800 MB. The
  new model (136 MB) downloads by itself the next time voice starts, and the
  old one is removed.
- **Spoken messages are answered in plain speech.** In a live voice
  conversation every agent — not only Shepherd — knows the message was
  spoken and answers without code or Markdown; once you type again, normal
  answers are back.
- **Skill descriptions are one simple sentence**: what the skill is about
  and when to use it. The shipped skills were rewritten that way; a
  description of two sentences is refused.
- The group of finished sessions in the navigation is called **Done**.

### Fixed

- A session that finished very quickly could keep showing "Working" until
  the page was reloaded.

## [0.4.0] - 2026-11-27

### Added

- **Side questions.** `/ask <question>` is answered from the conversation
  as it stands, without becoming part of it: the agent does not remember
  the question or its answer. It works while the agent is busy.
- **Reviews.** Comment on lines in **Changes** (point at a line and press
  the plus) and in **Files** (click a line number, or select lines and press
  Ctrl+Shift+M). **Review** collects the comments and sends them to the
  agent as one message that names the file and line of each. A `file:line`
  in a message opens that line.
- **Skills for Shepherd.** Under **Skills**: the instructions Shepherd reads
  for particular kinds of work (handing over work, reviewing, shipping,
  running things in parallel, giving an overview). Change them, switch them
  off, or write your own; Shepherd uses them from its next message.
- **Settings for models.** A default model and reasoning effort for coding
  sessions and for Shepherd. Shepherd can now also choose the reasoning
  effort of a session it starts.
- **Standing instructions for Shepherd**, and a context limit beyond which
  its conversation is compacted.
- **Proxy support.** `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` are used by
  workers (their link to the server and their updates), by the server
  (updates, voice models) and by the agents. The server's proxy can be set
  under **Settings → Network**; a worker takes `--proxy` or its environment
  when it joins and remembers it.
- **Join key in `.env`.** A dev container can read its join key from the
  project's git-ignored `.env`: `shepherd-worker join --env-file <file>`.
  The Workers page shows both ways.
- **Keyboard.** Ctrl/⌘ K finds sessions and actions; `?` lists the
  shortcuts (new session, next and previous session, go to a page, the
  views of a session, stop, queue, approve, …). The up arrow brings back
  earlier messages.
- **Sign out everywhere else**, under Settings → Passkeys, where the
  passkey you are signed in with is now marked.

### Changed

- **A new look.** Blue on neutral surfaces instead of green, in the dark
  and the light theme, and a pass over the whole UI: dialogs open in the
  middle of the window, toolbars stay on one row, notices no longer cover
  the message box.
- **Starting a session shows the model and its reasoning**, set to your
  defaults, instead of hiding them behind "Options".
- **Shepherd passes on what you asked for.** It no longer adds plans, test
  routines and reporting rules to a session's instructions: what and why,
  not how.
- **Shepherd's context stays small.** Its tools answer briefly and give
  detail on request (a diff is the list of files until one file is asked
  for), session updates carry how the turn ended, and its instructions are
  no longer stored with every conversation.
- **The one-time code of "Add worker" is no longer in the address**:
  `curl … /join.sh | sh -s -- --code <code>`. Addresses end up in proxy
  logs; arguments do not.
- **Live voice uses the page's own connection** instead of a WebSocket, so
  it works wherever the app itself works.
- `/ask` now asks a side question; the command that makes the agent ask
  before running tools is `/confirm`.
- An agent's question shows its options one per row, in full, and the
  number keys pick one.
- A review in the making is kept in the browser: it outlives its tab and
  is the same in every tab.

### Fixed

- Live voice failing with "WebSocket connection failed" on networks where
  a second connection does not get through.
- The `/help` dialog (and any dialog with long lines) opening off centre.
- Long answer options of an agent's question being cut off.

### Security

- Shepherd can only approve tool requests after you allow it in Settings,
  and while it answers a session update it only acts on the session that
  update is about. What sessions and workers report is stripped of anything
  that could pass for an instruction.
- Saving a file from the browser can no longer be redirected by a link
  planted in the repository, and `.git` cannot be reached through a link.
- The worker link refuses browsers, bounds what a stranger can send before
  signing in, and caps message sizes. A worker only accepts a plain
  `http://` server on its own machine unless started with `--insecure`.
- A worker's join key is removed from the environment of the agents it
  starts. A worker limited to folders stays limited when one of them is
  missing.
- Removing a passkey signs out the device that used it, and a sign-in that
  ends — from that browser or from another — also ends the live updates
  and the voice conversation it had open.
- API answers are never cached; HTTPS installs send
  `Strict-Transport-Security`.

## [0.3.0] - 2026-11-27

The project is now called **Coding Shepherd** (it was Code Orchestrator).

### Changed

- **New name.** The server command is `shepherd`, the worker
  `shepherd-worker`; settings are `SHEPHERD_*` in
  `~/.config/coding-shepherd/shepherd.env` and data lives in
  `~/.local/share/coding-shepherd`. Rerunning the installer moves an existing
  Code Orchestrator install over (service, settings, data).
- **Material design, built around the conversation.** There is no header any
  more: navigation is a drawer on the left, everything about the open session
  (name, state, model, permissions, usage, the sessions it manages) is a
  panel on the right, and both collapse to a rail. Light, dark or system theme.
- **Starting a session asks two things**: what to do and where. The rest is
  behind "Options".
- **Live updates use the page's own connection** (a server-sent event stream
  instead of a WebSocket), and the app keeps working by polling when they are
  blocked. This fixes the page that loaded but kept saying "reconnecting".
- The orchestrator is called **Shepherd**. One click opens its conversation;
  the sessions it manages are listed next to it.
- Workers and server now speak protocol version 2; workers update themselves.

### Added

- **Files**: browse a session's folder, edit text files with syntax colours
  (JavaScript/TypeScript, Python, Rust, JSON, YAML, Markdown with preview,
  CSV), view pictures, upload and download. Big and binary files are not
  opened, only offered for download.
- **Slash commands** in the message box: the app's own (`/model`, `/stop`,
  `/files`, `/rename`, `/new`, …) and the agent's (`/compact`, `/review`,
  `/usage`, … for GitHub Copilot), in one menu.
- **Multi-line messages**: the message box grows; Shift+Enter breaks the
  line (or make Enter do that in Settings).
- **Join keys for dev containers**: a reusable key lets machines add
  themselves as workers every time they start, under their project's name,
  without anyone opening a terminal. A rebuilt container comes back as the
  same worker.
- **Sign in to GitHub Copilot from the Workers page** (device code), instead
  of running `copilot login` in a terminal on each machine. A token in
  `COPILOT_GITHUB_TOKEN` works too.
- A worker limited to a project folder (`--root`) starts sessions there by
  default, so "start a session on webshop" needs no path.
- **Updates**: Settings shows the running version, whether a newer release
  exists and what changed; `shepherd update` (or "Update now" for a personal
  install) installs it, and workers follow the server's version by
  themselves. "What's new" shows this changelog.
- `shepherd join-key`, `shepherd update`, `shepherd-worker join` (safe to
  run at every start) and `shepherd-worker update`.

### Fixed

- A worker no longer keeps reporting "not signed in" after you signed the
  Copilot CLI in on that machine.
- Start-up bookkeeping of newer Copilot CLI versions (including the whole
  system prompt) is no longer stored in every trace.
- A session created or changed from the UI shows up at once, even when live
  updates are not connected.


## [0.2.0] - 2026-11-27

### Changed

- The installer now sets Code Orchestrator up as a personal application:
  without root it installs into `~/.local` and runs the server as a systemd
  user service of your account, with settings in
  `~/.config/code-orchestrator/orch.env` and data in
  `~/.local/share/code-orchestrator`. It enables lingering so the server runs
  without a login session.
- The system-wide service is now opt-in with `--system` (replaces
  `--service`); `--no-service` installs only the binaries.

### Added

- `orch` reads `~/.config/code-orchestrator/orch.env`, so `orch token` and
  `orch enroll` work without options for a personal install. `orch enroll`
  defaults the public URL like the server does.

### Fixed

- Workers trust the machine's CA store as well as the public CAs, so they
  can connect to a server whose certificate comes from a private CA.

## [0.1.0] - 2026-11-27

First public release.

### Added

- Server (`orch`) with an embedded web UI, REST API and live WebSocket
  updates, storing every session event in SQLite with full-text search.
- Workers (`orch-worker`) that run GitHub Copilot CLI sessions on any Linux
  machine and mirror them to the server without gaps or duplicates, across
  disconnects and restarts.
- One-line worker enrollment (`curl … | sh`) with a single-use code, an
  Ed25519 key pair per worker and mutual challenge–response authentication.
  `orch enroll` prints such a command from the server's terminal.
- Several workers per user, each confined to its own directories:
  `sh -s -- --dir <path> --root <path>` after the install command.
- Steering: reply, queue, inject into a running turn, stop, switch model,
  approve or deny tool requests, answer agent questions.
- Diffs (uncommitted, since session start, branch versus base) and optional
  per-session git worktrees.
- The orchestrator agent: a built-in session with tools to start, follow,
  search, steer and stop sessions on every worker.
- On-device voice: dictation, read-aloud and hands-free conversation with
  small local speech models.
- Passkey-only sign-in, audit log, and security headers.
- Static Linux binaries for x86_64 and aarch64, an install script with an
  optional systemd service, and CI that runs every test on each change.
