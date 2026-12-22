# Contributing

Thanks for your interest in Coding Shepherd. Bug reports, ideas and pull
requests are all welcome.

## Before you start

For anything larger than a small fix, please open an issue first so we can
agree on the approach.

The project deliberately has **few dependencies**. Prefer a small,
purpose-built module over a new crate or npm package, and explain in the pull
request why a new dependency is needed if you add one. The web UI's only
runtime dependencies are React and React DOM; the browser tests use Playwright.

## Setup

You need Rust 1.100+ and Node 26+ (LTS). See [Development](README.md#development)
for building and running. `cargo run -p shepherd-server -- --mock` gives you a
server with a scripted agent, so you can work without spending AI credits.

## Checks

The CI pipeline runs all of these; run them locally before you open a pull
request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd web && npm run typecheck)
(cd e2e && npm run typecheck)
scripts/e2e.sh
shellcheck -s sh install.sh scripts/*.sh
```

When a change touches how the UI draws or keeps conversations, compare it
with the build before it: `node scripts/bench-web.mjs` measures memory and
processor time with weeks of made-up sessions.

Add tests with your change: Rust unit tests next to the code, a check in
`scripts/smoke.mjs` for behaviour that crosses the server, worker and API,
and a Playwright test in `e2e/tests/` for anything a person does in the UI.
Every feature in [docs/FEATURES.md](docs/FEATURES.md) names its test.

The browser tests share one server and one account, and run one after
another. A test that lasts keeps to a few rules:

- **What only computes is tested without a browser.** Logic of the UI lives
  in modules that do not touch the page (`web/src/slash.ts`, `prompts.ts`,
  `spend.ts`) and is tested in `e2e/tests/logic.spec.ts`; the browser test
  of a feature checks what the page does with it.
- **Say what is meant, once.** `e2e/support.ts` names what a conversation
  shows (`replies`, `said`, `ran`, `sessionPanel`, `navigation`, `notice`)
  and what tests do often (`idleSession`, `tell`, `trace`, `enrollWorker`).
  Use those rather than a class name or a copy of a loop; elsewhere, find
  things by role and name, as a person does.
- **Wait for what you wait for.** No fixed sleeps: `expect(...)` and
  `expect.poll` in the browser tests, `until(...)` in `scripts/smoke.mjs`.
  An action that needs the one before it waits for its effect first.
- **Assume nothing about the rest.** Other tests leave sessions, projects
  and spending behind. Name what you make after the run (`makeRepo` does),
  look for your own rows, and do not count what is on a page.
- **Put back what you change, also when you fail.** Settings in an
  `afterEach` (`restoreSettings`), workers in an `afterAll`
  (`removeWorker`): not at the end of the last test.

## Documentation

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains the design and the
reasons behind it; please read it before a larger change, and update it,
[docs/FEATURES.md](docs/FEATURES.md) and [CHANGELOG.md](CHANGELOG.md) in the
same pull request.

## Pull requests

- Keep each pull request focused on one change.
- Describe what changed and why, and how you tested it.
- Add a line to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) for
  anything users will notice.

By contributing you agree that your contributions are licensed under the
[MIT License](LICENSE).
