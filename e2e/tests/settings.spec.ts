// Settings: updates and what's new, appearance, typing, passkeys, the log.
import { expect, test } from '@playwright/test';
import { api, composer, makeRepo, notice, openSession, replies, restoreSettings, sessionPanel, settingsNow, startSession, waitForState } from '../support';

// These tests change the owner's settings. One that fails half way must not
// leave them changed for every test that runs after it.
let baseline: Record<string, unknown> = {};
test.beforeAll(async ({ request }) => {
  baseline = await settingsNow(request);
});
test.afterEach(({ request }) => restoreSettings(request, baseline));

test('updates: the running version, what is available and what is new', async ({ page }) => {
  await page.goto('/#/settings');
  const updates = page.getByRole('region', { name: 'Updates' });
  await expect(updates.getByText(/You are running Coding Shepherd \d+\.\d+\.\d+/)).toBeVisible();
  await updates.getByRole('button', { name: 'Check for updates' }).click();
  // The test release feed announces a newer version with its notes.
  await expect(updates.getByText('Version 99.0.0 is available.')).toBeVisible();
  await expect(updates.getByText('A feature from the future, announced by the test feed.')).toBeVisible();
  // This copy was not installed by the installer, so it does not offer to replace itself.
  await expect(updates.getByRole('button', { name: 'Update now' })).toHaveCount(0);

  await updates.getByRole('button', { name: 'What’s new' }).click();
  const log = updates.locator('.changelog').last();
  await expect(log.getByRole('heading', { name: /0\.3\.0/ })).toBeVisible();
  await expect(log.getByRole('heading', { name: 'Added' }).first()).toBeVisible();
  await updates.getByRole('button', { name: 'Hide what’s new' }).click();
  await expect(updates.locator('.changelog').filter({ hasText: '0.1.0' })).toHaveCount(0);
});

test('the theme can be forced and is remembered', async ({ page }) => {
  await page.goto('/#/settings');
  const html = page.locator('html');
  await expect(html).not.toHaveAttribute('data-theme', /.+/);
  const background = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  await page.getByRole('tab', { name: 'Dark' }).click();
  await expect(html).toHaveAttribute('data-theme', 'dark');
  const dark = await background();
  await page.getByRole('tab', { name: 'Light' }).click();
  await expect(html).toHaveAttribute('data-theme', 'light');
  expect(await background()).not.toBe(dark);
  await page.reload();
  await expect(html).toHaveAttribute('data-theme', 'light');
  await page.getByRole('tab', { name: 'System' }).click();
  await expect(html).not.toHaveAttribute('data-theme', /.+/);
});

test('Enter can be made to break the line instead of sending', async ({ page, request }) => {
  const session = await startSession(request, { cwd: makeRepo('typing'), title: 'Typing' });
  await page.goto('/#/settings');
  await page.getByText('Enter sends the message').click();
  await expect(page.getByText('Enter starts a new line; Ctrl+Enter sends')).toBeVisible();
  await openSession(page, session.id);
  await expect(page.locator('.composer-hint')).toContainText('Ctrl+Enter to send');
  await composer(page).pressSequentially('one');
  await composer(page).press('Enter');
  await composer(page).pressSequentially('two');
  await expect(composer(page)).toHaveValue('one\ntwo');
  await composer(page).press('Control+Enter');
  await expect(replies(page)).toContainText('two');
  await waitForState(request, session.id, 'idle');
  await page.goto('/#/settings');
  await page.getByText('Enter sends the message').click();
  await expect(page.getByText('Shift+Enter starts a new line')).toBeVisible();
});

test('passkeys, notifications and the security log', async ({ page, context }) => {
  await context.grantPermissions(['notifications']);
  await page.goto('/#/settings');
  const passkeys = page.getByRole('region', { name: 'Passkeys' });
  await expect(passkeys.getByText('software key')).toBeVisible();
  // The only passkey cannot be removed.
  await expect(passkeys.getByRole('button', { name: 'Remove this passkey' }).first()).toBeDisabled();

  const notifications = page.getByRole('region', { name: 'Notifications' });
  await notifications.getByText('Notify me on this device').click();
  await expect(notifications.getByRole('switch')).toBeChecked();
  await notifications.getByText('Notify me on this device').click();
  await expect(notifications.getByRole('switch')).not.toBeChecked();

  const log = page.getByRole('region', { name: 'Security log' });
  await log.getByRole('button', { name: 'Show the log' }).click();
  await expect(log.getByText('passkey.created').first()).toBeVisible();

  const voice = page.getByRole('region', { name: 'Voice' });
  await expect(voice.getByText('audio is not sent to any third party')).toBeVisible();
});

test('GitHub Copilot and Claude Code are offered as the default agent', async ({ page }) => {
  await page.goto('/#/settings');
  const models = page.getByRole('region', { name: 'Models' });
  for (const label of ['Coding sessions: agent', 'Shepherd: agent']) {
    await expect(models.getByLabel(label).locator('option')).toHaveText([/^The first agent that is ready/, /^GitHub Copilot/, /^Claude Code/, /^Test agent/]);
  }
  // (The tests run on the test agent: global-setup made it the default.)
  await expect(models.getByLabel('Coding sessions: agent')).toHaveValue('mock');
  await models.getByLabel('Coding sessions: agent').selectOption({ label: 'Claude Code' });
  await models.getByLabel('Shepherd: agent').selectOption({ label: 'GitHub Copilot' });
  await models.getByRole('button', { name: 'Save' }).click();
  await expect(notice(page, 'Saved.')).toBeVisible();
  await page.reload();
  await expect(models.getByLabel('Coding sessions: agent')).toHaveValue('claude');
  await expect(models.getByLabel('Shepherd: agent')).toHaveValue('copilot');
  await models.getByLabel('Coding sessions: agent').selectOption('mock');
  await models.getByLabel('Shepherd: agent').selectOption('mock');
  await models.getByRole('button', { name: 'Save' }).click();
  await expect(models.getByRole('button', { name: 'Save' })).toBeDisabled();
});

test('default models are set once and shown when a session starts', async ({ page, request }) => {
  const repo = makeRepo('defaults');
  const seed = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Defaults seed' });
  await waitForState(request, seed.id, 'idle');
  await page.goto('/#/settings');
  const models = page.getByRole('region', { name: 'Models' });
  await expect(models.getByLabel('Coding sessions: model')).toHaveValue('');
  await expect(models.getByRole('button', { name: 'Save' })).toBeDisabled();
  await models.getByLabel('Coding sessions: model').selectOption('mock-2');
  await models.getByLabel('Coding sessions: reasoning').selectOption('high');
  await models.getByLabel('Shepherd: model').selectOption('mock-1');
  await models.getByRole('button', { name: 'Save' }).click();
  await expect(notice(page, 'Saved.')).toBeVisible();

  // The new-session dialog starts from them, and says so.
  await page.keyboard.press('n');
  const dialog = page.getByRole('dialog', { name: 'New session' });
  await expect(dialog.getByLabel('Model')).toHaveValue('mock-2');
  await expect(dialog.getByLabel('Reasoning')).toHaveValue('high');
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  // A session started without a choice (by the API, by Shepherd) gets them too.
  const plain = await startSession(request, { cwd: repo, title: 'Plain start' });
  expect((await (await request.get(`/api/sessions/${plain.id}/events?limit=1`)).json()).session.spec).toMatchObject({ model: 'mock-2', effort: 'high' });
  // A new Shepherd conversation uses its own default.
  await page.getByRole('button', { name: 'New Shepherd conversation' }).click();
  await expect(sessionPanel(page).getByLabel('Model')).toHaveValue('mock-1');

  // They survive a reload, and can be taken back.
  await page.goto('/#/settings');
  await page.reload();
  await expect(models.getByLabel('Coding sessions: model')).toHaveValue('mock-2');
  await models.getByLabel('Coding sessions: model').selectOption('');
  await models.getByLabel('Shepherd: model').selectOption('');
  await models.getByRole('button', { name: 'Save' }).click();
  await expect(models.getByRole('button', { name: 'Save' })).toBeDisabled();
  await page.keyboard.press('n');
  await expect(dialog.getByLabel('Model')).toHaveValue('mock-1');
});

test('Shepherd is given standing instructions and a context limit', async ({ page, request }) => {
  // A conversation that is open, and in use, before anything changes.
  const conversation = await startSession(request, { kind: 'orchestrator', fresh: true, prompt: 'show instructions', title: 'Standing' });
  await waitForState(request, conversation.id, 'idle');
  await page.goto('/#/settings');
  const shepherd = page.getByRole('region', { name: 'Shepherd' });
  await expect(shepherd.getByLabel('Compact the conversation beyond this many tokens')).toHaveValue('60000');
  await expect(shepherd.getByRole('switch', { name: /Shepherd may approve tool requests/ })).not.toBeChecked();
  await shepherd.getByLabel('Standing instructions').fill('Always answer in Dutch.');
  await shepherd.getByLabel('Compact the conversation beyond this many tokens').fill('500');
  await shepherd.getByRole('button', { name: 'Save' }).click();
  await expect(shepherd.getByRole('alert')).toContainText('leaves Shepherd nothing to work with');
  await shepherd.getByLabel('Compact the conversation beyond this many tokens').fill('80000');
  await shepherd.getByRole('button', { name: 'Save' }).click();
  await expect(shepherd.getByRole('alert')).toHaveCount(0);
  await expect(shepherd.getByRole('button', { name: 'Save' })).toBeDisabled();

  // Shepherd works under them from its next message, also in the conversation that was already open.
  await openSession(page, conversation.id);
  await expect(replies(page)).toHaveCount(1);
  await expect(replies(page).last()).toContainText('what and why, never how');
  await expect(replies(page).last()).not.toContainText('Always answer in Dutch.');
  await composer(page).fill('show instructions');
  await composer(page).press('Enter');
  await expect(replies(page)).toHaveCount(2);
  await expect(replies(page).last()).toContainText('Always answer in Dutch.');
  await expect(replies(page).last()).toContainText('what and why, never how');

  await page.goto('/#/settings');
  await shepherd.getByLabel('Standing instructions').fill('');
  await shepherd.getByLabel('Compact the conversation beyond this many tokens').fill('60000');
  await shepherd.getByRole('button', { name: 'Save' }).click();
  await expect(shepherd.getByRole('button', { name: 'Save' })).toBeDisabled();
  await api(request, 'delete', `/api/sessions/${conversation.id}`);
});

test('a network proxy is checked before it is stored', async ({ page }) => {
  await page.goto('/#/settings');
  const network = page.getByRole('region', { name: 'Network' });
  await expect(network.getByText('HTTPS_PROXY')).toBeVisible();
  await network.getByLabel('HTTPS proxy').fill('socks5://proxy.example.com:1080');
  await network.getByRole('button', { name: 'Save' }).click();
  await expect(network.getByRole('alert')).toContainText('socks5:// proxies are not supported');
  await network.getByLabel('HTTPS proxy').fill('http://proxy.example.com:3128');
  await network.getByLabel('No proxy for').fill('localhost,.internal.example.com');
  await network.getByRole('button', { name: 'Save' }).click();
  await expect(network.getByRole('alert')).toHaveCount(0);
  await page.reload();
  await expect(network.getByLabel('HTTPS proxy')).toHaveValue('http://proxy.example.com:3128');
  await expect(network.getByLabel('No proxy for')).toHaveValue('localhost,.internal.example.com');
  // Back to none, so nothing else in this run goes looking for that proxy.
  await network.getByLabel('HTTPS proxy').fill('');
  await network.getByLabel('No proxy for').fill('');
  await network.getByRole('button', { name: 'Save' }).click();
  await expect(network.getByRole('button', { name: 'Save' })).toBeDisabled();
  const log = page.getByRole('region', { name: 'Security log' });
  await log.getByRole('button', { name: 'Show the log' }).click();
  await expect(log.getByText('settings.changed').first()).toBeVisible();
});

test('other browsers can be signed out', async ({ page }) => {
  await page.goto('/#/settings');
  const passkeys = page.getByRole('region', { name: 'Passkeys' });
  await passkeys.getByRole('button', { name: 'Sign out everywhere else' }).click();
  await expect(notice(page, /No other browser was signed in|Signed out \d+ other browser/)).toBeVisible();
  // This browser stays signed in.
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();
});
