# Dev containers

A dev container (or any machine that is rebuilt often) adds itself as a
worker every time it starts, with a **join key** instead of a one-time
code. A rebuilt container comes back as the same worker, with the same
project and its sessions.

## Setting it up

1. Make a join key: **Workers → Add worker → Dev containers** (or
   `shepherd join-key` on the server). It starts with `shk_`.
2. Keep the key out of the repository, in one of two places:
   - the project's `.env` file, listed in `.gitignore` (the worker warns
     when git would commit it):

     ```sh
     SHEPHERD_JOIN_KEY=shk_…
     COPILOT_GITHUB_TOKEN=…        # optional: signs the agent in
     CLAUDE_CODE_OAUTH_TOKEN=…     # optional
     ```

   - or the user's own environment, passed on by the container:
     `"containerEnv": {"SHEPHERD_JOIN_KEY": "${localEnv:SHEPHERD_JOIN_KEY}"}`.
3. In `.devcontainer/devcontainer.json`, join at every start, with the
   server's address as Workers → Add worker shows it:

   ```jsonc
   "postStartCommand": "curl -fsSL https://shepherd.example.com/join.sh | sh -s -- --name ${localWorkspaceFolderBasename} --project ${containerWorkspaceFolder} --env-file ${containerWorkspaceFolder}/.env"
   ```

   Leave `--env-file` out when the key comes from `containerEnv`.
4. The container needs the agent's CLI, for example `npm install -g
   @github/copilot` in its Dockerfile. Without a token in the environment,
   sign it in with **Sign in** on the Workers page.

The container then joins under the project's name, with its workspace as
the project, and connects: no terminal, no codes. The options of the join
command are in [workers](workers.md).

## Keeping the key safe

Whoever holds a join key can add a worker, so treat it like a password. It
is never part of a URL or of the repository: `join.sh` is the same for
everyone. Revoke a key under Workers; workers that already joined stay.
The worker hides the key from the agents it starts, but code in the
container running as the same user can read the `.env` file: give
containers that run untrusted code a key of their own.
