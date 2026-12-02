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

export async function api<T = any>(request: APIRequestContext, method: 'get' | 'post' | 'delete' | 'patch', url: string, data?: unknown): Promise<T> {
  const response = await request[method](url, { headers, data });
  expect(response.ok(), `${method} ${url}: ${await response.text()}`).toBeTruthy();
  return response.json();
}

/** Open a session's page and wait until its conversation is there. */
export async function openSession(page: Page, id: string, view: '' | 'files' | 'changes' = '') {
  await page.goto(`/#/s/${id}${view ? `/${view}` : ''}`);
  await expect(page.getByRole('complementary', { name: 'Session' })).toBeVisible();
}

/** The message box of the open conversation. */
/** What a session's trace shows, from top to bottom: 'user', 'reasoning', 'tools', 'question', … */
export async function traceOrder(page: Page): Promise<string[]> {
  return page.evaluate(() =>
    [...document.querySelectorAll('.msg-user, .msg-assistant, .reasoning, .tools, .tcard')].map((element) => {
      if (element.classList.contains('tcard')) return 'card';
      return ['msg-user', 'msg-assistant', 'reasoning', 'tools'].find((name) => element.classList.contains(name))!.replace('msg-', '');
    }),
  );
}

export const composer = (page: Page) => page.getByRole('textbox', { name: 'Message', exact: true });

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
