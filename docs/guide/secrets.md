# Secrets

Keys and passwords a project needs to run and test its code (a database, a
payment provider's test account) are kept in Shepherd, in one place. Agents,
`!` commands and terminals get them as environment variables, as the code
would in production.

Shepherd itself cannot read, add or change secrets. The user does that under
**Settings → Secrets**.

## Setting it up

1. **Settings → Secrets → Set up with a passkey.** The passkey has to
   support the PRF extension: most security keys, password managers and
   recent platforms do. Without one, a recovery code works everywhere.
2. Keep the recovery code in a password manager. It is shown once.
3. Add secrets one by one, or paste a project's `.env` with **Import .env**.
   Choose which projects each is shared with; one secret can serve several.
4. Delete the `.env` file. Code that loads one with a dotenv library keeps
   working: variables that are set already are left as they are.

Nothing changes in the repository or in a dev container, so people who do
not use Shepherd keep working as they did.

Names such as `ANTHROPIC_API_KEY`, `GITHUB_TOKEN`, `GH_HOST` or `PATH` are refused: the
agent itself would use them. Call the project's own `APP_ANTHROPIC_API_KEY`,
for example, and have the code read that.

## Unlocked and locked

- Signing in with a passkey that opens the secrets unlocks them, for eight
  hours unless changed. On another device, sign in, unlock, and choose
  **Let a passkey unlock them** once.
- They lock when the time is up, with **Lock**, when the last browser signs
  out, and when the server restarts.
- **Locking does not stop work.** An agent that is at work keeps its
  secrets until it is done, and what it left running (a test, a server)
  counts as work, for up to twelve hours. About five minutes after that its
  process is stopped, and the secrets are gone with it. The conversation
  stays; the next message starts the agent again.
- An agent that starts while they are locked is told which secrets are
  missing, and the app asks to unlock them. After unlocking, it has them
  from its next message.
- A terminal or a `!` command that is open keeps them until it ends.
- A session that starts while the user is away has no secrets once they are
  locked. For a night of routines, let them stay unlocked for longer.

## What to know

- What a command prints is part of the conversation, and is stored. Agents
  are told never to print a value.
- An agent can use the secrets of its project for anything it can run. Give
  it keys of test accounts, with as few rights as will do.
