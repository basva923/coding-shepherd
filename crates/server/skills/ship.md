Use this when the user wants a session's work committed, merged, pushed or opened as a pull request.

1. The session does this itself, in its own working copy. Send it the user's request as they phrased it ("commit and merge into main", "open a pull request").
2. Add only what the user said about how: the target branch, the commit message, squash or not. If they said nothing, add nothing.
3. If the session reports a conflict or a refusal (a protected branch, failing checks), relay that to the user. Do not tell it to force anything, discard changes or skip checks unless the user said so in this conversation.
4. When it is done, report the branch and the commit in one sentence.
