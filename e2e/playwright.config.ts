// End-to-end tests of the web UI against a real server with the scripted
// mock agent: no AI credits are spent and nothing outside e2e/.tmp is
// touched. Run them with scripts/e2e.sh (or `npm test` here once the
// binaries are built).
//
//   SHEPHERD_BIN_DIR        where shepherd and shepherd-worker are   [../target/debug]
//   SHEPHERD_E2E_PORT       port for the throwaway server            [7791]
//   SHEPHERD_E2E_CHANNEL    browser channel, e.g. "chrome" to use the installed Chrome
//   SHEPHERD_VOICE_MODELS   directory with the speech models; enables the voice tests

import { defineConfig } from '@playwright/test';
import path from 'node:path';

export const ROOT = import.meta.dirname;
export const TMP = path.join(ROOT, '.tmp');
export const BIN_DIR = path.resolve(ROOT, process.env.SHEPHERD_BIN_DIR ?? '../target/debug');
export const PORT = Number(process.env.SHEPHERD_E2E_PORT ?? 7791);
export const FEED_PORT = PORT + 1;
export const BASE_URL = `http://localhost:${PORT}`;
export const STATE_FILE = path.join(TMP, 'state.json');
export const DATA_DIR = path.join(TMP, 'data');
/** A scripted stand-in for the Claude Code CLI and the directory it keeps conversations in. */
export const FAKE_CLAUDE = path.join(ROOT, 'fake-claude.mjs');
export const CLAUDE_DIR = path.join(TMP, 'claude');
/** Speech models for the voice tests; without them those tests are skipped. */
const VOICE_MODELS = process.env.SHEPHERD_VOICE_MODELS ? path.resolve(process.env.SHEPHERD_VOICE_MODELS) : '';

export default defineConfig({
  testDir: 'tests',
  // One server and one account are shared, so tests run one after another.
  workers: 1,
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  timeout: 45_000,
  expect: { timeout: 10_000 },
  reporter: process.env.CI ? [['list'], ['html', { open: 'never' }]] : [['list']],
  globalSetup: './global-setup.ts',
  use: {
    baseURL: BASE_URL,
    storageState: STATE_FILE,
    channel: process.env.SHEPHERD_E2E_CHANNEL || undefined,
    viewport: { width: 1440, height: 900 },
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  webServer: [
    {
      // A fresh data directory every run. The real Copilot CLI is kept out,
      // and Claude Code is a scripted stand-in: nothing spends credits. The
      // owner's default agent is the scripted mock (see global-setup.ts).
      // Terminals get a shell that reads no profile and keeps no history.
      command: `rm -rf "${TMP}" && mkdir -p "${DATA_DIR}" && ${VOICE_MODELS ? `ln -s "${VOICE_MODELS}" "${DATA_DIR}/voice" && ` : ''}exec "${BIN_DIR}/shepherd" --mock --listen 127.0.0.1:${PORT} --public-url ${BASE_URL} --data-dir "${DATA_DIR}"`,
      url: `${BASE_URL}/api/auth/state`,
      reuseExistingServer: false,
      stdout: 'pipe',
      env: { SHELL: '/bin/sh', COPILOT_CLI_PATH: '/nonexistent/copilot', CLAUDE_CLI_PATH: FAKE_CLAUDE, CLAUDE_CONFIG_DIR: CLAUDE_DIR, SHEPHERD_UPDATE_URL: `http://localhost:${FEED_PORT}`, SHEPHERD_LOG: 'warn' },
    },
    {
      // A release feed announcing a newer version, for the update tests.
      command: `node feed.mjs ${FEED_PORT}`,
      url: `http://localhost:${FEED_PORT}/release.json`,
      reuseExistingServer: false,
    },
  ],
});
