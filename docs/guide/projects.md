# Projects

A **project** is a name, a folder and the [worker](workers.md) the folder
is on. Coding sessions run in projects: that is how you say where, and how
you find your sessions back.

## Adding one

- In the app: **Projects → Add project** (or **Add project** on a worker's
  card). Pick the worker, walk to the folder, and name it; the name
  defaults to the folder's.
- When a machine joins: `--project <dir>` on the join command.

A folder is one project however it is spelled. Refused: `/`, a home
directory, and a folder outside the `--root` folders the worker is limited
to. A project is the folder of one repository or one piece of work, not a
folder of many.

## Using one

- Every session runs in a project. A session can work in a
  git worktree of its own, so several sessions can change one repository at
  the same time. Archiving such a session removes its worktree to free the
  room it took, unless it still holds work that is not committed or
  something else changed files in it within the last day; its branch stays,
  and restoring the session makes the worktree again.
- The navigation and the board show the sessions of every project, or of
  the one you choose.
- Conversations held in the folder with the agent's own CLI (`claude`,
  `copilot`) come along, and ones started there later show up too. Ones
  not used for a week arrive archived, except the last five.
- A [routine](routines.md) can start sessions in one or more projects on a schedule.

## Changing one

- Rename a project on the Projects page.
- Removing a project archives its sessions (they stay readable), removes
  the scheduled routines that ran nowhere else, and deletes nothing on the
  machine. It is refused while one of its sessions is at work.
- Uninstalling a worker removes its projects.
