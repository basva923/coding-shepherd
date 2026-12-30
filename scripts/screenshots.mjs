// The pictures of the README: the real web UI on a throwaway server, filled
// with the made-up working day of a made-up developer. No agent runs, no AI
// credits are spent, and nothing of the machine it runs on is in a picture:
// the folders and names shown are fictional.
//
//   node scripts/screenshots.mjs [name ...]     all of them, or only these
//
//   SHEPHERD_BIN_DIR       where the binaries are              [target/debug]
//   SHEPHERD_WEB_DIR       the UI to photograph                [web/dist]
//   SHEPHERD_SHOTS_DIR     where the pictures go               [docs/images]
//   SHEPHERD_SHOTS_PORT    port for the throwaway server       [7895]
//   SHEPHERD_E2E_CHANNEL   browser channel, e.g. "chrome"
//
// Needs what the browser tests need (`npm ci` in e2e/), and node 26 for its
// SQLite. Look at every picture before you commit it.

import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { Passkey } from './passkey.mjs';

const ROOT = path.resolve(import.meta.dirname, '..');
const { chromium } = createRequire(path.join(ROOT, 'e2e/package.json'))('@playwright/test');
const BIN = path.resolve(ROOT, process.env.SHEPHERD_BIN_DIR ?? 'target/debug');
const WEB = path.resolve(ROOT, process.env.SHEPHERD_WEB_DIR ?? 'web/dist');
const OUT = path.resolve(ROOT, process.env.SHEPHERD_SHOTS_DIR ?? 'docs/images');
const PORT = Number(process.env.SHEPHERD_SHOTS_PORT ?? 7895);
const ORIGIN = `http://localhost:${PORT}`;
const MINUTE = 60_000;

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-shots-'));
const data = path.join(tmp, 'data');
const code = path.join(tmp, 'code');
/** What the pictures say instead of the throwaway folder and of the scripted agent's models. */
const SHOWN = [
  [code, '/home/sam/code'],
  ['Fake Sonnet', 'Sonnet'],
];

// The agents are the scripted stand-ins of the tests, and no worker of this
// machine is touched: each has a directory of its own (`--dir`).
const env = {
  ...process.env,
  SHEPHERD_WEB_DIR: WEB,
  SHEPHERD_UPDATE_URL: 'off',
  SHEPHERD_LOG: 'warn',
  COPILOT_CLI_PATH: path.join(ROOT, 'e2e/fake-copilot.mjs'),
  COPILOT_HOME: path.join(tmp, 'copilot'),
  CLAUDE_CLI_PATH: path.join(ROOT, 'e2e/fake-claude.mjs'),
  CLAUDE_CONFIG_DIR: path.join(tmp, 'claude'),
};

// ---- a server and its workers ---------------------------------------------------------

const children = new Set();
function run(program, args) {
  const child = spawn(path.join(BIN, program), args, { stdio: 'ignore', env });
  children.add(child);
  child.once('exit', () => children.delete(child));
  return child;
}
const ended = (child) =>
  new Promise((done) => {
    if (child.exitCode !== null || child.signalCode !== null) return done();
    child.once('exit', done);
    child.kill();
  });

async function until(what, look) {
  for (let i = 0; i < 150; i++) {
    if (await look()) return;
    await new Promise((done) => setTimeout(done, 100));
  }
  throw new Error(`waited too long for ${what}`);
}

async function startServer() {
  const server = run('shepherd', ['--listen', `127.0.0.1:${PORT}`, '--public-url', ORIGIN, '--data-dir', data]);
  await until('the server', () => fetch(`${ORIGIN}/api/auth/state`).then((r) => r.ok, () => false));
  return server;
}

let cookie = '';
async function call(method, url, body) {
  const response = await fetch(ORIGIN + url, { method, headers: { origin: ORIGIN, cookie, 'content-type': 'application/json' }, body: body && JSON.stringify(body) });
  if (!response.ok) throw new Error(`${method} ${url}: ${response.status} ${await response.text()}`);
  cookie ||= response.headers.get('set-cookie')?.split(';')[0] ?? '';
  return response.json();
}

async function register() {
  const token = /[A-Z0-9]{4}(-[A-Z0-9]{4}){3}/.exec(execFileSync(path.join(BIN, 'shepherd'), ['token', '--data-dir', data], { encoding: 'utf8' }))[0];
  const passkey = new Passkey(ORIGIN);
  const started = await call('POST', '/api/auth/register/start', { token, name: 'Sam' });
  await call('POST', '/api/auth/register/finish', { flow: started.flow, token, ...passkey.create(started.options), label: 'Laptop' });
}

/** Add a machine by its one-time code. Answers with its id, its folder and where it keeps its sessions. */
async function addWorker(name) {
  const { command } = await call('POST', '/api/workers/enroll', { name });
  const dir = path.join(tmp, 'workers', name);
  const out = execFileSync(path.join(BIN, 'shepherd-worker'), ['join', '--url', ORIGIN, '--dir', dir, '--no-service', '--code', /--code ([a-z0-9]+)/.exec(command)[1]], { encoding: 'utf8', env });
  return { id: / as (wrk_[a-z0-9]+)/.exec(out)[1], dir, state: path.join(dir, 'state') };
}

// ---- the made-up projects ---------------------------------------------------------------

function write(dir, files) {
  for (const [name, content] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), content);
  }
}

/** A repository with what is committed, and what an agent changed since. */
function repo(name, files, changed = {}) {
  const dir = path.join(code, name);
  write(dir, { 'README.md': `# ${name}\n`, ...files });
  const git = (...args) => execFileSync('git', ['-c', 'user.name=Sam', '-c', 'user.email=sam@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd: dir, stdio: 'ignore' });
  git('init', '-q', '-b', 'main');
  git('add', '-A');
  git('commit', '-qm', 'First version');
  write(dir, changed);
  return dir;
}

const CHECKOUT = `import { useState } from 'react';
import { placeOrder } from '../api/orders';

export function CheckoutForm({ cart }) {
  const [email, setEmail] = useState('');
  const [postcode, setPostcode] = useState('');

  async function submit(event) {
    event.preventDefault();
    await placeOrder({ cart, email, postcode });
  }

  return (
    <form onSubmit={submit}>
      <input value={email} onChange={(e) => setEmail(e.target.value)} />
      <input value={postcode} onChange={(e) => setPostcode(e.target.value)} />
      <button>Place order</button>
    </form>
  );
}
`;

const CHECKOUT_CHANGED = `import { useState } from 'react';
import { placeOrder } from '../api/orders';
import { validate } from './validation';

export function CheckoutForm({ cart }) {
  const [email, setEmail] = useState('');
  const [postcode, setPostcode] = useState('');
  const [errors, setErrors] = useState({});

  async function submit(event) {
    event.preventDefault();
    const found = validate({ email, postcode });
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    await placeOrder({ cart, email: email.trim(), postcode });
  }

  return (
    <form onSubmit={submit} noValidate>
      <Field label="Email" value={email} onChange={setEmail} error={errors.email} />
      <Field label="Postcode" value={postcode} onChange={setPostcode} error={errors.postcode} />
      <button>Place order</button>
    </form>
  );
}
`;

const VALIDATION = `const EMAIL = /^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$/;
const POSTCODE = /^[0-9]{4,5}$/;

/** What is wrong with the form, by field; empty when nothing is. */
export function validate({ email, postcode }) {
  const errors = {};
  if (!EMAIL.test(email.trim())) errors.email = 'Enter a valid email address';
  if (!POSTCODE.test(postcode)) errors.postcode = 'Enter a 4 or 5 digit postcode';
  return errors;
}
`;

const VALIDATION_TEST = `import { expect, test } from 'vitest';
import { validate } from './validation';

test('a complete form has no errors', () => {
  expect(validate({ email: 'sam@example.com', postcode: '1000' })).toEqual({});
});

test('an address without a domain is refused', () => {
  expect(validate({ email: 'sam@', postcode: '1000' })).toHaveProperty('email');
});
`;

// ---- the made-up day ----------------------------------------------------------------------

const id = (name) => `ses_${name.padEnd(20, '0')}`;
let calls = 0;
const said = (text, source = 'user') => ['user', { id: `u${++calls}`, text, source, mode: 'enqueue' }];
const reply = (text) => ['assistant', { id: `a${++calls}`, text }];
const step = (name, args, output = '', ok = true) => {
  const call = `c${++calls}`;
  return [['tool_start', { id: call, name, args }], ['tool_end', { id: call, ok, output, exit_code: ok ? 0 : 1 }]];
};
const busy = (name, args) => ['tool_start', { id: `c${++calls}`, name, args }];
const state = (name, reason) => ['state', { state: name, ...(reason ? { reason } : {}) }];

/** Every session: `ago` is how many minutes ago it last did something. */
function sessions(project) {
  const start = (session, title, prompt) => step('start_session', { project: session.name, prompt, title }, `Started ${id(title.split(' ')[1])}`);
  return [
    {
      id: id('shepherd'), kind: 'orchestrator', title: 'Shepherd', backend: 'claude', model: 'fake-sonnet', ago: 1,
      events: [
        said('Checkout on the webshop accepts any email address. Add validation, and write tests for the cart. And why is the api slow with big orders?'),
        state('running'),
        ...step('list_projects', {}, 'webshop, api, mobile-app, docs'),
        ...start(project.webshop, 'Validate checkout form', 'Validate the checkout form'),
        ...start(project.webshop, 'Tests for the cart', 'Write tests for the cart'),
        ...start(project.api, 'Find slow orders', 'Find out why big orders are slow'),
        reply('Three sessions are on it, and I will tell you when one finishes or needs you:\n\n- **Validate checkout form** in webshop\n- **Tests for the cart** in webshop, in its own worktree\n- **Find slow orders** in api, on build-server'),
        state('idle'),
        said('Session update: Validate checkout form finished.', 'system'),
        state('running'),
        ...step('get_session', { session_id: id('checkout') }, 'finished'),
        ...step('get_diff', { session_id: id('checkout') }, '3 files, +29 -4'),
        reply('**Validate checkout form** is done. Email and postcode are checked before the order is sent, with a message under the field. All 48 tests pass and the changes are ready for your review.\n\n**Find slow orders** found the cause, a query for every order line, and is fixing it now.'),
        state('idle'),
      ],
    },
    {
      id: id('checkout'), title: 'Validate checkout form', project: project.webshop, backend: 'claude', model: 'fake-sonnet', ago: 6, unread: true, parent: true, usd: 0.42,
      events: [
        said('Checkout accepts any email address. Validate the form before an order is placed, so that customers see what is wrong.', 'orchestrator'),
        state('running'),
        ['reasoning', { id: 'r1', text: 'The form posts straight to the API. I will add a small validation module and show the message next to the field.' }],
        ...step('Read', { file_path: 'src/checkout/CheckoutForm.jsx' }, CHECKOUT),
        ...step('Write', { file_path: 'src/checkout/validation.js' }, 'File created'),
        ...step('Edit', { file_path: 'src/checkout/CheckoutForm.jsx' }, 'File updated'),
        ...step('Write', { file_path: 'src/checkout/validation.test.js' }, 'File created'),
        ...step('Bash', { command: 'npm test' }, 'Test Files  9 passed (9)\n     Tests  48 passed (48)'),
        reply('The checkout form now checks its input before an order is placed.\n\n- `validation.js` checks the email address and the postcode\n- Each message is shown under its field\n- Nothing is sent while something is wrong\n\nAll **48 tests** pass, two of them new.'),
        state('idle'),
      ],
    },
    {
      id: id('cart'), title: 'Tests for the cart', project: project.webshop, backend: 'copilot', model: 'auto', ago: 0, parent: true, premium: 1,
      events: [
        said('Write tests for the shopping cart: adding, removing, and the total with a discount.', 'orchestrator'),
        state('running'),
        ...step('view', { path: 'src/cart/cart.js' }, 'export function total(cart) {}'),
        ...step('create', { path: 'src/cart/cart.test.js' }, 'Created'),
        ...step('bash', { command: 'npm test -- cart' }, 'Tests  1 failed | 11 passed (12)', false),
        reply('One test fails: a discount is taken off twice when an item is removed. That is a real bug, so I am fixing it in `cart.js`.'),
        ...step('edit', { path: 'src/cart/cart.js' }, 'Updated'),
        busy('bash', { command: 'npm test -- cart' }),
      ],
    },
    {
      id: id('slow'), title: 'Find slow orders', project: project.api, backend: 'claude', model: 'fake-sonnet', ago: 0, parent: true, usd: 0.87,
      events: [
        said('Orders with many lines are slow. Find out why, and fix it.', 'orchestrator'),
        state('running'),
        ...step('Grep', { pattern: 'order_lines' }, 'src/orders.rs:88'),
        ...step('Bash', { command: 'cargo bench orders' }, 'orders/200 lines  time: 412 ms'),
        reply('Every order line is fetched with a query of its own: 200 lines are 201 queries. One join brings it down to one.'),
        ...step('Edit', { file_path: 'src/orders.rs' }, 'File updated'),
        busy('Bash', { command: 'cargo bench orders' }),
      ],
    },
    {
      id: id('login'), title: 'Upgrade the login library', project: project.mobile, backend: 'copilot', model: 'auto', ago: 3, state: 'waiting', reason: 'permission', mode: 'ask', premium: 2,
      events: [
        said('Upgrade the login library to its latest version and fix what breaks.'),
        state('running'),
        ...step('view', { path: 'package.json' }, '{}'),
        ...step('bash', { command: 'npm outdated' }, 'login-kit  4.2.0  5.1.0'),
        reply('Version 5 renames `signIn` to `authenticate`, in four places. I will install it first.'),
        ['permission', { id: 'p1', kind: 'shell', title: 'Run a shell command', detail: 'npm install login-kit@5.1.0' }],
        state('waiting', 'permission'),
      ],
    },
    {
      id: id('dark'), title: 'Dark mode for settings', project: project.mobile, backend: 'claude', model: 'fake-sonnet', ago: 9, state: 'waiting', reason: 'question', usd: 0.31,
      events: [
        said('Give the settings screen a dark mode.'),
        state('running'),
        ...step('Read', { file_path: 'src/theme.ts' }, 'export const colors = {}'),
        ...step('Grep', { pattern: '#ffffff' }, '14 matches'),
        reply('The colours are written out in 14 places, so I will move them to the theme.'),
        ['question', { id: 'q1', question: 'Should the app follow the phone, or have a switch of its own?', choices: ['Follow the phone', 'A switch in settings', 'Both'], freeform: true }],
        state('waiting', 'question'),
      ],
    },
    {
      id: id('docs'), title: 'Docs for release 2.4', project: project.docs, backend: 'copilot', model: 'auto', ago: 0, premium: 1,
      events: [
        said('Update the docs for release 2.4.'),
        state('running'),
        ...step('bash', { command: 'git log v2.3..v2.4 --oneline' }, '18 commits'),
        reply('Eighteen changes since 2.3, five of them visible to users. I am writing those up.'),
        ...step('edit', { path: 'guide/install.md' }, 'Updated'),
        busy('edit', { path: 'guide/whats-new.md' }),
      ],
    },
    {
      id: id('audit'), title: 'Nightly dependency check', project: project.api, backend: 'copilot', model: 'auto', ago: 312, premium: 1,
      events: [
        said('Check the dependencies for known problems and update what is safe.', 'routine'),
        state('running'),
        ...step('bash', { command: 'cargo audit' }, '0 vulnerabilities found'),
        ...step('bash', { command: 'cargo update --dry-run' }, '3 packages'),
        reply('No known vulnerabilities. Three patch updates are applied, and all tests pass.'),
        state('idle'),
      ],
    },
    {
      id: id('images'), title: 'Smaller product images', project: project.webshop, backend: 'claude', model: 'fake-sonnet', ago: 95, usd: 0.24,
      events: [
        said('The product page loads 6 MB of images. Bring that down.'),
        state('running'),
        ...step('Bash', { command: 'npm run build' }, 'built in 4.1s'),
        ...step('Edit', { file_path: 'src/product/Gallery.jsx' }, 'File updated'),
        reply('The product page went from 6.1 MB to 780 kB: images are served in the size they are shown at, and load when they are scrolled to.'),
        state('idle'),
      ],
    },
  ];
}

/** Put the day into the database, as the server would have stored it. `states`: where each worker keeps its sessions. */
function fill(project, states) {
  const db = new DatabaseSync(path.join(data, 'shepherd.db'));
  const now = Date.now();
  const event = db.prepare('INSERT INTO events (session_id, seq, ts, kind, data) VALUES (?, ?, ?, ?, ?)');
  const session = db.prepare(
    `INSERT INTO sessions (id, worker_id, project_id, kind, parent_id, title, title_locked, spec, state, state_reason, model, preview, last_seq, input_tokens, output_tokens, model_calls,
       cost, cost_usd, context_tokens, context_limit, created_at, updated_at, read_seq, news_seq)
     VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 200000, ?, ?, ?, ?)`,
  );
  db.exec('BEGIN');
  for (const s of sessions(project)) {
    const last = s.events.at(-1);
    const end = now - s.ago * MINUTE - 20_000;
    // A step takes a few seconds, never the same.
    const times = [end];
    for (let i = 1; i <= s.events.length; i++) times.unshift(times[0] - 1_300 - ((i * 37) % 11) * 900);
    const at = (seq) => times[seq];
    s.events.forEach(([kind, body], i) => event.run(s.id, i + 1, at(i + 1), kind, JSON.stringify(body)));
    const seq = s.events.length;
    const spec = { kind: s.kind ?? 'coding', backend: s.backend, model: s.model, cwd: s.project?.dir ?? path.join(data, 'orchestrator'), permission_mode: s.mode ?? 'auto' };
    const preview = s.events.findLast(([kind]) => kind === 'assistant')[1].text.replace(/[*`]/g, '').slice(0, 200);
    // Its worker knows it too, or it would say that the session is gone. As
    // idle: a worker that starts takes up what was busy.
    const known = path.join(states[s.project?.worker_id ?? 'local'], 'sessions', s.id);
    fs.mkdirSync(known, { recursive: true });
    const head = s.project && execFileSync('git', ['rev-parse', 'HEAD'], { cwd: s.project.dir, encoding: 'utf8' }).trim();
    fs.writeFileSync(path.join(known, 'meta.json'), JSON.stringify({ spec, cwd: spec.cwd, native_id: null, next_seq: seq + 1, state: 'idle', start_head: head, start_at: at(0), initialized: true }));
    session.run(
      s.id, s.project?.worker_id ?? 'local', s.project?.id ?? null, spec.kind, s.parent ? id('shepherd') : null, s.title, JSON.stringify(spec),
      s.state ?? (last[0] === 'state' ? last[1].state : 'running'), s.reason ?? null, s.model, preview, seq, 48_000 * seq, 610 * seq, seq,
      s.premium ?? 0, s.usd ?? 0, 3_100 * seq, at(0), end, s.unread ? 0 : seq, seq,
    );
  }
  // Weeks of spending, a little different every day and quiet in the weekend.
  const spend = db.prepare('INSERT INTO spend (bucket, project_id, backend, model, calls, input, output, usd, premium) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)');
  const share = [[project.webshop, 3.1], [project.api, 2.2], [project.mobile, 1.5], [project.docs, 0.6]];
  for (let day = 0; day < 90; day++) {
    const ts = now - day * 24 * 60 * MINUTE;
    const weekend = [0, 6].includes(new Date(ts).getDay());
    share.forEach(([of, usd], i) => {
      const amount = usd * (weekend ? 0.12 : 1) * (0.55 + (((day * 37 + i * 53) % 89) / 89) * 0.9);
      spend.run(Math.floor(ts / 900_000), of.id, 'claude', i % 2 ? 'sonnet' : 'opus', 40, Math.round(amount * 900_000), Math.round(amount * 14_000), amount, 0);
    });
  }
  db.exec('COMMIT');
  db.close();
}

// ---- the pictures ----------------------------------------------------------------------------

/** Write a comment on a line of the diff, and leave it saved there. */
async function comment(page, code, text) {
  const line = page.locator('.diff-line').filter({ hasText: code });
  await line.hover();
  await line.getByRole('button', { name: /^Comment on/ }).click();
  await page.keyboard.type(text);
  await page.keyboard.press('Control+Enter');
  await page.mouse.move(0, 0);
  await page.getByText(text).evaluate((note) => note.scrollIntoView({ block: 'center' }));
}

/** A PNG as WebP, which the browser can write: a fifth of the size, and it stays in the repository for ever. */
async function webp(page, png) {
  const base64 = await page.evaluate(async (source) => {
    const image = new Image();
    image.src = `data:image/png;base64,${source}`;
    await image.decode();
    const canvas = document.createElement('canvas');
    [canvas.width, canvas.height] = [image.width, image.height];
    canvas.getContext('2d').drawImage(image, 0, 0);
    return canvas.toDataURL('image/webp', 0.88).split(',')[1];
  }, png.toString('base64'));
  return Buffer.from(base64, 'base64');
}

const DESKTOP = { width: 1360, height: 800 };
const PHONE = { width: 390, height: 780 };
const SHOTS = [
  { name: 'shepherd', at: `/s/${id('shepherd')}`, dark: true },
  { name: 'board', at: '/board' },
  { name: 'changes', at: `/s/${id('checkout')}/changes`, prefs: { navCollapsed: true, panelCollapsed: true }, before: (page) => comment(page, 'const POSTCODE', 'Allow letters too: we also ship to the UK and the Netherlands.') },
  { name: 'spending', at: '/settings/spending' },
  { name: 'routines', at: '/routines' },
  { name: 'phone', at: `/s/${id('dark')}`, size: PHONE },
];

async function photograph(only) {
  const browser = await chromium.launch({ channel: process.env.SHEPHERD_E2E_CHANNEL || undefined });
  const [name, value] = cookie.split('=');
  try {
    for (const shot of SHOTS.filter((s) => !only.length || only.includes(s.name))) {
      for (const colorScheme of shot.dark ? ['light', 'dark'] : ['light']) {
        const context = await browser.newContext({
          viewport: shot.size ?? DESKTOP,
          deviceScaleFactor: 2,
          colorScheme,
          locale: 'en-GB',
          timezoneId: 'UTC',
          reducedMotion: 'reduce',
          storageState: { cookies: [{ name, value, domain: 'localhost', path: '/', expires: Date.now() / 1000 + 3600, httpOnly: true, secure: false, sameSite: 'Strict' }], origins: [] },
        });
        const page = await context.newPage();
        if (shot.prefs) await page.addInitScript((prefs) => localStorage.setItem('shepherd.prefs', prefs), JSON.stringify(shot.prefs));
        await page.goto(`${ORIGIN}/#${shot.at}`);
        await page.waitForLoadState('load');
        await page.waitForTimeout(1500);
        await shot.before?.(page);
        await page.evaluate(
          (shown) => {
            const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
            while (walk.nextNode()) for (const [from, to] of shown) if (walk.currentNode.data.includes(from)) walk.currentNode.data = walk.currentNode.data.replaceAll(from, to);
          },
          SHOWN,
        );
        const file = path.join(OUT, `${shot.name}${colorScheme === 'dark' ? '-dark' : ''}.webp`);
        fs.writeFileSync(file, await webp(page, await page.screenshot()));
        console.log(path.relative(ROOT, file));
        await context.close();
      }
    }
  } finally {
    await browser.close();
  }
}

async function main() {
  for (const dir of [data, code, env.COPILOT_HOME, env.CLAUDE_CONFIG_DIR, OUT]) fs.mkdirSync(dir, { recursive: true });
  let server = await startServer();
  await register();
  const machines = [await addWorker('build-server'), await addWorker('laptop')];
  const online = () => call('GET', '/api/workers').then(({ workers }) => workers.length === 3 && workers.every((w) => w.online));
  let running = machines.map(({ dir }) => run('shepherd-worker', ['run', '--dir', dir]));
  await until('the workers', online);

  const add = (worker, dir) => call('POST', '/api/projects', { worker_id: worker, dir });
  const shop = repo(
    'webshop',
    { 'src/checkout/CheckoutForm.jsx': CHECKOUT, 'src/cart/cart.js': 'export const total = (cart) => cart.reduce((sum, item) => sum + item.price, 0);\n', 'package.json': '{ "name": "webshop" }\n' },
    { 'src/checkout/CheckoutForm.jsx': CHECKOUT_CHANGED, 'src/checkout/validation.js': VALIDATION, 'src/checkout/validation.test.js': VALIDATION_TEST },
  );
  const project = {
    webshop: await add('local', shop),
    api: await add(machines[0].id, repo('api', { 'src/orders.rs': 'pub fn orders() {}\n' })),
    mobile: await add(machines[1].id, repo('mobile-app', { 'src/theme.ts': 'export const colors = {};\n' })),
    docs: await add('local', repo('docs', { 'guide/install.md': '# Install\n' })),
  };
  const routine = (name, prompt, schedule, ...of) => call('POST', '/api/routines', { name, prompt, schedule, project_ids: of.map((project) => project.id), worktree: false, enabled: true });
  await routine('Nightly dependency check', 'Check the dependencies for known problems and update what is safe.', '0 3 * * *', project.api, project.webshop);
  await routine('Morning triage', 'Read the issues that came in since yesterday, and label them.', '0 9 * * 1-5', project.webshop);
  await routine('Review PR', 'Review the current branch against main. Look for bugs first, style last.', '');

  // The day is written while nothing runs, so that the server reads it as its own.
  await Promise.all([server, ...running].map(ended));
  fill(project, { local: path.join(data, 'worker'), [machines[0].id]: machines[0].state, [machines[1].id]: machines[1].state });
  server = await startServer();
  running = machines.map(({ dir }) => run('shepherd-worker', ['run', '--dir', dir]));
  await until('the workers', online);
  await photograph(process.argv.slice(2));
}

try {
  await main();
} finally {
  await Promise.all([...children].map(ended));
  fs.rmSync(tmp, { recursive: true, force: true });
}
