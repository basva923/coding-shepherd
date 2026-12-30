// Helpers shared by the tests: folders and their projects, the API, worker processes.

import { expect, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { BASE_URL, BIN_DIR, TMP } from './playwright.config';

/** A PNG of one colour, `width` by `height` pixels. */
export function png(width: number, height: number, [red, green, blue]: [number, number, number] = [26, 86, 219]): Buffer {
  const chunk = (name: string, body: Buffer) => {
    const named = Buffer.concat([Buffer.from(name), body]);
    const out = Buffer.alloc(named.length + 8);
    out.writeUInt32BE(body.length, 0);
    named.copy(out, 4);
    out.writeUInt32BE(zlib.crc32(named), named.length + 4);
    return out;
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([8, 2, 0, 0, 0], 8); // 8 bits a channel, RGB
  const row = Buffer.concat([Buffer.from([0]), Buffer.alloc(width * 3).map((_, i) => [red, green, blue][i % 3]!)]);
  const pixels = Buffer.concat(Array.from({ length: height }, () => row));
  return Buffer.concat([Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'), chunk('IHDR', header), chunk('IDAT', zlib.deflateSync(pixels)), chunk('IEND', Buffer.alloc(0))]);
}

let counter = 0;

/** A small git repository to run sessions in. */
export function makeRepo(name: string, files: Record<string, string | Buffer> = {}): string {
  const dir = path.join(TMP, 'repos', `${name}-${Date.now().toString(36)}-${counter++}`);
  fs.mkdirSync(dir, { recursive: true });
  const all: Record<string, string | Buffer> = { 'README.md': `# ${name}\n\nA project for the tests.\n`, ...files };
  for (const [file, content] of Object.entries(all)) {
    fs.mkdirSync(path.dirname(path.join(dir, file)), { recursive: true });
    fs.writeFileSync(path.join(dir, file), content);
  }
  const git = (...args: string[]) => execFileSync('git', args, { cwd: dir, stdio: 'ignore' });
  git('init', '-q', '-b', 'main');
  git('add', '-A');
  git('-c', 'user.email=test@example.com', '-c', 'user.name=test', 'commit', '-qm', 'init');
  return dir;
}

/** Requests need this site's Origin to pass the cross-site check. */
const headers = { origin: BASE_URL };

export interface SessionInfo {
  id: string;
  title: string;
  state: string;
}

export interface ProjectInfo {
  id: string;
  name: string;
  worker_id: string;
  dir: string;
}

/** The project for a folder on a worker (the built-in one unless named); made when the folder is not one yet. */
export async function projectFor(request: APIRequestContext, dir: string, workerId = 'local'): Promise<ProjectInfo> {
  const response = await request.post('/api/projects', { headers, data: { worker_id: workerId, dir } });
  expect(response.ok(), await response.text()).toBeTruthy();
  return response.json();
}

/**
 * Start a session with the scripted agent, without going through the UI.
 * `cwd` names the folder to work in: the session starts in its project.
 */
export async function startSession(request: APIRequestContext, body: Record<string, unknown>): Promise<SessionInfo> {
  const { cwd, ...rest } = body;
  const project = typeof cwd === 'string' ? { project_id: (await projectFor(request, cwd)).id } : {};
  const response = await request.post('/api/sessions', { headers, data: { backend: 'mock', ...project, ...rest } });
  expect(response.ok(), await response.text()).toBeTruthy();
  return response.json();
}

export async function sessionState(request: APIRequestContext, id: string): Promise<string> {
  const response = await request.get(`/api/sessions/${id}/events?limit=1`);
  return (await response.json()).session.state;
}

export async function waitForState(request: APIRequestContext, id: string, state: string) {
  await expect.poll(() => sessionState(request, id), { timeout: 30_000 }).toBe(state);
}

export async function api<T = any>(request: APIRequestContext, method: 'get' | 'post' | 'delete' | 'patch' | 'put', url: string, data?: unknown): Promise<T> {
  const response = await request[method](url, { headers, data });
  expect(response.ok(), `${method} ${url}: ${await response.text()}`).toBeTruthy();
  return response.json();
}

/** Open a session's page and wait until its conversation is there. */
export async function openSession(page: Page, id: string, view: '' | 'files' | 'changes' | 'terminal' = '') {
  await page.goto(`/#/s/${id}${view ? `/${view}` : ''}`);
  await expect(sessionPanel(page)).toBeVisible();
}

/** What a session's trace shows, from top to bottom: 'user', 'reasoning', 'tools', 'question', … */
export async function traceOrder(page: Page): Promise<string[]> {
  return page.evaluate(() =>
    [...document.querySelectorAll('.msg-user, .msg-assistant, .reasoning, .tools, .tcard')].map((element) => {
      if (element.classList.contains('tcard')) return 'card';
      return ['msg-user', 'msg-assistant', 'reasoning', 'tools'].find((name) => element.classList.contains(name))!.replace('msg-', '');
    }),
  );
}

/** The message box of the open conversation. */
export const composer = (page: Page) => page.getByRole('textbox', { name: 'Message', exact: true });

// What a conversation shows, by what it is: named here once, so that a test
// says "the agent's replies" and a change to the markup is a change here.
/** What the agent said, message by message. */
export const replies = (page: Page) => page.locator('.msg-assistant');
/** What was said to the agent, message by message. */
export const said = (page: Page) => page.locator('.msg-user .bubble');
/** A command the user ran in the session's folder (`!command`), by how it starts. */
export const ran = (page: Page, command: string) => page.getByRole('group', { name: `Command: ${command}`, exact: false });
/** The navigation drawer, and the panel of the open session. */
export const navigation = (page: Page) => page.getByRole('complementary', { name: 'Navigation' });
export const sessionPanel = (page: Page) => page.getByRole('complementary', { name: 'Session' });
/** A notice at the bottom of the window. */
export const notice = (page: Page, text: string | RegExp) => page.getByRole('status').filter({ hasText: text });

export interface TraceEvent {
  seq: number;
  ts: number;
  kind: string;
  data: any;
}

/** The stored events of a session, oldest first (the last `limit` of them). */
export async function trace(request: APIRequestContext, id: string, limit = 1000): Promise<TraceEvent[]> {
  return (await api(request, 'get', `/api/sessions/${id}/events?limit=${limit}`)).events;
}

/** A session as the lists have it: its state, title, usage and the rest. */
export async function sessionInfo(request: APIRequestContext, id: string): Promise<Record<string, any>> {
  return (await api(request, 'get', `/api/sessions/${id}/events?limit=1`)).session;
}

/** A session with the scripted agent that is ready and has had no turn yet. */
export async function idleSession(request: APIRequestContext, name: string, files: Record<string, string | Buffer> = {}): Promise<SessionInfo & { cwd: string }> {
  const cwd = makeRepo(name, files);
  const session = await startSession(request, { cwd, title: name });
  await waitForState(request, session.id, 'idle');
  return { ...session, cwd };
}

/** Fork a session above one of its messages, as the conversation's button does. */
export async function fork(request: APIRequestContext, id: string, message: string): Promise<SessionInfo> {
  const said = (await trace(request, id)).find((event) => event.kind === 'user' && event.data.text === message);
  expect(said, `nothing like "${message}" was said`).toBeTruthy();
  return (await api(request, 'post', `/api/sessions/${id}/fork`, { seq: said!.seq })).session;
}

/** What a fork is refused with: the status and the reason. */
export async function forkRefused(request: APIRequestContext, id: string, seq: number): Promise<[number, string]> {
  const response = await request.post(`/api/sessions/${id}/fork`, { headers, data: { seq } });
  return [response.status(), (await response.json()).error];
}

/** The last thing a session's agent said. */
export async function lastReply(request: APIRequestContext, id: string): Promise<string> {
  return (await trace(request, id)).findLast((event) => event.kind === 'assistant')?.data.text ?? '';
}

/** Say something to a session without the page, and wait for the turn to end. */
export async function tell(request: APIRequestContext, id: string, text: string) {
  const before = (await sessionInfo(request, id)).last_seq as number;
  await api(request, 'post', `/api/sessions/${id}/messages`, { text });
  await expect.poll(async () => (await trace(request, id, 50)).some((event) => event.seq > before && event.kind === 'state' && event.data.state === 'idle'), { timeout: 30_000 }).toBeTruthy();
}

/** Answer the question a session waits on, as its page does: an answer names its question. */
export async function answer(request: APIRequestContext, id: string, text: string) {
  const question = (await trace(request, id, 200)).findLast((event) => event.kind === 'question');
  expect(question, 'the session asked nothing').toBeTruthy();
  await api(request, 'post', `/api/sessions/${id}/answer`, { request_id: question!.data.id, answer: text });
}

/** Mark sessions as read, as looking at their conversation does (`read` false: unread again). */
export async function markRead(request: APIRequestContext, ids: string[], read = true) {
  await api(request, 'post', '/api/sessions/read', { ids, read });
}

/** A session's row in the navigation, by its title. `needs`: and by what it says the session needs from you. */
export const navRow = (page: Page, title: string, needs = '') => navigation(page).getByRole('link', { name: new RegExp(`${title}\\b.*${needs}`) });

/** Send a message with a picture, as the message box does: the picture first, then the message that names it. */
export async function tellWithPicture(request: APIRequestContext, id: string, text: string, picture: Buffer) {
  const uploaded = await request.post(`/api/sessions/${id}/pictures`, { headers: { ...headers, 'content-type': 'application/octet-stream' }, data: picture });
  expect(uploaded.ok(), await uploaded.text()).toBeTruthy();
  await api(request, 'post', `/api/sessions/${id}/messages`, { text, images: [(await uploaded.json()).id] });
}

/** Put pictures on the clipboard's way into the message box, as pasting a screenshot does. */
export async function paste(page: Page, files: { name: string; type: string; bytes: Buffer }[]) {
  const encoded = files.map((file) => ({ name: file.name, type: file.type, base64: file.bytes.toString('base64') }));
  await composer(page).evaluate((box, list) => {
    const data = new DataTransfer();
    for (const file of list) data.items.add(new File([Uint8Array.from(atob(file.base64), (c) => c.charCodeAt(0))], file.name, { type: file.type }));
    box.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
  }, encoded);
}

export async function send(page: Page, text: string) {
  await composer(page).fill(text);
  await composer(page).press('Enter');
}

const workers: ChildProcess[] = [];
const WORKER_BIN = `${BIN_DIR}/shepherd-worker`;
const workerEnv = (env: Record<string, string>) => ({ ...process.env, COPILOT_CLI_PATH: '/nonexistent/copilot', CLAUDE_CLI_PATH: '/nonexistent/claude', SHEPHERD_LOG: 'warn', ...env });

/** Run a worker that has joined (again, after it was stopped). */
export function runWorker(dir: string, env: Record<string, string> = {}): ChildProcess {
  const child = spawn(WORKER_BIN, ['run', '--dir', dir], { stdio: 'ignore', env: workerEnv(env) });
  workers.push(child);
  return child;
}

/** Join a worker process to the server (one-time code or join key) and run it.
 *  Always in a directory of its own (`--dir`): never this machine's worker. */
export function joinWorker(dir: string, args: string[], env: Record<string, string> = {}): { id: string; process: ChildProcess } {
  const out = execFileSync(WORKER_BIN, ['join', '--url', BASE_URL, '--dir', dir, '--no-service', '--mock', ...args], { encoding: 'utf8', env: workerEnv(env) });
  const id = / as (wrk_[a-z0-9]+)/.exec(out)?.[1];
  if (!id) throw new Error(`the worker did not join: ${out}`);
  return { id, process: runWorker(dir, env) };
}

/**
 * Add a machine as a worker, the way its owner does: a one-time code from
 * the server, joined with it, and running. Answers once it is online.
 */
export async function enrollWorker(request: APIRequestContext, name: string, args: string[] = [], env: Record<string, string> = {}): Promise<{ id: string; process: ChildProcess }> {
  const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name });
  const worker = joinWorker(workerDir(name.replace(/\W+/g, '-')), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!, ...args], env);
  const online = async () => (await api<{ workers: { id: string; online: boolean }[] }>(request, 'get', '/api/workers')).workers.some((w) => w.id === worker.id && w.online);
  await expect.poll(online, { timeout: 30_000 }).toBe(true);
  return worker;
}

/**
 * Stop the workers of this file and take one out of the server's list, in an
 * `afterAll`: also when a test failed half way. Other tests look at which
 * workers are offline, and one left behind would be one.
 */
export async function removeWorker(request: APIRequestContext, id: string) {
  stopWorkers();
  // Gone already is as good as removed.
  if (id) await request.delete(`/api/workers/${id}`, { headers });
}

/** The owner's settings on the server, as they are now. */
export async function settingsNow(request: APIRequestContext): Promise<Record<string, unknown>> {
  return (await api(request, 'get', '/api/settings')).settings;
}

/**
 * Put the settings back as they were (in an `afterEach`): a test that
 * changes them and fails must not change what every later test runs with.
 */
export async function restoreSettings(request: APIRequestContext, settings: Record<string, unknown>) {
  await api(request, 'put', '/api/settings', settings);
}

/** In the "Add a project" dialog: go to a folder of the worker. */
export async function chooseFolder(dialog: Locator, dir: string) {
  // The picker first opens where the worker starts; typing before that
  // answer is in would be overwritten by it.
  await expect(dialog.locator('.menu')).toBeVisible();
  const folder = dialog.getByRole('textbox', { name: 'Folder' });
  await folder.fill(dir);
  await dialog.getByRole('button', { name: 'Open', exact: true }).click();
  await expect(dialog.locator('.menu')).toBeVisible();
}

export function stopWorkers() {
  for (const worker of workers.splice(0)) worker.kill('SIGKILL');
}

export const workerDir = (name: string) => path.join(TMP, 'workers', `${name}-${Date.now().toString(36)}-${counter++}`);

/** In the dialog of a routine: the switch for one of the projects it runs in. */
export const projectChip = (dialog: Locator, name: string) => dialog.getByRole('group', { name: 'Projects' }).getByRole('button', { name, exact: true });
