// Commands for the session's folder: a line that starts with an exclamation
// mark is run there by the user, not sent to the agent. What it prints is in
// the conversation, and the agent is told with the next message.
import { expect, test } from '@playwright/test';
import { api, composer, idleSession, openSession, ran, replies, said, send, sessionInfo, sessionPanel, trace, waitForState } from '../support';

test.describe("commands in the session's folder", () => {
  let sessionId = '';
  test.beforeAll(async ({ request }) => {
    sessionId = (await idleSession(request, 'shell', { 'notes.txt': 'remember the milk\n' })).id;
  });
  test.beforeEach(async ({ page }) => {
    await openSession(page, sessionId);
  });

  test('a line that starts with ! runs in the folder and shows what it printed', async ({ page, request }) => {
    const before = await sessionInfo(request, sessionId);
    await composer(page).fill('!cat notes.txt; ls | wc -l');
    // The box says what will happen, and its button is no longer "Send".
    await expect(page.getByText(/Runs in the session.s folder, as you/)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Run', exact: true })).toBeVisible();
    await composer(page).press('Enter');

    const command = ran(page, 'cat notes.txt');
    await expect(command).toContainText('remember the milk');
    await expect(command).toContainText('exit 0');
    await expect(command).toContainText('you ran this');
    await expect(composer(page)).toHaveValue('');

    // It is a step of the trace that says whose it was, and not a turn of the agent.
    const events = (await trace(request, sessionId)).filter((event) => event.seq > before.last_seq);
    expect(events.map((event) => event.kind)).toEqual(['tool_start', 'tool_end']);
    expect(events[0]!.data).toMatchObject({ name: 'shell', by: 'user', args: { command: 'cat notes.txt; ls | wc -l' } });
    expect(events[1]!.data).toMatchObject({ ok: true, exit_code: 0 });
    expect(events[1]!.data.output).toMatch(/^remember the milk\n\s*2\n$/);
    const after = await sessionInfo(request, sessionId);
    expect([after.state, after.model_calls]).toEqual([before.state, before.model_calls]);
    await expect(replies(page)).toHaveCount(0);

    // Like a message, it comes back with the up arrow.
    await composer(page).press('ArrowUp');
    await expect(composer(page)).toHaveValue('!cat notes.txt; ls | wc -l');
  });

  test('a command that fails says so, and long output shows its end first', async ({ page }) => {
    await send(page, '!seq 1 40; exit 3');
    const command = ran(page, 'seq 1 40');
    await expect(command).toContainText('exit 3');
    const output = command.locator('pre');
    await expect(output).toHaveText(/^27\n28\n[\s\S]*\n40$/);
    await command.getByRole('button', { name: 'Show all 40 lines' }).click();
    await expect(output).toHaveText(/^1\n2\n[\s\S]*\n40$/);
    await command.getByRole('button', { name: 'Show only the end' }).click();
    await expect(output).toHaveText(/^27\n/);
  });

  test('the agent is told what was run with the next message, and only once', async ({ page }) => {
    await send(page, '!echo the build is green');
    await expect(ran(page, 'echo the build is green')).toContainText('exit 0');
    await send(page, 'parrot and now go on');
    // The conversation keeps what was typed; the agent got more than that.
    await expect(said(page).last()).toContainText('parrot and now go on');
    await expect(said(page).last()).not.toContainText('the build is green');
    const reply = replies(page).last();
    await expect(reply).toContainText('$ echo the build is green');
    await expect(reply).toContainText('[exit code 0]');
    await expect(reply).toContainText('parrot and now go on');
    await send(page, 'parrot one more time');
    await expect(replies(page).last()).toHaveText(/^parrot one more time/);
    await expect(replies(page).last()).not.toContainText('the build is green');
  });

  test('a running command shows what it prints and is stopped with its button', async ({ page, request }) => {
    await send(page, '!echo warming up; sleep 120');
    const command = ran(page, 'echo warming up');
    await expect(command).toContainText('warming up');
    // The session is not at work: this is no turn.
    expect((await sessionInfo(request, sessionId)).state).toBe('idle');
    // A page that opens later is told what was printed so far.
    await page.reload();
    await expect(ran(page, 'echo warming up')).toContainText('warming up');
    await ran(page, 'echo warming up').getByRole('button', { name: 'Stop' }).click();
    await expect(ran(page, 'echo warming up')).toContainText('[stopped]');
    await expect(ran(page, 'echo warming up')).toContainText('not finished');
    await expect(ran(page, 'echo warming up').getByRole('button', { name: 'Stop' })).toHaveCount(0);
  });

  test('a command runs while the agent works, without becoming part of its turn', async ({ page, request }) => {
    await send(page, 'take it slow');
    await expect(sessionPanel(page)).toContainText('Working');
    await send(page, '!echo meanwhile in the folder');
    await expect(ran(page, 'echo meanwhile')).toContainText('exit 0');
    expect((await sessionInfo(request, sessionId)).state).toBe('running');
    await api(request, 'post', `/api/sessions/${sessionId}/abort`);
    await waitForState(request, sessionId, 'idle');
  });
});
