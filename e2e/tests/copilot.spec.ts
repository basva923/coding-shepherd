// GitHub Copilot's MCP servers and folder trust, with a scripted stand-in for
// the CLI (e2e/fake-copilot.mjs): a session has the servers the CLI has in a
// terminal, and asks about a folder the CLI would ask about there.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, TMP } from '../playwright.config';
import { api, joinWorker, makeRepo, openSession, projectFor, send, stopWorkers, traceOrder, workerDir } from '../support';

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

  test.afterAll(() => stopWorkers());

  test('a session has the built-in and the own servers', async ({ page, request }) => {
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'copilot box' });
    worker = joinWorker(workerDir('copilot'), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!], {
      COPILOT_CLI_PATH: path.join(ROOT, 'fake-copilot.mjs'),
      COPILOT_HOME: home,
    }).id;
    const ready = async () => (await api<{ workers: { id: string; online: boolean; info: { backends: { name: string; ready: boolean }[] } }[] }>(request, 'get', '/api/workers')).workers.find((w) => w.id === worker && w.online)?.info.backends.some((b) => b.name === 'copilot' && b.ready);
    await expect.poll(ready, { timeout: 30_000 }).toBe(true);
    await openSession(page, (await start(request, plain, 'hello')).id);
    await expect(page.locator('.msg-assistant')).toContainText('Copilot heard: hello (servers: mine, github-mcp-server)');
  });

  test("a repository's servers wait for the folder to be trusted, also when tools are approved automatically", async ({ page, request }) => {
    const session = await start(request, repo, 'use the database', { permission_mode: 'auto' });
    await openSession(page, session.id);
    const card = page.locator('.tcard-pending');
    await expect(card).toContainText(`Trust ${repo}?`);
    await expect(card).toContainText('repo-db: npx -y repo-db');
    await expect(page.locator('.msg-assistant')).toHaveCount(0);
    await card.getByRole('button', { name: 'Approve' }).click();
    // What was said first is answered now, with the repository's servers.
    await expect(page.locator('.msg-assistant')).toContainText('Copilot heard: use the database (servers: mine, github-mcp-server, repo-db, broken-one)');
    await expect(page.getByText('The MCP server "broken-one" is not available: spawn nowhere ENOENT')).toHaveCount(1);
    // The CLI remembers: in its terminal, and in the next session here.
    expect(JSON.parse(fs.readFileSync(path.join(home, 'config.json'), 'utf8')).trustedFolders).toEqual([repo]);
    await openSession(page, (await start(request, repo, 'again')).id);
    await expect(page.locator('.msg-assistant')).toContainText('repo-db');
    await expect(page.locator('.tcard')).toHaveCount(0);
  });

  test('thoughts stay between the tool calls they came between', async ({ page, request }) => {
    // The page is open while the thoughts stream in.
    await openSession(page, (await start(request, plain, 'hello')).id);
    await expect(page.locator('.msg-assistant')).toContainText('Copilot heard: hello');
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
    await expect(page.locator('.msg-assistant').last()).toContainText('Copilot heard: think it through');
    expect(await turn()).toEqual(['reasoning', 'tools', 'reasoning', 'tools', 'assistant']);
  });

  test('a folder that is not trusted is worked in without them', async ({ page, request }) => {
    await openSession(page, (await start(request, other, 'carefully')).id);
    await page.locator('.tcard-pending').getByRole('button', { name: 'Deny' }).click();
    await expect(page.locator('.msg-assistant')).toContainText('Copilot heard: carefully (servers: mine, github-mcp-server)');
    await send(page, 'more');
    await expect(page.locator('.msg-assistant').last()).toContainText('Copilot heard: more (servers: mine, github-mcp-server)');

    // Leave no offline worker behind for the tests that count them.
    stopWorkers();
    await api(request, 'delete', `/api/workers/${worker}`);
  });
});
