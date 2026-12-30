// The projects' secrets: managed in one place, unlocked with a passkey, and
// in the environment of what runs in the projects they are shared with.
import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { api, enrollWorker, makeRepo, notice, openSession, projectFor, ran, removeWorker, send, startSession, tell, trace, waitForState } from '../support';
import { registrationToken } from '../global-setup';
import { DATA_DIR, STATE_FILE } from '../playwright.config';

const REST_SECONDS = 2;
const VALUE = 'sk_test_hunter2_$weird "value"';

/** A browser of its own, with a passkey whose authenticator has the PRF extension, signed in. */
async function ownBrowser(browser: Browser): Promise<{ context: BrowserContext; page: Page }> {
  const context = await browser.newContext({ storageState: { cookies: [], origins: [] } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send('WebAuthn.enable');
  await cdp.send('WebAuthn.addVirtualAuthenticator', {
    options: { protocol: 'ctap2', ctap2Version: 'ctap2_1', transport: 'internal', hasResidentKey: true, hasUserVerification: true, hasPrf: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  await page.goto('/');
  await page.getByRole('button', { name: 'New device? Use a registration token' }).click();
  await page.getByLabel('Registration token').fill(registrationToken());
  await page.getByRole('button', { name: 'Create passkey' }).click();
  await expect(page.getByRole('complementary', { name: 'Navigation' })).toBeVisible();
  return { context, page };
}

/** The processes on this machine that have a value in their environment. */
function holding(value: string): string[] {
  const found: string[] = [];
  for (const pid of fs.readdirSync('/proc').filter((name) => /^\d+$/.test(name))) {
    try {
      if (fs.readFileSync(`/proc/${pid}/environ`, 'latin1').includes(value)) found.push(fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').replace(/\0/g, ' '));
    } catch {
      /* it ended, or is not ours */
    }
  }
  return found;
}

/** What a session's agent says it was told: all it said since the last message. */
async function instructions(page: Page, id: string): Promise<string> {
  await tell(page.request, id, 'show instructions');
  const events = await trace(page.request, id);
  return events.slice(events.findLastIndex((e) => e.kind === 'user')).filter((e) => e.kind === 'assistant').map((e) => e.data.text).join('\n');
}

const vault = (page: Page) => api<{ vault: any }>(page.request, 'get', '/api/bootstrap').then((boot) => boot.vault);

test.describe('secrets', () => {
  test.describe.configure({ mode: 'serial' });
  let context: BrowserContext;
  let page: Page;
  let workerId = '';
  let shop = { id: '', dir: '' };
  let blog = { id: '', dir: '' };
  let recovery = '';

  test.beforeAll(async ({ browser }) => {
    ({ context, page } = await ownBrowser(browser));
    const env = { SHEPHERD_SECRETS_REST_SECONDS: String(REST_SECONDS), CLAUDE_CLI_PATH: path.join(import.meta.dirname, '../fake-claude.mjs'), CLAUDE_CONFIG_DIR: path.join(DATA_DIR, '../claude-secrets'), COPILOT_CLI_PATH: path.join(import.meta.dirname, '../fake-copilot.mjs'), COPILOT_HOME: path.join(DATA_DIR, '../copilot-secrets') };
    workerId = (await enrollWorker(page.request, 'secrets-box', [], env)).id;
    const agents = async () => (await api<{ workers: any[] }>(page.request, 'get', '/api/workers')).workers.find((w) => w.id === workerId)?.info.backends.filter((b: any) => b.ready).map((b: any) => b.name);
    await expect.poll(agents, { timeout: 30_000 }).toEqual(expect.arrayContaining(['copilot', 'claude']));
    shop = await projectFor(page.request, makeRepo('secret-shop'), workerId);
    blog = await projectFor(page.request, makeRepo('secret-blog'), workerId);
  });

  test.afterAll(async ({ browser }) => {
    const owner = await browser.newContext({ storageState: STATE_FILE });
    await owner.request.delete('/api/vault', { headers: { origin: new URL(page.url()).origin } });
    await removeWorker(owner.request, workerId);
    const { passkeys } = await api<{ passkeys: { id: string; name: string }[] }>(owner.request, 'get', '/api/auth/passkeys');
    for (const passkey of passkeys) if (passkey.name !== 'software key') await api(owner.request, 'delete', `/api/auth/passkeys/${passkey.id}`);
    await owner.close();
    await context.close();
  });

  test('a passkey sets them up, and they are stored encrypted', async () => {
    await page.goto('/#/settings/secrets');
    await page.getByRole('button', { name: 'Set up with a passkey' }).click();
    const dialog = page.getByRole('dialog', { name: 'Your recovery code' });
    recovery = (await dialog.locator('code').textContent())!;
    expect(recovery).toMatch(/^([0-9A-Z]{4}-){6}[0-9A-Z]{4}$/);
    await dialog.getByRole('button', { name: 'I have kept it' }).click();
    await expect(page.getByRole('heading', { name: /Unlocked until/ })).toBeVisible();

    await page.getByRole('button', { name: 'Add a secret' }).click();
    const form = page.getByRole('dialog', { name: 'Add a secret' });
    await form.getByLabel('Name', { exact: true }).fill('ANTHROPIC_API_KEY');
    await form.getByLabel('Value').fill(VALUE);
    await form.getByLabel('Note').fill('Test account');
    await form.getByRole('button', { name: /^secret-shop/ }).click();
    // One that would become the agent's own key is refused, with a way out.
    await form.getByRole('button', { name: 'Save' }).click();
    await expect(form.getByRole('alert')).toContainText('APP_ANTHROPIC_API_KEY');
    await form.getByLabel('Name', { exact: true }).fill('STRIPE_KEY');
    await form.getByRole('button', { name: 'Save' }).click();
    const row = page.getByRole('listitem', { name: 'STRIPE_KEY' });
    await expect(row).toContainText('Test account');
    await expect(row).toContainText('secret-shop');
    await expect(row).not.toContainText(VALUE);
    await row.getByRole('button', { name: 'Show the value' }).click();
    await expect(row).toContainText(VALUE);

    // Nothing of it is on the server's disk.
    for (const file of fs.readdirSync(DATA_DIR).filter((name) => name.startsWith('shepherd.db'))) {
      expect(fs.readFileSync(path.join(DATA_DIR, file)).includes('hunter2'), file).toBe(false);
    }
  });

  test('a .env file is imported, and one secret serves several projects', async () => {
    await page.getByRole('button', { name: 'Import .env' }).click();
    const form = page.getByRole('dialog', { name: 'Import a .env file' });
    await form.getByLabel('Contents of the file').fill('# the database\nexport DATABASE_URL="postgres://dev:pw@db/dev"\nEMPTY=\nSTRIPE_KEY=other');
    await form.getByRole('button', { name: /^secret-shop/ }).click();
    await form.getByRole('button', { name: 'Import' }).click();
    await expect(form.getByRole('alert')).toContainText('already has a secret called STRIPE_KEY');
    expect((await vault(page)).secrets).toHaveLength(1);
    await form.getByLabel('Contents of the file').fill('DATABASE_URL="postgres://dev:pw@db/dev"\nEMPTY=');
    await form.getByRole('button', { name: 'Import' }).click();
    await expect(notice(page, '1 secret added')).toBeVisible();

    const row = page.getByRole('listitem', { name: 'DATABASE_URL' });
    await row.getByRole('button', { name: 'Change' }).click();
    const edit = page.getByRole('dialog', { name: 'Change DATABASE_URL' });
    await edit.getByRole('button', { name: /^secret-blog/ }).click();
    await edit.getByRole('button', { name: 'Save' }).click();
    await expect(row).toContainText('secret-blog');
    await page.getByLabel('Show the secrets of').selectOption({ label: await page.locator('option', { hasText: 'secret-blog' }).first().innerText() });
    await expect(page.getByRole('listitem', { name: 'STRIPE_KEY' })).toHaveCount(0);
    await expect(row).toBeVisible();
  });

  test('agents, commands and terminals have those of their project, and no others', async () => {
    const show = 'printf "%s|%s" "$STRIPE_KEY" "$DATABASE_URL"';
    const output = async (id: string) => (await trace(page.request, id)).findLast((event) => event.kind === 'tool_end')!.data.output;
    for (const backend of ['mock', 'claude', 'copilot']) {
      const one = await startSession(page.request, { project_id: shop.id, backend, title: `Shop ${backend}` });
      await waitForState(page.request, one.id, 'idle');
      await tell(page.request, one.id, `run: ${show}`);
      expect(await output(one.id), backend).toBe(`${VALUE}|postgres://dev:pw@db/dev`);
      const told = await instructions(page, one.id);
      expect(told).toContain('- STRIPE_KEY: Test account');
      expect(told).not.toContain('hunter2');

      const other = await startSession(page.request, { project_id: blog.id, backend, title: `Blog ${backend}` });
      await waitForState(page.request, other.id, 'idle');
      await tell(page.request, other.id, `run: ${show}`);
      expect(await output(other.id), backend).toBe('|postgres://dev:pw@db/dev');
    }
    // A session in a worktree of its own works in another folder, for the same project.
    const tree = await startSession(page.request, { project_id: shop.id, worktree: true, title: 'Shop worktree' });
    await waitForState(page.request, tree.id, 'idle');
    await openSession(page, tree.id);
    await send(page, `!${show}`);
    await expect(ran(page, 'printf')).toContainText(`${VALUE}|postgres`);
    // A terminal is a shell with them.
    await openSession(page, tree.id, 'terminal');
    await page.getByRole('button', { name: 'Open a terminal' }).click();
    await expect(page.locator('.term')).toContainText('$');
    await page.getByRole('textbox', { name: 'Terminal' }).focus();
    await page.keyboard.type('echo "db=$DATABASE_URL"');
    await page.keyboard.press('Enter');
    await expect(page.locator('.term')).toContainText('db=postgres://dev:pw@db/dev');
    const { terminal } = await api<{ terminal: { id: string } }>(page.request, 'get', `/api/sessions/${tree.id}/terminal`);
    await api(page.request, 'delete', `/api/terminals/${terminal.id}`);
    // Used is written down; what was used is not.
    const { entries } = await api<{ entries: { action: string; detail: string }[] }>(page.request, 'get', '/api/audit');
    expect(entries.some((e) => e.action === 'secrets.used' && e.detail.includes('STRIPE_KEY'))).toBe(true);
    expect(JSON.stringify(entries)).not.toContain('hunter2');
  });

  test('locking leaves work alone, and what is done lets go of them', async () => {
    // One session at work, and one that left something running.
    const busy = await startSession(page.request, { project_id: shop.id, backend: 'claude', title: 'Busy', prompt: 'run: sleep 9; printf "still $STRIPE_KEY"' });
    const left = await startSession(page.request, { project_id: shop.id, backend: 'claude', title: 'Left running' });
    await waitForState(page.request, left.id, 'idle');
    await tell(page.request, left.id, 'run: sleep 8 </dev/null >/dev/null 2>&1 &');
    // Copilot sessions with secrets have a process each: it goes as well.
    const copilot = await startSession(page.request, { project_id: shop.id, backend: 'copilot', title: 'Copilot at work', prompt: 'run: sleep 7; printf "still $STRIPE_KEY"' });
    await waitForState(page.request, copilot.id, 'running');
    await waitForState(page.request, busy.id, 'running');

    await page.goto('/#/settings/secrets');
    await page.getByRole('button', { name: 'Lock', exact: true }).click();
    await expect(page.getByRole('heading', { name: 'Locked' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Add a secret' })).toBeDisabled();
    const id = (await vault(page)).secrets.find((s: any) => s.name === 'STRIPE_KEY').id;
    const headers = { origin: new URL(page.url()).origin };
    expect((await page.request.post(`/api/vault/secrets/${id}/value`, { headers })).status()).toBe(423);
    expect((await page.request.patch(`/api/vault/secrets/${id}`, { headers, data: { projects: [blog.id] } })).status()).toBe(423);

    // The work that was under way goes on, and still has them.
    await waitForState(page.request, busy.id, 'idle');
    expect((await trace(page.request, busy.id)).findLast((e) => e.kind === 'tool_end')!.data.output).toBe(`still ${VALUE}`);
    await waitForState(page.request, copilot.id, 'idle');
    expect((await trace(page.request, copilot.id)).findLast((e) => e.kind === 'tool_end')!.data.output).toBe(`still ${VALUE}`);
    // Then no process on the machine has them any more.
    await expect.poll(() => holding('hunter2'), { timeout: 40_000 }).toEqual([]);

    // The session goes on without them, and its agent knows.
    await tell(page.request, busy.id, 'run: printf "now [$STRIPE_KEY]"');
    expect((await trace(page.request, busy.id)).findLast((e) => e.kind === 'tool_end')!.data.output).toBe('now []');
    expect(await instructions(page, busy.id)).toContain('are not set now (they are locked');
    // The owner is told, wherever they are; unlocking there helps that session.
    const prompt = page.getByRole('dialog', { name: 'Secrets are locked' });
    await expect(prompt).toContainText('works without its secrets');
    await prompt.getByRole('button', { name: 'Unlock' }).click();
    await expect(prompt).toHaveCount(0);
    await tell(page.request, busy.id, 'run: printf "again [$STRIPE_KEY]"');
    expect((await trace(page.request, busy.id)).findLast((e) => e.kind === 'tool_end')!.data.output).toBe(`again [${VALUE}]`);
  });

  test('signing in unlocks them, and signing out locks them', async ({ browser }) => {
    // The other sign-ins of this account are over: this browser is the last one.
    await api(page.request, 'post', '/api/vault/lock');
    await page.goto('/#/settings');
    await page.getByRole('button', { name: 'Sign out', exact: true }).click();
    await page.getByRole('button', { name: 'Sign in with passkey' }).click();
    await page.goto('/#/settings/secrets');
    await expect(page.getByRole('heading', { name: /Unlocked until/ })).toBeVisible();

    // Someone signed in with another passkey does not get in with it.
    const owner = await browser.newContext({ storageState: STATE_FILE });
    const headers = { origin: new URL(page.url()).origin };
    await api(owner.request, 'post', '/api/vault/lock');
    const { passkeys } = await vault(page);
    const wrong = { credential_id: passkeys[0], prf: Buffer.alloc(32, 7).toString('base64url') };
    expect((await owner.request.post('/api/vault/unlock', { headers, data: wrong })).status()).toBe(403);
    expect((await owner.request.post('/api/vault/unlock', { headers, data: { recovery: 'AAAA-AAAA' } })).status()).toBe(403);
    await owner.close();
  });

  test('the recovery code unlocks them too, and a new one replaces it', async () => {
    await page.goto('/#/settings/secrets');
    await expect(page.getByRole('heading', { name: 'Locked' })).toBeVisible();
    await page.getByRole('button', { name: 'Use the recovery code' }).click();
    await page.getByRole('textbox', { name: 'Recovery code' }).fill(recovery.toLowerCase());
    await page.getByRole('button', { name: 'Unlock', exact: true }).click();
    await expect(page.getByRole('heading', { name: /Unlocked until/ })).toBeVisible();
    page.once('dialog', (dialog) => void dialog.accept());
    await page.getByRole('button', { name: 'New recovery code' }).click();
    await page.getByRole('dialog', { name: 'Your recovery code' }).getByRole('button', { name: 'I have kept it' }).click();
    await api(page.request, 'post', '/api/vault/lock');
    const old = await page.request.post('/api/vault/unlock', { headers: { origin: new URL(page.url()).origin }, data: { recovery } });
    expect(old.status()).toBe(403);
  });
});
