// GitHub Copilot's MCP servers and folder trust, with a scripted stand-in for
// the CLI (e2e/fake-copilot.mjs): a session has the servers the CLI has in a
// terminal, and asks about a folder the CLI would ask about there.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, TMP } from '../playwright.config';
import { api, enrollWorker, makeRepo, openSession, png, projectFor, removeWorker, replies, send, sessionPanel, tellWithPicture, traceOrder, waitForState } from '../support';

test.describe('copilot as in a terminal', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(60_000);
  const home = path.join(TMP, `copilot-${Date.now().toString(36)}`);
  const plain = makeRepo('copilot-plain');
  const repo = makeRepo('copilot-mcp', { '.mcp.json': JSON.stringify({ mcpServers: { 'repo-db': { command: 'npx', args: ['-y', 'repo-db'] }, 'broken-one': { command: 'nowhere' } } }) });
  const other = makeRepo('copilot-other', { '.mcp.json': JSON.stringify({ mcpServers: { 'other-db': { command: 'npx' } } }) });
  let worker = '';

  const start = async (request: import('@playwright/test').APIRequestContext, dir: string, prompt: string, extra: Record<string, unknown> = {}) =>
    api<{ id: string }>(request, 'post', '/api/sessions', { project_id: (await projectFor(request, dir, worker)).id, backend: 'copilot', prompt, ...extra });

  test.afterAll(({ request }) => removeWorker(request, worker));

  test('a session has the built-in and the own servers', async ({ page, request }) => {
    worker = (await enrollWorker(request, 'copilot box', [], { COPILOT_CLI_PATH: path.join(ROOT, 'fake-copilot.mjs'), COPILOT_HOME: home })).id;
    const ready = async () => (await api<{ workers: { id: string; online: boolean; info: { backends: { name: string; ready: boolean }[] } }[] }>(request, 'get', '/api/workers')).workers.find((w) => w.id === worker && w.online)?.info.backends.some((b) => b.name === 'copilot' && b.ready);
    await expect.poll(ready, { timeout: 30_000 }).toBe(true);
    await openSession(page, (await start(request, plain, 'hello')).id);
    await expect(replies(page)).toContainText('Copilot heard: hello (servers: mine, github-mcp-server)');
  });

  test('a picture sent with a message reaches it as an attachment', async ({ page, request }) => {
    const session = await start(request, plain, 'hello');
    await waitForState(request, session.id, 'idle');
    const screenshot = png(32, 24);
    await tellWithPicture(request, session.id, 'what is on this', screenshot);
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText(`Copilot heard: what is on this [with 1 attachment: picture-1.png: image/png, ${screenshot.length} bytes]`);
  });

  test("a repository's servers wait for the folder to be trusted, also when tools are approved automatically", async ({ page, request }) => {
    const session = await start(request, repo, 'use the database', { permission_mode: 'auto' });
    await openSession(page, session.id);
    const card = page.locator('.tcard-pending');
    await expect(card).toContainText(`Trust ${repo}?`);
    await expect(card).toContainText('repo-db: npx -y repo-db');
    await expect(replies(page)).toHaveCount(0);
    await card.getByRole('button', { name: 'Approve' }).click();
    // What was said first is answered now, with the repository's servers.
    await expect(replies(page)).toContainText('Copilot heard: use the database (servers: mine, github-mcp-server, repo-db, broken-one)');
    await expect(page.getByText('The MCP server "broken-one" is not available: spawn nowhere ENOENT')).toHaveCount(1);
    // The CLI remembers: in its terminal, and in the next session here.
    expect(JSON.parse(fs.readFileSync(path.join(home, 'config.json'), 'utf8')).trustedFolders).toEqual([repo]);
    await openSession(page, (await start(request, repo, 'again')).id);
    await expect(replies(page)).toContainText('repo-db');
    await expect(page.locator('.tcard')).toHaveCount(0);
  });

  test('thoughts stay between the tool calls they came between', async ({ page, request }) => {
    // The page is open while the thoughts stream in.
    await openSession(page, (await start(request, plain, 'hello')).id);
    await expect(replies(page)).toContainText('Copilot heard: hello');
    await send(page, 'think it through');
    const turn = async () => {
      const order = await traceOrder(page);
      return order.slice(order.lastIndexOf('user') + 1);
    };
    // While the turn runs: each thought once, where it was thought.
    await expect.poll(turn).toEqual(['reasoning', 'tools', 'reasoning', 'tools']);
    await expect(page.locator('.reasoning').first()).toContainText('I should list the files first.');
    await expect(page.locator('.reasoning').last()).toContainText('I should read the files first.');
    await expect(page.locator('.reasoning').filter({ hasText: 'Thinking…' })).toHaveCount(0);
    await expect(replies(page).last()).toContainText('Copilot heard: think it through');
    expect(await turn()).toEqual(['reasoning', 'tools', 'reasoning', 'tools', 'assistant']);
  });

  test('a model with a long-context tier runs with the window chosen for it', async ({ page, request }) => {
    const session = await start(request, plain, 'hello', { model: 'big', context_tier: 'long_context' });
    await openSession(page, session.id);
    const panel = sessionPanel(page);
    await expect(panel.getByLabel('Context window').locator('option')).toHaveText(['264k tokens', '1M tokens']);
    await expect(panel.getByLabel('Context window')).toHaveValue('long_context');
    await expect(panel.getByText('Context 5.0k of 1.00M tokens')).toBeVisible();
    // Switched while it runs, the next turn has the smaller window.
    await panel.getByLabel('Context window').selectOption('default');
    await waitForState(request, session.id, 'idle');
    await send(page, 'smaller now');
    await expect(replies(page).last()).toContainText('Copilot heard: smaller now');
    await expect(panel.getByText('Context 5.0k of 264k tokens')).toBeVisible();
  });

  test('a folder that is not trusted is worked in without them', async ({ page, request }) => {
    await openSession(page, (await start(request, other, 'carefully')).id);
    await page.locator('.tcard-pending').getByRole('button', { name: 'Deny' }).click();
    await expect(replies(page)).toContainText('Copilot heard: carefully (servers: mine, github-mcp-server)');
    await send(page, 'more');
    await expect(replies(page).last()).toContainText('Copilot heard: more (servers: mine, github-mcp-server)');
  });
});
