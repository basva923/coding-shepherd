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

## Development

Requirements: Rust 1.100+ and Node 26+ (LTS).

```sh
cd web && npm ci && npm run build && cd ..   # the web UI (the server embeds web/dist)
cargo run -p shepherd-server -- --mock       # server with a scripted agent that spends no credits
cargo test --workspace                       # unit and integration tests
scripts/e2e.sh                               # end-to-end tests: API and browser, mock agent
scripts/build.sh                             # static release binaries in ./dist
scripts/deploy.sh me@testbox                 # build and install on a test machine over SSH
```

For UI work, run `npm run dev` in `web/` and start the server with
`--public-url http://localhost:5173` so passkeys match the dev origin.

`scripts/e2e.sh` runs two suites against throwaway servers with the scripted
agent:

- `scripts/smoke.mjs` drives the public API with its own software passkey
  and real worker processes: registration, sessions, steering, permissions,
  the live stream, files, slash commands, the orchestrator, worktrees,
  search, enrollment, join keys, agent sign-in, worker self-update.
- `e2e/` holds the [Playwright](https://playwright.dev) tests of the web UI,
  one file per feature. They need a browser: `npx playwright install chromium`
  in `e2e/`, or `SHEPHERD_E2E_CHANNEL=chrome` to use an installed Chrome.
  With `SHEPHERD_VOICE_MODELS` set they also cover dictation and read-aloud.
  What only computes (what a `/` or a `!` means, how spending is put into
  days and bars) is tested there without a browser, in `logic.spec.ts`.

The voice crate has its own tests against the real models when
`SHEPHERD_VOICE_MODELS` points at a directory (missing models are downloaded
into it, about 520 MB):

```sh
SHEPHERD_VOICE_MODELS=/tmp/voice-models cargo test -p shepherd-voice
```

`scripts/build.sh --target aarch64-unknown-linux-gnu` cross-compiles (with
`gcc-aarch64-linux-gnu` and `g++-aarch64-linux-gnu` installed). The binaries
link glibc statically (`crt-static`), which is what lets the server carry the
ONNX Runtime used for voice and still be a single portable file.

### Pictures in the README

`node scripts/screenshots.mjs` takes them again, from the real UI on a
throwaway server filled with a made-up day of work. Run it after a change to
how the UI looks, and look at every picture before you commit it.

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

## Continuous integration and releases

Every push and pull request runs formatting, clippy, the TypeScript checks,
shellcheck, all Rust tests, the voice model tests and the end-to-end tests,
then builds the static binaries for x86_64 and aarch64 and tests the
installer against them: binaries only, the personal user service, updating,
taking over a Code Orchestrator install, and the system-wide service.

To release, bump `version` in `Cargo.toml`, move the `Unreleased` notes in
[CHANGELOG.md](CHANGELOG.md) under the new version, and push a tag:

```sh
git tag v0.3.0 && git push origin v0.3.0
```

The same pipeline then publishes the binaries, `install.sh`, `release.json`
(the version and its notes, which running servers read) and `SHA256SUMS` as
a GitHub release.

## License

By contributing you agree that your contributions are licensed under the
[MIT License](LICENSE).
