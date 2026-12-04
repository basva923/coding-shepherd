// The size of a model's context window, where the model offers more than one
// (the mock agent's `mock-2` does: 128k or 1M tokens; `mock-1` has one): it is
// chosen wherever a model is, and the session runs with it.
import { expect, test } from '@playwright/test';
import { api, makeRepo, navigation, notice, openSession, projectFor, replies, restoreSettings, send, sessionPanel, settingsNow, startSession, waitForState } from '../support';

const spec = async (request: import('@playwright/test').APIRequestContext, id: string) => (await api(request, 'get', `/api/sessions/${id}/events?limit=1`)).session.spec;

test.describe('context window', () => {
  let repo = '';
  test.beforeAll(async ({ request }) => {
    repo = makeRepo('context');
    // The project a new session is offered.
    await waitForState(request, (await startSession(request, { cwd: repo, prompt: 'hello', title: 'Context seed' })).id, 'idle');
  });

  test('the new-session dialog offers it for a model that has a choice', async ({ page }) => {
    await page.goto('/#/workers');
    await page.getByRole('button', { name: 'New session' }).click();
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await expect(dialog.getByLabel('Model')).toHaveValue('mock-1');
    // One window: nothing to choose, no room taken.
    await expect(dialog.getByLabel('Context window')).toHaveCount(0);
    await dialog.getByLabel('Model').selectOption('mock-2');
    await expect(dialog.getByLabel('Context window').locator('option')).toHaveText(['128k tokens', '1M tokens']);
    await expect(dialog.getByLabel('Context window')).toHaveValue('default');
    await dialog.getByLabel('Context window').selectOption({ label: '1M tokens' });
    await dialog.getByLabel('What should the agent do?').fill('read everything');
    await dialog.getByRole('button', { name: 'Start' }).click();
    await expect(replies(page)).toContainText('Done. You said: read everything');
    const panel = sessionPanel(page);
    await expect(panel.getByLabel('Context window')).toHaveValue('long_context');
    // The agent runs with it: the meter says so.
    await expect(panel.getByText(/Context [\d.]+k of 1\.00M tokens/)).toBeVisible();
  });

  test('the panel and /window change it while the session runs, and a model without it drops it', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Context panel', model: 'mock-2' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    const panel = sessionPanel(page);
    await expect(panel.getByText('Context 4.2k of 128k tokens')).toBeVisible();
    await panel.getByLabel('Context window').selectOption('long_context');
    await expect.poll(async () => (await spec(request, session.id)).context_tier).toBe('long_context');
    await send(page, 'and now');
    await expect(panel.getByText(/of 1\.00M tokens/)).toBeVisible();

    await send(page, '/window 128k');
    await expect(panel.getByLabel('Context window')).toHaveValue('default');
    await send(page, '/window enormous');
    await expect(notice(page, 'Context windows: default (128k tokens), long_context (1M tokens)')).toBeVisible();
    await send(page, '/window long_context');
    await expect(panel.getByLabel('Context window')).toHaveValue('long_context');

    // mock-1 has no such window: switching to it must not fail on it.
    await panel.getByLabel('Model').selectOption('mock-1');
    await expect.poll(async () => (await spec(request, session.id)).context_tier).toBeUndefined();
    await expect(panel.getByLabel('Context window')).toHaveCount(0);
    await expect(page.getByText('could not switch model')).toHaveCount(0);
  });

  test.describe('as a default', () => {
    let before: Record<string, unknown> = {};
    test.beforeEach(async ({ request }) => {
      before = await settingsNow(request);
    });
    test.afterEach(({ request }) => restoreSettings(request, before));

    test('it is set in the settings and used where the model offers it', async ({ page, request }) => {
      await page.goto('/#/settings');
      const models = page.getByRole('region', { name: 'Models' });
      // With no model chosen, the windows any model has, by name.
      await expect(models.getByLabel('Coding sessions: context window').locator('option')).toHaveText([
        "The model's default context window",
        'Standard context window',
        'Long context context window',
      ]);
      await models.getByLabel('Coding sessions: model').selectOption('mock-2');
      await models.getByLabel('Coding sessions: context window').selectOption('long_context');
      await models.getByRole('button', { name: 'Save' }).click();
      await expect(notice(page, 'Saved.')).toBeVisible();

      await page.keyboard.press('n');
      const dialog = page.getByRole('dialog', { name: 'New session' });
      await expect(dialog.getByLabel('Context window')).toHaveValue('long_context');
      await dialog.getByRole('button', { name: 'Cancel' }).click();
      // A session started without a choice gets it; one on a model without it does not.
      expect((await spec(request, (await startSession(request, { cwd: repo, title: 'Default window' })).id)).context_tier).toBe('long_context');
      expect((await spec(request, (await startSession(request, { cwd: repo, title: 'One window', model: 'mock-1' })).id)).context_tier).toBeUndefined();
    });
  });

  test('Shepherd starts a session with the window it was asked for', async ({ page, request }) => {
    const project = (await projectFor(request, repo)).name;
    await page.goto('/');
    await navigation(page).getByRole('button', { name: /^Shepherd/ }).click();
    await expect(sessionPanel(page).getByRole('heading', { name: 'Shepherd' })).toBeVisible();
    await send(page, `in ${project} model mock-2 context long_context start: look at all of it`);
    await expect(page.locator('.tool-label').filter({ hasText: 'Started a session' }).last()).toBeVisible();
    await sessionPanel(page).locator('.flock').getByRole('link', { name: /look at all of it/ }).click();
    await expect(sessionPanel(page).getByLabel('Context window')).toHaveValue('long_context');
    // A window the model does not have is refused, with what it does have.
    await navigation(page).getByRole('button', { name: /^Shepherd/ }).click();
    await expect(sessionPanel(page).getByRole('heading', { name: 'Shepherd' })).toBeVisible();
    await send(page, `in ${project} model mock-1 context long_context start: too much`);
    await expect(replies(page).filter({ hasText: 'the model mock-1 has one context window only, not "long_context"' })).toBeVisible();
  });
});
