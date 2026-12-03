// Live updates: pushed over the page's own connection, and the app keeps
// working when they cannot be.
import { expect, test } from '@playwright/test';
import { api, composer, makeRepo, navigation, notice, openSession, replies, said, send, sessionPanel, startSession, waitForState } from '../support';

test('updates are pushed over an event stream, not a second connection', async ({ page, request }) => {
  const sockets: string[] = [];
  page.on('websocket', (socket) => sockets.push(socket.url()));
  const stream = page.waitForResponse((response) => response.url().endsWith('/api/live'));
  await page.goto('/#/workers');
  expect((await stream).headers()['content-type']).toBe('text/event-stream');
  await expect(page.getByTitle('Live', { exact: true })).toBeVisible();

  // A session started elsewhere shows up without a reload, and streams.
  const session = await startSession(request, { cwd: makeRepo('live'), prompt: 'do something slow', title: 'Pushed session' });
  const nav = navigation(page);
  await expect(nav.getByRole('link', { name: /Pushed session/ })).toBeVisible();
  await expect(nav.getByText('Working', { exact: false }).first()).toBeVisible();
  await nav.getByRole('link', { name: /Pushed session/ }).click();
  await expect(page.locator('.working')).toContainText(/Working, step \d+ of 20/);
  await page.getByRole('button', { name: 'Stop' }).click();
  await waitForState(request, session.id, 'idle');
  expect(sockets).toEqual([]);
});

test('without the stream the app keeps working, and says so', async ({ page, request }) => {
  // The stream cannot be opened at all (a proxy that blocks it, a broken network path).
  await page.route('**/api/live', (route) => route.abort());
  const session = await startSession(request, { cwd: makeRepo('polling'), title: 'Polled session' });
  await openSession(page, session.id);
  await expect(notice(page, 'Live updates paused')).toBeVisible({ timeout: 10_000 });

  // Sending works, and the answer arrives by polling.
  await send(page, 'are you still there');
  await expect(replies(page).filter({ hasText: 'Done. You said: are you still there' })).toBeVisible({ timeout: 20_000 });
  await expect(sessionPanel(page).getByText('Idle')).toBeVisible({ timeout: 15_000 });
  // So do sessions started elsewhere.
  await startSession(request, { cwd: makeRepo('polling'), title: 'Seen by polling' });
  await expect(navigation(page).getByRole('link', { name: /Seen by polling/ })).toBeVisible({ timeout: 15_000 });

  // When the stream is possible again, the app goes back to it by itself.
  await page.unroute('**/api/live');
  await expect(page.getByTitle('Live', { exact: true })).toBeVisible({ timeout: 20_000 });
  await expect(notice(page, 'Live updates paused')).toHaveCount(0);
  await send(page, 'and now live again');
  await expect(replies(page).filter({ hasText: 'Done. You said: and now live again' })).toBeVisible();
  await expect(composer(page)).toHaveValue('');
});

test('a trace that missed what was pushed catches up by itself', async ({ page, request }) => {
  const session = await startSession(request, { cwd: makeRepo('caught-up'), title: 'Catching up' });
  await waitForState(request, session.id, 'idle');
  // The server never learns that this tab watches the session, so the
  // events of the next turn are not pushed to it; only the summary is.
  await page.route('**/api/live/*/watch', (route) => route.fulfill({ json: { ok: true } }));
  await openSession(page, session.id);
  await expect(page.getByText('No messages yet')).toBeVisible();
  await expect(page.getByTitle('Live', { exact: true })).toBeVisible();

  // Said from elsewhere, so nothing in this tab knows of it.
  await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: 'said in another tab' });
  await expect(said(page).filter({ hasText: 'said in another tab' })).toBeVisible();
  await expect(replies(page).filter({ hasText: 'Done. You said: said in another tab' })).toBeVisible();
  // Nothing twice, nothing missing.
  await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: 'and once more' });
  await expect(replies(page).filter({ hasText: 'Done. You said: and once more' })).toBeVisible();
  await expect(said(page)).toHaveCount(2);
  await expect(replies(page)).toHaveCount(2);
});
