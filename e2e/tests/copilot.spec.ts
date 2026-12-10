// GitHub Copilot's MCP servers and folder trust, with a scripted stand-in for
// the CLI (e2e/fake-copilot.mjs): a session has the servers the CLI has in a
// terminal, and asks about a folder the CLI would ask about there.
// And stopping a turn that runs a command: what it waited for goes with it.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, TMP } from '../playwright.config';
import { api, enrollWorker, makeRepo, openSession, png, projectFor, removeWorker, replies, send, sessionPanel, tellWithPicture, trace, traceOrder, waitForState } from '../support';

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

  test('a side question that needs a command is answered, with a read-only one', async ({ page, request }) => {
    const session = await start(request, plain, 'hello');
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await send(page, '/ask look up how many commits there are');
    // The first command is refused with a reason, so the agent goes on (a
    // refusal without one stopped it: "the agent gave no answer"); the
    // read-only one it tries next is allowed.
    const card = page.locator('.tcard-aside');
    await expect(card).toContainText('There are 3 commits (looked up with git log after a refusal).');
    // Nothing of it reached the session.
    await expect(page.locator('.tcard-pending')).toHaveCount(0);
    await expect(replies(page)).toHaveCount(1);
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

  test('a turn stopped while its command waits for approval leaves nothing to approve', async ({ page, request }) => {
    const session = await start(request, plain, 'run sleep 300', { permission_mode: 'ask' });
    await openSession(page, session.id);
    const pending = page.locator('.tcard-pending');
    const stop = page.getByRole('button', { name: 'Stop', exact: true });
    await expect(pending).toContainText('sleep 300');
    await stop.click();
    await waitForState(request, session.id, 'idle');
    await expect(page.locator('.tcard').filter({ hasText: 'sleep 300' })).toContainText('expired');
    // The next turn asks for its own command, and for nothing else.
    await send(page, 'run sleep 3');
    await expect(pending).toHaveCount(1);
    await expect(pending).toContainText('sleep 3');
    await expect(page.locator('.tcard').filter({ hasText: 'sleep 300' })).toContainText('expired');
    // Approved, the command runs: the session works, it does not wait for anyone.
    await pending.getByRole('button', { name: 'Approve' }).click();
    await waitForState(request, session.id, 'running');
    await expect(pending).toHaveCount(0);
    // And that turn is stopped as any other: the command does not run to its end.
    await stop.click();
    await waitForState(request, session.id, 'idle');
    await expect(stop).toHaveCount(0);
    await expect(replies(page)).toHaveCount(0);
    // A turn after two stopped ones is an ordinary turn.
    await send(page, 'run date');
    await pending.getByRole('button', { name: 'Approve' }).click();
    await expect(replies(page)).toContainText('Copilot ran: date');
    const states = (await trace(request, session.id)).filter((event) => event.kind === 'state').map((event) => event.data.state);
    expect(states).toEqual(['running', 'waiting', 'idle', 'running', 'waiting', 'running', 'idle', 'running', 'waiting', 'running', 'idle']);
  });

  test('a request the agent withdraws when its turn is stopped has expired', async ({ page, request }) => {
    const session = await start(request, plain, 'run sleep 300 early', { permission_mode: 'ask' });
    await openSession(page, session.id);
    await expect(page.locator('.tcard-pending')).toContainText('sleep 300 early');
    await page.getByRole('button', { name: 'Stop', exact: true }).click();
    await waitForState(request, session.id, 'idle');
    // Nobody denied it.
    const card = page.locator('.tcard').filter({ hasText: 'sleep 300 early' });
    await expect(card).toContainText('expired');
    await expect(card).not.toContainText('denied');
    const done = (await trace(request, session.id)).find((event) => event.kind === 'permission_done');
    expect(done?.data).toMatchObject({ allow: false, by: 'agent', expired: true });
  });

  test('a request the agent settles by itself is not waited for', async ({ page, request }) => {
    const session = await start(request, plain, 'run rm -rf / by the rules', { permission_mode: 'ask' });
    await openSession(page, session.id);
    await expect(replies(page)).toContainText('Copilot was not allowed to run: rm -rf / by the rules');
    await expect(page.locator('.tcard').filter({ hasText: 'rm -rf /' })).toContainText('denied');
    // While the agent went on by itself, the session did not say it waited.
    const events = await trace(request, session.id);
    const settled = events.findIndex((event) => event.kind === 'permission_done');
    expect(events[settled]!.data).toMatchObject({ allow: false, by: 'agent' });
    expect(events.slice(settled + 1).filter((event) => event.kind === 'state').map((event) => event.data.state)).toEqual(['running', 'idle']);
  });

  test('a turn the agent cannot stop says so and goes on', async ({ page, request }) => {
    const session = await start(request, plain, 'run unstoppable sleep 2', { permission_mode: 'auto' });
    await openSession(page, session.id);
    await page.getByRole('button', { name: 'Stop', exact: true }).click();
    await expect(page.locator('.tcard').filter({ hasText: 'could not stop: the command does not let go' })).toBeVisible();
    await expect(replies(page)).toContainText('Copilot ran: unstoppable sleep 2');
  });

  for (const [how, command, said] of [
    ['of that turn', 'run sleep 300 stuck', 'Stopped: the agent did not stop the turn, so the session let go of it'],
    ['at all', 'run sleep 300 frozen', 'Stopped: the Copilot CLI did not answer and was ended'],
  ] as const) {
    test(`a turn is stopped also when the agent does not answer ${how}`, async ({ page, request }) => {
      const session = await start(request, plain, command, { permission_mode: 'auto' });
      await openSession(page, session.id);
      await waitForState(request, session.id, 'running');
      await page.getByRole('button', { name: 'Stop', exact: true }).click();
      // Nobody waits for an agent that hangs: after a moment the session lets go of it.
      await waitForState(request, session.id, 'idle');
      await expect(page.getByText(said)).toBeVisible();
      // The next message attaches an agent again.
      await send(page, 'hello again');
      await expect(replies(page).last()).toContainText('Copilot heard: hello again');
      await waitForState(request, session.id, 'idle');
    });
  }
});
