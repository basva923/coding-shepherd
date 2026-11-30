// The shell: no header anywhere, context in the two side panels, which
// collapse to rails and become overlays on small screens.
import { expect, test } from '@playwright/test';
import { makeRepo, openSession, startSession, waitForState } from '../support';

test.describe('layout', () => {
  let sessionId = '';
  test.beforeAll(async ({ request }) => {
    const session = await startSession(request, { cwd: makeRepo('layout'), prompt: 'find the zebra crossing', title: 'Layout session' });
    sessionId = session.id;
    await waitForState(request, sessionId, 'idle');
  });

  test('the conversation uses the full height: there is no header', async ({ page }) => {
    await openSession(page, sessionId);
    await expect(page.locator('main header, main [role=banner]')).toHaveCount(0);
    const trace = await page.locator('.trace').boundingBox();
    const composer = await page.locator('.composer-wrap').boundingBox();
    const viewport = page.viewportSize()!;
    expect(trace!.y).toBeLessThanOrEqual(1);
    expect(Math.round(composer!.y + composer!.height)).toBe(viewport.height);
    // Title, state and settings are in the panel on the right.
    const panel = page.getByRole('complementary', { name: 'Session' });
    await expect(panel.getByRole('heading', { name: 'Layout session' })).toBeVisible();
    await expect(panel.getByText('Idle')).toBeVisible();
    await expect(panel.getByText('This server')).toBeVisible();
  });

  test('the navigation collapses to a rail and remembers it', async ({ page }) => {
    await openSession(page, sessionId);
    const nav = page.getByRole('complementary', { name: 'Navigation' });
    expect((await nav.boundingBox())!.width).toBeGreaterThan(250);
    await page.getByRole('button', { name: 'Collapse the navigation' }).click();
    expect((await nav.boundingBox())!.width).toBeLessThan(80);
    await page.reload();
    await expect(page.getByRole('button', { name: 'Show the navigation' })).toBeVisible();
    // The rail still reaches everything.
    await nav.getByRole('link', { name: 'Workers' }).click();
    await expect(page.getByRole('heading', { name: 'Workers' })).toBeVisible();
    await page.getByRole('button', { name: 'Show the navigation' }).click();
    await expect(nav.getByText('Coding Shepherd')).toBeVisible();
  });

  test('the session panel collapses to a rail that still switches views', async ({ page }) => {
    await openSession(page, sessionId);
    const panel = page.getByRole('complementary', { name: 'Session' });
    await page.getByRole('button', { name: 'Hide the session panel' }).click();
    expect((await panel.boundingBox())!.width).toBeLessThan(70);
    await panel.getByRole('button', { name: 'Files' }).click();
    await expect(page).toHaveURL(/\/files$/);
    await expect(page.getByText('Pick a file')).toBeVisible();
    await panel.getByRole('button', { name: 'Chat' }).click();
    await expect(page.locator('.composer')).toBeVisible();
    await page.getByRole('button', { name: 'Show the session panel' }).click();
    await expect(panel.getByRole('heading', { name: 'Layout session' })).toBeVisible();
  });

  test('on a small screen the panels are overlays', async ({ page }) => {
    await page.setViewportSize({ width: 420, height: 800 });
    await openSession(page, sessionId);
    const nav = page.getByRole('complementary', { name: 'Navigation' });
    await expect(nav).not.toBeInViewport();
    await expect(page.locator('.composer')).toBeInViewport();
    await page.getByRole('button', { name: 'Navigation', exact: true }).click();
    await expect(nav.getByText('Coding Shepherd')).toBeInViewport();
    await nav.getByRole('link', { name: 'Settings' }).click();
    await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();
    await expect(nav).not.toBeInViewport();
    // The session panel opens the same way.
    await openSession(page, sessionId);
    await page.getByRole('button', { name: 'Session', exact: true }).click();
    await expect(page.getByRole('heading', { name: 'Layout session' })).toBeInViewport();
  });

  test('search finds a session by what was said in it', async ({ page }) => {
    await page.goto('/#/workers');
    await page.getByRole('searchbox', { name: 'Search all transcripts' }).fill('zebra');
    const hit = page.getByRole('complementary', { name: 'Navigation' }).getByRole('link', { name: /Layout session/ }).first();
    await expect(hit.locator('mark')).toHaveText('zebra');
    await hit.click();
    await expect(page).toHaveURL(new RegExp(sessionId));
    await expect(page.locator('.bubble').first()).toContainText('find the zebra crossing');
    // Picking a result clears the search.
    await expect(page.getByRole('searchbox', { name: 'Search all transcripts' })).toHaveValue('');
  });
});
