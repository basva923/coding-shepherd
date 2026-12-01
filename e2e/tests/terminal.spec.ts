// Conversations held by an agent's own CLI, next to the worker: started in a
// terminal before the worker joined, and continued there afterwards. The
// transcripts are written here in Claude Code's own format; the agent that
// continues them is the scripted stand-in (e2e/fake-claude.mjs).
import { expect, test } from '@playwright/test';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { FAKE_CLAUDE, TMP } from '../playwright.config';
import { api, joinWorker, makeRepo, openSession, png, send, stopWorkers, workerDir } from '../support';

/** A conversation as Claude Code keeps it: one JSON entry per line. */
function conversation(claudeDir: string, cwd: string, id = crypto.randomUUID()) {
  const file = path.join(claudeDir, 'projects', cwd.replace(/[^a-zA-Z0-9]/g, '-'), `${id}.jsonl`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const write = (minutesAgo: number, entries: Record<string, unknown>[]) => {
    const timestamp = new Date(Date.now() - minutesAgo * 60_000).toISOString();
    const lines = entries.map((entry) => JSON.stringify({ isSidechain: false, cwd, sessionId: id, timestamp, uuid: crypto.randomUUID(), ...entry }));
    fs.appendFileSync(file, lines.map((line) => `${line}\n`).join(''));
  };
  const say = (minutesAgo: number, user: string, assistant: string) =>
    write(minutesAgo, [
      { type: 'user', message: { role: 'user', content: user } },
      {
        type: 'assistant',
        message: { id: `msg_${crypto.randomUUID()}`, model: 'claude-sonnet-5-5', role: 'assistant', content: [{ type: 'text', text: assistant }], usage: { input_tokens: 5, output_tokens: 9 } },
      },
    ]);
  return { id, file, write, say };
}

interface Row {
  id: string;
  title: string;
  state: string;
  worker_id: string;
  project_id: string | null;
  archived_at: number | null;
  spec: { resume?: string; backend: string };
}

test.describe('conversations from the terminal', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(90_000);
  test.afterAll(() => stopWorkers());

  const repo = makeRepo('terminal');
  const claudeDir = path.join(TMP, `claude-terminal-${Date.now().toString(36)}`);
  const recent = conversation(claudeDir, repo);
  const older = [1, 2, 3, 4, 5].map(() => conversation(claudeDir, repo));
  const inner = path.join(repo, 'packages', 'inner');
  const elsewhere = conversation(claudeDir, makeRepo('elsewhere'));
  let worker = '';
  let session = '';

  const sessionsOf = async (request: import('@playwright/test').APIRequestContext) =>
    ((await api<{ sessions: Row[] }>(request, 'get', '/api/sessions')).sessions ?? []).filter((s) => s.worker_id === worker);
  const trace = async (request: import('@playwright/test').APIRequestContext) =>
    (await api<{ events: { kind: string; data: Record<string, unknown> }[] }>(request, 'get', `/api/sessions/${session}/events?limit=500`)).events;

  test('the conversations already held in a project come along with it', async ({ page, request }) => {
    recent.say(2 * 24 * 60, 'add a health check endpoint', 'Added a /health endpoint.');
    recent.write(2 * 24 * 60, [{ type: 'custom-title', customTitle: 'Health check' }]);
    older.forEach((old, i) => old.say((40 + i) * 24 * 60, `old task ${i + 1}`, 'Done.'));
    fs.mkdirSync(inner, { recursive: true });
    elsewhere.say(60, 'not in this project', 'Right.');

    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'terminal box' });
    // The machine joins with the folder as its project.
    worker = joinWorker(workerDir('terminal'), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!, '--project', repo], {
      CLAUDE_CLI_PATH: FAKE_CLAUDE,
      CLAUDE_CONFIG_DIR: claudeDir,
    }).id;

    await expect.poll(async () => (await sessionsOf(request)).map((s) => s.title).sort(), { timeout: 30_000 }).toEqual(['Health check', 'old task 1', 'old task 2', 'old task 3', 'old task 4', 'old task 5']);
    const rows = await sessionsOf(request);
    const health = rows.find((s) => s.title === 'Health check')!;
    session = health.id;
    expect(health.spec).toMatchObject({ backend: 'claude', resume: recent.id });
    // Nothing outside the project arrives. The last few conversations are
    // shown, however old; the rest of the history arrives archived.
    const projects = (await api<{ projects: { id: string; dir: string }[] }>(request, 'get', '/api/projects')).projects;
    expect(projects.find((p) => p.id === health.project_id)?.dir).toBe(repo);
    expect(rows.filter((s) => s.archived_at).map((s) => s.title)).toEqual(['old task 5']);
    await expect.poll(async () => (await sessionsOf(request)).find((s) => s.id === session)?.state).toBe('idle');

    await openSession(page, session);
    const asked = page.locator('.msg-user').filter({ hasText: 'add a health check endpoint' });
    await expect(asked).toContainText('in the terminal');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Added a /health endpoint.' })).toBeVisible();
  });

  test('the pictures of a conversation come along: what was pasted, and what the agent looked at', async ({ page, request }) => {
    const looked = conversation(claudeDir, repo);
    const image = (picture: Buffer) => ({ type: 'image', source: { type: 'base64', media_type: 'image/png', data: picture.toString('base64') } });
    looked.write(4, [
      { type: 'user', message: { role: 'user', content: [{ type: 'text', text: 'why is this page empty?' }, image(png(120, 90))] } },
      { type: 'assistant', message: { id: 'msg_look', model: 'claude-sonnet-5-5', role: 'assistant', content: [{ type: 'tool_use', id: 'toolu_look', name: 'Read', input: { file_path: 'shots/page.png' } }], usage: { input_tokens: 5, output_tokens: 9 } } },
      { type: 'user', message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'toolu_look', content: [image(png(300, 200, [200, 60, 60]))] }] } },
      { type: 'assistant', message: { id: 'msg_seen', model: 'claude-sonnet-5-5', role: 'assistant', content: [{ type: 'text', text: 'The list is hidden.' }], usage: { input_tokens: 5, output_tokens: 9 } } },
    ]);
    await expect.poll(async () => (await sessionsOf(request)).some((s) => s.spec.resume === looked.id), { timeout: 30_000 }).toBe(true);
    await openSession(page, (await sessionsOf(request)).find((s) => s.spec.resume === looked.id)!.id);
    await expect(page.locator('.msg-assistant').filter({ hasText: 'The list is hidden.' })).toBeVisible();
    const size = (image: import('@playwright/test').Locator) => image.evaluate((img: HTMLImageElement) => `${img.naturalWidth}x${img.naturalHeight}`);
    await expect.poll(() => size(page.locator('.msg-user').filter({ hasText: 'why is this page empty?' }).locator('img'))).toBe('120x90');
    await expect.poll(() => size(page.locator('.tool').filter({ hasText: 'shots/page.png' }).locator('.trace-pictures img'))).toBe('300x200');
  });

  test('a message typed while the agent was working is part of the conversation', async ({ page, request }) => {
    const busy = conversation(claudeDir, repo);
    busy.write(5, [
      { type: 'user', message: { role: 'user', content: 'start the long task' } },
      { type: 'attachment', attachment: { type: 'queued_command', prompt: 'also update the docs', commandMode: 'prompt', origin: { kind: 'human' } } },
      { type: 'assistant', message: { id: 'msg_busy', model: 'claude-sonnet-5-5', role: 'assistant', content: [{ type: 'text', text: 'Both done.' }], usage: { input_tokens: 5, output_tokens: 9 } } },
    ]);
    await expect.poll(async () => (await sessionsOf(request)).some((s) => s.spec.resume === busy.id), { timeout: 30_000 }).toBe(true);
    await openSession(page, (await sessionsOf(request)).find((s) => s.spec.resume === busy.id)!.id);
    await expect(page.locator('.msg-user').filter({ hasText: 'also update the docs' })).toContainText('in the terminal');
  });

  test('it is continued here, and what is done in the terminal afterwards follows', async ({ page, request }) => {
    await openSession(page, session);
    await send(page, 'and add a test');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Claude heard: and add a test' })).toBeVisible();
    await expect.poll(async () => (await sessionsOf(request)).find((s) => s.id === session)?.state).toBe('idle');

    // Back in the terminal (`claude --resume`), the conversation goes on: a
    // few seconds later at the earliest (what the agent writes in the first
    // seconds after its turn here is still that turn's).
    await page.waitForTimeout(4000);
    recent.say(0, 'rename it to /healthz', 'Renamed to /healthz.');
    const terminalSaid = page.locator('.msg-user').filter({ hasText: 'rename it to /healthz' });
    await expect(terminalSaid).toContainText('in the terminal', { timeout: 30_000 });
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Renamed to /healthz.' })).toBeVisible();

    // What was done here is in the trace once, not again from the transcript.
    const events = await trace(request);
    const said = (text: string) => events.filter((e) => (e.kind === 'user' || e.kind === 'assistant') && e.data.text === text).length;
    expect([said('and add a test'), said('Claude heard: and add a test'), said('rename it to /healthz')]).toEqual([1, 1, 1]);
    expect(events.find((e) => e.data.text === 'and add a test')!.data.source).toBe('user');
  });

  test('a conversation open in another process is not continued here until it is closed there', async ({ page }) => {
    // The CLI records the process that has a conversation open.
    const record = path.join(claudeDir, 'sessions', `${process.pid}.json`);
    fs.mkdirSync(path.dirname(record), { recursive: true });
    fs.writeFileSync(record, JSON.stringify({ pid: process.pid, sessionId: recent.id, cwd: repo, kind: 'interactive' }));

    await openSession(page, session);
    await send(page, 'one more thing');
    await expect(page.getByText(/open in another Claude Code process on this machine/).first()).toBeVisible();

    fs.rmSync(record);
    await send(page, 'one more thing');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Claude heard: one more thing' })).toBeVisible();

  });

  test('a project added again, or inside another one, has its conversations', async ({ page, request }) => {
    const within = conversation(claudeDir, inner);
    within.say(90, 'work on the inner package', 'Done.');
    const project = async (dir: string) => (await api<{ projects: { id: string; dir: string }[] }>(request, 'get', '/api/projects')).projects.find((p) => p.dir === dir)?.id;
    const home = async (native: string) => (await sessionsOf(request)).find((s) => s.spec.resume === native)?.project_id;
    const outer = (await project(repo))!;
    await expect.poll(() => home(within.id), { timeout: 30_000 }).toBe(outer);

    // A project inside it takes what was held in its folder.
    const nested = await api<{ id: string }>(request, 'post', '/api/projects', { worker_id: worker, dir: inner });
    await expect.poll(() => home(within.id)).toBe(nested.id);
    expect(await home(recent.id)).toBe(outer);

    // Removed and added again, a project has its sessions back (archived, as
    // removing it left them), and choosing it shows them.
    const before = (await sessionsOf(request)).length;
    await api(request, 'delete', `/api/projects/${outer}`);
    const again = await api<{ id: string; name: string }>(request, 'post', '/api/projects', { worker_id: worker, dir: repo, name: 'Terminal again' });
    expect(again.id).not.toBe(outer);
    await expect.poll(() => home(recent.id)).toBe(again.id);
    expect(await home(within.id)).toBe(nested.id);
    expect((await sessionsOf(request)).length).toBe(before);
    await page.goto('/#/projects');
    await page.locator('.card').filter({ hasText: 'Terminal again' }).getByTitle('Show its sessions on the board').click();
    await expect(page.locator('.nav-item-archived').filter({ hasText: 'Health check' })).toBeVisible();

    // Leave no offline worker behind for the tests that count them.
    stopWorkers();
    await api(request, 'delete', `/api/workers/${worker}`);
  });
});
