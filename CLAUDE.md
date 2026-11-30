# Coding Shepherd

A professional tool, used heavily, for one person orchestrating many coding
agents. You own this code and are fully responsible for keeping it well
structured.

- **Architecture first.** Design before you build. Say no to a feature whose
  design is bad rather than saying yes and damaging the architecture; propose
  the better design instead.
- **Security matters.** Treat every input, worker and file path as hostile.
- **Public repository.** This is (or will be) a public repo: never add
  personal, confidential or local information (host names, accounts, paths
  of a particular machine, tokens).
- **No dependencies** unless one is really needed or it is a well-known
  security dependency. Prefer a small purpose-built module.
- **Performance and scale.** Always design for production amounts of data:
  many sessions, long traces, big repositories, several workers.
- **Latest Copilot CLI.** Always build and test against the latest GitHub
  Copilot CLI (`copilot update`); its API schema ships with it in
  `~/.cache/copilot/pkg/*/<version>/schemas/`.
- **Tests.** Every feature has a Playwright end-to-end test in `e2e/`
  (`scripts/e2e.sh` runs everything against the mock agent, no AI credits).
- **UI.** Material design. Vertical space is the scarce resource: prefer
  sidebars over headers.
- **Documentation.** `docs/ARCHITECTURE.md` records the design and the
  reasons behind it; `docs/FEATURES.md` lists what the product does. Update
  both in the same change as the code, and add user-visible changes to
  `CHANGELOG.md` (the app shows it as "what's new").

Layout: `crates/protocol` (wire types), `crates/worker` (runs agents on a
machine), `crates/server` (HTTP API, storage, the orchestrator agent),
`crates/voice` (speech), `web/` (React UI), `e2e/` (Playwright).
