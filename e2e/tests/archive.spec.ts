// Archiving finished sessions keeps the navigation, the board and
// Shepherd's lists short: one click (or `e`) per session, one for all that
// are done, undo from the notice, and Shepherd can do it when asked.
import { expect, test, type Page } from '@playwright/test';
import { api, composer, makeRepo, markRead, navigation, openSession, startSession, waitForState } from '../support';

const nav = (page: Page) => navigation(page);
const archivedAt = async (request: import('@playwright/test').APIRequestContext, id: string) =>
  (await api(request, 'get', `/api/sessions/${id}/events?limit=1`)).session.archived_at;

test.describe('archive', () => {
  test.describe.configure({ mode: 'serial' });

  test('a finished session is archived from the navigation, and the archive can be undone', async ({ page, request }) => {
    const repo = makeRepo('archive-nav');
    const done = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Finished work' });
    await waitForState(request, done.id, 'idle');

    await page.goto('/');
    const row = nav(page).locator('.nav-row').filter({ hasText: 'Finished work' });
    await row.hover();
    await row.getByRole('button', { name: 'Archive “Finished work”' }).click();
    await expect(page.locator('.snackbar')).toContainText('“Finished work” archived');
    await expect(nav(page).getByRole('link', { name: /Finished work/ })).toHaveCount(0);
    expect(await archivedAt(request, done.id)).toBeTruthy();

    await page.locator('.snackbar').getByRole('button', { name: 'Undo' }).click();
    await expect(nav(page).getByRole('link', { name: /Finished work/ })).toBeVisible();
    expect(await archivedAt(request, done.id)).toBeNull();
    await api(request, 'delete', `/api/sessions/${done.id}`);
  });

  test('every finished session that was read goes at once; busy and unread ones stay', async ({ page, request }) => {
    const repo = makeRepo('archive-all');
    const first = await startSession(request, { cwd: repo, prompt: 'one', title: 'Done one' });
    const second = await startSession(request, { cwd: repo, prompt: 'two', title: 'Done two' });
    const unread = await startSession(request, { cwd: repo, prompt: 'three', title: 'Done but not read' });
    const asking = await startSession(request, { cwd: repo, prompt: 'ask me a question', title: 'Still asking' });
    await waitForState(request, first.id, 'idle');
    await waitForState(request, second.id, 'idle');
    await waitForState(request, unread.id, 'idle');
    await waitForState(request, asking.id, 'waiting');
    await markRead(request, [first.id, second.id]);

    await page.goto('/#/board');
    await page.getByRole('button', { name: /^Archive done/ }).click();
    await expect(page.locator('.snackbar')).toContainText('sessions archived');
    await expect(page.getByRole('article', { name: 'Done one' })).toHaveCount(0);
    await expect(page.getByRole('article', { name: 'Done two' })).toHaveCount(0);
    // A session that waits for an answer is not done.
    await expect(page.getByRole('article', { name: 'Still asking' })).toBeVisible();
    await expect(page.getByRole('article', { name: 'Still asking' }).getByRole('button', { name: /^Archive/ })).toHaveCount(0);
    expect(await archivedAt(request, asking.id)).toBeNull();
    // Nor is one that nobody looked at: sweeping would hide it unseen. It has its own button.
    await expect(page.getByRole('article', { name: 'Done but not read' })).toBeVisible();
    expect(await archivedAt(request, unread.id)).toBeNull();

    // The navigation offers the same for its "Done" group.
    await page.locator('.snackbar').getByRole('button', { name: 'Undo' }).click();
    await expect(nav(page).locator('.nav-label').filter({ hasText: 'Done' })).toBeVisible();
    await nav(page).getByRole('button', { name: 'Archive all' }).click();
    await expect(nav(page).getByRole('link', { name: /Done one/ })).toHaveCount(0);
    await expect(nav(page).getByRole('link', { name: /Still asking/ })).toBeVisible();
    await expect(nav(page).getByRole('link', { name: /Done but not read/ })).toBeVisible();
    for (const id of [first.id, second.id, unread.id, asking.id]) await api(request, 'delete', `/api/sessions/${id}`);
  });

  test('`e` archives the open session and moves on', async ({ page, request }) => {
    const repo = makeRepo('archive-key');
    const older = await startSession(request, { cwd: repo, prompt: 'older', title: 'Key older' });
    await waitForState(request, older.id, 'idle');
    const newer = await startSession(request, { cwd: repo, prompt: 'newer', title: 'Key newer' });
    await waitForState(request, newer.id, 'idle');

    await openSession(page, newer.id);
    await composer(page).blur();
    await page.keyboard.press('e');
    await expect(page).not.toHaveURL(new RegExp(newer.id));
    expect(await archivedAt(request, newer.id)).toBeTruthy();
    await expect(page.getByRole('dialog')).toHaveCount(0);
    for (const id of [older.id, newer.id]) await api(request, 'delete', `/api/sessions/${id}`);
  });

  test('years of archived sessions are listed a hundred at a time', async ({ page, request }) => {
    const one = await startSession(request, { cwd: makeRepo('archive-many'), prompt: 'hello', title: 'Kept for later' });
    await waitForState(request, one.id, 'idle');
    // More than a test can make: the page is told of copies of it.
    await page.route('**/api/bootstrap', async (route) => {
      const response = await route.fetch();
      const boot = await response.json();
      const session = boot.sessions.find((s: { id: string }) => s.id === one.id);
      const copies = Array.from({ length: 230 }, (_, i) => ({ ...session, id: `ses_${String(i).padStart(20, 'z')}`, title: `Old work ${i}`, archived_at: 1000 + i, updated_at: 1000 + i }));
      await route.fulfill({ response, json: { ...boot, sessions: [session, ...copies] } });
    });
    await page.goto('/');
    await nav(page).getByRole('button', { name: /^Archived/ }).click();
    const old = nav(page).getByRole('link', { name: /Old work/ });
    await expect(old).toHaveCount(100);
    // The most recent first.
    await expect(old.first()).toContainText('Old work 229');
    const more = nav(page).getByRole('button', { name: /^Show more/ });
    await expect(more).toContainText('130');
    await more.click();
    await expect(old).toHaveCount(200);
    await more.click();
    await expect(old).toHaveCount(230);
    await expect(more).toHaveCount(0);
    await api(request, 'delete', `/api/sessions/${one.id}`);
  });

  test('Shepherd archives what you are done with', async ({ request }) => {
    const repo = makeRepo('archive-shepherd');
    const done = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Shepherd tidies this' });
    await waitForState(request, done.id, 'idle');
    const shepherd = await startSession(request, { kind: 'orchestrator', fresh: true, prompt: 'archive Shepherd tidies this', title: 'Tidy' });
    await waitForState(request, shepherd.id, 'idle');
    await expect.poll(() => archivedAt(request, done.id)).toBeTruthy();
    const trace = await api(request, 'get', `/api/sessions/${shepherd.id}/events?limit=50`);
    expect(JSON.stringify(trace.events)).toContain('Archived 1 session.');
    for (const id of [done.id, shepherd.id]) await api(request, 'delete', `/api/sessions/${id}`);
  });
});
