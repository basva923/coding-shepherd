// The board: the whole flock at a glance, with a quick reply per session.
import { expect, test } from '@playwright/test';
import { makeRepo, startSession, waitForState } from '../support';

test('the board shows the sessions side by side and can answer them', async ({ page, request }) => {
  const repo = makeRepo('board');
  const calm = await startSession(request, { cwd: repo, prompt: 'hello from the board', title: 'Calm one' });
  const stuck = await startSession(request, { cwd: repo, prompt: 'ask me a question', title: 'Waiting one' });
  await waitForState(request, calm.id, 'idle');
  await waitForState(request, stuck.id, 'waiting');

  await page.goto('/#/board');
  await expect(page.getByRole('heading', { name: 'Board' })).toBeVisible();
  const tiles = page.locator('.tile');
  // The session that needs attention comes first.
  await expect(tiles.first()).toContainText('Waiting one');
  await expect(tiles.first()).toContainText('Asks you something');
  const calmTile = page.getByRole('article', { name: 'Calm one' });
  await expect(calmTile).toContainText('Done. You said: hello from the board');
  // A tile is big enough to read in: a few of them fill the window, not a dozen.
  const size = (await calmTile.boundingBox())!;
  expect(size.width).toBeGreaterThanOrEqual(460);
  expect(size.height).toBeGreaterThanOrEqual(500);

  // Answer the question from the tile.
  const waitingTile = page.getByRole('article', { name: 'Waiting one' });
  await waitingTile.getByRole('button', { name: 'Quick fix' }).click();
  await expect(waitingTile).toContainText('Going with: Quick fix');

  // Reply from the tile; several lines are possible.
  const reply = calmTile.getByRole('textbox', { name: 'Message Calm one' });
  await reply.pressSequentially('a second message');
  await reply.press('Shift+Enter');
  await reply.pressSequentially('on two lines');
  await reply.press('Enter');
  await expect(calmTile).toContainText('Done. You said: a second message');
  await expect(reply).toHaveValue('');

  // A line for the session's folder runs there, from a tile as from the conversation.
  await reply.fill('!echo from the board');
  await reply.press('Enter');
  await expect(calmTile.getByRole('group', { name: 'Command: echo from the board' })).toContainText('exit 0');

  await calmTile.getByRole('link', { name: 'Calm one' }).click();
  await expect(page).toHaveURL(new RegExp(calm.id));
  await page.goto('/#/board');
  await page.getByRole('button', { name: 'New session' }).last().click();
  await expect(page.getByRole('dialog', { name: 'New session' })).toBeVisible();
});
