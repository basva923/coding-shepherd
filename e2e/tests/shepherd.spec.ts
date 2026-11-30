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
    // (Earlier conversations may be in the archive; one is open.)
    expect(sessions.filter((s: any) => s.kind === 'orchestrator' && !s.archived_at)).toHaveLength(1);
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

  test('what it passes on from a spoken message is marked as spoken', async ({ page, request }) => {
    const sessions = (await api(request, 'get', '/api/sessions')).sessions;
    const shepherd = sessions.find((s: any) => s.kind === 'orchestrator' && !s.archived_at);
    // Said aloud (a live voice conversation sends what it heard this way).
    await api(request, 'post', `/api/sessions/${shepherd.id}/messages`, { text: `in ${project} start: read the flock its rights`, source: 'voice' });
    await page.goto('/');
    await expect(page.locator('.bubble').filter({ hasText: 'read the flock its rights' })).toContainText('spoken');
    const panel = page.getByRole('complementary', { name: 'Session' });
    await panel.locator('.flock').getByRole('link', { name: /read the flock its rights/ }).click();
    // The session is named after the request, not after the mark...
    await expect(panel.getByRole('heading', { name: 'read the flock its rights', exact: true })).toBeVisible();
    // ...and is told that the request was spoken: it went through speech
    // recognition, and the answer will be told rather than shown.
    await expect(page.locator('.bubble').first()).toHaveText(/^\[voice\] read the flock its rights/);
    await expect(page.locator('.bubble').first()).toContainText('from Shepherd');
    // Its instructions say what to make of a spoken message, mishearings included.
    await expect(page.locator('.msg-assistant').filter({ hasText: 'You said: [voice] read the flock its rights' }).first()).toBeVisible();

    // What is typed next is passed on as it is.
    await page.goBack();
    await send(page, 'tell read the flock its rights: now in writing');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Delivered to "read the flock its rights"' })).toBeVisible();
    await panel.locator('.flock').getByRole('link', { name: /read the flock its rights/ }).click();
    await expect(page.locator('.bubble').filter({ hasText: 'now in writing' })).toHaveText(/^now in writing/);
  });

  test('there is one Shepherd: a fresh conversation archives the one that was open', async ({ page, request }) => {
    await page.goto('/');
    await expect(page).toHaveURL(/#\/s\/ses_/);
    const first = page.url();
    const open = async () => (await api(request, 'get', '/api/sessions')).sessions.filter((s: any) => s.kind === 'orchestrator' && !s.archived_at);
    const [before] = await open();
    // Asking for Shepherd again, from anywhere, gives the conversation that is open.
    expect((await api(request, 'post', '/api/sessions', { kind: 'orchestrator' })).id).toBe(before.id);
    expect(await open()).toHaveLength(1);

    await page.getByRole('button', { name: /^New Shepherd conversation/ }).click();
    await expect(page).not.toHaveURL(first);
    await expect(page.getByText('Talk to Shepherd')).toBeVisible();
    const [fresh, ...others] = await open();
    expect(others).toHaveLength(0);
    expect(fresh.id).not.toBe(before.id);
    // Its instructions are assembled when it starts; they are not stored with every conversation.
    expect('system_prompt' in fresh.spec).toBeFalsy();
    // The sessions the earlier conversation followed report to this one now.
    const panel = page.getByRole('complementary', { name: 'Session' });
    await expect(panel.locator('.flock').getByRole('link', { name: /write a file for the flock/ })).toBeVisible();

    // The earlier conversation is in the archive; restoring it makes it the Shepherd again.
    const nav = page.getByRole('complementary', { name: 'Navigation' });
    const archive = nav.getByRole('button', { name: /^Archived/ });
    if ((await archive.getAttribute('aria-expanded')) !== 'true') await archive.click();
    await expect(nav.locator('.nav-item-archived').filter({ hasText: 'Shepherd' }).first()).toBeVisible();
    await api(request, 'patch', `/api/sessions/${before.id}`, { archived: false });
    const [restored, ...rest] = await open();
    expect(rest).toHaveLength(0);
    expect(restored.id).toBe(before.id);
    // The navigation follows: one Shepherd, and it is the restored one.
    await nav.getByRole('button', { name: /^Shepherd/ }).click();
    await expect(page).toHaveURL(first);
  });
});
