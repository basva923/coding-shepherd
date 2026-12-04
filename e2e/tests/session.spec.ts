// Coding sessions: starting one, talking to it, steering, approvals,
// questions, settings and housekeeping.
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { api, composer, makeRepo, navRow, navigation, openSession, replies, said, send, sessionPanel, startSession, traceOrder, waitForState } from '../support';

test.describe('sessions', () => {
  let repo = '';
  test.beforeAll(async ({ request }) => {
    repo = makeRepo('sessions');
    // A first session: its project is the one a new session is offered.
    const seed = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Seed' });
    await waitForState(request, seed.id, 'idle');
  });

  test('the new-session dialog asks what and in which project, and shows the model and its reasoning', async ({ page }) => {
    await page.goto('/#/workers');
    await page.getByRole('button', { name: 'New session' }).click();
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await expect(dialog.getByLabel('What should the agent do?')).toBeFocused();
    await expect(dialog.getByLabel('Project', { exact: true })).toBeVisible();
    // What a session costs and how well it does is never a surprise.
    await expect(dialog.getByLabel('Model')).toHaveValue('mock-1');
    await expect(dialog.getByLabel('Reasoning')).toHaveValue('');
    await expect(dialog.getByLabel('Reasoning').locator('option')).toHaveText(["The model's default", 'low', 'high']);
    // Everything else is behind "Options".
    await expect(dialog.getByText('Own git worktree')).toHaveCount(0);
    await expect(dialog.getByLabel('Agent', { exact: true })).toHaveCount(0);
    await expect(dialog.getByLabel('Name')).toHaveCount(0);
    await dialog.getByRole('button', { name: 'Options', exact: true }).click();
    await expect(dialog.getByLabel('Agent', { exact: true })).toBeVisible();
    await expect(dialog.getByText('Own git worktree')).toBeVisible();
    await dialog.getByRole('button', { name: 'Fewer options' }).click();
    await dialog.getByLabel('Model').selectOption('mock-2');
    await dialog.getByLabel('Reasoning').selectOption('high');

    // The project used last is the one offered, with where it is.
    await expect(dialog.getByLabel('Project', { exact: true }).locator('option:checked')).toHaveText(path.basename(repo));
    await expect(dialog.getByText(`This server · …/repos/${path.basename(repo)}`)).toBeVisible();
    await dialog.getByLabel('What should the agent do?').fill('describe the project');
    await dialog.getByRole('button', { name: 'Start' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await expect(said(page)).toHaveText(/describe the project/);
    await expect(replies(page)).toContainText('Done. You said: describe the project');
    // What was chosen is what the session runs with, and where.
    const panel = sessionPanel(page);
    await expect(panel.locator('dl.props')).toContainText(`Project${path.basename(repo)}`);
    await expect(panel.getByLabel('Model')).toHaveValue('mock-2');
    await expect(panel.getByLabel('Reasoning effort')).toHaveValue('high');
    // The new session is in the navigation right away.
    await expect(navigation(page).getByRole('link', { name: /describe the project/ })).toBeVisible();
  });

  test('"n" opens the dialog, and a project can be added from it', async ({ page }) => {
    const fresh = makeRepo('fresh');
    await page.goto('/#/workers');
    await expect(page.getByRole('heading', { name: 'Workers' })).toBeVisible();
    await page.keyboard.press('n');
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await dialog.getByLabel('Project', { exact: true }).selectOption({ label: 'New project…' });
    const add = page.getByRole('dialog', { name: 'Add a project' });
    await add.getByRole('textbox', { name: 'Folder' }).fill(fresh);
    await add.getByRole('button', { name: 'Open', exact: true }).click();
    await expect(add.getByText('No sub-folders')).toBeVisible();
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(add).toHaveCount(0);
    // The new project is the one the session will start in.
    await expect(dialog.getByLabel('Project', { exact: true }).locator('option:checked')).toHaveText(path.basename(fresh));
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
  });

  test('messages can have several lines', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, title: 'Multi-line' });
    await openSession(page, session.id);
    await expect(page.getByText('No messages yet')).toBeVisible();
    const box = composer(page);
    await box.pressSequentially('first line');
    await box.press('Shift+Enter');
    await box.pressSequentially('second line');
    await expect(box).toHaveValue('first line\nsecond line');
    // The box grows with its content.
    const before = (await box.boundingBox())!.height;
    for (let i = 0; i < 4; i++) await box.press('Shift+Enter');
    expect((await box.boundingBox())!.height).toBeGreaterThan(before);
    for (let i = 0; i < 4; i++) await box.press('Backspace');
    await box.press('Enter');
    await expect(box).toHaveValue('');
    const bubble = said(page).first();
    await expect(bubble).toContainText('first line');
    expect(await bubble.evaluate((el) => (el as HTMLElement).innerText)).toContain('first line\nsecond line');
    await expect(replies(page)).toContainText('second line');
  });

  test('a running turn can be steered and stopped', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'do something slow', title: 'Slow one' });
    await openSession(page, session.id);
    await expect(sessionPanel(page).getByText('Working')).toBeVisible();
    await expect(page.locator('.tool-detail').filter({ hasText: 'step 1' }).first()).toBeVisible();
    await expect(page.getByRole('button', { name: 'Queue' })).toBeVisible();
    await send(page, 'use the other approach');
    await expect(replies(page).filter({ hasText: 'adjusting course: use the other approach' })).toBeVisible();
    await expect(said(page).filter({ hasText: 'use the other approach' })).toContainText('steered');
    await page.getByRole('button', { name: 'Stop' }).click();
    await expect(page.locator('.note').filter({ hasText: 'Stopped' })).toBeVisible();
    await expect(sessionPanel(page).getByText('Idle')).toBeVisible();
    // A call that was cut off by the stop is not shown as still running.
    await expect(page.locator('.tools .spinner')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Send' })).toBeVisible();
  });

  test('a tool request waits for approval', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, permission_mode: 'ask', prompt: 'this needs permission', title: 'Asks first' });
    await openSession(page, session.id);
    const card = page.locator('.tcard').filter({ hasText: 'Run a shell command' });
    await expect(card).toContainText('rm -rf build/');
    await expect(sessionPanel(page).getByText('Needs you: permission')).toBeVisible();
    await expect(navRow(page, 'Asks first', 'Needs your approval')).toBeVisible();
    await card.getByRole('button', { name: 'Approve' }).click();
    await expect(card.getByText('approved')).toBeVisible();
    await expect(replies(page)).toContainText('Done.');
    await expect(sessionPanel(page).getByText('Idle')).toBeVisible();
    // Denying is recorded too.
    await send(page, 'this needs permission again');
    const second = page.locator('.tcard').filter({ hasText: 'Run a shell command' }).last();
    await second.getByRole('button', { name: 'Deny' }).click();
    await expect(second.getByText('denied')).toBeVisible();
  });

  test('the agent can ask a question', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'ask me a question', title: 'Has a question' });
    await openSession(page, session.id);
    const card = page.locator('.tcard').filter({ hasText: 'The agent asks' });
    await expect(card).toContainText('Which approach do you prefer?');
    await expect(page.getByRole('button', { name: 'Answer', exact: true })).toBeVisible();
    await card.getByRole('button', { name: 'Proper refactor' }).click();
    await expect(card.locator('.tcard-answer')).toHaveText('Proper refactor');
    await expect(replies(page).filter({ hasText: 'Going with: Proper refactor' })).toBeVisible();
  });

  test('answers can be whole sentences, and are picked with a number key', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'ask me a question with long options', title: 'Long options' });
    await openSession(page, session.id);
    const card = page.locator('.tcard').filter({ hasText: 'The agent asks' });
    const choices = card.getByRole('group', { name: 'Answers' }).getByRole('button');
    await expect(choices).toHaveCount(3);
    await expect(choices.nth(1)).toContainText('Rewrite the whole validation layer so that every field is checked in one place, which takes longer and touches many files');
    // Every option is shown in full, inside the card: wrapped, not cut off.
    const cardBox = (await card.boundingBox())!;
    for (const choice of await choices.all()) {
      const box = (await choice.boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(cardBox.x);
      expect(box.x + box.width).toBeLessThanOrEqual(cardBox.x + cardBox.width + 0.5);
      expect(await choice.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBeTruthy();
    }
    expect((await choices.nth(0).boundingBox())!.height).toBeGreaterThan((await choices.nth(2).boundingBox())!.height);
    // The same on a narrow board tile.
    await page.goto('/#/board');
    const tile = page.getByRole('article', { name: 'Long options' });
    const tileBox = (await tile.boundingBox())!;
    const inTile = (await tile.locator('.choice').first().boundingBox())!;
    expect(inTile.x + inTile.width).toBeLessThanOrEqual(tileBox.x + tileBox.width);

    // On the board, where several sessions may wait for an answer, a key picks nothing.
    await expect(tile.locator('.choice kbd')).toHaveCount(0);
    await page.keyboard.press('2');
    await page.waitForTimeout(300);
    await expect(tile.locator('.choice')).toHaveCount(3);

    // In the session a number picks an answer; it does not also switch to the files ("2" does that otherwise).
    await openSession(page, session.id);
    await composer(page).press('Escape');
    await expect(choices.nth(1).locator('kbd')).toHaveText('2');
    await page.keyboard.press('2');
    await expect(card.locator('.tcard-answer')).toContainText('Rewrite the whole validation layer');
    await expect(page).toHaveURL(new RegExp(`#/s/${session.id}$`));
    await expect(replies(page).filter({ hasText: 'Going with: Rewrite the whole validation layer' })).toBeVisible();
  });

  test('a side question is answered without becoming part of the conversation', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'hello aside', title: 'Side questions' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await expect(replies(page)).toContainText('Done. You said: hello aside');
    await send(page, '/ask why did you do it that way?');
    const card = page.locator('.tcard-aside');
    await expect(card).toContainText('why did you do it that way?');
    await expect(card).toContainText("not in the agent's context");
    await expect(card).toContainText('Side answer to “why did you do it that way?”, after 1 turn(s) of the conversation.');
    // It is not a message of the conversation: no bubble, no reply, no turn.
    await expect(said(page)).toHaveCount(1);
    await expect(replies(page)).toHaveCount(1);
    await expect(sessionPanel(page).getByText('Idle')).toBeVisible();
    // It can be asked while the agent is working, too.
    await send(page, 'now do something slow');
    await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible();
    await send(page, '/ask are you nearly there?');
    await expect(card.nth(1)).toContainText('Side answer to “are you nearly there?”');
    await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible();
    await page.getByRole('button', { name: 'Stop' }).click();
    // The question is kept with the trace.
    await page.reload();
    await expect(page.locator('.tcard-aside').first()).toContainText('Side answer to “why did you do it that way?”');
  });

  test('earlier messages come back with the up arrow', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, title: 'History' });
    await openSession(page, session.id);
    await send(page, 'first message');
    await expect(replies(page).filter({ hasText: 'first message' })).toBeVisible();
    await send(page, 'second message');
    await expect(replies(page).filter({ hasText: 'second message' })).toBeVisible();
    await composer(page).press('ArrowUp');
    await expect(composer(page)).toHaveValue('second message');
    await composer(page).press('ArrowUp');
    await expect(composer(page)).toHaveValue('first message');
    await composer(page).press('ArrowDown');
    await expect(composer(page)).toHaveValue('second message');
    await composer(page).press('ArrowDown');
    await expect(composer(page)).toHaveValue('');
  });

  test('a failed turn is shown as an error', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'please fail now', title: 'Fails' });
    await openSession(page, session.id);
    await expect(page.getByRole('alert').filter({ hasText: 'mock failure requested by the prompt' })).toBeVisible();
    await expect(sessionPanel(page).locator('.state-error')).toHaveText('Error');
  });

  test('the panel changes name, model, permissions and trace detail', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'hello panel', title: 'Panel session' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    const panel = sessionPanel(page);

    await panel.getByRole('heading', { name: 'Panel session' }).click();
    await panel.getByLabel('Session name').fill('Renamed in the panel');
    await panel.getByLabel('Session name').press('Enter');
    await expect(panel.getByRole('heading', { name: 'Renamed in the panel' })).toBeVisible();
    await expect(navigation(page).getByRole('link', { name: /Renamed in the panel/ })).toBeVisible();

    await panel.getByLabel('Model').selectOption('mock-2');
    await expect.poll(async () => (await api(request, 'get', `/api/sessions/${session.id}/events?limit=1`)).session.spec.model).toBe('mock-2');
    await panel.getByLabel('Reasoning effort').selectOption('high');
    await expect.poll(async () => (await api(request, 'get', `/api/sessions/${session.id}/events?limit=1`)).session.spec.effort).toBe('high');

    await panel.getByText('Ask before running tools').click();
    await expect(panel.getByText('Commands and edits wait for your approval')).toBeVisible();
    await expect(page.locator('.note').filter({ hasText: 'Tool requests now wait for approval' })).toBeVisible();

    await expect(page.locator('.rawrow')).toHaveCount(0);
    await panel.getByText('Full trace').click();
    await expect(page.locator('.rawrow').filter({ hasText: 'usage' })).toBeVisible();
    await expect(panel.getByText(/model call/)).toBeVisible();
    await expect(panel.getByText(/Context .* tokens/)).toBeVisible();
  });

  test('tool calls and reasoning expand to their detail', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'look around', title: 'Details' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await page.locator('.tool-head').first().click();
    await expect(page.locator('.tool-output')).toContainText('total 0');
    await page.locator('.reasoning button').click();
    await expect(page.locator('.reasoning-body')).toContainText('I will look around');
  });

  test('a long run of tool calls folds down to its last steps', async ({ page, request }) => {
    // The scripted agent takes a step a second for as long as it is let.
    const session = await startSession(request, { cwd: repo, prompt: 'slow and steady', title: 'Many steps' });
    await openSession(page, session.id);
    const earlier = page.getByRole('button', { name: /^\d+ earlier steps/ });
    await expect(earlier).toBeVisible({ timeout: 25_000 });
    // What is going on now stays in view: the last few steps.
    await expect(page.locator('.tools .tool')).toHaveCount(3);
    await api(request, 'post', `/api/sessions/${session.id}/abort`);
    await waitForState(request, session.id, 'idle');
    await earlier.click();
    await expect(earlier).toHaveCount(0);
    expect(await page.locator('.tools .tool').count()).toBeGreaterThan(6);
  });

  test('thoughts stay between the tool calls they came between', async ({ page, request }) => {
    // Three thoughts, each before a tool call: one stored as it was streamed,
    // one stored under another name, one never stored. Then a question, so
    // that the turn stays open.
    const session = await startSession(request, { cwd: repo, prompt: 'hold on', title: 'Thoughts' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await expect(replies(page)).toContainText('Done. You said: hold on');
    await send(page, 'ponder deeply, then a question');
    // A thought says that it is being thought while it is the last thing there.
    await expect(page.locator('.reasoning').last()).toContainText('Thinking…');
    await expect(page.locator('.tcard-pending')).toContainText('Which approach do you prefer?');
    const turn = async () => {
      const order = await traceOrder(page);
      return order.slice(order.lastIndexOf('user') + 1);
    };
    expect(await turn()).toEqual(['reasoning', 'tools', 'reasoning', 'tools', 'reasoning', 'tools', 'reasoning', 'tools', 'card']);
    await expect(page.locator('.reasoning')).toHaveText([/The user asked/, /Reasoning.*The user asked/, /Reasoning.*First I list what is there\./, /Reasoning.*Then I read the file that matters\./, /Reasoning.*A passing thought that is never kept\./]);

    // Someone who opens the session now sees what was stored, in the same order.
    await page.reload();
    await expect(page.locator('.tcard-pending')).toBeVisible();
    expect(await turn()).toEqual(['reasoning', 'tools', 'reasoning', 'tools', 'reasoning', 'tools', 'card']);

    await page.locator('.tcard-pending').getByRole('button', { name: 'Quick fix' }).click();
    await expect(replies(page).last()).toContainText('Done. You said: ponder deeply');
    expect(await turn()).toEqual(['reasoning', 'tools', 'reasoning', 'tools', 'reasoning', 'tools', 'card', 'assistant', 'assistant']);
  });

  test('a session can be archived, restored and deleted', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Housekeeping' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await page.getByRole('button', { name: 'Archive', exact: true }).click();
    const nav = navigation(page);
    await expect(nav.getByRole('link', { name: /Housekeeping/ })).toHaveCount(0);
    await nav.getByRole('button', { name: /Archived/ }).click();
    await nav.getByRole('link', { name: /Housekeeping/ }).click();
    await page.getByRole('button', { name: 'Unarchive' }).click();
    await expect(page.getByRole('button', { name: 'Archive', exact: true })).toBeVisible();

    page.once('dialog', (dialog) => dialog.accept());
    await page.getByRole('button', { name: 'Delete' }).click();
    await expect(nav.getByRole('link', { name: /Housekeeping/ })).toHaveCount(0);
    expect((await request.get(`/api/sessions/${session.id}/events`)).status()).toBe(404);
  });

  test('a session that does not exist says so', async ({ page }) => {
    await page.goto('/#/s/ses_doesnotexist');
    await expect(page.getByText('This session does not exist')).toBeVisible();
  });
});
