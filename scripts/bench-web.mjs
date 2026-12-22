// What the web UI costs a browser with a working environment's worth of
// data: memory, page elements and processor time, on a throwaway server
// filled with long made-up conversations. Spends no AI credits.
//
//   node scripts/bench-web.mjs [--json file]
//
//   SHEPHERD_BIN_DIR       where the shepherd binary is        [target/debug]
//   SHEPHERD_WEB_DIR       the UI to measure                   [web/dist]
//   SHEPHERD_BENCH_PORT    port for the throwaway server       [7890]
//   SHEPHERD_BENCH_TRACE   folder for a DevTools trace of every step
//   SHEPHERD_E2E_CHANNEL   browser channel, e.g. "chrome"
//
// Needs what the browser tests need (`npm ci` in e2e/), and node 26 for its
// SQLite. The numbers are for comparing two builds on one machine.

import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { Passkey } from './passkey.mjs';

const ROOT = path.resolve(import.meta.dirname, '..');
const { chromium } = createRequire(path.join(ROOT, 'e2e/package.json'))('@playwright/test');
const BIN = path.resolve(ROOT, process.env.SHEPHERD_BIN_DIR ?? 'target/debug', 'shepherd');
const WEB = path.resolve(ROOT, process.env.SHEPHERD_WEB_DIR ?? 'web/dist');
const PORT = Number(process.env.SHEPHERD_BENCH_PORT ?? 7890);
const ORIGIN = `http://localhost:${PORT}`;

/** How much there is: a few weeks of heavy use. */
const LONG = 24; // conversations of
const TURNS = 60; // turns of
const STEPS = 14; // tool calls each
const LISTED = 300; // sessions in all, most of them archived

// ---- made-up conversations ----------------------------------------------------------

/** The same numbers every run, so that two runs measure the same thing. */
let seed = 7;
const random = () => ((seed = (seed * 48271) % 2147483647) - 1) / 2147483646;
const between = (from, to) => Math.floor(from + random() * (to - from));
const WORDS = 'the session worker stores every event before it answers so a restart loses nothing and the page asks for what it missed by number while the agent goes on with its turn in the folder of the project'.split(' ');
const words = (n) => Array.from({ length: n }, () => WORDS[between(0, WORDS.length)]).join(' ');
const code = (lines) => Array.from({ length: lines }, (_, i) => `${'  '.repeat(i % 4)}const value${i} = await load("${words(2)}", { retries: ${between(1, 9)} }); // ${words(4)}`).join('\n');
const answer = () => `## ${words(4)}\n\n${words(60)} \`src/${words(1)}.ts:${between(1, 400)}\` ${words(30)}.\n\n- **${words(2)}**: ${words(14)}\n- ${words(16)}\n- ${words(12)}\n\n\`\`\`ts\n${code(between(8, 40))}\n\`\`\`\n\n| what | where |\n| --- | --- |\n| ${words(3)} | \`${words(1)}.rs\` |\n| ${words(3)} | ${words(5)} |\n\n${words(50)}.`;
/** Mostly short, now and then as long as an agent's output gets. */
const output = () => {
  const r = random();
  return code(r < 0.5 ? between(1, 6) : r < 0.85 ? between(20, 90) : r < 0.97 ? between(120, 320) : between(400, 520)).slice(0, 48 * 1024);
};

function* conversation() {
  let id = 0;
  yield ['state', { state: 'idle' }];
  for (let turn = 0; turn < TURNS; turn++) {
    yield ['user', { id: `u${turn}`, text: words(between(10, 80)), source: 'user', mode: 'enqueue' }];
    yield ['state', { state: 'running' }];
    for (let step = 0; step < STEPS; step++) {
      const call = `call${id++}`;
      if (step % 3 === 0) yield ['reasoning', { id: `r${id}`, text: words(between(20, 120)) }];
      if (step % 5 === 4) yield ['assistant', { id: `n${id}`, text: `${words(20)}.` }];
      const [name, args] = step % 4 === 3 ? ['edit', { path: `src/${words(1)}.ts`, old_str: code(8), new_str: code(12) }] : step % 2 ? ['view', { path: `src/${words(1)}.ts` }] : ['bash', { command: `npm test -- ${words(3)}` }];
      yield ['tool_start', { id: call, name, args }];
      yield ['tool_end', { id: call, ok: random() > 0.05, output: output(), exit_code: 0 }];
      yield ['usage', { model: 'mock-1', input: between(1000, 90000), output: between(50, 2000), cache_read: 1000, cache_write: 0, reasoning: 10 }];
    }
    yield ['assistant', { id: `a${turn}`, text: answer() }];
    yield ['state', { state: 'idle' }];
  }
}

function fill(file, project) {
  const db = new DatabaseSync(file);
  const now = Date.now();
  const spec = JSON.stringify({ kind: 'coding', backend: 'mock', cwd: project.dir, permission_mode: 'auto' });
  const session = db.prepare(
    `INSERT INTO sessions (id, worker_id, project_id, kind, title, spec, state, model, preview, last_seq, created_at, updated_at, archived_at, read_seq, news_seq)
     VALUES (?, ?, ?, 'coding', ?, ?, 'idle', 'mock-1', ?, ?, ?, ?, ?, ?, ?)`,
  );
  const event = db.prepare('INSERT INTO events (session_id, seq, ts, kind, data) VALUES (?, ?, ?, ?, ?)');
  const ids = [];
  let bytes = 0;
  db.exec('BEGIN');
  for (let n = 0; n < LISTED; n++) {
    const id = `ses_${String(n).padStart(20, 'a')}`;
    let seq = 0;
    const put = (kind, data) => {
      const text = JSON.stringify(data);
      bytes += text.length;
      event.run(id, ++seq, now - (LISTED - n) * 60_000 + seq, kind, text);
    };
    if (n < LONG) for (const [kind, data] of conversation()) put(kind, data);
    else for (const [kind, data] of [['user', { id: 'u', text: words(12), source: 'user', mode: 'enqueue' }], ['assistant', { id: 'a', text: words(30) }], ['state', { state: 'idle' }]]) put(kind, data);
    session.run(id, project.worker_id, project.id, words(5), spec, words(16), seq, now - n * 3_600_000, now - n * 60_000, n < 40 ? null : now, seq, seq);
    if (n < LONG) ids.push(id);
  }
  db.exec('COMMIT');
  db.close();
  return { ids, megabytes: bytes / 1e6 };
}

// ---- the server ------------------------------------------------------------------------

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-bench-'));
const data = path.join(tmp, 'data');
let server;

async function start() {
  server = spawn(BIN, ['--mock', '--listen', `127.0.0.1:${PORT}`, '--public-url', ORIGIN, '--data-dir', data], {
    stdio: 'ignore',
    env: { ...process.env, SHEPHERD_WEB_DIR: WEB, COPILOT_CLI_PATH: '/nonexistent/copilot', CLAUDE_CLI_PATH: '/nonexistent/claude', SHEPHERD_UPDATE_URL: 'off', SHEPHERD_LOG: 'warn' },
  });
  for (let i = 0; i < 100; i++) {
    if (await fetch(`${ORIGIN}/api/auth/state`).then((r) => r.ok, () => false)) return;
    await new Promise((done) => setTimeout(done, 100));
  }
  throw new Error('the server did not start');
}
const stop = () =>
  new Promise((done) => {
    if (!server || server.exitCode !== null) return done();
    server.once('exit', done);
    server.kill();
  });

let cookie = '';
async function call(method, url, body) {
  const response = await fetch(ORIGIN + url, { method, headers: { origin: ORIGIN, cookie, 'content-type': 'application/json' }, body: body && JSON.stringify(body) });
  if (!response.ok) throw new Error(`${method} ${url}: ${response.status} ${await response.text()}`);
  cookie ||= response.headers.get('set-cookie')?.split(';')[0] ?? '';
  return response.json();
}

async function prepare() {
  fs.mkdirSync(data, { recursive: true });
  await start();
  const token = /[A-Z0-9]{4}(-[A-Z0-9]{4}){3}/.exec(execFileSync(BIN, ['token', '--data-dir', data], { encoding: 'utf8' }))[0];
  const passkey = new Passkey(ORIGIN);
  const started = await call('POST', '/api/auth/register/start', { token, name: 'Bench' });
  await call('POST', '/api/auth/register/finish', { flow: started.flow, token, ...passkey.create(started.options), label: 'bench' });
  const repo = path.join(tmp, 'project');
  fs.mkdirSync(repo);
  const project = await call('POST', '/api/projects', { worker_id: 'local', dir: repo });
  await stop();
  const filled = fill(path.join(data, 'shepherd.db'), project);
  await start();
  return filled;
}

// ---- measuring ---------------------------------------------------------------------------

const results = [];
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function main() {
  const { ids, megabytes } = await prepare();
  console.log(`${LISTED} sessions, ${LONG} of them long, ${megabytes.toFixed(0)} MB of events\n`);
  const browser = await chromium.launch({ channel: process.env.SHEPHERD_E2E_CHANNEL || undefined });
  const [name, value] = cookie.split('=');
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    storageState: { cookies: [{ name, value, domain: 'localhost', path: '/', expires: Date.now() / 1000 + 3600, httpOnly: true, secure: false, sameSite: 'Strict' }], origins: [] },
  });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  const whole = await browser.newBrowserCDPSession();
  await cdp.send('Performance.enable');

  const renderers = async () => (await whole.send('SystemInfo.getProcessInfo')).processInfo.filter((p) => p.type === 'renderer').map((p) => p.id);
  /** Processor time the page took on all its threads: other programs on the
   *  machine make things take longer, but hardly change this. */
  const processor = async () => {
    let ticks = 0;
    for (const id of await renderers()) {
      const fields = fs.readFileSync(`/proc/${id}/stat`, 'utf8').split(') ')[1].split(' ');
      ticks += Number(fields[11]) + Number(fields[12]);
    }
    return ticks * 10; // of 10 ms each
  };
  const metrics = async () => Object.fromEntries((await cdp.send('Performance.getMetrics')).metrics.map((m) => [m.name, m.value]));
  const own = async () => {
    // What is its own: the program itself is shared by every tab.
    const size = (id) => [...fs.readFileSync(`/proc/${id}/smaps_rollup`, 'utf8').matchAll(/^Private_\w+:\s+(\d+)/gm)].reduce((sum, [, kb]) => sum + Number(kb), 0);
    return Math.max(...(await renderers()).map(size)) / 1024;
  };
  const report = (what, values) => {
    results.push({ what, ...values });
    console.log(`${what.padEnd(46)} ${Object.entries(values).map(([k, v]) => `${k} ${typeof v === 'number' ? Math.round(v * 10) / 10 : v}`).join(' · ')}`);
  };
  /** What the page holds on to, after a garbage collection. */
  const memory = async (what) => {
    for (let i = 0; i < 3; i++) await cdp.send('HeapProfiler.collectGarbage');
    const m = await metrics();
    report(what, { 'heap MB': m.JSHeapUsedSize / 1e6, elements: await page.evaluate(() => document.getElementsByTagName('*').length), nodes: m.Nodes, 'renderer MB': await own() });
  };
  /** What the page does while `action` goes on. */
  const work = async (what, action) => {
    await page.evaluate(() => {
      window.longest = 0;
      window.watcher?.disconnect();
      window.watcher = new PerformanceObserver((list) => list.getEntries().forEach((e) => (window.longest = Math.max(window.longest, e.duration))));
      window.watcher.observe({ entryTypes: ['longtask'] });
    });
    const before = await metrics();
    const spent = await processor();
    const at = Date.now();
    if (process.env.SHEPHERD_BENCH_TRACE) await browser.startTracing(page, { path: path.join(process.env.SHEPHERD_BENCH_TRACE, `${what.replace(/\W+/g, '-')}.json`) });
    await action();
    if (process.env.SHEPHERD_BENCH_TRACE) await browser.stopTracing();
    const after = await metrics();
    const total = await processor();
    const took = (key) => (after[key] - before[key]) * 1000;
    report(what, { 'cpu ms': total - spent, 'script ms': took('ScriptDuration'), 'style+layout ms': took('LayoutDuration') + took('RecalcStyleDuration'), 'longest task ms': await page.evaluate(() => window.longest), 'of ms': Date.now() - at });
  };
  const settled = () => page.waitForFunction(() => document.querySelector('.trace .msg-assistant') && !document.querySelector('.auth'));
  const open = async (id) => {
    await page.evaluate((to) => (location.hash = `/s/${to}`), id);
    await settled();
    await wait(250);
  };
  const idle = async (id) => {
    for (let i = 0; i < 600; i++) {
      if ((await call('GET', `/api/sessions/${id}/events?limit=1`)).session.state === 'idle') return;
      await wait(100);
    }
  };
  const say = (id, text) => call('POST', `/api/sessions/${id}/messages`, { text, mode: 'enqueue' });

  await work('open the app on a long conversation', async () => {
    await page.goto(`${ORIGIN}/#/s/${ids[0]}`);
    await settled();
    await wait(1000);
  });
  await memory('… and at rest');

  await work(`look at ${LONG} long conversations`, async () => {
    for (const id of ids) await open(id);
  });
  await memory('… and at rest');

  await page.reload();
  await settled();
  await open(ids[1]);
  await work('scroll back to the start of one', async () => {
    for (let i = 0; i < 200; i++) {
      const there = await page.evaluate(() => {
        const trace = document.querySelector('.trace');
        // Away from the top and back: at the top already, nothing would be scrolled.
        trace.scrollTop = 400;
        trace.scrollTop = 0;
        trace.dispatchEvent(new Event('scroll'));
        return /earlier messages/.test(document.querySelector('.trace-inner > .note')?.textContent ?? '');
      });
      if (!there && i > 3) break;
      await wait(60);
    }
  });
  await memory('… and at rest');

  await page.evaluate(() => (document.querySelector('.trace').scrollTop = 1e9));
  await wait(300);
  await work('a reply streams into it (120 words)', async () => {
    await say(ids[1], 'tell me a story, slow please');
    await wait(1500);
    await idle(ids[1]);
  });
  const box = page.getByRole('textbox', { name: 'Message', exact: true });
  await work('type 60 characters below it', async () => {
    await box.focus();
    await page.keyboard.type('a message to the agent of about sixty characters, or a bit m', { delay: 30 });
  });
  await work('20 tool calls run in it', async () => {
    await say(ids[1], 'slow');
    await wait(1500);
    await idle(ids[1]);
  });

  await page.evaluate(() => (location.hash = '/board'));
  await page.locator('.tile .msg-assistant').first().waitFor();
  await wait(1000);
  await memory('the board');
  await work('8 replies stream on the board', async () => {
    const busy = ids.slice(0, 8);
    await Promise.all(busy.map((id) => say(id, 'tell me a story, slow please')));
    await wait(1500);
    await Promise.all(busy.map(idle));
  });
  await browser.close();
}

try {
  await main();
  const at = process.argv.indexOf('--json');
  if (at > 0) fs.writeFileSync(process.argv[at + 1], JSON.stringify(results, null, 2));
} finally {
  await stop();
  fs.rmSync(tmp, { recursive: true, force: true });
}
