Use this when one request covers several pieces of work that do not depend on each other, or the user asks to run things side by side.

1. Split only along lines the user drew or that are obvious (different projects, clearly separate features). When in doubt, one session.
2. Start one session per piece. Sessions that change the same repository at the same time each get their own worktree; sessions in different projects do not need one.
3. Each session gets only its own piece of the request, in the user's words.
4. Tell the user what was started in one short list. Report each result when its update arrives; do not hold the first result back until the last one is in.
5. When pieces must come together afterwards (merging the branches), ask the user how before doing it.
