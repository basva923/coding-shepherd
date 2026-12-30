# Routines

A **routine** is a prompt you keep, under a name. Without a schedule it is a
prompt to use by hand; with one it starts a coding session in one or more
[projects](projects.md) by itself.

## A prompt to use by hand

- Under **Routines**, write the prompt, name it and choose **No schedule**.
- In any message box, `/` and the name as one word puts the prompt in the
  box: "Review PR" is `/review-pr`. Names that differ only in capitals and
  punctuation are one name.
- Where the prompt says `$ARGUMENTS`, what you type after the name is
  filled in. Such a prompt cannot have a schedule.
- A routine with a project also has **Run now**.

## A routine on a schedule

- Choose the projects and when: a common schedule or a cron expression
  (minute, hour, day of the month, month, day of the week; `0 9 * * 1-5` is
  weekdays at nine; lists, ranges, steps, names and `@daily` work). The
  dialog shows the next runs as you type.
- Times are in the user's time zone (Settings → Routines; it starts as the
  browser's). Nine o'clock stays nine o'clock when the clocks change.
- With several projects each run is a session in every one of them. A
  project where it cannot start is skipped; the others go on.
- Each run is an ordinary session named after the routine, optionally in a
  git worktree of its own, working unattended. Its first message says it came from a routine.
- **Runs with** sets the agent, model, reasoning effort and context window
  of its runs. What is left at the default follows Settings. A run does not
  start when the project's worker no longer offers what was chosen.
- A run is skipped in a project while the previous run there is still at
  work or when the worker is offline; the routine says why. A run the server missed is made
  up for within a quarter of an hour, and skipped after that.
- More often than every five minutes is refused (the server's
  `SHEPHERD_ROUTINE_MIN_MINUTES` changes that).
- Switch a routine off and on, change it, run it now, or remove it; its
  sessions stay.
