// Updating a worker's agents from the Workers page: the agent's own CLI does
// it (here the scripted stand-in, e2e/fake-claude.mjs), the page follows it,
// and open sessions go on with the new version without losing a turn.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { FAKE_CLAUDE, TMP } from '../playwright.config';
import { api, joinWorker, makeRepo, openSession, projectFor, send, startSession, stopWorkers, waitForState, workerDir } from '../support';

test.describe('updating agents', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(90_000);
  test.afterAll(async ({ request }) => {
    // Other tests look at which workers are offline: leave none behind.
    if (worker) await api(request, 'delete', `/api/workers/${worker}`);
    stopWorkers();
  });

  const claudeDir = path.join(TMP, `claude-agents-${Date.now().toString(36)}`);
  const put = (name: string, text: string) => fs.writeFileSync(path.join(claudeDir, name), text);
  let worker = '';
  let session = '';

  test.beforeAll(async ({ request }) => {
    fs.mkdirSync(claudeDir, { recursive: true });
    put('version', '2.0.0');
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'agents box' });
    worker = joinWorker(workerDir('agents'), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!], { CLAUDE_CLI_PATH: FAKE_CLAUDE, CLAUDE_CONFIG_DIR: claudeDir }).id;
    await expect
      .poll(async () => (await api(request, 'get', '/api/workers')).workers.find((w: any) => w.id === worker)?.online)
      .toBe(true);
    const project = await projectFor(request, makeRepo('agents'), worker);
    session = (await startSession(request, { backend: 'claude', project_id: project.id, prompt: 'show version' })).id;
    await waitForState(request, session, 'idle');
  });

  test('an agent is updated, and the turn in progress is not cut off', async ({ page, request }) => {
    put('latest', '2.1.0');
    // The session is busy while the update happens.
    await openSession(page, session);
    await expect(page.getByRole('main').getByText('Running 2.0.0.')).toBeVisible();
    await send(page, 'slow work');
    await waitForState(request, session, 'running');

    await page.goto('/#/workers');
    const card = page.getByRole('article', { name: 'agents box' });
    const agent = card.locator('.agent').filter({ hasText: 'Claude Code' });
    await expect(agent).toContainText('2.0.0');
    await agent.getByRole('button', { name: 'Update' }).click();
    const updating = agent.getByRole('button', { name: 'Updating…' });
    await expect(updating).toBeDisabled();
    // It is the worker that is updating: another look at the page shows it too, and a second update is refused.
    await page.reload();
    await expect(updating).toBeDisabled();
    const again = await request.post(`/api/workers/${worker}/update-agent`, { headers: { origin: new URL(page.url()).origin }, data: { backend: 'claude' } });
    expect([again.status(), await again.text()]).toEqual([503, expect.stringContaining('already being updated')]);

    await expect(page.getByRole('status').filter({ hasText: 'agents box: Claude Code is updated from 2.0.0 to 2.1.0.' })).toBeVisible();
    await expect(agent).toContainText('2.1.0');
    await expect(agent.getByRole('button', { name: 'Update' })).toBeEnabled();

    // The turn that was in progress ends as it would have, and the next one runs the new version.
    await openSession(page, session);
    await expect(page.getByRole('main').getByText('Claude heard: slow work')).toBeVisible({ timeout: 20_000 });
    await waitForState(request, session, 'idle');
    await send(page, 'show version');
    await expect(page.getByRole('main').getByText('Running 2.1.0.')).toBeVisible();
    await expect(page.getByText('continuing with a fresh agent session')).toHaveCount(0);
  });

  test('an agent that is up to date, or cannot be updated, says so', async ({ page }) => {
    await page.goto('/#/workers');
    const agent = page.getByRole('article', { name: 'agents box' }).locator('.agent').filter({ hasText: 'Claude Code' });
    await agent.getByRole('button', { name: 'Update' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'Claude Code stays at 2.1.0.' })).toContainText('Claude Code is up to date (2.1.0)');
    await expect(agent.getByRole('button', { name: 'Update' })).toBeEnabled();

    put('update-error', 'Insufficient permissions to install update');
    await agent.getByRole('button', { name: 'Update' }).click();
    await expect(page.getByText('agents box: Claude Code could not be updated:')).toContainText('Insufficient permissions to install update');
    await expect(agent).toContainText('2.1.0');
    await expect(agent.getByRole('button', { name: 'Update' })).toBeEnabled();
  });

  test('only agents that are installed and have an updater are offered', async ({ page, request }) => {
    await page.goto('/#/workers');
    const card = page.getByRole('article', { name: 'agents box' });
    for (const other of ['Test agent', 'GitHub Copilot']) {
      await expect(card.locator('.agent').filter({ hasText: other })).toBeVisible();
      await expect(card.locator('.agent').filter({ hasText: other }).getByRole('button', { name: 'Update' })).toHaveCount(0);
    }
    const origin = new URL(page.url()).origin;
    for (const backend of ['mock', 'copilot', '/bin/sh']) {
      const response = await request.post(`/api/workers/${worker}/update-agent`, { headers: { origin }, data: { backend } });
      expect([backend, response.status()]).toEqual([backend, 503]);
    }
    // Updates are in the security log.
    const { entries } = await api<{ entries: { action: string; detail: string }[] }>(request, 'get', '/api/audit');
    expect(entries.some((e) => e.action === 'agent.update_started' && e.detail === `claude on ${worker}`)).toBe(true);
  });
});
