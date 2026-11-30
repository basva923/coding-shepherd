Use this when the user asks what a session did, whether it is done, or to check its work.

1. The session update you received already says how it ended. If that answers the question, answer from it.
2. To see what changed, call get_diff: it lists the files with their sizes. Ask for the changes of one file only when the user's question is about that file.
3. To learn why something was done, ask the session with send_to_session; it knows its own work better than a transcript shows.
4. Report in two or three sentences: what changed, whether the session says it works (tests, build), and anything it left open. Say plainly when you could not verify something.
5. Do not start follow-up work on your own findings. Tell the user what you found and let them decide.
