# Features

What Coding Shepherd does today. Keep this list current: a change that adds,
removes or alters a feature updates it in the same commit, and every feature
here has an end-to-end test (named in brackets; `smoke` is
`scripts/smoke.mjs`, the others are files in `e2e/tests/`).

## Shepherd, the orchestrator

- One conversation with an agent that manages your coding sessions; opened
  with one click, created on first use [shepherd].
- There is one Shepherd: a new conversation archives the one that was open,
  restoring an archived one makes it the Shepherd again, and the sessions
  Shepherd follows report to whichever is open [shepherd, smoke].
- Tools: list projects, list workers and their models, find folders and add
  one as a project, start a session in a project (optionally in its own git
  worktree, with a chosen agent, model, reasoning effort and context
  window), message or
  steer a session, answer its question, read how it ended or its
  transcript, wait for it, stop it, read its diff, search all transcripts,
  follow a session it did not start, list what waits for you, archive
  sessions you are done with, list routines and make, change or remove one
  when you ask [shepherd, smoke, archive, attention].
- While it answers a session update it makes no routine: that waits for
  you [unit tests in `orchestrator.rs`].
- Runs on GitHub Copilot or Claude Code, chosen in Settings [claude].
- It passes on what you asked for — what and why, not how — and adds
  nothing of its own to a session's instructions [shepherd].
- Told automatically when a session it owns finishes, asks something, needs
  an approval or fails, with how the turn ended; reports back
  [shepherd, attention, smoke].
- **It never answers a question by accident.** A message it sends to a
  session that waits on a question is refused and shows it the question, to
  pass on to you. When you told it the answer, it gives it as an answer to
  that question, and the conversation says that Shepherd answered
  [attention, smoke, unit tests in `orchestrator.rs`].
- Built to run for days across many projects: tools answer briefly and give
  detail on request, and a conversation is compacted when its context grows
  past a limit you set [smoke, settings].
- **Skills**: instructions for particular kinds of work that Shepherd reads
  only when a request calls for them. Each is described in one simple
  sentence: what it is about and when to use it. A few ship with the app; each can be
  read, changed, switched off and put back, and you can write your own
  [skills, smoke].
- **It knows the product.** The guides in `docs/guide/` (workers, dev
  containers, port forwarding, projects, routines) ship as skills, so
  Shepherd can explain how to add a machine, set up a dev container,
  forward a port, add a project or make a routine [skills, unit tests in
  `skills.rs`].
- Standing instructions that always apply; changes reach conversations that
  are already open [settings, smoke].
- It can decide a session's tool requests only when you allow that; by
  default it passes them on to you [smoke].
- While it answers a session update and you have not spoken since, it only
  acts on the session the update is about: starting a session or adding a
  project waits for you [unit tests in `orchestrator.rs`].
- The sessions it manages are listed next to the conversation; each session
  links back to it [shepherd].

## Coding sessions

- Agents: **GitHub Copilot CLI** and **Claude Code**, wherever a worker has
  them installed and signed in; the default for new sessions is chosen in
  Settings [settings, claude]. With Claude Code: approvals, questions, side
  questions, its slash commands, queued messages, the model and reasoning
  chosen at the start, cost in dollars [claude].
- Start one by saying what to do and in which project; the project used
  last, or the one the lists show, is offered, and a new project can be
  added from the dialog. The model and its reasoning effort are shown, set
  to your defaults, and the size of its context window where the model
  offers more than one (GitHub Copilot's long-context tier); agent, own git
  worktree, approvals and name are optional [session, projects, settings,
  context, copilot].
- Live trace: messages, reasoning, tool calls with output, approvals,
  questions, errors, notes; long runs of tool calls fold; a full-trace mode
  shows every stored event; what the agent is thinking streams in where it
  is thought, between the tool calls around it [session, copilot].
- Conversations of any length: the page opens at the end and loads older
  messages when you scroll to them ("Show earlier messages"), with what you
  read staying in its place. It keeps what is near and lets go of the rest;
  a step's whole output is fetched when you open it [performance, logic;
  unit tests in `brief.rs`].
- **Pictures the agent looks at are in the conversation**: an image file it
  reads, a screenshot a tool takes. Each is shown under the step that got
  it, without opening the step, and opens at full size with its dimensions
  and a download. With Copilot, Claude Code and conversations taken over
  from a terminal — there also the pictures pasted into a message. Pictures
  are fetched when they are scrolled to, a picture of megabytes arrives in
  parts, and one looked at twice is kept once [pictures, claude, terminal,
  smoke; Copilot's format: unit tests in `copilot.rs`].
- A picture an agent names in its answer (`![the page](shots/page.png)`) is
  shown when it is a file of the session; one from elsewhere is a link and
  is never fetched [pictures].
- Reply, queue a message for after the turn, steer the running turn, stop
  it [session, commands, shortcuts, smoke]. Stopping a turn ends what it
  waited for: an approval nobody gave has expired, and is not asked again
  in a later turn; an agent that could not stop says so [copilot, claude,
  logic]. An agent that does not answer at all is let go of after ten
  seconds: the session is idle, and the next message attaches it again
  [copilot, claude].
- **Send a picture with a message**: paste a screenshot into the message
  box, drop a picture on it or choose a file — up to eight, each shown
  until it is sent and removable. The agent gets the picture (GitHub
  Copilot as an attachment, Claude Code as an image), and the conversation
  shows it with the message. PNG, JPEG, GIF and WebP go as they are;
  another kind of picture, or one over 8 MB, is drawn again by the browser
  as one that can be sent. What is not a picture is refused, and the
  message stays in the box [attach, claude, copilot, smoke].
- **Run a command yourself**: a line that starts with `!` runs in the
  session's folder, in your shell on that machine. What it prints streams
  into the conversation and stays there, with its exit code; long output
  shows its end first. It is no turn — it runs while the agent works or
  rests, spends nothing, and is stopped with its own button — and the
  agent is told what you ran and what it printed with your next message,
  once. A command ends after half an hour, with its session, and when it
  is stopped, together with everything it started. Not in a Shepherd
  conversation, which has no folder [shell, smoke; unit tests in
  `shell.rs` and `proc.rs`].
- Approve or deny tool requests; answer the agent's questions by button,
  number key or text — options may be whole sentences [session, smoke].
- **Only an answer answers a question.** While a session waits on one, the
  message box answers it ("Type your answer…"), by the question's name. A
  message that reaches the session any other way — from Shepherd, from a
  page that did not show the question — is a message: it is kept, and is
  the next turn once the question is answered [attention, smoke, unit test
  in `worker/lib.rs`].
- **Fork a conversation above one of your messages**: a new session whose
  conversation is this one up to that message, and whose agent remembers
  that much and nothing after it. With GitHub Copilot, Claude Code and
  conversations taken over from a terminal. The session it came from is not
  touched and goes on by itself; the fork is named after it, says where it
  was forked from, links back, and stays when the other is deleted. It
  works in the same folder — the same worktree, which stays until the last
  of them is deleted — with the files as they are now. What the other
  session spent is not counted again [fork, smoke; unit tests in
  `worker/lib.rs`, `claude.rs`, `copilot.rs` and `db.rs`].
- **Edit a message you sent**: it is sent again, changed, in a fork made
  above it, together with the pictures it came with; Enter sends, Esc
  cancels. What was said stays said in the session it was said in. The
  first message can be changed too: the fork then starts with nothing said
  [fork].
- Only a message that began a turn can be forked above or edited: one that
  was steered into a running turn or queued behind it has no place of its
  own in the conversation, and neither has a slash command. Messages from
  before forking existed cannot be either, nor a conversation with Shepherd
  [fork, smoke; unit test in `db.rs`].
- **Side questions** (`/ask`): answered from a copy of the conversation, so
  neither question nor answer becomes part of what the agent remembers;
  possible while the agent works. The agent may look things up for it —
  read files, run read-only commands such as `git log` — but change
  nothing [session, copilot, smoke].
- Change model, reasoning effort, context window and permission mode at any
  time; rename;
  archive and restore; delete [session, smoke].
- **Archive what is done** in one step: from a session's row in the
  navigation or its tile on the board, with `e` (then on to the next
  session), or every finished session you have read at once ("Archive all"
  in the navigation, "Archive done" on the board); busy sessions and
  results you have not read are left alone, and the notice offers **Undo**.
  Or ask Shepherd. The archived ones are at the foot of the navigation, a
  hundred at a time [archive, attention].
- Usage per session: context window, tokens, model calls, cost (premium
  requests, credits or dollars, as the agent reports) [session, claude].
- Full-text search across all transcripts [layout, smoke].
- Traces survive disconnects and restarts of worker or server without gaps
  or duplicates [smoke].
- **Copilot's MCP servers, as in a terminal**: GitHub's own, yours, those of
  plugins and the repository's. A repository that would start programs is
  asked about first, as the Copilot CLI does: the session lists what it
  would run and waits for you; Copilot remembers the folder. A server that
  does not start or needs a sign-in is a note in the trace [copilot].
- **Use the agent's own CLI next to Shepherd.** A conversation continued in
  a terminal (`claude --resume`, `copilot --resume`) shows up in its session
  within seconds, marked "in the terminal", and the next message from
  Shepherd continues from it. A conversation open in another process of the
  agent is not continued from Shepherd until it is closed there, so it
  never forks [terminal].

## What needs you

- **Read and unread.** A session is unread from the moment its turn ends,
  it asks something, needs an approval or fails, until you have its
  conversation in front of you. Unread sessions are bold with a blue dot;
  one you never opened — started by Shepherd or by a routine — says "New".
  The Shepherd conversation has the same mark [attention, logic; unit test
  in `hub.rs`].
- **One list of what to do next.** "Needs you" in the navigation holds the
  sessions that ask you something or wait for an approval, then the ones
  that failed, then the finished ones you have not read; "Working" and
  "Done" follow. Showing one project still says how many need you in the
  others [attention, projects, logic].
- **Reading is looking, or acting.** Opening a conversation reads it, in a
  window that is in front; so does writing, answering or deciding in it,
  from its page or from its tile on the board. A turn that ends while you
  watch is read; one that ends while you look elsewhere is not. Shepherd
  reading or answering a session is not you reading it [attention, smoke].
- **Mark read, mark unread.** "Mark read" in the navigation deals with
  every finished session at once and leaves what waits for you; a tile on
  the board has a button for it. `Shift+U` marks the open session unread,
  to come back to, and it stays so while you look at it [attention].
- **`U` goes to the next session that needs you**, in the order of the
  list, and says so when nothing does [attention, logic].
- **The tab says how much waits**: `(3) Coding Shepherd` [attention].
- What you read is kept on the server, so it is the same in every browser
  and on every device, and after a restart [smoke].
- A turn in which the agent said nothing (it was stopped, it only
  compacted its conversation) is no news; nor is what you do in a terminal
  in a conversation that Shepherd follows [unit test in `hub.rs`].
- **Ask Shepherd what needs you**: it lists the sessions that wait for an
  answer, an approval or a look, and the results you have not read
  [attention, smoke].

## Message box

- Multi-line: grows with its content; Enter sends and Shift+Enter breaks the
  line, or the other way round (Settings) [session, settings].
- The up arrow brings back earlier messages [session].
- Slash commands from one menu, with keyboard selection and completion
  [commands]:
  - the app's: `/help`, `/ask`, `/new`, `/stop`, `/steer`, `/queue`,
    `/model`, `/effort`, `/window`, `/auto`, `/confirm`, `/rename`, `/chat`, `/files`,
    `/changes`, `/trace`, `/voice`, `/archive`, `/delete`, `/shepherd`,
    `/board`, `/projects`, `/routines`, `/workers`, `/skills`, `/spending`,
    `/shortcuts`, `/settings`;
  - your routines: the prompts you keep (below);
  - the agent's own, run on its worker — for GitHub Copilot `/compact`,
    `/review`, `/usage`, `/context`, `/plan` and the rest of its list; for
    Claude Code `/compact`, `/context`, its skills and the rest of its list
    [commands, smoke, claude].
- **The prompt of a routine, a slash away**: `/` and a routine's name, as
  one word ("Review PR" is `/review-pr`), puts its prompt in the box, to
  send or to add to; a prompt with `$ARGUMENTS` takes what you type after
  its name there, and any other gets it added at the end. Every routine is
  offered, with or without a schedule; one whose word is a command of the
  app is not, and its card says so. Also in the new-session dialog and the
  quick reply of the board [prompts, board, logic, smoke; unit test in
  `routines.rs`].
- **Keep a message you sent** as a routine from the conversation ("Keep as
  a routine"): it starts without a schedule [prompts].
- `!` at the start of a line runs a command in the session's folder, and a
  pasted picture goes with the message (see *Coding sessions*)
  [shell, attach].
- A draft is kept per session, with the pictures that wait in it [attach].

## Keyboard

- A command palette (Ctrl/⌘ K) finds sessions and actions from anywhere,
  also from inside the message box [shortcuts].
- Shortcuts for everything frequent: new session, next and previous
  session, the next session that needs you (`u`), mark this session unread
  or read (`Shift+U`), archive this session (`e`), go to Shepherd, board, projects,
  routines, workers, skills, settings and spending, the
  views of a session, the message box, folding the side panels, stopping a
  turn, queueing a message, approving and denying, picking an answer, and a
  voice conversation (start or end it, stop the reading, the microphone)
  [shortcuts, spending, session, voice, attention].
- The voice keys are Alt+V, Alt+S and Alt+M, so they work while the cursor
  is in the message box, on a Mac too [voice].
- Keys that decide something (approve, deny, pick an answer) only act on
  the session that is open, on one request at a time, and never on the
  board [shortcuts, session].
- `?` lists them all [shortcuts].

## Files

- Browse the session's folder as a tree, one level at a time; `.git` is
  hidden [files].
- Edit text files with syntax colours for JavaScript/TypeScript, Python,
  Rust, JSON, YAML, Markdown and CSV; Markdown has a rendered preview,
  which stays while the agent works, when it rewrites the file and after a
  look at the conversation [files].
- What is typed is saved by itself, a second after the last keystroke and at
  once when another file or view is opened; Ctrl+S saves right away. A dot
  shows what is not saved yet, and a save that failed says why until one
  succeeds [files].
- A file that changed on disk since it was opened, or was deleted, is not
  overwritten or brought back without asking [files, smoke, unit tests in
  `fs.rs`].
- Pictures (PNG, JPEG, GIF, WebP, AVIF, BMP, ICO, SVG) are shown, with
  their dimensions and size, and open at their own size [files, pictures].
- Markdown follows the usual line rule, in previews and agent answers alike:
  a single line break inside a paragraph is a space, so text wrapped in the
  source flows on; a line ending in two spaces or a backslash breaks there
  [files].
- The preview of a Markdown file shows the pictures it names, found from
  where the file is, and its `file:line` references are links [pictures].
- A fenced `mermaid` block — in an agent's answer or a Markdown preview — is
  drawn as a diagram in the colours of the theme; its code is a click away,
  and a block Mermaid cannot read stays code with the reason [files].
- Files over 1 MB and binary files are not opened, only offered for
  download [files, smoke].
- Upload (button or drag and drop), download, create, copy and delete files;
  make, move and delete folders with what is in them. Nothing that exists is
  replaced by a new file, a copy or a move; an upload that would replace
  something asks first [files, smoke, unit tests in `fs.rs`].
- A right click (or a long press, or the menu key) on a file or folder has all
  of that in a menu. F2 renames, Delete deletes, the arrow keys walk the tree,
  and dragging moves; a move can be undone from its notice [files].
- A file that is renamed or moved while it is being edited stays open, with
  what was typed and its review comments [files].
- Find and replace in the open file (Ctrl/⌘ F, Ctrl/⌘ H), go to a line
  (Ctrl+G), indent or outdent the selected lines (Tab, Shift+Tab), make them a
  comment or not (Ctrl/⌘ /). Escape and then Tab leaves the editor [files,
  logic].
- Long lines can be wrapped, while editing too; the choice is shared with the
  Changes view and remembered [wrap].
- Large files stay fast: only the visible lines are drawn [files].
- A `file:line` in a message is a link that opens the file at that line
  [review].
- **The files of another worktree**: when the session's repository has more
  than one worktree — another session's, or one the agent made itself — a
  picker chooses whose files are shown, edited, uploaded and downloaded
  [worktree].

## Terminal

- Your own shell in the session's folder, on the machine of its worker, as a
  view of the session (`4`, `/terminal`): colours, full-screen programs, the
  size of the window, 2000 lines back [console, logic, unit tests in
  `terminal.rs`].
- Only its button opens it. It goes on while you look at another view or
  reload, and ends when you close it, sign out, put the session away, or do
  not look at it for half an hour — with what runs in it [console, smoke].
- It belongs to the sign-in that opened it: no other sign-in, site or
  visitor can see it or type into it [console, smoke].
- The agent is not told what happens in it, and nothing of it is stored; the
  security log has when one was opened and ended [console, smoke].
- What a program prints cannot reach the clipboard, the page or the shell's
  input. A paste of several lines that would run at once is asked about
  [console, logic].
- Ctrl+C copies when text is selected and Ctrl+Shift+C always; Shift+PageUp
  scrolls back; F6 leaves it for the rest of the window [console].

## Changes and reviews

- Diff of uncommitted work, of everything since the session started, and of
  the branch against its base, with a file list; the files are not squeezed
  to fit, the list scrolls [changes, smoke].
- **The changes of a session are its own**: commits that came in while it
  worked (pulled, merged, rebased onto, a branch switched to) are left out,
  also from files that both changed. How a conflict was resolved does show.
  Sessions share the log of a folder: what another session, or you, commit in
  the same folder counts too; what was committed in another worktree and
  merged here is listed as pulled in [commits, unit tests in `history.rs`].
- **The changes of one commit**: a list of the commits of the session (or the
  branch), its own first and what was pulled in apart from them, shows one of
  them as it was committed; a merge shows what it changed itself. The choice
  lasts as long as the page [commits].
- Diffs of any practical size (20 000 files, files with hundreds of thousands
  of changed lines) open at once and scroll smoothly: changes are fetched as
  you get to them [changes, smoke].
- Inline or side by side, with the two sides scrolling together; the choice
  is remembered, and where there is no room the diff is inline [changes].
- Long lines can be wrapped, inline and side by side; what is copied has no
  extra line breaks [wrap].
- **A picture that changed is shown** as it was and as it is, next to each
  other, each with its dimensions; one that is new or gone is shown alone.
  Also for files outside the folder the session works in, which the diff of
  its repository lists [pictures, unit tests in `diff.rs`].
- The file list is flat or a tree with collapsible folders and their totals;
  the choice is remembered [changes].
- The file list marks the file being read and follows it while the diff is
  scrolled [changes].
- After a refresh only files that changed are fetched again, and a comment
  being written stays [changes].
- **The changes of another worktree**: the same picker in the Changes view
  shows what is uncommitted in any worktree of the repository, or what its
  branch changed. Files and Changes look at the same worktree; a comment
  made there is sent with the review under the name of its worktree, and a
  worktree that is removed is no longer looked at. Nothing but a worktree of
  the session's own repository can be asked for [worktree, unit tests in
  `git.rs`].
- Optional per-session git worktree, so several sessions can change one
  repository at once [smoke].
- While the worktree is set up the session shows it as a step: the progress
  of the checkout, what the `post-checkout` hook prints, and the time it
  takes. Stop ends it with everything it started; a set-up that fails says
  why and leaves nothing behind [worktree, unit tests in `worktree.rs`].
- **Archiving frees the room a worktree takes.** When a session with a
  worktree of its own is archived, the worktree is removed — build output,
  installed packages and all — as long as nothing is lost by it: its branch
  keeps what was committed, and a worktree with changes or files that are
  not committed, or that is not on a branch, stays (the session says
  which). Restoring the session, or writing to it, makes the worktree again
  from its branch, hook and all, as a step you can watch; a branch that was
  deleted meanwhile is made again where it was. A worktree that forks
  share stays while one of them is not archived. Sessions archived earlier,
  or while their worker was offline, are cleared when the worker next
  connects. Deleting a session removes its worktree whatever is in it.
  A worktree that something else than its own session changed within the
  last day — the agent of another session, a person, a build — stays in both
  cases, and is removed once nothing has changed in it for a day
  [worktree, unit tests in `worktree.rs` and `lib.rs` of the worker].
- A running tool call shows how long it has been at it [worktree].
- **Review**: comment on lines of the diff (added, unchanged and removed
  ones) and on lines or selections of a file; the comments are collected
  and sent to the agent as one message that names the file and line of
  each and links to it. A comment made on a commit names that commit, and
  shows there [commits]. A review in the making is kept in the browser: it
  outlives the tab and is the same in every tab [review].

## Board

- Tiles big enough to read in: two or three side by side, each most of a
  window high, with text at the size of a conversation [board]. A tile shows
  the end of its conversation and stays there; one that is out of sight
  rests until it is scrolled to [performance].
- All live sessions side by side — who waits for you or failed first, then
  what is at work, then what there is to read, then what is done — each
  with its project, what it needs from you, its latest activity and a quick
  reply box; what is typed in the tile of a session that asks something
  answers its question [board, attention, logic].
- Shows every project, or the one chosen in the navigation; "Archive done"
  then archives that project's finished sessions [projects].

## Spending

- A tab of Settings (`g $`, `/spending`): what your sessions used and what
  their agents say it cost, per project and in all — today, this week, the
  last thirty days and ever [spending, smoke].
- A bar per day (the last thirty) or per week (the last fourteen), split by
  project or by model; each bar says its total and its parts on hover, on
  keyboard focus and to a screen reader, and the same numbers can be shown
  as a table [spending, logic].
- Units are shown one at a time and never added up: dollars (Claude Code),
  premium requests and AI credits (GitHub Copilot), and tokens (every
  agent). Only units in which something was spent are offered [spending,
  logic].
- A day is a day in your time zone, the one of Settings; a week starts on
  Monday [unit tests in `spend.rs`, logic].
- What was spent stays when its session is deleted, and what sessions used
  before this existed is counted from their traces [spending, smoke, unit
  tests in `db.rs`].
- A session's cost goes on when its agent starts counting anew (a Claude
  Code process that was idle is started again and counts from zero)
  [unit test in `session.rs`].
- The page follows the sessions: it asks again when one of them used
  something [spending].

## Projects

- A project is a name, a folder and the worker the folder is on. Coding
  sessions run in projects [projects, smoke].
- Add one by picking a worker and walking to the folder; it is named after
  the folder unless you name it. A folder is one project however it is
  spelled; `/`, a home directory and a folder outside the ones a worker is
  limited to are refused by the worker [projects, smoke].
- The Projects page lists each project with its worker, its folder and what
  its sessions are doing; start a session from there, or show the project's
  sessions on the board [projects].
- The navigation and the board show the sessions of every project — each
  row then says which — or of one; the choice is kept in the browser
  [projects].
- Rename a project; remove one, which archives its sessions (they stay
  readable) and deletes nothing on the machine. A project with a session
  still at work stays [projects, smoke].
- **Conversations already there come along.** A project brings in the
  Claude Code and GitHub Copilot conversations held in its folder — when it
  is added, and whenever one is started in a terminal later — with their
  history, times and titles. Ones not used for a week arrive archived,
  except the last five of a project. A project added again, or inside
  another one, has the sessions of its folder [terminal].
- Sessions from before projects existed are sorted into projects made from
  the folders they ran in [unit test in `db.rs`].

## Routines

- A routine is a prompt you keep. With a schedule it starts a coding
  session in a project by itself; optionally every run works in a git
  worktree of its own [routines, smoke].
- **A routine runs in one project or in several**: each run is a session in
  every one of them, and its card shows the last run in each. Where it
  cannot start it is skipped, with the reason, and the others go on
  [routines, smoke, unit test in `routines.rs`].
- **A routine needs no schedule.** Without one it is a prompt to use by
  hand: with a slash and its name in a message box (see *Message box*), or,
  when it has a project, with "Run now". It needs no project, has nothing
  to switch on or off, and stays when a project it named is removed. A
  prompt with `$ARGUMENTS` is one to fill in: it cannot have a schedule
  [prompts, smoke].
- Two routines cannot be typed the same way after a slash: names that
  differ only in capitals and punctuation are one name [prompts, smoke].
- The schedule is cron (minute, hour, day of the month, month, day of the
  week; lists, ranges, steps, names, `@daily` and the like). The dialog
  offers the common ones and shows the next runs of whatever is typed; what
  is not a schedule, never runs, or runs more often than every five minutes
  is refused with the reason [routines, smoke, unit tests in `cron.rs`].
- Schedules are in your time zone, a setting that starts as your browser's:
  nine o'clock stays nine o'clock when the clocks change. A time the clocks
  skip runs that much later; a time they show twice runs once
  [routines, smoke, unit tests in `cron.rs` and `tz.rs`].
- A routine with a project can have an agent, model, reasoning effort and
  context window of its own; the dialog offers what the projects' workers have
  and says what your defaults come to. What one of them does not offer is
  refused when it is saved, and a run does not start, with the reason, when
  it is no longer offered [routines, smoke, unit test in `routines.rs`].
- A run is an ordinary session, named after its routine and marked as its
  run; its first message says it came from a routine. The Routines page
  shows each routine's next run, its latest runs and what the last one came
  to [routines, smoke].
- A routine does not start in a project while its previous run there is
  still at work, nor when the worker is offline: the run is skipped and the routine says why
  [smoke].
- A run the server was not there for is made up for within a quarter of an
  hour, and skipped after that [unit test in `routines.rs`].
- Run a routine now; switch it off and on; change it; remove it (its
  sessions stay). Removing a project removes the scheduled routines that
  ran nowhere else [routines, smoke].
- Routines made or changed elsewhere — another tab, Shepherd — appear by
  themselves [routines].

## Workers

- A machine has one worker: one identity and one service of the user the
  agents work as, however many projects it holds [workers, smoke].
- Add a machine with a one-line command that works once; the code is an
  argument of the script, never part of an address [workers, smoke].
  `--project` adds folders as projects right away [smoke, terminal].
- Join keys: reusable, revocable secrets with which machines add themselves
  at every start; a rebuilt dev container comes back as the same worker,
  with its workspace as the same project. The key is read from the
  environment or from a project's `.env` file [workers, smoke].
- A machine's owner can limit its projects to folders (`--root`)
  [smoke].
- Sign GitHub Copilot in from the Workers page with a device code
  [workers, smoke]. (The final authorisation at GitHub is not automated.)
- See each worker's agents, versions, models and projects; refresh, rename
  [workers].
- **Update GitHub Copilot or Claude Code on a worker** from the Workers
  page. The agent's own CLI updates itself, the card shows that it is under
  way, and a notice says how it ended. Turns in progress are not cut off;
  open sessions use the new version from their next turn. Offered where the
  agent is installed. An install a package manager owns (Homebrew, apt) is
  left to it: the notice passes on what the CLI says to run; an npm install
  is only updated while none of the agent's sessions is working [agents].
- **Uninstall a worker from the Workers page**: it stops and removes itself
  from its machine (service, identity, session records, program; worktrees
  stay). A worker that is offline is removed at once and uninstalls itself
  when it next connects. Its projects go with it; its sessions are archived
  and stay readable. `shepherd-worker uninstall` on the machine does the
  same and tells the server [workers, smoke].
- Workers reconnect by themselves and update themselves to their server's
  build [smoke].

## Port forwarding

- **Open what an agent runs on a worker as `localhost` on your own
  computer.** A forward makes a port of a worker's machine a port of
  another machine's `localhost`; the connection travels over the links the
  machines already have with the server, so nothing is exposed. Made on
  the Workers page (worker, port, machine, port there), listed with
  whether its machine listens, and removed there [forward].
- To **another worker** (the one on your laptop), or to **a computer
  without a worker** that runs the forwarding script: one Python file
  without dependencies, downloaded from the server and started once with
  a one-time code; afterwards without arguments. It listens on that
  computer's localhost only and runs nothing [forward].
- The page says why a forward does not work: the port is in use on that
  machine, the machine or the script is not connected, the worker is
  offline. A program that is not there ends the connection [forward,
  unit tests in `worker/forward.rs`].
- A script reaches only the ports forwarded to its computer; its token
  opens nothing else, a page cannot use its link, and removing the
  computer cuts it off and stops its forwards. Removing a worker removes
  the forwards from it and to it [forward].
- Megabytes in both directions and many connections at once arrive as
  sent; a connection that sends more than it may is ended by the server
  [forward, unit tests in `server/forward.rs`].
- Shepherd forwards a port, lists what is forwarded and stops forwarding
  when asked — never on the say-so of a session update [forward, unit
  tests in `orchestrator.rs`].
- The script uses the system's HTTP proxy, refuses a server that is not
  `https` unless it is on its own machine, and takes a certificate
  authority of your own (`--cafile`). (Tested on Linux; the proxy and
  certificate options are not covered by automated tests.)

## Network

- Proxy support through `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`: for the
  worker's link to the server and its updates, for the server's own
  downloads, and for the agents; the server's can be set in Settings
  [smoke, settings].
- A worker only talks plain `http://` to a server on its own machine,
  unless told otherwise [smoke].
- A worker that falls over is started again: by systemd, and where there is
  none (a container) by its own keeper [resilience].
- A session its worker no longer has (its disk was full, its state was
  removed) says so instead of looking busy, and begins again there with
  your next message; a session that cannot be stored on the worker does not
  begin, and says why [resilience; unit tests in the worker].

## Live updates

- Pushed over the page's own connection (an event stream) [live, smoke].
- When they cannot be pushed the app keeps working by polling, says so, and
  returns to live updates by itself [live].
- A conversation on screen that missed something that was pushed fetches
  exactly what it misses [live].
- **When the server's disk is full** it says so, for as long as it lasts,
  and refuses what it could not store instead of answering as if it had
  happened; stopping a turn or a command still works. When there is room
  again it carries on by itself, with what happened meanwhile [resilience;
  unit tests in `db.rs`].

## Voice

- Dictate a message; have a reply read aloud [voice].
- Spoken messages are marked for the agent, which then answers in plain
  spoken text — no code or Markdown — until you type again [voice, claude].
- Hands-free conversation: talk, and the reply is spoken sentence by
  sentence while it is written. It uses the page's own connection, like
  everything else [voice].
- **Talking over a reply stops it at once**, and none of the rest is read —
  also when the agent goes on writing it. The agent is told that it was
  interrupted and how far it was heard, so it does not build on what you
  never heard; the message is marked as interrupting [voice, unit tests in
  `dialogue.rs`].
- **A sound is not a turn.** A cough, a key or a noise that stays does not
  cost the reply: it is held for a moment and goes on where it was. So does
  "mm-hmm" while you listen [voice, detector, unit tests in `dialogue.rs`].
- **"Stop"** (or "wait", "hold on") while a reply is read ends the reading
  without bothering the agent; so do the pulsing circle and the `S` key.
  The microphone can be turned off (`M`), and `V` starts or ends the
  conversation [voice].
- A turn ends after a pause you choose (quick, normal, patient); a short
  answer ends sooner. A soft tone says that you were heard; it can be
  turned off [voice, detector].
- A question the agent asks is read with its options, and what you say
  next answers it — that question, and only one that was read out. A
  question the session was already waiting on when the conversation began
  is read out first. A tool request is announced and decided on the screen
  [unit tests in `dialogue.rs`].
- The conversation survives a broken connection: it reconnects and goes on
  where it was, without saying anything twice [voice].
- The conversation goes on while you look at something else: another
  session, the board, the settings. The navigation shows it and leads back,
  and its microphone can be turned off and on there;
  another session's waveform button moves it there [voice].
- What was heard is not always what was said: every agent is told to go by
  what you evidently meant, and Shepherd passes a request on with misheard
  words put right, not copied [unit test in `orchestrator.rs`].
- The `[voice]` mark is for the agent only: it shows in no reply and in
  nothing Shepherd passes on to a session [shepherd, smoke].
- Speech recognition and synthesis run on the server's CPU, with models
  chosen under Settings → Voice: NVIDIA Parakeet 110M (English, light; the
  default) or Parakeet 0.6B v3 (25 languages) listens; Supertonic 2 (fast;
  the default) or Kokoro 82M (more natural, slower, American English)
  speaks. Each has its own voices [voice].

## Updates

- Settings shows the running version, whether a newer release exists and
  its notes, and the changelog [settings].
- `shepherd update`, or "Update now" for a personal install, installs a
  release; `--from <dir>` installs release files from a directory [CI
  install job].
- An install of Code Orchestrator (the former name) is taken over with its
  settings and data [CI install job].

## Settings

- Default agent (GitHub Copilot or Claude Code, always offered), model,
  reasoning effort and context window for coding sessions and for
  Shepherd; a default window is used where the model offers it [context]. A conversation
  keeps the agent it started with [settings, smoke, claude].
- Shepherd's standing instructions, context limit, and whether it may
  approve tool requests [settings, smoke].
- Network proxy [settings, smoke].
- The time zone the schedules of routines are in, and the days of spending
  [routines, smoke].

## Secrets

- **One place for the credentials of all projects**, under Settings: add,
  change, show, copy and remove them, with a note for the agent. A secret is
  shared with the projects you choose, one or several, and a name can have
  another value in another project [secrets, unit tests in `vault.rs`].
- **Import a `.env` file**: all of its lines, or none and the reason
  [secrets].
- **As environment variables** for agents (GitHub Copilot, Claude Code) and
  every command they run, `!` commands and terminals, also in a worktree. An
  agent only has those of its own project. It is told their names and notes,
  never a value [secrets].
- Names the agents or the system use themselves (`ANTHROPIC_API_KEY`, `PATH`)
  are refused, with another name proposed [secrets, unit tests in
  `secrets.rs`].
- **Stored encrypted, unlocked with a passkey**: signing in does it with the
  same touch. A recovery code, shown once, does it too, and can be replaced
  [secrets].
- **They lock** after the hours you choose, by hand, when the last browser
  signs out and when the server restarts [secrets, unit tests in `vault.rs`].
- **Locking leaves work alone.** A session at work keeps its secrets, and so
  does what it left running; when all of it is done its agent is stopped, and
  no process has them any more. The next message starts it again [secrets,
  unit tests in `secrets.rs`].
- When something has to start without its secrets, its agent is told, the
  app asks to unlock them wherever you are, and the session has them from
  its next message [secrets].
- The security log says when they were unlocked, locked, shown, changed and
  used by which project, never a value [secrets].

## Account and security

- Passkey-only sign-in; a registration token adds a device; passkeys can be
  added and removed, and removing one signs its device out. The passkey
  this browser signed in with is marked [auth, settings, smoke].
- A sign-in lasts four hours, however busy it is. When it runs out the
  app stays as it is: a small prompt asks for the passkey, a message being
  written can be finished and sent meanwhile, and what was being done
  happens once the passkey has been shown. A tab that was waiting too
  carries on with it. Being signed out from elsewhere closes the app
  [auth, smoke].
- Sign out every other browser at once [settings, smoke].
- A sign-in that ends — here, from another browser, or because its time
  is up — takes its open live
  updates, voice conversation and terminals with it, and adding a passkey it
  had begun [auth, console, smoke].
- Nobody who has not signed in can keep the owner or the workers out: wrong
  registration tokens and started sign-ins use nothing up, requests that
  stall are ended, connections are bounded below what the process may
  open, and idle sockets on the worker link make room for newcomers
  [smoke].
- Security log of sign-ins, rejected attempts, passkeys, enrollments, join
  keys, workers removed and uninstalled, agent sign-ins and updates, settings, skills
  and updates, of terminals opened and ended, and of ports forwarded and the
  computers that forward
  [settings, smoke].
- Desktop notifications when a session finishes, fails or needs you
  [settings].

## Appearance

- Material design; light, dark or system theme [settings].
- No header: navigation drawer and session panel, both collapsible, both
  overlays on small screens [layout].
- The pages of the app are one row of six at the foot of the navigation
  [spending].
- Dialogs open in the middle of the window [commands].
