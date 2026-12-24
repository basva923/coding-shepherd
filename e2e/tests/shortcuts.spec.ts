// The keyboard: shortcuts, their overview, and the command palette.
import { expect, test } from '@playwright/test';
import { composer, makeRepo, navigation, openSession, said, sessionPanel, startSession, waitForState } from '../support';

test.describe('keyboard', () => {
  let first = '';
  let second = '';
  test.beforeAll(async ({ request }) => {
    const repo = makeRepo('keyboard');
    first = (await startSession(request, { cwd: repo, prompt: 'hello', title: 'Keyboard alpha' })).id;
    await waitForState(request, first, 'idle');
    second = (await startSession(request, { cwd: repo, prompt: 'hello', title: 'Keyboard beta' })).id;
    await waitForState(request, second, 'idle');
  });

  /** Take the focus out of the message box, as a click on the page does. */
  const leaveBox = async (page: import('@playwright/test').Page) => {
    await composer(page).press('Escape');
    await expect(composer(page)).not.toBeFocused();
  };

  test('? lists the shortcuts', async ({ page }) => {
    await page.goto('/#/board');
    await expect(page.getByRole('heading', { name: 'Board' })).toBeVisible();
    await page.keyboard.press('?');
    const help = page.getByRole('dialog', { name: 'Keyboard shortcuts' });
    for (const group of ['Anywhere', 'Go to', 'In a session', 'Message box']) await expect(help.getByRole('heading', { name: group })).toBeVisible();
    await expect(help.getByText('Go to a session, or do something')).toBeVisible();
    await expect(help.getByText('Queue for after the current turn')).toBeVisible();
    // While a dialog is open, keys belong to it.
    await page.keyboard.press('n');
    await expect(page.getByRole('dialog', { name: 'New session' })).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(help).toHaveCount(0);
  });

  test('g goes to pages, the number keys to the views of a session', async ({ page }) => {
    await openSession(page, first);
    await leaveBox(page);
    await page.keyboard.press('2');
    await expect(page).toHaveURL(/\/files$/);
    await page.keyboard.press('3');
    await expect(page).toHaveURL(/\/changes$/);
    await page.keyboard.press('1');
    await expect(page.locator('.composer')).toBeVisible();
    await leaveBox(page);
    await page.keyboard.press('g');
    await page.keyboard.press('w');
    await expect(page.getByRole('heading', { name: 'Workers' })).toBeVisible();
    await page.keyboard.press('g');
    await page.keyboard.press('k');
    await expect(page).toHaveURL(/#\/skills$/);
    await page.keyboard.press('g');
    await page.keyboard.press(',');
    await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();
    await page.keyboard.press('g');
    await page.keyboard.press('b');
    await expect(page.getByRole('heading', { name: 'Board' })).toBeVisible();
    // A lone "g" followed by nothing does nothing.
    await page.keyboard.press('g');
    await page.waitForTimeout(1400);
    await page.keyboard.press('w');
    await expect(page.getByRole('heading', { name: 'Board' })).toBeVisible();
  });

  test('j and k walk the sessions, / goes to the message box, and typing is never hijacked', async ({ page }) => {
    await openSession(page, second);
    await leaveBox(page);
    const title = sessionPanel(page).getByRole('heading').first();
    const before = await title.innerText();
    // Reading a session moves it in the list: walk from where it ends up.
    await expect(navigation(page).locator(`a[href="#/s/${second}"]`)).not.toHaveClass(/unread/);
    // Walking looks at sessions: the focus stays out of their message boxes, so the next key is a key again.
    await page.keyboard.press('j');
    await expect(title).not.toHaveText(before);
    await expect(composer(page)).not.toBeFocused();
    await page.keyboard.press('k');
    await expect(title).toHaveText(before);
    await expect(composer(page)).toHaveValue('');
    await page.keyboard.press('/');
    await expect(composer(page)).toBeFocused();
    // Letters typed into the box are text, not shortcuts.
    await composer(page).pressSequentially('jkn g b');
    await expect(composer(page)).toHaveValue('jkn g b');
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await expect(title).toHaveText(before);
    // With Alt the sessions are walked from inside the box.
    await composer(page).press('Alt+ArrowDown');
    await expect(title).not.toHaveText(before);
    await composer(page).press('Alt+ArrowUp');
    await expect(title).toHaveText(before);
    await composer(page).fill('');
  });

  test('the panels fold away with [ and ]', async ({ page }) => {
    await openSession(page, first);
    await leaveBox(page);
    const nav = navigation(page);
    const panel = sessionPanel(page);
    const wide = (await nav.boundingBox())!.width;
    await page.keyboard.press('[');
    await expect.poll(async () => (await nav.boundingBox())!.width).toBeLessThan(80);
    await page.keyboard.press(']');
    await expect.poll(async () => (await panel.boundingBox())!.width).toBeLessThan(80);
    await page.keyboard.press('[');
    await page.keyboard.press(']');
    await expect.poll(async () => (await nav.boundingBox())!.width).toBe(wide);
  });

  test('Ctrl+K finds sessions and actions', async ({ page }) => {
    await openSession(page, first);
    // It works from inside the message box.
    await composer(page).press('Control+k');
    const palette = page.getByRole('dialog', { name: 'Go to or do' });
    const search = palette.getByRole('combobox');
    await expect(search).toBeFocused();
    await expect(palette.getByRole('option').first()).toContainText('This session: conversation');
    await search.fill('keyb beta');
    await expect(palette.getByRole('option')).toHaveCount(1);
    await expect(palette.getByRole('option').first()).toContainText('Keyboard beta');
    await search.press('Enter');
    await expect(palette).toHaveCount(0);
    await expect(page).toHaveURL(new RegExp(second));

    await page.keyboard.press('Control+k');
    await search.fill('work');
    await expect(palette.getByRole('option').first()).toContainText('Workers');
    await search.press('ArrowDown');
    await search.press('ArrowUp');
    await search.press('Enter');
    await expect(page.getByRole('heading', { name: 'Workers' })).toBeVisible();

    await page.keyboard.press('Control+k');
    await search.fill('zzzz nothing');
    await expect(palette.getByText('Nothing matches')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(palette).toHaveCount(0);
  });

  test('Ctrl+. stops a turn, Alt+Enter queues a message, Shift+A approves', async ({ page, request }) => {
    const repo = makeRepo('keys');
    const slow = await startSession(request, { cwd: repo, prompt: 'do something slow', title: 'Keys slow' });
    await openSession(page, slow.id);
    await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible();
    await composer(page).fill('and then this');
    await composer(page).press('Alt+Enter');
    // Queued, not steered.
    await expect(said(page).filter({ hasText: 'and then this' })).not.toContainText('steered');
    await composer(page).press('Control+.');
    await expect(page.locator('.note').filter({ hasText: 'Stopped' })).toBeVisible();

    const asks = await startSession(request, { cwd: repo, permission_mode: 'ask', prompt: 'this needs permission', title: 'Keys approval' });
    await openSession(page, asks.id);
    const card = page.locator('.tcard').filter({ hasText: 'Run a shell command' });
    await expect(card.getByRole('button', { name: 'Approve' })).toBeVisible();
    // On the board, where several sessions may be waiting, a key decides nothing.
    await page.goto('/#/board');
    const tile = page.getByRole('article', { name: 'Keys approval' });
    await expect(tile.getByRole('button', { name: 'Approve' })).toBeVisible();
    await page.keyboard.press('Shift+A');
    await page.waitForTimeout(300);
    await expect(tile.getByRole('button', { name: 'Approve' })).toBeVisible();
    await openSession(page, asks.id);
    await leaveBox(page);
    // A plain "a" approves nothing.
    await page.keyboard.press('a');
    await expect(card.getByRole('button', { name: 'Approve' })).toBeVisible();
    await page.keyboard.press('Shift+A');
    await expect(card.getByText('approved')).toBeVisible();
  });
});
