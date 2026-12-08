// Port forwarding: a port of a worker's machine as localhost on another
// machine. To another worker, and to a computer that only runs the
// forwarding script (real Python, the script as the server hands it out);
// from the Workers page and through Shepherd; and what the server refuses.
import { spawn, type ChildProcess } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { expect, request as anyone, test, type Locator, type Page } from '@playwright/test';
import { BASE_URL, PORT, TMP } from '../playwright.config';
import { api, joinWorker, navigation, notice, removeWorker, replies, runWorker, send, workerDir } from '../support';

/** A port nothing listens on (it was free a moment ago). */
function freePort(): Promise<number> {
  return new Promise((resolve) => {
    const probe = net.createServer().listen(0, '127.0.0.1', () => {
      const { port } = probe.address() as net.AddressInfo;
      probe.close(() => resolve(port));
    });
  });
}

/** What `http://127.0.0.1:<port><path>` answers: `[status, body]`, or why it could not be asked. */
async function get(port: number, path = '/', body?: Buffer): Promise<[number, Buffer] | string> {
  try {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, body ? { method: 'POST', body: new Uint8Array(body) } : {});
    return [response.status, Buffer.from(await response.arrayBuffer())];
  } catch (error) {
    return String((error as { cause?: { code?: string } }).cause?.code ?? error);
  }
}
const text = async (port: number, path = '/') => {
  const answer = await get(port, path);
  return typeof answer === 'string' ? answer : answer[1].toString();
};

/**
 * The forwarding script's link, spoken by hand: a WebSocket opened with a
 * token, what the server said on it so far, and a way to say something.
 */
function scriptLink(token: string): Promise<{ heard: Record<string, any>[]; tell: (message: unknown) => void; close: () => void }> {
  return new Promise((resolve, reject) => {
    const asked = http.request({
      host: '127.0.0.1',
      port: PORT,
      path: '/forward/ws',
      headers: { authorization: `Bearer ${token}`, connection: 'Upgrade', upgrade: 'websocket', 'sec-websocket-version': '13', 'sec-websocket-key': crypto.randomBytes(16).toString('base64') },
    });
    asked.on('response', (response) => reject(new Error(`the link was refused: ${response.statusCode}`)));
    asked.on('error', reject);
    asked.on('upgrade', (_response, socket, head) => {
      const heard: Record<string, any>[] = [];
      let buffer = head;
      const read = () => {
        // Text frames from a server: not masked, never in parts here.
        while (buffer.length >= 2) {
          let [length, start] = [buffer[1]! & 0x7f, 2];
          if (length === 126) [length, start] = [buffer.readUInt16BE(2), 4];
          else if (length === 127) [length, start] = [Number(buffer.readBigUInt64BE(2)), 10];
          if (buffer.length < start + length) return;
          if ((buffer[0]! & 0x0f) === 1) heard.push(JSON.parse(buffer.subarray(start, start + length).toString()));
          buffer = buffer.subarray(start + length);
        }
      };
      socket.on('data', (part: Buffer) => {
        buffer = Buffer.concat([buffer, part]);
        read();
      });
      read();
      const tell = (message: unknown) => {
        const payload = Buffer.from(JSON.stringify(message));
        const mask = crypto.randomBytes(4);
        const header = payload.length < 126 ? Buffer.from([0x81, 0x80 | payload.length]) : Buffer.from([0x81, 0x80 | 126, payload.length >> 8, payload.length & 0xff]);
        socket.write(Buffer.concat([header, mask, payload.map((byte, index) => byte ^ mask[index % 4]!)]));
      };
      resolve({ heard, tell, close: () => socket.destroy() });
    });
    asked.end();
  });
}

const section = (page: Page) => page.getByRole('region', { name: 'Port forwarding' });
const forwarded = (page: Page, port: number) => section(page).getByRole('list', { name: 'Forwarded ports' }).getByRole('listitem').filter({ hasText: `localhost:${port}` });

/** Fill in the "Forward a port" dialog and send it. */
async function forward(dialog: Locator, from: string, port: number, to: string, there?: number) {
  await dialog.getByLabel('Worker', { exact: true }).selectOption({ label: from });
  await dialog.getByLabel('Port', { exact: true }).fill(String(port));
  await dialog.getByLabel('Forward to').selectOption({ label: to });
  if (there) await dialog.getByLabel('Port there').fill(String(there));
  await dialog.getByRole('button', { name: 'Forward', exact: true }).click();
}

test.describe('port forwarding', () => {
  test.describe.configure({ mode: 'serial' });

  // The program an agent left running "on the worker": a web page, something
  // large, and an echo of what is sent to it.
  const large = crypto.randomBytes(6 * 1024 * 1024);
  let program: http.Server;
  let programPort = 0;
  let laptop: { id: string; process: ChildProcess } = { id: '', process: undefined as never };
  const laptopDir = workerDir('laptop');
  const scripts: ChildProcess[] = [];
  const scriptDir = path.join(TMP, 'forward-script');

  test.beforeAll(async ({ request }) => {
    program = http.createServer((req, res) => {
      if (req.url === '/large') return res.end(large);
      if (req.method === 'POST') {
        const parts: Buffer[] = [];
        req.on('data', (part) => parts.push(part));
        return req.on('end', () => res.end(Buffer.concat(parts)));
      }
      res.setHeader('content-type', 'text/html');
      res.end('<title>Shop</title><h1>The shop the agent built</h1>');
    });
    await new Promise<void>((resolve) => program.listen(0, '127.0.0.1', resolve));
    programPort = (program.address() as net.AddressInfo).port;
    // "My laptop", with a worker on it.
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'Laptop' });
    laptop = joinWorker(laptopDir, ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!]);
    const online = async () => (await api<{ workers: { id: string; online: boolean }[] }>(request, 'get', '/api/workers')).workers.some((w) => w.id === laptop.id && w.online);
    await expect.poll(online, { timeout: 30_000 }).toBe(true);
  });

  test.afterAll(async ({ request }) => {
    scripts.forEach((script) => script.kill('SIGKILL'));
    program.close();
    const { forwarders } = await api<{ forwarders: { id: string }[] }>(request, 'get', '/api/forwards');
    for (const forwarder of forwarders) await request.delete(`/api/forwarders/${forwarder.id}`, { headers: { origin: BASE_URL } });
    await removeWorker(request, laptop.id);
  });

  test('a port of one worker is localhost on another', async ({ page, browser }) => {
    const there = await freePort();
    await page.goto('/#/workers');
    await expect(section(page).getByText('Nothing is exposed to anyone else')).toBeVisible();
    await section(page).getByRole('button', { name: 'Forward a port' }).click();
    const dialog = page.getByRole('dialog', { name: 'Forward a port' });
    // Not a port, and not a port a machine may listen on: nothing to send.
    await dialog.getByLabel('Port', { exact: true }).fill('70000');
    await expect(dialog.getByRole('button', { name: 'Forward', exact: true })).toBeDisabled();
    await dialog.getByLabel('Port', { exact: true }).fill('80');
    await expect(dialog.getByText('A port from 1024 to 65535')).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Forward', exact: true })).toBeDisabled();
    // A machine does not forward to itself.
    await dialog.getByLabel('Worker', { exact: true }).selectOption({ label: 'This server' });
    await expect(dialog.getByLabel('Forward to').getByRole('option')).toHaveText(['Laptop (worker)']);

    await forward(dialog, 'This server', programPort, 'Laptop (worker)', there);
    await expect(dialog).toHaveCount(0);
    const row = forwarded(page, there);
    await expect(row).toContainText(`localhost:${there} on Laptop`);
    await expect(row).toContainText(`port ${programPort} on This server`);
    await expect(row.getByText('listening', { exact: true })).toBeVisible();

    // The page the agent built, in a browser "on the laptop".
    const visitor = await (await browser.newContext()).newPage();
    await visitor.goto(`http://localhost:${there}/`);
    await expect(visitor.getByRole('heading', { name: 'The shop the agent built' })).toBeVisible();
    await visitor.context().close();
    // Megabytes arrive as they were sent, in both directions.
    const down = await get(there, '/large');
    expect(typeof down !== 'string' && down[1].equals(large)).toBe(true);
    const up = await get(there, '/echo', large);
    expect(typeof up !== 'string' && up[1].equals(large)).toBe(true);

    // The same port of that machine is forwarded once.
    await section(page).getByRole('button', { name: 'Forward a port' }).click();
    await forward(dialog, 'This server', programPort + 1, 'Laptop (worker)', there);
    await expect(dialog.getByText(`localhost:${there} on Laptop is forwarded already`)).toBeVisible();
    await dialog.getByRole('button', { name: 'Cancel' }).click();

    // When the laptop's worker goes away the row says so; back, it listens again.
    laptop.process.kill('SIGKILL');
    await expect(row.getByText('Laptop is offline')).toBeVisible();
    expect(await text(there)).toBe('ECONNREFUSED');
    laptop.process = runWorker(laptopDir);
    await expect(row.getByText('listening', { exact: true })).toBeVisible();
    await expect.poll(() => text(there)).toContain('The shop the agent built');

    // Stopping it closes the port on the laptop.
    await row.getByRole('button', { name: `Stop forwarding localhost:${there}` }).click();
    await expect(notice(page, `localhost:${there} on Laptop is no longer forwarded.`)).toBeVisible();
    await expect(row).toHaveCount(0);
    await expect.poll(() => text(there)).toBe('ECONNREFUSED');
  });

  test('a port that is taken, and a program that is not there, say so', async ({ page, request }) => {
    // Something on the laptop has the port already.
    const taken = net.createServer();
    await new Promise<void>((resolve) => taken.listen(0, '127.0.0.1', resolve));
    const busy = (taken.address() as net.AddressInfo).port;
    await page.goto('/#/workers');
    await section(page).getByRole('button', { name: 'Forward a port' }).click();
    await forward(page.getByRole('dialog', { name: 'Forward a port' }), 'This server', programPort, 'Laptop (worker)', busy);
    await expect(forwarded(page, busy).getByText(`port ${busy} is in use on this machine`)).toBeVisible();
    taken.close();
    await forwarded(page, busy).getByRole('button', { name: /Stop forwarding/ }).click();
    await expect(forwarded(page, busy)).toHaveCount(0);

    // Nothing listens on the worker: the connection is made and ended.
    const [nothing, there] = [await freePort(), await freePort()];
    const made = await api(request, 'post', '/api/forwards', { worker_id: 'local', port: nothing, to_kind: 'worker', to_id: laptop.id, local_port: there });
    await expect(forwarded(page, there).getByText('listening', { exact: true })).toBeVisible();
    expect(await text(there)).toMatch(/ECONNRESET|UND_ERR_SOCKET|SocketError|other side closed/);
    await api(request, 'delete', `/api/forwards/${made.id}`);
  });

  test('a computer without a worker runs the forwarding script', async ({ page, request }) => {
    test.setTimeout(90_000);
    const there = await freePort();
    await page.goto('/#/workers');
    await section(page).getByRole('button', { name: 'Add a computer without a worker' }).click();
    const add = page.getByRole('dialog', { name: 'Add a computer without a worker' });
    await expect(add.getByText('It runs no agents and no commands.')).toBeVisible();
    await add.getByLabel('Name').fill('Work laptop');
    await add.getByRole('button', { name: 'Create command' }).click();
    const [fetchCommand, command] = await add.locator('.command pre').allInnerTexts();
    // What is downloaded is the same for everyone; the code is an argument.
    expect(fetchCommand).toBe(`curl -fsS ${BASE_URL}/forward.py -o shepherd-forward.py`);
    expect(command).toMatch(new RegExp(`^python3 shepherd-forward\\.py ${BASE_URL} --code [a-z0-9]{32}$`));
    await expect(add.getByText('Waiting for the script to connect')).toBeVisible();
    await expect(section(page).getByRole('list', { name: 'Computers without a worker' })).toContainText('waiting for the script to run with its code');

    // On the "laptop": save the script the page links to, and run the command.
    const download = await request.get(await add.getByRole('link', { name: 'shepherd-forward.py' }).getAttribute('href').then((href) => href!));
    expect(download.headers()['content-disposition']).toContain('shepherd-forward.py');
    fs.mkdirSync(scriptDir, { recursive: true });
    const script = path.join(scriptDir, 'shepherd-forward.py');
    fs.writeFileSync(script, await download.body());
    const config = path.join(scriptDir, 'config', 'config.json');
    const run = (args: string[]) => {
      const child = spawn('python3', [script, ...args, '--config', config], { stdio: ['ignore', 'pipe', 'pipe'] });
      const said = { out: '' };
      child.stdout.on('data', (part) => (said.out += part));
      child.stderr.on('data', (part) => (said.out += part));
      scripts.push(child);
      return { child, said };
    };
    const code = / --code (\S+)$/.exec(command)![1]!;
    let laptopScript = run([BASE_URL, '--code', code]);
    await expect(add.getByText('Work laptop is connected.')).toBeVisible();
    // Its token is in a file only its user can read; the code is worth nothing now.
    expect(fs.statSync(config).mode & 0o777).toBe(0o600);
    const again = run([BASE_URL, '--code', code]);
    await expect.poll(() => again.said.out).toContain('this code is invalid, expired or already used');

    // Forward a port to it, straight from there.
    await add.getByRole('button', { name: 'Forward a port to it' }).click();
    const dialog = page.getByRole('dialog', { name: 'Forward a port' });
    await expect(dialog.getByLabel('Forward to')).toHaveValue(/^forwarder:/);
    await forward(dialog, 'This server', programPort, 'Work laptop (forwarding script)', there);
    const row = forwarded(page, there);
    await expect(row).toContainText(`localhost:${there} on Work laptop`);
    await expect(row.getByText('listening', { exact: true })).toBeVisible();
    await expect.poll(() => laptopScript.said.out).toContain(`http://localhost:${there}  ->  port ${programPort} on This server`);

    expect(await text(there)).toContain('The shop the agent built');
    const down = await get(there, '/large');
    expect(typeof down !== 'string' && down[1].equals(large)).toBe(true);
    const up = await get(there, '/echo', large);
    expect(typeof up !== 'string' && up[1].equals(large)).toBe(true);
    // A page's worth of connections at once.
    const many = await Promise.all(Array.from({ length: 24 }, (_, n) => get(there, '/echo', Buffer.from(`request ${n}`))));
    expect(many.map((answer) => (typeof answer === 'string' ? answer : answer[1].toString()))).toEqual(Array.from({ length: 24 }, (_, n) => `request ${n}`));

    // The script stopped: the row says so. Started again without arguments, it carries on.
    laptopScript.child.kill('SIGKILL');
    await expect(row.getByText('the script is not running')).toBeVisible();
    laptopScript = run([]);
    await expect(row.getByText('listening', { exact: true })).toBeVisible();
    await expect.poll(() => text(there)).toContain('The shop the agent built');

    // The script can do one thing. With its token it cannot use the app…
    const token = JSON.parse(fs.readFileSync(config, 'utf8')).token as string;
    const asScript = { authorization: `Bearer ${token}`, origin: BASE_URL };
    const stranger = await anyone.newContext({ storageState: { cookies: [], origins: [] } });
    expect((await stranger.get(`${BASE_URL}/api/bootstrap`, { headers: asScript })).status()).toBe(401);
    expect((await stranger.post(`${BASE_URL}/api/forwards`, { headers: asScript, data: {} })).status()).toBe(401);
    // … a page cannot use its link, and a wrong token is turned away.
    expect((await stranger.get(`${BASE_URL}/forward/ws`, { headers: asScript })).status()).toBe(403);
    expect((await stranger.get(`${BASE_URL}/forward/ws`, { headers: { authorization: `Bearer ${token}x` } })).status()).toBe(401);
    expect((await stranger.post(`${BASE_URL}/forward/enroll`, { headers: { origin: BASE_URL }, data: { code } })).status()).toBe(403);
    await stranger.dispose();

    // Removing the computer cuts the script off and stops what was forwarded to it.
    page.once('dialog', (confirm) => {
      expect(confirm.message()).toContain('The port forwarded to it stops being forwarded.');
      void confirm.accept();
    });
    await section(page).getByRole('list', { name: 'Computers without a worker' }).getByRole('button', { name: 'Remove' }).click();
    await expect(row).toHaveCount(0);
    await expect(section(page).getByText('Work laptop')).toHaveCount(0);
    await expect.poll(() => laptopScript.said.out, { timeout: 20_000 }).toContain('the server no longer knows this computer');
    await expect.poll(() => laptopScript.child.exitCode).toBe(1);
    await expect.poll(() => text(there)).toBe('ECONNREFUSED');
  });

  test('a script only reaches what was forwarded to it', async ({ request }) => {
    // Two computers with the script; a port is forwarded to the first only.
    const enrolled = async (name: string) => {
      const added = await api(request, 'post', '/api/forwarders', { name });
      const answer = await fetch(`${BASE_URL}/forward/enroll`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ code: / --code (\S+)$/.exec(added.command)![1] }) });
      expect(answer.status).toBe(200);
      return { id: added.forwarder.id as string, token: (await answer.json()).token as string };
    };
    const [first, second] = [await enrolled('First'), await enrolled('Second')];
    const made = await api(request, 'post', '/api/forwards', { worker_id: 'local', port: programPort, to_kind: 'forwarder', to_id: first.id, local_port: 4000 });

    const [one, two] = [await scriptLink(first.token), await scriptLink(second.token)];
    // Each is told its own forwards, and nothing of the other's.
    await expect.poll(() => one.heard.find((m) => m.f === 'listen')?.forwards).toEqual([{ id: made.id, port: 4000, label: `port ${programPort} on This server` }]);
    await expect.poll(() => two.heard.find((m) => m.f === 'listen')?.forwards).toEqual([]);

    // The second opens a connection for the first's forward: refused.
    const stolen = crypto.randomBytes(15).toString('base64url');
    two.tell({ f: 'open', stream: stolen, forward: made.id });
    await expect.poll(() => two.heard.find((m) => m.f === 'close' && m.stream === stolen)?.error).toBe('this port is not forwarded (any more)');
    // It cannot say where a connection leads either: there is no such thing to say.
    two.tell({ f: 'dial', stream: stolen, port: 22 });
    two.tell({ f: 'listening', id: made.id, error: 'made up' });

    // The first opens one, and gets the program's answer.
    const stream = crypto.randomBytes(15).toString('base64url');
    one.tell({ f: 'open', stream, forward: made.id });
    one.tell({ f: 'data', stream, data: Buffer.from('GET / HTTP/1.0\r\n\r\n').toString('base64') });
    const answer = () => Buffer.concat(one.heard.filter((m) => m.f === 'data' && m.stream === stream).map((m) => Buffer.from(m.data, 'base64url'))).toString();
    await expect.poll(answer).toContain('The shop the agent built');
    // The second does not get to speak on that connection, or to end it.
    two.tell({ f: 'data', stream, data: 'AAAA' });
    two.tell({ f: 'close', stream });
    const state = (await api(request, 'get', '/api/forwards')).forwards.find((f: any) => f.id === made.id);
    expect([state.state, state.error]).toEqual(['starting', undefined]);

    // A connection that sends more at once than a connection may is ended by the server.
    const greedy = crypto.randomBytes(15).toString('base64url');
    one.tell({ f: 'open', stream: greedy, forward: made.id });
    one.tell({ f: 'data', stream: greedy, data: Buffer.alloc(40 * 1024, 65).toString('base64') });
    await expect.poll(() => one.heard.find((m) => m.f === 'close' && m.stream === greedy)?.error).toBe('the connection sent more than it may');

    one.close();
    two.close();
    await api(request, 'delete', `/api/forwarders/${first.id}`);
    await api(request, 'delete', `/api/forwarders/${second.id}`);
    expect((await api(request, 'get', '/api/forwards')).forwards.filter((f: any) => f.id === made.id)).toHaveLength(0);
  });

  test('Shepherd forwards a port when asked', async ({ page, request }) => {
    const there = await freePort();
    await page.goto('/');
    await navigation(page).getByRole('button', { name: /^Shepherd/ }).click();
    await send(page, `forward port ${programPort} of This server to Laptop as ${there}`);
    await expect(page.locator('.tool-label').filter({ hasText: 'Forwarded a port' })).toBeVisible();
    await expect(replies(page).filter({ hasText: `Port ${programPort} on This server is http://localhost:${there} on that machine.` })).toBeVisible();
    await expect.poll(() => text(there)).toContain('The shop the agent built');
    await send(page, 'list forwards');
    await expect(replies(page).filter({ hasText: `port ${programPort} on This server is localhost:${there} on Laptop — listening` })).toBeVisible();
    await send(page, `stop forwarding port ${programPort} of This server`);
    await expect(replies(page).filter({ hasText: `Port ${programPort} on This server is no longer forwarded.` })).toBeVisible();
    await expect.poll(() => text(there)).toBe('ECONNREFUSED');
    expect((await api(request, 'get', '/api/forwards')).forwards).toHaveLength(0);
  });

  test('removing a worker removes the forwards from it and to it', async ({ request }) => {
    const there = await freePort();
    await api(request, 'post', '/api/forwards', { worker_id: 'local', port: programPort, to_kind: 'worker', to_id: laptop.id, local_port: there });
    await api(request, 'post', '/api/forwards', { worker_id: laptop.id, port: programPort, to_kind: 'worker', to_id: 'local', local_port: await freePort() });
    expect((await api(request, 'get', '/api/forwards')).forwards).toHaveLength(2);
    await removeWorker(request, laptop.id);
    laptop.id = '';
    expect((await api(request, 'get', '/api/forwards')).forwards).toHaveLength(0);
  });
});
