// Claude Code as the agent of coding sessions and of Shepherd. The worker
// drives the CLI in its stream-JSON mode; here the CLI is a scripted
// stand-in that speaks the same protocol (e2e/fake-claude.mjs).
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { BASE_URL } from '../playwright.config';
import { api, composer, makeRepo, openSession, png, projectFor, replies, restoreSettings, said, send, sessionPanel, settingsNow, startSession, tellWithPicture, waitForState } from '../support';

const events = async (request: import('@playwright/test').APIRequestContext, id: string) =>
  JSON.stringify((await api(request, 'get', `/api/sessions/${id}/events?limit=200`)).events);

test.describe('Claude Code', () => {
  test.describe.configure({ mode: 'serial' });
  const repo = makeRepo('claude');
  // The default agent is changed here: put back, also when a test fails half way.
  let baseline: Record<string, unknown> = {};
  test.beforeAll(async ({ request }) => {
    baseline = await settingsNow(request);
  });
  test.afterEach(({ request }) => restoreSettings(request, baseline));

  test('the worker offers it with its models, and a session can be started on it', async ({ page, request }) => {
    const project = await projectFor(request, repo);
    await page.goto('/#/workers');
    const agent = page.locator('.agent').filter({ hasText: 'Claude Code' }).first();
    await expect(agent).toContainText('ready');
    await expect(agent).toContainText('9.9.9');
    await expect(agent).toContainText('Fake Sonnet');

    await page.getByRole('button', { name: 'New session' }).click();
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await dialog.getByRole('button', { name: 'Options', exact: true }).click();
    await dialog.getByLabel('Agent', { exact: true }).selectOption({ label: 'Claude Code' });
    await expect(dialog.getByLabel('Model')).toHaveValue('fake-sonnet');
    await dialog.getByLabel('Reasoning').selectOption('high');
    await dialog.getByLabel('Project', { exact: true }).selectOption(project.id);
    await dialog.getByLabel('What should the agent do?').fill('summarise the project');
    await dialog.getByRole('button', { name: 'Start' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await expect(replies(page)).toContainText('Claude heard: summarise the project');
    const panel = sessionPanel(page);
    await expect(panel).toContainText('Claude Code');
    await expect(panel.getByLabel('Model')).toHaveValue('fake-sonnet');
    // What it cost, in dollars, as the CLI reports it.
    await expect(panel).toContainText('$0.01');
  });

  test('a picture it reads is shown in the conversation', async ({ page, request }) => {
    const session = await startSession(request, { backend: 'claude', cwd: repo, prompt: 'look at the picture', title: 'Claude looks' });
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText('Claude heard: look at the picture');
    const picture = page.locator('.tool').filter({ hasText: 'logo.png' }).locator('.trace-pictures img');
    await expect(picture).toBeVisible();
    await expect.poll(() => picture.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(2);
    // The trace keeps what the result said, and names the picture.
    const stored = JSON.parse(await events(request, session.id)) as { kind: string; data: any }[];
    const end = stored.find((event) => event.kind === 'tool_end' && event.data.images)!;
    expect(end.data.output).toBe('[image]');
    expect(end.data.images).toEqual([{ id: expect.any(String), mime: 'image/png', size: 77 }]);
    expect(JSON.stringify(stored)).not.toContain('iVBORw0KGgo');
  });

  test('a picture sent with a message reaches it as a picture', async ({ page, request }) => {
    const session = await startSession(request, { backend: 'claude', cwd: repo, title: 'Claude is shown' });
    await waitForState(request, session.id, 'idle');
    const screenshot = png(32, 24);
    await tellWithPicture(request, session.id, 'what is on this', screenshot);
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText(`Claude heard: what is on this [with 1 image: image/png, ${screenshot.length} bytes]`);
    await expect(page.locator('.msg-user').getByRole('img')).toBeVisible();
  });

  for (const how of ['', ' quietly']) {
    test(`a turn stopped while a tool waits for approval leaves nothing to approve${how && ', also when the agent does not say so'}`, async ({ page, request }) => {
      const session = await startSession(request, { backend: 'claude', cwd: repo, permission_mode: 'ask', prompt: `this needs permission${how}`, title: 'Claude is interrupted' });
      await openSession(page, session.id);
      const pending = page.locator('.tcard-pending');
      await expect(pending).toContainText('rm -rf build');
      await page.getByRole('button', { name: 'Stop', exact: true }).click();
      await waitForState(request, session.id, 'idle');
      await expect(page.locator('.tcard').filter({ hasText: 'rm -rf build' })).toContainText('expired');
      // The next turn asks for its own tool, and for nothing else; approved, it works.
      await send(page, 'slow, and this needs permission too');
      await expect(pending).toHaveCount(1);
      await pending.getByRole('button', { name: 'Approve' }).click();
      await waitForState(request, session.id, 'running');
      await expect(pending).toHaveCount(0);
      await expect(replies(page).last()).toContainText('Claude heard: slow, and this needs permission too');
      await waitForState(request, session.id, 'idle');
    });
  }

  test('a turn is stopped also when the agent does not answer', async ({ page, request }) => {
    test.setTimeout(60_000);
    const session = await startSession(request, { backend: 'claude', cwd: repo, prompt: 'be deaf to me', title: 'Claude hangs' });
    await openSession(page, session.id);
    await waitForState(request, session.id, 'running');
    await page.getByRole('button', { name: 'Stop', exact: true }).click();
    // Nobody waits for an agent that hangs: after a moment its process is ended.
    await waitForState(request, session.id, 'idle');
    await expect(page.getByText('Stopped: Claude Code did not answer and was ended')).toBeVisible();
    // The next message resumes the conversation in a new process.
    await send(page, 'still there');
    await expect(replies(page).last()).toContainText('Claude heard: still there');
  });

  test('tool requests wait for approval, and questions are answered', async ({ page, request }) => {
    const session = await startSession(request, { backend: 'claude', cwd: repo, permission_mode: 'ask', prompt: 'this needs permission', title: 'Claude asks' });
    await openSession(page, session.id);
    const card = page.locator('.tcard').filter({ hasText: 'Clean the build directory' });
    await expect(card).toContainText('rm -rf build');
    await card.getByRole('button', { name: 'Approve' }).click();
    await expect(card.getByText('approved')).toBeVisible();
    await expect(replies(page).last()).toContainText('Claude heard: this needs permission');

    await send(page, 'ask me a question');
    await page.getByRole('button', { name: 'Quick fix' }).click();
    await expect(replies(page).filter({ hasText: 'Going with: Quick fix' })).toBeVisible();
    await waitForState(request, session.id, 'idle');
  });

  test('it knows what a spoken message is, answers side questions and runs its commands', async ({ page, request }) => {
    const session = await startSession(request, { backend: 'claude', cwd: repo, prompt: 'show instructions', title: 'Claude knows' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    // The rule about spoken messages is part of its instructions.
    await expect(replies(page).first()).toContainText('was spoken in a live voice conversation');

    await send(page, '/ask what are you doing?');
    await expect(page.locator('.tcard-aside')).toContainText('Side answer (not remembered): what are you doing?');

    await composer(page).fill('/');
    await expect(page.getByRole('option', { name: /\/context/ })).toBeVisible();
    await composer(page).fill('');
    await send(page, '/context');
    await expect(page.getByText('Context: 12.5k of 200k tokens')).toBeVisible();

    // A message sent while it works waits for the turn to end.
    await send(page, 'a slow one');
    await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible();
    await composer(page).fill('queued after');
    await composer(page).press('Alt+Enter');
    await expect(said(page).filter({ hasText: 'queued after' })).toBeVisible();
    await expect(replies(page).filter({ hasText: 'Claude heard: queued after' })).toBeVisible({ timeout: 20_000 });
    // Stopping ends the turn without calling it a failure.
    await send(page, 'another slow one');
    await expect(page.getByRole('button', { name: 'Stop' })).toBeVisible();
    await page.getByRole('button', { name: 'Stop' }).click();
    await expect(page.locator('.note').filter({ hasText: 'Stopped' })).toBeVisible();
    await waitForState(request, session.id, 'idle');
  });

  test('Shepherd runs on Claude Code, with its own tools', async ({ request }) => {
    const shepherd = await startSession(request, { kind: 'orchestrator', fresh: true, backend: 'claude', prompt: 'list sessions', title: 'Shepherd on Claude' });
    await waitForState(request, shepherd.id, 'idle');
    // Its tools come from the host, over the control channel.
    expect(await events(request, shepherd.id)).toContain('Shepherd on Claude: ');
    expect(await events(request, shepherd.id)).toContain('Claude asks');

    // Its instructions are Shepherd's, and changes reach the open conversation
    // (the agent is attached again, resuming the same conversation).
    await api(request, 'post', `/api/sessions/${shepherd.id}/messages`, { text: 'show instructions' });
    await expect.poll(() => events(request, shepherd.id)).toContain('You are Shepherd');
    const skill = await request.put('/api/skills/claude-check', {
      headers: { origin: BASE_URL },
      data: { description: 'How to check Claude; use it when asked.', body: 'Check twice.' },
    });
    expect(skill.ok()).toBeTruthy();
    await waitForState(request, shepherd.id, 'idle');
    await api(request, 'post', `/api/sessions/${shepherd.id}/messages`, { text: 'show instructions again' });
    await expect.poll(() => events(request, shepherd.id), { timeout: 20_000 }).toContain('- claude-check: How to check Claude');

    // It starts coding sessions like any Shepherd.
    await api(request, 'post', `/api/sessions/${shepherd.id}/messages`, { text: `in ${path.basename(repo)} start: say hello` });
    await expect.poll(async () => (await api(request, 'get', '/api/sessions')).sessions.some((s: { parent_id: string }) => s.parent_id === shepherd.id)).toBe(true);
    await request.delete('/api/skills/claude-check', { headers: { origin: BASE_URL } });
    // Other tests expect to start their own Shepherd conversation.
    await api(request, 'delete', `/api/sessions/${shepherd.id}`);
  });

  test('the default agent is chosen in Settings', async ({ page }) => {
    await page.goto('/#/settings');
    const models = page.getByRole('region', { name: 'Models' });
    await expect(models.getByLabel('Shepherd: agent').locator('option')).toContainText(['The first agent that is ready', 'Claude Code', 'Test agent']);
    await models.getByLabel('Shepherd: agent').selectOption({ label: 'Claude Code' });
    await expect(models.getByLabel('Shepherd: model').locator('option')).toContainText(["The agent's default model", 'Fake Sonnet', 'Fake Haiku']);
    await models.getByRole('button', { name: 'Save' }).click();
    await expect(page.getByText('Saved.')).toBeVisible();
    // Put back what the other tests expect.
    await models.getByLabel('Shepherd: agent').selectOption({ label: 'Test agent' });
    await models.getByRole('button', { name: 'Save' }).click();
    await expect(page.getByText('Saved.').last()).toBeVisible();
  });
});
