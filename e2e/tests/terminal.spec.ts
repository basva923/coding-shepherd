// Conversations held by an agent's own CLI, next to the worker: started in a
// terminal before the worker joined, and continued there afterwards. The
// transcripts are written here in Claude Code's own format; the agent that
// continues them is the scripted stand-in (e2e/fake-claude.mjs).
import { expect, test } from '@playwright/test';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { FAKE_CLAUDE, TMP } from '../playwright.config';
import { api, joinWorker, makeRepo, openSession, send, stopWorkers, workerDir } from '../support';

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
  const old = conversation(claudeDir, repo);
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
    old.say(40 * 24 * 60, 'tidy the README', 'Tidied.');
    elsewhere.say(60, 'not in this project', 'Right.');

    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'terminal box' });
    // The machine joins with the folder as its project.
    worker = joinWorker(workerDir('terminal'), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!, '--project', repo], {
      CLAUDE_CLI_PATH: FAKE_CLAUDE,
      CLAUDE_CONFIG_DIR: claudeDir,
    }).id;

    await expect.poll(async () => (await sessionsOf(request)).map((s) => s.title).sort(), { timeout: 30_000 }).toEqual(['Health check', 'tidy the README']);
    const rows = await sessionsOf(request);
    const health = rows.find((s) => s.title === 'Health check')!;
    session = health.id;
    expect(health.spec).toMatchObject({ backend: 'claude', resume: recent.id });
    // Old history arrives archived; nothing outside the project arrives.
    const projects = (await api<{ projects: { id: string; dir: string }[] }>(request, 'get', '/api/projects')).projects;
    expect(projects.find((p) => p.id === health.project_id)?.dir).toBe(repo);
    expect(rows.find((s) => s.title === 'tidy the README')!.archived_at).toBeTruthy();
    expect(health.archived_at).toBeNull();
    await expect.poll(async () => (await sessionsOf(request)).find((s) => s.id === session)?.state).toBe('idle');

    await openSession(page, session);
    const asked = page.locator('.msg-user').filter({ hasText: 'add a health check endpoint' });
    await expect(asked).toContainText('in the terminal');
    await expect(page.locator('.msg-assistant').filter({ hasText: 'Added a /health endpoint.' })).toBeVisible();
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

  test('a conversation open in another process is not continued here until it is closed there', async ({ page, request }) => {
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

    // Leave no offline worker behind for the tests that count them.
    stopWorkers();
    await api(request, 'delete', `/api/workers/${worker}`);
  });
});
