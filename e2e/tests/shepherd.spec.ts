// Shepherd, the orchestrator: one conversation that starts, follows and
// reports on coding sessions.
import { expect, test } from '@playwright/test';
import { api, makeRepo, projectFor, send } from '../support';

test.describe('Shepherd', () => {
  test.describe.configure({ mode: 'serial' });
  // The project Shepherd is asked to work in, by name.
  let project = '';
  test.beforeAll(async ({ request }) => {
    project = (await projectFor(request, makeRepo('flock'))).name;
  });

  test('the navigation opens the Shepherd conversation, creating it once', async ({ page, request }) => {
    await page.goto('/');
    const nav = page.getByRole('complementary', { name: 'Navigation' });
    await nav.getByRole('button', { name: /^Shepherd/ }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    const panel = page.getByRole('complementary', { name: 'Session' });
    await expect(panel.getByRole('heading', { name: 'Shepherd' })).toBeVisible();
    await expect(page.getByText('Talk to Shepherd')).toBeVisible();
    await expect(page.getByPlaceholder('Tell Shepherd what you want done…')).toBeVisible();
    // It has no files of its own: only the conversation.
    await expect(panel.getByRole('tab', { name: 'Files' })).toHaveCount(0);
    await expect(panel.getByText('The sessions Shepherd starts or follows appear here.')).toBeVisible();

    // Opening it again does not start another conversation.
    const url = page.url();
    await page.goto('/#/workers');
    await nav.getByRole('button', { name: /^Shepherd/ }).click();
    await expect(page).toHaveURL(url);
    const sessions = (await api(request, 'get', '/api/sessions')).sessions;
    expect(sessions.filter((s: any) => s.kind === 'orchestrator')).toHaveLength(1);
    // The start page leads there too.
    await page.goto('/');
    await expect(page).toHaveURL(url);
  });

  test('it uses its tools to look at the workers', async ({ page }) => {
    await page.goto('/');
    await send(page, 'list workers');
    await expect(page.locator('.tool-label').filter({ hasText: 'Checked the workers' })).toBeVisible();
    await expect(page.locator('.msg-assistant').filter({ hasText: 'This server' })).toBeVisible();
  });

  test('it starts a session, shows it in its flock and reports when it is done', async ({ page }) => {
    await page.goto('/');
    await send(page, `in ${project} start: write a file for the flock`);
    await expect(page.locator('.tool-label').filter({ hasText: 'Started a session' })).toBeVisible();
    const panel = page.getByRole('complementary', { name: 'Session' });
    const child = panel.locator('.flock').getByRole('link', { name: /write a file for the flock/ });
    await expect(child).toBeVisible();
    await expect(panel.getByRole('heading', { name: /Flock · 1/ })).toBeVisible();

    // The automatic update arrives when the session settles, and Shepherd reports it.
    await expect(page.locator('.note').filter({ hasText: 'Session update' })).toBeVisible({ timeout: 20_000 });
    await expect(page.locator('.msg-assistant').filter({ hasText: /^Update:.*write a file for the flock/ })).toBeVisible();
    await page.locator('.note').filter({ hasText: 'Session update' }).getByRole('button').click();
    // The update says how the session ended, so Shepherd need not go and read it.
    await expect(page.locator('.note pre')).toContainText('finished. It said: "Done. You said: write a file for the flock"');

    // The tool call links to the session; the session links back.
    await child.click();
    const childPanel = page.getByRole('complementary', { name: 'Session' });
    await expect(childPanel.getByRole('heading', { name: 'write a file for the flock' })).toBeVisible();
    await expect(page.locator('.bubble').first()).toContainText('from Shepherd');
    await expect(childPanel.getByRole('heading', { name: 'Managed by' })).toBeVisible();
    await childPanel.locator('.flock').getByRole('link', { name: 'Shepherd' }).click();
    await expect(page.getByPlaceholder('Tell Shepherd what you want done…')).toBeVisible();
  });

  test('it can message and stop the sessions it manages', async ({ page }) => {
    await page.goto('/');
    await send(page, 'tell write a file for the flock: now do something slow');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Delivered to "write a file for the flock"' })).toBeVisible();
    const child = page.getByRole('complementary', { name: 'Session' }).locator('.flock').getByRole('link', { name: /write a file for the flock/ });
    await expect(child.locator('.dot-running')).toBeVisible();
    await send(page, 'stop write a file for the flock');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Stop requested' })).toBeVisible();
    await expect(child.locator('.dot-idle')).toBeVisible({ timeout: 15_000 });
  });

  test('it starts a session with the model and reasoning that were asked for', async ({ page }) => {
    await page.goto('/');
    await send(page, `in ${project} model mock-2 effort high start: think it through`);
    await expect(page.locator('.tool-label').filter({ hasText: 'Started a session' }).last()).toBeVisible();
    await page.getByRole('complementary', { name: 'Session' }).locator('.flock').getByRole('link', { name: /think it through/ }).click();
    const child = page.getByRole('complementary', { name: 'Session' });
    await expect(child.getByRole('heading', { name: 'think it through' })).toBeVisible();
    await expect(child.getByLabel('Model')).toHaveValue('mock-2');
    await expect(child.getByLabel('Reasoning effort')).toHaveValue('high');
    // What the session was told is what was asked, nothing added.
    await expect(page.locator('.bubble').first()).toHaveText(/^think it through/);
  });

  test('a fresh conversation can be started next to it', async ({ page, request }) => {
    await page.goto('/');
    const first = page.url();
    await page.getByRole('button', { name: 'New Shepherd conversation' }).click();
    await expect(page).not.toHaveURL(first);
    await expect(page.getByText('Talk to Shepherd')).toBeVisible();
    const sessions = (await api(request, 'get', '/api/sessions')).sessions;
    expect(sessions.filter((s: any) => s.kind === 'orchestrator')).toHaveLength(2);
    // Its instructions are assembled when it starts; they are not stored with every conversation.
    expect(sessions.every((s: any) => !('system_prompt' in s.spec))).toBeTruthy();
  });
});
