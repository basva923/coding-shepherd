// Slash commands: the app's own and the agent's, from one menu.
import { expect, test } from '@playwright/test';
import { composer, makeRepo, notice, openSession, replies, said, send, sessionInfo, sessionPanel, startSession, waitForState } from '../support';

test.describe('slash commands', () => {
  let sessionId = '';
  test.beforeAll(async ({ request }) => {
    const session = await startSession(request, { cwd: makeRepo('commands'), prompt: 'hello', title: 'Commands' });
    sessionId = session.id;
    await waitForState(request, sessionId, 'idle');
  });
  test.beforeEach(async ({ page }) => {
    await openSession(page, sessionId);
  });

  test('typing a slash opens a menu of app and agent commands', async ({ page }) => {
    await composer(page).fill('/');
    const menu = page.getByRole('listbox', { name: 'Commands' });
    await expect(menu.getByRole('option', { name: /\/model/ })).toBeVisible();
    await expect(menu.getByRole('option', { name: /\/files/ })).toBeVisible();
    // The agent's own commands are loaded from its worker.
    await expect(menu.getByRole('option', { name: /\/usage/ })).toContainText('agent');
    await expect(menu.getByRole('option', { name: /\/compact/ })).toBeVisible();

    await composer(page).fill('/us');
    await expect(menu.getByRole('option')).toHaveCount(1);
    await composer(page).press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(composer(page)).toHaveValue('/us');
  });

  test('arrow keys choose and Tab completes', async ({ page }) => {
    await composer(page).fill('/re');
    const menu = page.getByRole('listbox', { name: 'Commands' });
    await expect(menu.getByRole('option').first()).toHaveAttribute('aria-selected', 'true');
    await composer(page).press('ArrowDown');
    await expect(menu.getByRole('option').nth(1)).toHaveAttribute('aria-selected', 'true');
    await composer(page).press('ArrowUp');
    await composer(page).press('Tab');
    await expect(composer(page)).toHaveValue('/rename ');
    await expect(menu).toHaveCount(0);
  });

  test('an agent command runs on the worker and prints into the trace', async ({ page }) => {
    await composer(page).fill('/usa');
    await composer(page).press('Enter');
    const output = page.locator('.command-output').last();
    await expect(output).toContainText('/usage');
    await expect(output).toContainText('Turns:');
    await expect(page.locator('.msg-command .bubble').last()).toHaveText(/^\/usage/);
    await expect(composer(page)).toHaveValue('');
  });

  test('an agent command can start a turn', async ({ page }) => {
    await send(page, '/review focus on the tests');
    await expect(replies(page).filter({ hasText: 'Review the changes. focus on the tests' })).toBeVisible();
  });

  test('app commands act on the session', async ({ page }) => {
    const panel = sessionPanel(page);
    await send(page, '/rename Renamed by a command');
    await expect(panel.getByRole('heading', { name: 'Renamed by a command' })).toBeVisible();
    await send(page, '/model mock-2');
    await expect(panel.getByLabel('Model')).toHaveValue('mock-2');
    await send(page, '/model nonsense');
    await expect(notice(page, 'Models: mock-1, mock-2')).toBeVisible();
    await send(page, '/confirm');
    await expect(panel.getByText('Commands and edits wait for your approval')).toBeVisible();
    await send(page, '/auto');
    await expect(panel.getByText('The agent works autonomously')).toBeVisible();
    await send(page, '/trace');
    await expect(page.locator('.rawrow').first()).toBeVisible();
    await send(page, '/rename Commands');
  });

  test('view commands switch the main area', async ({ page }) => {
    await send(page, '/files');
    await expect(page).toHaveURL(/\/files$/);
    await expect(page.getByText('Pick a file')).toBeVisible();
    await page.getByRole('tab', { name: 'Chat' }).click();
    await send(page, '/changes');
    await expect(page).toHaveURL(/\/changes$/);
    await page.getByRole('tab', { name: 'Chat' }).click();
    await send(page, '/workers');
    await expect(page.getByRole('heading', { name: 'Workers' })).toBeVisible();
  });

  test('/help lists the commands and /new starts a session with the text', async ({ page }) => {
    await composer(page).fill('/help');
    await composer(page).press('Enter');
    const help = page.getByRole('dialog', { name: 'Commands' });
    await expect(help.getByText('/steer')).toBeVisible();
    await expect(help.getByText('The agent', { exact: true })).toBeVisible();
    await expect(help.getByText('/compact')).toBeVisible();
    await expect(help.getByText('Ask a side question: answered from this conversation, without becoming part of it')).toBeVisible();
    // The dialog sits in the middle of the window, whatever it contains.
    const box = (await help.boundingBox())!;
    const viewport = page.viewportSize()!;
    expect(Math.abs(box.x + box.width / 2 - viewport.width / 2)).toBeLessThan(2);
    expect(Math.abs(box.y + box.height / 2 - viewport.height / 2)).toBeLessThan(2);
    await page.keyboard.press('Escape');
    await expect(help).toHaveCount(0);
    // Focus is back in the message box.
    await expect(composer(page)).toBeFocused();
    await send(page, '/shortcuts');
    await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toBeVisible();
    await page.keyboard.press('Escape');
    await send(page, '/new write the release notes');
    await expect(page.getByRole('dialog', { name: 'New session' }).getByLabel('What should the agent do?')).toHaveValue('write the release notes');
  });

  test('commands lead to the pages of the app, and back to the conversation', async ({ page }) => {
    for (const [command, place] of Object.entries({ board: 'board', projects: 'projects', routines: 'routines', skills: 'skills', settings: 'settings', spending: 'settings/spending' })) {
      await openSession(page, sessionId);
      await send(page, `/${command}`);
      await expect(page, command).toHaveURL(new RegExp(`#/${place}$`));
    }
    await openSession(page, sessionId, 'files');
    await sessionPanel(page).getByRole('tab', { name: 'Chat' }).click();
    await send(page, '/files');
    await expect(page).toHaveURL(/\/files$/);
  });

  test('a running turn is steered, added to and stopped with commands', async ({ page, request }) => {
    await send(page, 'take it slow');
    await expect(sessionPanel(page)).toContainText('Working');
    await send(page, '/steer go left');
    await expect(replies(page).filter({ hasText: 'Understood, adjusting course: go left' })).toBeVisible();
    await send(page, '/queue and then the rest');
    // What was queued waits for the turn, which /stop ends.
    await expect(said(page).filter({ hasText: 'and then the rest' })).toBeVisible();
    await expect(replies(page).filter({ hasText: 'You said: and then the rest' })).toHaveCount(0);
    await send(page, '/stop');
    await expect(replies(page).filter({ hasText: 'Done. You said: and then the rest' })).toBeVisible({ timeout: 20_000 });
    await waitForState(request, sessionId, 'idle');
  });

  test('the reasoning effort is set with a command', async ({ page }) => {
    await send(page, '/effort high');
    await expect(sessionPanel(page).getByLabel('Reasoning effort')).toHaveValue('high');
    await send(page, '/effort enormous');
    await expect(notice(page, 'Effort levels: low, high')).toBeVisible();
  });

  test('a session is archived and deleted with commands', async ({ page, request }) => {
    const session = await startSession(request, { cwd: makeRepo('commands-gone'), title: 'Going away' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await send(page, '/archive');
    await expect(notice(page, '“Going away” archived')).toBeVisible();
    expect((await sessionInfo(request, session.id)).archived_at).toBeTruthy();
    await openSession(page, session.id);
    page.once('dialog', (confirm) => void confirm.accept());
    await send(page, '/delete');
    await expect.poll(async () => (await request.get(`/api/sessions/${session.id}/events?limit=1`)).status()).toBe(404);
  });

  test('text that merely starts with a slash is a message', async ({ page }) => {
    await send(page, '/etc/hosts looks wrong');
    await expect(said(page).filter({ hasText: '/etc/hosts looks wrong' })).toBeVisible();
    await expect(replies(page).filter({ hasText: 'You said: /etc/hosts looks wrong' })).toBeVisible();
  });
});
