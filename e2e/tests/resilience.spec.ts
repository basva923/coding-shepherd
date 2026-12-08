// When things go wrong underneath: the server's disk is full, a worker lost
// a session, a worker falls over where nothing but its keeper starts it
// again. Nothing may be answered as if it had happened when it did not, and
// nothing may be stuck for good.
//
// A full disk is a real one, as far as the server can tell: a server of its
// own (the others must not be disturbed) whose every write to a file is
// made to fail by the kernel (a file size limit of nothing), and to work
// again, while it runs.
import { expect, test, type Browser, type Page } from '@playwright/test';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { BASE_URL, BIN_DIR, PORT, TMP } from '../playwright.config';
import { Passkey } from '../../scripts/passkey.mjs';
import { api, joinWorker, makeRepo, openSession, projectFor, replies, runWorker, send, sessionInfo, sessionPanel, trace, waitForState, workerDir } from '../support';

const AGENTS = { COPILOT_CLI_PATH: '/nonexistent/copilot', CLAUDE_CLI_PATH: '/nonexistent/claude', SHEPHERD_UPDATE_URL: 'off', SHEPHERD_LOG: 'warn' };

/** A server of its own, signed in to, whose disk can be made to take nothing. */
class OwnServer {
  readonly origin = `http://localhost:${PORT + 2}`;
  private readonly dir = path.join(TMP, `own-server-${Date.now().toString(36)}`);
  private process?: ChildProcess;
  private cookie = '';

  async start() {
    fs.mkdirSync(this.dir, { recursive: true });
    // Its writes fail with an error, as on a full disk, not with a signal.
    const command = `trap "" XFSZ; exec "$0" --mock --listen 127.0.0.1:${PORT + 2} --public-url ${this.origin} --data-dir "$1"`;
    this.process = spawn('sh', ['-c', command, `${BIN_DIR}/shepherd`, this.dir], { stdio: 'ignore', env: { ...process.env, ...AGENTS } });
    await expect.poll(() => fetch(`${this.origin}/api/auth/state`).then((r) => r.ok, () => false), { timeout: 20_000 }).toBe(true);
    const out = execFileSync(`${BIN_DIR}/shepherd`, ['token', '--data-dir', this.dir], { encoding: 'utf8' });
    const token = /[A-Z0-9]{4}(-[A-Z0-9]{4}){3}/.exec(out)![0];
    const passkey = new Passkey(this.origin);
    const post = (url: string, body: unknown) => fetch(this.origin + url, { method: 'POST', headers: { origin: this.origin, 'content-type': 'application/json' }, body: JSON.stringify(body) });
    const started = await (await post('/api/auth/register/start', { token, name: 'Tester' })).json();
    const finished = await post('/api/auth/register/finish', { flow: started.flow, token, ...passkey.create(started.options), label: 'software key' });
    this.cookie = finished.headers.get('set-cookie')!.split(';')[0]!;
  }

  /** Whether its disk takes anything. */
  full(full: boolean) {
    execFileSync('prlimit', ['--pid', String(this.process!.pid), `--fsize=${full ? 0 : 'unlimited'}:unlimited`]);
  }

  async call(method: string, url: string, body?: unknown): Promise<{ status: number; json: any }> {
    const headers: Record<string, string> = { origin: this.origin, cookie: this.cookie };
    if (body !== undefined) headers['content-type'] = 'application/json';
    const response = await fetch(this.origin + url, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    return { status: response.status, json: await response.json().catch(() => null) };
  }

  /** A page of a browser that is signed in to it. */
  async page(browser: Browser): Promise<Page> {
    const [name, value] = this.cookie.split('=');
    const cookies = [{ name: name!, value: value!, domain: 'localhost', path: '/', expires: Date.now() / 1000 + 3600, httpOnly: true, secure: false, sameSite: 'Strict' as const }];
    const context = await browser.newContext({ baseURL: this.origin, storageState: { cookies, origins: [] } });
    return context.newPage();
  }

  stop() {
    this.process?.kill('SIGKILL');
  }
}

test.describe('when the disk of the server is full', () => {
  test.setTimeout(90_000);
  const server = new OwnServer();
  test.beforeAll(() => server.start());
  test.afterAll(() => server.stop());

  test('it says so, refuses what it cannot store, still stops a turn, and carries on when there is room', async ({ browser }) => {
    const local = (await server.call('GET', '/api/bootstrap')).json.local_worker;
    const project = (await server.call('POST', '/api/projects', { worker_id: local, dir: makeRepo('full-disk') })).json;
    // The built-in worker takes a moment to say which agents it has.
    let session = { id: '' };
    await expect
      .poll(async () => {
        const made = await server.call('POST', '/api/sessions', { backend: 'mock', project_id: project.id, prompt: 'hello' });
        session = made.json;
        return made.status;
      })
      .toBe(200);
    const state = async () => (await server.call('GET', `/api/sessions/${session.id}/events?limit=1`)).json.session.state;
    await expect.poll(state).toBe('idle');

    const page = await server.page(browser);
    await page.goto(`/#/s/${session.id}`);
    await expect(replies(page)).toContainText('Done. You said: hello');
    await send(page, 'tell me a slow story');
    await expect.poll(state).toBe('running');

    server.full(true);
    // Said for as long as it lasts, with the reason and what to do.
    const alert = page.getByRole('alert').filter({ hasText: 'The server cannot store anything' });
    await expect(alert).toContainText('Make room on its disk');
    // Nothing is answered as if it had happened.
    const refused = await server.call('POST', `/api/sessions/${session.id}/messages`, { text: 'are you there' });
    expect(refused.status).toBe(507);
    expect(refused.json.error).toContain('The server cannot store anything');
    expect((await server.call('POST', '/api/sessions', { backend: 'mock', project_id: project.id, prompt: 'a new one' })).status).toBe(507);
    await send(page, 'are you there');
    await expect(page.getByRole('status').filter({ hasText: 'The server cannot store anything' })).toBeVisible();
    // What stops something goes through: it may be what fills the disk.
    expect((await server.call('POST', `/api/sessions/${session.id}/abort`)).status).toBe(200);
    // A page opened meanwhile is told too.
    expect((await server.call('GET', '/api/bootstrap')).json.storage_error).toContain('The server cannot store anything');

    server.full(false);
    // It notices by itself, and what happened meanwhile is there: the turn was stopped.
    await expect(alert).toHaveCount(0, { timeout: 20_000 });
    await expect(page.getByText('Stopped', { exact: true })).toBeVisible();
    await expect.poll(state).toBe('idle');
    expect((await server.call('GET', '/api/bootstrap')).json.storage_error).toBeNull();
    // And it is as it was: the next message is answered.
    await send(page, 'are you there now');
    await expect(replies(page).last()).toContainText('Done. You said: are you there now');
    await page.context().close();
  });
});

test.describe('a worker that lost a session', () => {
  test.setTimeout(90_000);
  const dir = workerDir('lost-box');
  const repo = makeRepo('lost');
  let worker = { id: '', process: undefined as ChildProcess | undefined };

  test.afterAll(async ({ request }) => {
    worker.process?.kill('SIGKILL');
    if (worker.id) await request.delete(`/api/workers/${worker.id}`, { headers: { origin: BASE_URL } });
  });

  test('says so: a session that looked busy is not, and the next message begins it again', async ({ page, request }) => {
    const online = async () => (await api<{ workers: { id: string; online: boolean }[] }>(request, 'get', '/api/workers')).workers.some((w) => w.id === worker.id && w.online);
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'lost box' });
    worker = joinWorker(dir, ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!]);
    await expect.poll(online, { timeout: 30_000 }).toBe(true);
    const project = await projectFor(request, repo, worker.id);
    const start = (prompt: string) => api<{ id: string }>(request, 'post', '/api/sessions', { backend: 'mock', project_id: project.id, prompt });
    const quiet = await start('remember this');
    await waitForState(request, quiet.id, 'idle');
    const busy = await start('tell me a slow story');
    await waitForState(request, busy.id, 'running');

    // The worker falls over, and what it kept of its sessions is gone.
    worker.process!.kill('SIGKILL');
    await expect.poll(online).toBe(false);
    fs.rmSync(path.join(dir, 'state', 'sessions'), { recursive: true });
    worker.process = runWorker(dir);
    await expect.poll(online, { timeout: 30_000 }).toBe(true);

    // Nothing waits for a turn that nobody is running.
    await waitForState(request, busy.id, 'error');
    expect((await sessionInfo(request, busy.id)).state_reason).toContain('no longer has the session');
    await openSession(page, busy.id);
    await expect(sessionPanel(page)).toContainText('no longer has the session');
    await expect(page.getByRole('button', { name: 'Stop', exact: true })).toHaveCount(0);

    // A message begins it again there, and says that the agent starts anew.
    await openSession(page, quiet.id);
    await expect(replies(page)).toContainText('Done. You said: remember this');
    await send(page, 'and again');
    await expect(replies(page).last()).toContainText('Done. You said: and again');
    await expect(page.getByText('it begins again here')).toBeVisible();
    const events = await trace(request, quiet.id);
    expect(events.map((event) => event.seq)).toEqual(events.map((_, index) => index + 1));
    // The one that was busy too.
    await openSession(page, busy.id);
    await send(page, 'go on');
    await expect(replies(page).last()).toContainText('Done. You said: go on');
    await waitForState(request, busy.id, 'idle');
  });
});

test.describe('a worker that nothing else keeps running', () => {
  test.setTimeout(90_000);
  const dir = workerDir('kept-box');
  let keeper: ChildProcess | undefined;
  let id = '';
  const running = () => Number(fs.readFileSync(path.join(dir, 'state', 'worker.lock'), 'utf8').trim() || 0);
  const alive = (pid: number) => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };

  test.afterAll(async ({ request }) => {
    keeper?.kill('SIGKILL');
    try {
      process.kill(running(), 'SIGKILL');
    } catch {
      // Not running.
    }
    if (id) await request.delete(`/api/workers/${id}`, { headers: { origin: BASE_URL } });
  });

  test('is started again when it falls over, and left alone when it is stopped', async ({ request }) => {
    const online = async () => (await api<{ workers: { id: string; online: boolean }[] }>(request, 'get', '/api/workers')).workers.some((w) => w.id === id && w.online);
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'kept box' });
    const env = { ...process.env, ...AGENTS };
    const out = execFileSync(`${BIN_DIR}/shepherd-worker`, ['join', '--url', BASE_URL, '--dir', dir, '--no-service', '--mock', '--code', /--code ([a-z0-9]+)/.exec(command)![1]!], { encoding: 'utf8', env });
    id = / as (wrk_[a-z0-9]+)/.exec(out)![1]!;
    // What `join` starts where there is no systemd.
    keeper = spawn(`${BIN_DIR}/shepherd-worker`, ['keep', '--dir', dir], { stdio: 'ignore', env });
    await expect.poll(online, { timeout: 30_000 }).toBe(true);
    const first = running();
    expect(alive(first)).toBe(true);

    // Killed, as for the memory it used: it comes back by itself.
    process.kill(first, 'SIGKILL');
    await expect.poll(online).toBe(false);
    await expect.poll(online, { timeout: 30_000 }).toBe(true);
    const second = running();
    expect(second).not.toBe(first);

    // Stopped on purpose, it stays stopped: the keeper goes with it.
    const ended = new Promise((resolve) => keeper!.once('exit', resolve));
    process.kill(second, 'SIGTERM');
    await ended;
    await expect.poll(online).toBe(false);
    await new Promise((resolve) => setTimeout(resolve, 4000));
    expect(alive(second)).toBe(false);
    expect(await online()).toBe(false);
  });
});
