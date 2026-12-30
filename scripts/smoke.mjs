#!/usr/bin/env node
// End-to-end smoke test against a running server started with --mock.
//
//   SHEPHERD_URL=http://localhost:7711 SHEPHERD_TOKEN=XXXX-XXXX-XXXX-XXXX node scripts/smoke.mjs
//
// It registers with a software passkey (an independent WebAuthn
// implementation on Node's crypto), signs in again with it, and exercises
// sessions, steering, permissions, questions, side questions, diffs, search,
// the live event stream, files, slash commands, the orchestrator with its
// skills and settings, projects, routines, worker enrollment and uninstalling, join keys
// (also from an env file),
// a proxy, agent sign-in and updates through the public HTTP API only.
// (The web UI itself is covered by the Playwright tests in e2e/.)

import crypto from 'node:crypto';
import { execFileSync, spawn as spawnProcess, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { Passkey as SoftwarePasskey } from './passkey.mjs';

const URL_BASE = (process.env.SHEPHERD_URL || 'http://localhost:7700').replace(/\/$/, '');
const TOKEN = process.env.SHEPHERD_TOKEN || '';
const WORKER_BIN = process.env.SHEPHERD_WORKER_BIN || '';
const origin = new URL(URL_BASE).origin;
const rpId = new URL(URL_BASE).hostname;

let cookie = '';
let passed = 0;
const b64 = (buf) => Buffer.from(buf).toString('base64url');
/** A software passkey bound to the server under test. */
class Passkey extends SoftwarePasskey {
  constructor() {
    super(origin);
  }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Run a program to its end and return what it printed; never throws. */
function spawnSyncText(bin, args, env) {
  const done = spawnSync(bin, args, { encoding: 'utf8', env });
  return { out: done.stdout ?? '', err: done.stderr ?? String(done.error ?? '') };
}

/** The same without blocking this process (for a program that talks to a server running in it). */
function spawnText(bin, args, env) {
  return new Promise((resolve) => {
    const child = spawn(bin, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
    let [out, err] = ['', ''];
    child.stdout.on('data', (d) => (out += d));
    child.stderr.on('data', (d) => (err += d));
    child.on('close', () => resolve({ out, err }));
  });
}

// Whatever this test starts is stopped when it ends, also when a check fails
// half-way: a worker left running would keep knocking on the next test server.
const started_ = [];
function spawn(...args) {
  const child = spawnProcess(...args);
  started_.push(child);
  return child;
}
process.on('exit', () => {
  for (const child of started_) {
    try { child.kill('SIGKILL'); } catch { /* already gone */ }
  }
});

function check(condition, label, detail = '') {
  if (!condition) {
    console.error(`  FAIL ${label} ${detail}`);
    process.exit(1);
  }
  passed += 1;
  console.log(`  ok   ${label}`);
}

async function api(method, pathname, body, opts = {}) {
  const headers = { origin: opts.origin ?? origin };
  if (cookie && !opts.anonymous) headers.cookie = cookie;
  if (body !== undefined) headers['content-type'] = 'application/json';
  const res = await fetch(URL_BASE + pathname, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  const setCookie = res.headers.get('set-cookie');
  if (setCookie && !opts.keepCookie) cookie = setCookie.split(';')[0];
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not json */ }
  return { status: res.status, json, text, headers: res.headers };
}

/** The project for a folder on a worker (the built-in one unless named): made when it is not one yet. */
async function projectFor(dir, workerId) {
  const made = await api('POST', '/api/projects', { worker_id: workerId ?? (await api('GET', '/api/bootstrap')).json.local_worker, dir });
  if (made.status !== 200) throw new Error(`no project for ${dir}: ${made.text}`);
  return made.json;
}

/** Start a coding session in a folder, through its project. */
async function startIn(dir, body, workerId) {
  const project = await projectFor(dir, workerId);
  return api('POST', '/api/sessions', { backend: 'mock', project_id: project.id, ...body });
}

/**
 * Open the worker link the way a program does (no Origin) and say nothing.
 * `said()` is what the server sent so far; `closed` whether it hung up.
 */
function silentWorkerSocket() {
  return new Promise((resolve) => {
    const state = { text: '', closed: false, socket: null, said: () => state.text, end: () => state.socket?.destroy() };
    const req = http.get(`${URL_BASE}/api/worker/ws`, { headers: { connection: 'Upgrade', upgrade: 'websocket', 'sec-websocket-version': '13', 'sec-websocket-key': crypto.randomBytes(16).toString('base64') } });
    req.on('upgrade', (_res, socket, head) => {
      state.socket = socket;
      state.text += head.toString('latin1');
      socket.on('data', (data) => { state.text += data.toString('latin1'); });
      socket.on('close', () => { state.closed = true; });
      socket.on('error', () => { state.closed = true; });
      resolve(state);
    });
    req.on('response', () => { state.closed = true; resolve(state); });
    req.on('error', () => { state.closed = true; resolve(state); });
  });
}

/**
 * A request to a sign-in endpoint that announces a body and never sends it.
 * Resolves with the status line and how long the server kept the connection.
 */
function stalledRequest(give = 40_000) {
  return new Promise((resolve) => {
    const started = Date.now();
    const { hostname, port } = new URL(URL_BASE);
    const socket = net.connect(Number(port), hostname);
    let answer = '';
    const done = (open) => resolve({ status: Number(answer.split(' ')[1] || 0), seconds: (Date.now() - started) / 1000, open });
    socket.on('connect', () => socket.write(`POST /api/auth/login/finish HTTP/1.1\r\nHost: ${hostname}\r\nOrigin: ${origin}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{`));
    socket.on('data', (data) => { answer += data.toString('latin1'); });
    socket.on('close', () => done(false));
    socket.on('error', () => done(false));
    setTimeout(() => { done(true); socket.destroy(); }, give);
  });
}

/** A request with a raw body (uploads) or a raw answer (downloads). */
async function raw(method, pathname, body) {
  const headers = { origin, cookie };
  if (body !== undefined) headers['content-type'] = 'application/octet-stream';
  const res = await fetch(URL_BASE + pathname, { method, headers, body });
  return { status: res.status, bytes: Buffer.from(await res.arrayBuffer()), headers: res.headers };
}

/** Open the live event stream; `next(predicate)` waits for a matching message. */
async function liveStream() {
  const controller = new AbortController();
  const res = await fetch(`${URL_BASE}/api/live`, { headers: { cookie, accept: 'text/event-stream' }, signal: controller.signal });
  const reader = res.body.getReader();
  const seen = [];
  const waiters = [];
  let buffer = '';
  (async () => {
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += Buffer.from(value).toString();
        let end;
        while ((end = buffer.indexOf('\n\n')) >= 0) {
          const frame = buffer.slice(0, end);
          buffer = buffer.slice(end + 2);
          if (!frame.startsWith('data: ')) continue; // keepalive comment
          const message = JSON.parse(frame.slice(6));
          seen.push(message);
          for (const waiter of [...waiters]) if (waiter.predicate(message)) { waiters.splice(waiters.indexOf(waiter), 1); waiter.resolve(message); }
        }
      }
    } catch { /* closed */ }
  })();
  const next = (predicate, timeoutMs = 10000) => new Promise((resolve, reject) => {
    const found = seen.find(predicate);
    if (found) return resolve(found);
    const waiter = { predicate, resolve };
    waiters.push(waiter);
    setTimeout(() => reject(new Error('timed out waiting for a live message')), timeoutMs);
  });
  return { status: res.status, type: res.headers.get('content-type'), seen, next, close: () => controller.abort() };
}

// ---- helpers -------------------------------------------------------------------

/**
 * Wait until `look` answers with something: that answer, or `null` when it
 * never does. Whatever is waited for here — a worker coming online, a file
 * disappearing, an entry in the log — is waited for this way, and never by
 * sleeping for as long as it usually takes.
 */
async function until(look, timeoutMs = 10000, everyMs = 100) {
  for (const deadline = Date.now() + timeoutMs; ; ) {
    const found = await look();
    if (found) return found;
    if (Date.now() >= deadline) return null;
    await sleep(everyMs);
  }
}

async function eventsUntil(sessionId, predicate, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  let all = [];
  while (Date.now() < deadline) {
    const after = all.length ? all[all.length - 1].seq : 0;
    const res = await api('GET', `/api/sessions/${sessionId}/events?after=${after}&limit=1000`);
    all = all.concat(res.json.events);
    if (predicate(all, res.json.session)) return { events: all, session: res.json.session };
    await sleep(150);
  }
  console.error(all.map((e) => `${e.seq} ${e.kind} ${JSON.stringify(e.data).slice(0, 100)}`).join('\n'));
  throw new Error(`timed out waiting on ${sessionId}`);
}
const lastState = (events) => [...events].reverse().find((e) => e.kind === 'state')?.data.state;
/** Answer the question a session waits on: an answer names its question. */
async function answer(sessionId, text) {
  const { json } = await api('GET', `/api/sessions/${sessionId}/events?limit=200`);
  return api('POST', `/api/sessions/${sessionId}/answer`, { request_id: json.events.findLast((e) => e.kind === 'question')?.data.id, answer: text });
}
const reached = (state) => (events) => lastState(events) === state;

function tempRepo() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-repo-'));
  const git = (...args) => execFileSync('git', args, { cwd: dir, stdio: 'ignore' });
  git('init', '-q', '-b', 'main');
  fs.writeFileSync(path.join(dir, 'README.md'), '# demo\n');
  git('add', '-A');
  git('-c', 'user.email=smoke@example.com', '-c', 'user.name=smoke', 'commit', '-qm', 'init');
  return dir;
}

// ---- the test --------------------------------------------------------------------

console.log(`Smoke test against ${URL_BASE}`);

console.log('auth');
let res = await api('GET', '/api/auth/state');
check(res.status === 200 && res.json.authenticated === false, 'state is readable while signed out');
check((await api('GET', '/api/bootstrap')).status === 401, 'the API requires sign-in');
check(res.headers.get('content-security-policy')?.includes("default-src 'self'"), 'security headers are set');
check(res.headers.get('cache-control') === 'no-store', 'API answers are never cached');
check(!res.headers.get('strict-transport-security'), 'plain HTTP on localhost does not claim HTTPS');
{
  // The worker link is for programs: a web page (which always names itself) is turned away.
  const status = await new Promise((resolve) => {
    const req = http.get(`${URL_BASE}/api/worker/ws`, { headers: { connection: 'Upgrade', upgrade: 'websocket', 'sec-websocket-version': '13', 'sec-websocket-key': 'dGhlIHNhbXBsZSBub25jZQ==', origin: 'https://evil.example' } }, (r) => resolve(r.statusCode));
    req.on('upgrade', (r, socket) => { socket.destroy(); resolve(r.statusCode); });
    req.on('error', () => resolve(0));
  });
  check(status === 403, 'a browser cannot open the worker link', String(status));
}

// Sent now, looked at in "sign-ins" below: the server has to end it by itself.
const stalled = stalledRequest();

const passkey = new Passkey();
if (res.json.setup_needed) {
  check(TOKEN !== '', 'SHEPHERD_TOKEN provided for first registration');
  check((await api('POST', '/api/auth/register/start', { token: 'AAAA-AAAA-AAAA-AAAA', name: 'x' })).status === 403, 'a wrong registration token is refused');
  // Anyone can send wrong tokens; that must not use up the owner's chance to send the right one.
  const wrong = await Promise.all(Array.from({ length: 40 }, () => api('POST', '/api/auth/register/start', { token: 'BBBB-BBBB-BBBB-BBBB', name: 'x' })));
  check(wrong.every((r) => r.status === 403), 'and so is every further one', wrong.map((r) => r.status).join(' '));
  check((await api('POST', '/api/auth/register/start', { token: TOKEN, name: 'smoke' }, { origin: 'https://evil.example' })).status === 403, 'cross-site POST is refused');

  res = await api('POST', '/api/auth/register/start', { token: TOKEN, name: 'Smoke Tester' });
  check(res.status === 200 && res.json.options.rp.id === rpId, 'registration ceremony starts with the right token, however many wrong ones came before', JSON.stringify(res.json));
  const phished = await api('POST', '/api/auth/register/finish', { flow: res.json.flow, token: TOKEN, ...passkey.create(res.json.options, 'https://evil.example'), label: 'x' });
  check(phished.status === 400 && /evil\.example/.test(phished.json.error), 'a credential created on another origin is refused');
  {
    // A ceremony belongs to this server and is what the server made it.
    const [flowBody, seal] = res.json.flow.split('.');
    const edited = b64(Buffer.from(flowBody, 'base64url').toString().replace('"new_user":true', '"new_user":false'));
    const changed = await api('POST', '/api/auth/register/finish', { flow: `${edited}.${seal}`, token: TOKEN, ...passkey.create(res.json.options), label: 'x' });
    check(edited !== flowBody && changed.status === 400 && /expired/.test(changed.json.error), 'a ceremony that was tampered with is refused', JSON.stringify(changed.json));
    const login = await api('POST', '/api/auth/login/start', {});
    check((await api('POST', '/api/auth/register/finish', { flow: login.json.flow, token: TOKEN, ...passkey.create(login.json.options), label: 'x' })).status === 400, 'a sign-in ceremony cannot register a passkey');
  }

  const registration = { flow: res.json.flow, token: TOKEN, ...passkey.create(res.json.options), label: 'software key' };
  res = await api('POST', '/api/auth/register/finish', registration);
  check(res.status === 200 && cookie.includes('shepherd_session='), 'passkey registered and signed in', JSON.stringify(res.json));
  check((await api('POST', '/api/auth/register/finish', registration, { keepCookie: true })).status === 400, 'a ceremony cannot be replayed');
  check((await api('POST', '/api/auth/register/start', { token: TOKEN, name: 'again' })).status === 403, 'the registration token is single use');

  await api('POST', '/api/auth/logout');
  check((await api('GET', '/api/bootstrap')).status === 401, 'logout ends the session');
  cookie = '';

  res = await api('POST', '/api/auth/login/start', {});
  const stranger = new Passkey();
  check((await api('POST', '/api/auth/login/finish', { flow: res.json.flow, ...stranger.get(res.json.options) })).status === 401, 'an unknown passkey cannot sign in');
  res = await api('POST', '/api/auth/login/start', {});
  const assertion = passkey.get(res.json.options);
  const forged = { ...assertion, signature: b64(crypto.randomBytes(70)) };
  check((await api('POST', '/api/auth/login/finish', { flow: res.json.flow, ...forged })).status === 401, 'a forged signature cannot sign in');
  res = await api('POST', '/api/auth/login/start', {});
  // Anyone may start sign-ins, as many as they like. That must not end this one.
  for (let i = 0; i < 6; i++) await Promise.all(Array.from({ length: 250 }, () => api('POST', '/api/auth/login/start', {})));
  const signIn = { flow: res.json.flow, ...passkey.get(res.json.options) };
  res = await api('POST', '/api/auth/login/finish', signIn);
  check(res.status === 200 && cookie !== '', 'the passkey signs in, whatever number of sign-ins strangers started meanwhile', JSON.stringify(res.json));
  check((await api('POST', '/api/auth/login/finish', signIn, { keepCookie: true })).status === 400, 'a sign-in cannot be replayed');
  {
    // A sign-in lasts four hours and says so, so the page can ask for the
    // passkey in time. Using it does not make it last longer.
    const left = async () => (await api('GET', '/api/auth/state')).json.expires_in_ms;
    const first = await left();
    check(first > 4 * 3600e3 - 60e3 && first <= 4 * 3600e3, 'a sign-in lasts four hours', String(first));
    await api('GET', '/api/bootstrap');
    check((await left()) <= first, 'and being used does not extend it');
    check((await api('GET', '/api/auth/state', undefined, { anonymous: true })).json.expires_in_ms === null, 'a visitor has none');
    // The passkey again makes a new sign-in, in place of the one the browser had.
    const before = cookie;
    res = await api('POST', '/api/auth/login/start', {});
    res = await api('POST', '/api/auth/login/finish', { flow: res.json.flow, ...passkey.get(res.json.options) });
    check(res.status === 200 && cookie !== before, 'the passkey signs in again');
    const now = cookie;
    cookie = before;
    check((await api('GET', '/api/bootstrap')).status === 401, 'which ends the sign-in it replaces');
    cookie = now;
    check((await api('GET', '/api/bootstrap')).status === 200 && (await left()) >= first - 1000, 'and starts the four hours anew');
  }
} else {
  console.log('  (an account already exists; set SHEPHERD_COOKIE to reuse a login)');
  cookie = process.env.SHEPHERD_COOKIE || '';
}

console.log('bootstrap');
// The built-in worker describes itself a moment after the server is up.
let boot = await until(async () => {
  const answer = (await api('GET', '/api/bootstrap')).json;
  return answer.workers[0]?.info.backends.some((b) => b.name === 'mock') && answer;
}, 20000);
const local = boot.workers.find((w) => w.id === boot.local_worker);
check(local?.online && local.kind === 'embedded', 'the built-in worker is online');
check(local.info.backends.some((b) => b.name === 'mock' && b.ready), 'the mock agent is offered (server runs with --mock)');
res = await api('GET', '/api/auth/passkeys');
check(res.json.passkeys.length === 1 && res.json.passkeys[0].last_used_at, 'passkey is listed with last use');
check((await api('DELETE', `/api/auth/passkeys/${res.json.passkeys[0].id}`)).status === 400, 'the last passkey cannot be deleted');

console.log('projects');
const repo = tempRepo();
res = await api('POST', '/api/projects', { worker_id: boot.local_worker, dir: `${repo}/../${path.basename(repo)}/` });
const project = res.json;
check(res.status === 200 && project.dir === repo && project.name === path.basename(repo) && project.worker_id === boot.local_worker, 'a folder on a worker becomes a project, named after it', res.text);
check((await api('POST', '/api/projects', { worker_id: boot.local_worker, dir: repo, name: 'again' })).json.id === project.id, 'a folder is one project, however it is spelled');
for (const [dir, why] of [['/definitely/not/here', 'that does not exist'], [os.homedir(), 'that is a home directory'], ['/', 'that is the whole machine'], [path.join(repo, 'README.md'), 'that is a file']]) {
  check((await api('POST', '/api/projects', { worker_id: boot.local_worker, dir })).status === 400, `a folder ${why} is refused`);
}
check((await api('POST', '/api/projects', { worker_id: 'wrk_nope', dir: repo })).status === 404, 'a project needs a worker that exists');
res = await api('PATCH', `/api/projects/${project.id}`, { name: 'Smoke project' });
check(res.json.name === 'Smoke project' && (await api('GET', '/api/projects')).json.projects.some((p) => p.id === project.id && p.name === 'Smoke project'), 'a project is renamed');
check((await api('PATCH', `/api/projects/${project.id}`, { name: '  ' })).status === 400, 'but not to nothing');
check((await api('GET', '/api/bootstrap')).json.projects.length === 1, 'the first frame of the UI has the projects');
{
  const scratch = await projectFor(tempRepo());
  res = await api('POST', '/api/sessions', { backend: 'mock', project_id: scratch.id, prompt: 'ask me a question' });
  await eventsUntil(res.json.id, reached('waiting'));
  check((await api('DELETE', `/api/projects/${scratch.id}`)).status === 400, 'a project with a session at work is not removed');
  await answer(res.json.id, 'Quick patch');
  await eventsUntil(res.json.id, reached('idle'));
  check((await api('DELETE', `/api/projects/${scratch.id}`)).status === 200, 'a project is removed');
  const kept = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.id === res.json.id);
  check(kept?.archived_at > 0 && kept.project_id === scratch.id, 'its sessions are archived and stay readable');
  check((await api('POST', '/api/sessions', { backend: 'mock', project_id: scratch.id, prompt: 'x' })).status === 404, 'and no session starts in it any more');
  await api('DELETE', `/api/sessions/${res.json.id}`);
}

console.log('routines');
res = await api('GET', '/api/routines');
check(res.status === 200 && res.json.routines.length === 0 && res.json.timezone === 'UTC', 'there are no routines to begin with, and schedules are in UTC', res.text);
res = await api('POST', '/api/routines/preview', { schedule: '0 9 * * 1-5' });
check(res.status === 200 && res.json.next.length === 3 && res.json.next.every((ts) => new Date(ts).getUTCHours() === 9 && new Date(ts).getUTCMinutes() === 0 && ![0, 6].includes(new Date(ts).getUTCDay())),
  'a schedule says when it runs next', res.text);
for (const [schedule, why] of [['every morning', 'five parts'], ['61 * * * *', 'minute'], ['0 0 31 2 *', 'never runs']]) {
  res = await api('POST', '/api/routines/preview', { schedule });
  check(res.status === 400 && res.json.error.includes(why), `"${schedule}" is refused, with the reason`, res.text);
}
// Schedules are in the owner's time zone, which is a name from the time zone database.
const settingsBefore = (await api('GET', '/api/settings')).json.settings;
check((await api('PUT', '/api/settings', { ...settingsBefore, timezone: '../../etc/passwd' })).status === 400, 'a time zone is a name, never a path');
if (fs.existsSync('/usr/share/zoneinfo/Europe/Brussels')) {
  res = await api('PUT', '/api/settings', { ...settingsBefore, timezone: 'Europe/Brussels' });
  check(res.status === 200 && res.json.settings.timezone === 'Europe/Brussels', 'the time zone of schedules is a setting', res.text);
  res = await api('POST', '/api/routines/preview', { schedule: '0 9 * * *' });
  const brussels = new Intl.DateTimeFormat('en-GB', { timeZone: 'Europe/Brussels', hour: '2-digit', minute: '2-digit' });
  check(res.json.timezone === 'Europe/Brussels' && res.json.next.every((ts) => brussels.format(new Date(ts)) === '09:00'), 'nine o\'clock is nine o\'clock there, summer and winter', res.text);
  await api('PUT', '/api/settings', settingsBefore);
}
const routineRepo = tempRepo();
const routineProject = await projectFor(routineRepo);
res = await api('POST', '/api/routines', { prompt: 'say hello from the schedule\nand nothing else', schedule: '*  * * * *', project_ids: [routineProject.id] });
const everyMinute = res.json;
check(res.status === 200 && everyMinute.name === 'say hello from the schedule' && everyMinute.schedule === '* * * * *' && everyMinute.enabled && everyMinute.next_run_at - Date.now() <= 60_000,
  'a routine is a prompt, a schedule and a project; it is named after its prompt', res.text);
// It runs when its time comes: watched while the rest of this test goes on, and switched off after its first run.
const ranOnSchedule = (async () => {
  const ran = await until(async () => {
    const now = (await api('GET', '/api/routines')).json.routines.find((r) => r.id === everyMinute.id);
    return now?.last_session_id && now;
  }, 75000, 500);
  if (ran) await api('PATCH', `/api/routines/${everyMinute.id}`, { enabled: false });
  return ran;
})();
check((await api('POST', '/api/routines', { name: 'Say hello from the SCHEDULE', prompt: 'x', schedule: '0 9 * * *', project_ids: [routineProject.id] })).status === 400, 'two routines cannot have one name');
check((await api('POST', '/api/routines', { prompt: 'x', schedule: '0 9 * * *', project_ids: ['prj_nope'] })).status === 400, 'a routine needs a project that exists');
check((await api('POST', '/api/routines', { prompt: '  ', schedule: '0 9 * * *', project_ids: [routineProject.id] })).status === 400, 'and a prompt');
check((await api('POST', '/api/routines', { prompt: 'x', schedule: 'tomorrow', project_ids: [routineProject.id] })).status === 400, 'and a schedule that is one');
res = await api('POST', '/api/routines', { name: 'Slow work', prompt: 'slow work for the routine', schedule: '0 3 1 1 *', project_ids: [routineProject.id], worktree: true });
const yearly = res.json;
check(res.status === 200 && yearly.worktree && yearly.last_run_at === null, 'a routine can give each run its own worktree', res.text);
res = await api('POST', `/api/routines/${yearly.id}/run`);
const firstRun = res.json.sessions?.[0];
check(res.status === 200 && res.json.sessions.length === 1 && res.json.missed.length === 0 && firstRun.routine_id === yearly.id && firstRun.title === 'Slow work' && firstRun.project_id === routineProject.id && firstRun.spec.worktree, 'a routine can be run now: a session that names it', res.text);
const firstMessage = (await eventsUntil(firstRun.id, (ev) => ev.some((e) => e.kind === 'user'))).events.find((e) => e.kind === 'user').data;
check(firstMessage.source === 'routine' && firstMessage.text === 'slow work for the routine', 'its prompt is the first message, marked as the routine\'s', JSON.stringify(firstMessage));
res = await api('POST', `/api/routines/${yearly.id}/run`);
check(res.status === 503 && /previous run is still working/.test(res.json.error), 'a routine does not start while its previous run is at work', res.text);
await api('POST', `/api/sessions/${firstRun.id}/abort`);
await eventsUntil(firstRun.id, reached('idle'));
res = (await api('GET', '/api/routines')).json.routines.find((r) => r.id === yearly.id);
check(res.last_result === 'started' && res.last_session_id === firstRun.id && res.last_run_at > 0, 'what its last run came to is kept', JSON.stringify(res));
res = await api('PATCH', `/api/routines/${yearly.id}`, { enabled: false, name: 'Slow work, renamed' });
check(res.status === 200 && res.json.enabled === false && res.json.next_run_at === null && res.json.name === 'Slow work, renamed' && res.json.prompt === 'slow work for the routine', 'a routine is changed and switched off', res.text);
check((await api('GET', '/api/bootstrap')).json.routines.length === 2, 'the first frame of the UI has the routines');
{
  // What its runs work with.
  const wanted = { agent: 'mock', model: 'mock-2', effort: 'high', context_tier: 'long_context' };
  const base = { name: 'Thorough', prompt: 'think it through', project_ids: [routineProject.id] };
  res = await api('POST', '/api/routines', { ...base, ...wanted, model: 'gpt-none' });
  check(res.status === 400 && /no model "gpt-none"; it offers: mock-1, mock-2/.test(res.json.error), 'a routine is refused a model its worker does not offer', res.text);
  res = await api('POST', '/api/routines', { ...base, ...wanted, model: 'mock-1' });
  check(res.status === 400 && /one context window only/.test(res.json.error), 'and a context window its model does not have', res.text);
  res = await api('POST', '/api/routines', { ...base, agent: 'nobody' });
  check(res.status === 400 && /has no "nobody" agent/.test(res.json.error), 'and an agent that is not there', res.text);
  res = await api('POST', '/api/routines', { ...base, ...wanted });
  const thorough = res.json;
  check(res.status === 200 && Object.entries(wanted).every(([key, value]) => thorough[key] === value), 'a routine has a model, reasoning effort and context window of its own', res.text);
  const { spec, id } = (await api('POST', `/api/routines/${thorough.id}/run`)).json.sessions[0];
  check(spec.backend === 'mock' && spec.model === 'mock-2' && spec.effort === 'high' && spec.context_tier === 'long_context', 'and its runs work with them', JSON.stringify(spec));
  await eventsUntil(id, reached('idle'));
  await api('DELETE', `/api/sessions/${id}`);
  res = await api('PATCH', `/api/routines/${thorough.id}`, { model: 'mock-1' });
  check(res.status === 200 && res.json.model === 'mock-1' && res.json.effort === '' && res.json.context_tier === '', 'another model does not keep the levels of the one before', res.text);
  await api('DELETE', `/api/routines/${thorough.id}`);
}
{
  // A project that goes takes its routines with it.
  const scratch = await projectFor(tempRepo());
  res = await api('POST', '/api/routines', { prompt: 'in a project that goes away', schedule: '0 9 * * *', project_ids: [scratch.id] });
  const doomed = res.json.id;
  res = await api('DELETE', `/api/projects/${scratch.id}`);
  check(res.json.routines_removed === 1 && (await api('GET', '/api/routines')).json.routines.every((r) => r.id !== doomed), 'removing a project removes its routines');
}
{
  // One routine, several projects: a run is a session in each of them.
  const [one, two] = [await projectFor(tempRepo()), await projectFor(tempRepo())];
  const listed = async (id) => (await api('GET', '/api/routines')).json.routines.find((r) => r.id === id);
  res = await api('POST', '/api/routines', { name: 'Everywhere', prompt: 'slow look around', schedule: '0 3 1 1 *', project_ids: [one.id, two.id, one.id] });
  const everywhere = res.json;
  check(res.status === 200 && JSON.stringify(everywhere.project_ids) === JSON.stringify([one.id, two.id]), 'a routine runs in several projects, each of them once', res.text);
  check((await api('POST', '/api/routines', { prompt: 'x', project_ids: Array.from({ length: 51 }, () => one.id) })).status === 400, 'but not in any number of them');
  res = await api('POST', `/api/routines/${everywhere.id}/run`);
  const [first, second] = res.json.sessions ?? [];
  check(res.status === 200 && res.json.sessions.length === 2 && first.project_id === one.id && second.project_id === two.id && [first, second].every((s) => s.routine_id === everywhere.id), 'a run of it is a session in each', res.text);
  // The run in one project is stopped; the other goes on, and only keeps its own project busy.
  await eventsUntil(first.id, (ev) => ev.some((e) => e.kind === 'user'));
  await api('POST', `/api/sessions/${first.id}/abort`);
  await eventsUntil(first.id, reached('idle'));
  res = await api('POST', `/api/routines/${everywhere.id}/run`);
  check(res.status === 200 && res.json.sessions.length === 1 && res.json.sessions[0].project_id === one.id && res.json.missed.length === 1 && res.json.missed[0].project_id === two.id && /previous run is still working/.test(res.json.missed[0].reason),
    'where its previous run is at work it does not start, elsewhere it does', res.text);
  const again = res.json.sessions[0];
  res = await listed(everywhere.id);
  check(res.last_result.startsWith(`not started in ${two.name}: `) && res.last_session_id === again.id, 'and it says where it did not', JSON.stringify(res));
  res = await api('POST', `/api/routines/${everywhere.id}/run`);
  check(res.status === 503 && res.json.error.includes(`in ${one.name}: `) && res.json.error.includes(`in ${two.name}: `), 'when it starts nowhere, that is an error', res.text);
  for (const session of [second, again]) {
    await api('POST', `/api/sessions/${session.id}/abort`);
    await eventsUntil(session.id, reached('idle'));
  }
  // A project that goes is no longer one of its projects; the last one takes it along.
  res = await api('DELETE', `/api/projects/${one.id}`);
  check(res.json.routines_removed === 0 && JSON.stringify((await listed(everywhere.id)).project_ids) === JSON.stringify([two.id]), 'a routine goes on in the projects that are left', res.text);
  res = await api('DELETE', `/api/projects/${two.id}`);
  check(res.json.routines_removed === 1 && !(await listed(everywhere.id)), 'until there are none');
  for (const session of [first, second, again]) await api('DELETE', `/api/sessions/${session.id}`);
}
check((await api('DELETE', `/api/routines/${yearly.id}`)).status === 200 && (await api('GET', `/api/sessions/${firstRun.id}/events?limit=1`)).json.session.routine_id === yearly.id, 'a routine is removed; the sessions it started stay');
check((await api('POST', `/api/routines/${yearly.id}/run`)).status === 404, 'and it no longer runs');
await api('DELETE', `/api/sessions/${firstRun.id}`);

console.log('sessions');
check((await api('POST', '/api/sessions', { backend: 'mock', prompt: 'nowhere' })).status === 400, 'a coding session needs a project');
res = await startIn(repo, { prompt: 'please write a file for the frobnicator' });
check(res.status === 200 && res.json.state === 'starting', 'session created', JSON.stringify(res.json));
const s1 = res.json.id;
let run = await eventsUntil(s1, reached('idle'));
const kinds = run.events.map((e) => e.kind);
check(run.events.every((e, i) => e.seq === i + 1), 'events are gapless and ordered');
check(['user', 'reasoning', 'tool_start', 'tool_end', 'assistant', 'usage'].every((k) => kinds.includes(k)), 'the trace has every expected kind', kinds.join(','));
check(run.session.input_tokens > 0 && run.session.model_calls === 1 && run.session.model === 'mock-1', 'usage is aggregated on the session');
check(run.session.preview.startsWith('Done.'), 'the session summary carries the latest message');

res = await api('GET', `/api/sessions/${s1}/diff?mode=worktree`);
check(res.json.is_git && res.json.files.length === 1 && res.json.files[0].status === 'A' && res.json.files[0].added === 1 && !('patch' in res.json), 'the worktree diff lists the new file', JSON.stringify(res.json));
const changedFile = res.json.files[0];
const diffBase = res.json.base_id;
const patches = (files, base = diffBase) => api('POST', `/api/sessions/${s1}/diff/patches`, { base, files });
res = await patches([{ path: changedFile.path, untracked: true }]);
check(res.status === 200 && res.json.files[0].patch.includes('frobnicator') && res.json.files[0].version === changedFile.version, 'the changes in a file are fetched on demand', JSON.stringify(res.json));
res = await patches([{ path: '../../../../../../../../etc/passwd', untracked: true }]);
check(res.status !== 200 || (res.json.files[0].error && !res.json.files[0].patch), 'nothing outside the repository is shown as a change', JSON.stringify(res.json));
check((await patches([{ path: changedFile.path }], '--output=/tmp/x')).status === 400, 'a diff only compares with a commit');
check((await api('GET', `/api/sessions/${s1}/diff?mode=session`)).json.files.length === 1, 'session diff works');
check((await api('GET', `/api/sessions/${s1}/diff?mode=session&commit=HEAD`)).json.error?.includes('not a commit id'), 'a commit is named by its id only');

res = await api('GET', `/api/sessions/${s1}/events?before=4&limit=2`);
check(res.json.events.map((e) => e.seq).join() === '2,3', 'backward paging');

console.log('live updates');
const live = await liveStream();
check(live.status === 200 && live.type === 'text/event-stream', 'the live stream opens as an event stream');
const hello = await live.next((m) => m.t === 'hello');
check(/^[0-9A-Z]{20}$/.test(hello.stream), 'the stream announces its id');
check((await api('POST', `/api/live/${hello.stream}/watch`, { session_id: s1, on: true })).status === 200, 'a session can be watched');
check((await api('POST', '/api/live/NOSUCHSTREAM/watch', { session_id: s1, on: true })).status === 404, 'an ended stream is reported, so the page reconnects');
await api('POST', `/api/sessions/${s1}/messages`, { text: 'say something live' });
const pushed = await live.next((m) => m.t === 'events' && m.session_id === s1 && m.events.some((e) => e.kind === 'assistant'));
check(pushed.events.every((e) => e.seq > run.events.length), 'events of a watched session are pushed');
check(live.seen.some((m) => m.t === 'live' && m.kind === 'assistant_delta'), 'streamed text is pushed while the agent writes');
check(live.seen.some((m) => m.t === 'session' && m.session.id === s1), 'session summaries are pushed to everyone');
const other = await startIn(repo, { prompt: 'not watched' });
await eventsUntil(other.json.id, reached('idle'));
check(!live.seen.some((m) => m.t === 'events' && m.session_id === other.json.id), 'events of other sessions are not pushed');
check(live.seen.some((m) => m.t === 'session' && m.session.id === other.json.id), 'but their summaries are');
await api('DELETE', `/api/sessions/${other.json.id}`);
live.close();
await eventsUntil(s1, reached('idle'));

console.log('files');
res = await api('GET', `/api/sessions/${s1}/files?path=`);
const names = res.json.entries.map((e) => e.name);
check(res.status === 200 && names.includes('README.md') && !names.includes('.git'), 'the working copy is listed, without .git', names.join(','));
res = await api('GET', `/api/sessions/${s1}/files/text?path=README.md`);
check(res.json.text === '# demo\n' && res.json.size === 7 && res.json.mtime > 0, 'a text file opens');
const opened = res.json;
check((await api('PUT', `/api/sessions/${s1}/files/text?path=README.md`, { text: 'clobber', mtime: opened.mtime - 1000 })).status === 409, 'saving over a file that changed on disk is refused');
res = await api('PUT', `/api/sessions/${s1}/files/text?path=README.md`, { text: '# demo\n\nedited in the browser\n', mtime: opened.mtime });
check(res.status === 200 && fs.readFileSync(path.join(repo, 'README.md'), 'utf8').includes('edited in the browser'), 'the editor saves to the worker');
res = await api('PUT', `/api/sessions/${s1}/files/text?path=docs/new/notes.md`, { text: 'new file\n' });
check(res.status === 200 && fs.existsSync(path.join(repo, 'docs/new/notes.md')), 'a new file is created with its directories');
const blob = Buffer.from(Array.from({ length: 700_000 }, (_, i) => (i * 7) % 256));
res = await raw('POST', `/api/sessions/${s1}/files/raw?path=${encodeURIComponent('assets/logo é.bin')}`, blob);
check(res.status === 200 && fs.readFileSync(path.join(repo, 'assets/logo é.bin')).equals(blob), 'an upload arrives intact (in several parts)');
res = await raw('GET', `/api/sessions/${s1}/files/raw?path=${encodeURIComponent('assets/logo é.bin')}`);
check(res.status === 200 && res.bytes.equals(blob), 'a download is byte-identical');
check(res.headers.get('content-disposition').startsWith('attachment') && res.headers.get('content-type') === 'application/octet-stream' && res.headers.get('content-security-policy').includes('sandbox'),
  'downloads can never run as a page of the site');
check((await api('GET', `/api/sessions/${s1}/files/text?path=${encodeURIComponent('assets/logo é.bin')}`)).status === 415, 'binary files are not opened in the editor');
fs.writeFileSync(path.join(repo, 'big.log'), 'x'.repeat(1_200_000));
check((await api('GET', `/api/sessions/${s1}/files/text?path=big.log`)).status === 413, 'big files are not opened in the editor');
check((await raw('GET', `/api/sessions/${s1}/files/raw?path=big.log`)).bytes.length === 1_200_000, 'but they can be downloaded');
for (const bad of ['../outside.txt', '/etc/hostname', '.git/config', 'docs/../../x']) {
  check((await api('GET', `/api/sessions/${s1}/files/text?path=${encodeURIComponent(bad)}`)).status === 400, `reading ${bad} is refused`);
}
check((await api('PUT', `/api/sessions/${s1}/files/text?path=${encodeURIComponent('../escaped.txt')}`, { text: 'x' })).status === 400 && !fs.existsSync(path.join(repo, '..', 'escaped.txt')),
  'writing outside the working copy is refused');
check((await api('GET', `/api/sessions/${s1}/files/text?path=nope.txt`)).status === 404, 'a missing file is a 404');
check((await api('DELETE', `/api/sessions/${s1}/files?path=big.log`)).status === 200 && !fs.existsSync(path.join(repo, 'big.log')), 'a file can be deleted');
check((await api('DELETE', `/api/sessions/${s1}/files?path=docs`)).status === 400, 'directories are not deleted from here');

{
  const at = (name, rest = '') => `/api/sessions/${s1}/files${rest}?path=${encodeURIComponent(name)}`;
  const there = (name) => fs.existsSync(path.join(repo, name));
  check((await api('POST', at('made/deep', '/folder'))).status === 200 && fs.statSync(path.join(repo, 'made/deep')).isDirectory(), 'a folder is made, with those on the way');
  check((await api('POST', at('made/deep', '/folder'))).status === 400, 'not where something is already');
  fs.writeFileSync(path.join(repo, 'made/a.txt'), 'a\n');
  check((await api('PUT', at('made/a.txt', '/text'), { text: '', create: true })).status === 400 && fs.readFileSync(path.join(repo, 'made/a.txt'), 'utf8') === 'a\n', 'making a file never empties the one there is');
  check((await api('POST', at('made/a.txt', '/copy'), { to: 'made/b.txt' })).status === 200 && fs.readFileSync(path.join(repo, 'made/b.txt'), 'utf8') === 'a\n', 'a file is copied');
  check((await api('POST', at('made/a.txt', '/move'), { to: 'made/b.txt' })).status === 400 && there('made/a.txt'), 'a move does not replace what is there');
  check((await api('POST', at('made', '/move'), { to: 'moved/here' })).status === 200 && there('moved/here/a.txt') && !there('made'), 'a folder is moved with what is in it');
  check((await api('POST', at('moved', '/move'), { to: 'moved/here/in' })).status === 400, 'but not into itself');
  fs.mkdirSync(path.join(repo, '..', `${path.basename(repo)}-outside`));
  const outside = path.join(repo, '..', `${path.basename(repo)}-outside`);
  fs.writeFileSync(path.join(outside, 'precious'), 'x');
  fs.symlinkSync(outside, path.join(repo, 'moved/link'));
  for (const bad of ['../x', '/tmp/x', '.git/x', 'moved/link/x']) {
    const tried = [await api('POST', at(bad, '/folder')), await api('POST', at('moved/here/a.txt', '/move'), { to: bad }), await api('POST', at('moved/here/a.txt', '/copy'), { to: bad }), await api('DELETE', `${at(bad)}&recursive=true`)];
    check(tried.every((one) => one.status === 400) && fs.readdirSync(outside).length === 1, `nothing is made, moved, copied or deleted at ${bad}`, tried.map((one) => one.status).join());
  }
  for (const top of ['', '.', '.git']) check((await api('DELETE', `${at(top)}&recursive=true`)).status === 400 && there('.git'), `"${top}" is not deleted`);
  check((await api('DELETE', `${at('moved')}&recursive=true`)).status === 200 && !there('moved') && fs.existsSync(path.join(outside, 'precious')), 'a folder is deleted when that is asked for, and what a link in it leads to is not');
  fs.rmSync(outside, { recursive: true });
}

console.log('terminals');
{
  const open = (body = { cols: 80, rows: 24 }) => api('POST', `/api/sessions/${s1}/terminal`, body);
  check((await api('POST', `/api/sessions/${s1}/terminal`, { cols: 80, rows: 24 }, { origin: 'https://evil.example' })).status === 403, 'another site cannot open one');
  check((await api('POST', `/api/sessions/${s1}/terminal`, { cols: 80, rows: 24 }, { anonymous: true })).status === 401, 'nor can a visitor');
  check((await api('GET', `/api/sessions/${s1}/terminal`)).json.terminal === null, 'there is none until it is asked for');
  res = await open();
  check(res.status === 200 && res.json.terminal.ended === null, 'a terminal opens', res.text);
  const { id } = res.json.terminal;
  check((await open()).json.terminal.id === id, 'asking again answers the same one');
  const output = await fetch(`${URL_BASE}/api/terminals/${id}/output`, { headers: { cookie } });
  check(output.headers.get('content-type') === 'application/octet-stream' && output.headers.get('content-disposition') === 'attachment' && output.headers.get('content-security-policy').includes('sandbox'), 'what it prints is never a page');
  let printed = '';
  const ended = (async () => { for await (const part of output.body) printed += Buffer.from(part).toString(); })();
  const seen = async (text) => { for (let i = 0; i < 100 && !printed.includes(text); i++) await sleep(50); return printed.includes(text); };
  const type = (data, opts) => api('POST', `/api/terminals/${id}/input`, { data }, opts);
  await type('echo top-$((20 + 3))-secret; pwd\r');
  check(await seen('top-23-secret') && await seen(path.basename(repo)), 'it runs what is typed, in the folder of the session', printed);
  check((await type('touch hacked\r', { origin: 'https://evil.example' })).status === 403 && (await type('touch hacked\r', { anonymous: true })).status === 401, 'another site and a visitor cannot type into it');
  check((await type('x'.repeat(70_000))).status === 400, 'what is typed at once is bounded');

  // Another sign-in of the same owner.
  const mine = cookie;
  const start = await api('POST', '/api/auth/login/start', {}, { anonymous: true });
  cookie = '';
  await api('POST', '/api/auth/login/finish', { flow: start.json.flow, ...passkey.get(start.json.options) });
  check((await api('GET', `/api/sessions/${s1}/terminal`)).json.terminal === null, 'another sign-in is not told of it');
  const tried = [await type('touch hacked\r'), await api('GET', `/api/terminals/${id}/output`), await api('POST', `/api/terminals/${id}/size`, { cols: 9, rows: 9 }), await api('DELETE', `/api/terminals/${id}`)];
  check(tried.every((one) => one.status === 404), 'and cannot read it, type into it or close it', tried.map((one) => one.status).join());
  // Its own ends when it signs out, with what runs in it.
  const theirs = (await open()).json.terminal.id;
  const pidFile = path.join(repo, 'terminal.pid');
  await api('POST', `/api/terminals/${theirs}/input`, { data: `echo $$ > ${pidFile}; exec sleep 300\r` });
  for (let i = 0; i < 100 && !(fs.existsSync(pidFile) && fs.readFileSync(pidFile, 'utf8')); i++) await sleep(50);
  const pid = Number(fs.readFileSync(pidFile, 'utf8'));
  const runs = () => { try { process.kill(pid, 0); return true; } catch { return false; } };
  check(theirs !== id && pid > 0 && runs(), 'it has one of its own');
  await api('POST', '/api/auth/logout');
  for (let i = 0; i < 100 && runs(); i++) await sleep(100);
  check(!runs(), 'which ends when it signs out, with what runs in it');
  cookie = mine;
  fs.rmSync(pidFile);

  check(!fs.existsSync(path.join(repo, 'hacked')), 'nothing of that was run');
  check((await api('DELETE', `/api/terminals/${id}`)).status === 200, 'it is closed');
  check(await Promise.race([ended.then(() => true), sleep(3000).then(() => false)]), 'which ends what was still sent of it');
  check((await type('echo late\r')).status === 404, 'and nothing can be typed any more');
  const entries = (await api('GET', '/api/audit')).json.entries;
  check(['terminal.opened', 'terminal.ended'].every((action) => entries.some((entry) => entry.action === action && entry.detail.includes(s1))), 'the security log has that it was there');
  check(!JSON.stringify(entries).includes('secret') && !(await api('GET', `/api/sessions/${s1}/events`)).text.includes('top-23'), 'and nothing has what was in it');
}

console.log('slash commands');
res = await api('GET', `/api/sessions/${s1}/commands`);
check(res.status === 200 && ['compact', 'review', 'usage'].every((n) => res.json.commands.some((c) => c.name === n)), "the agent's commands are listed", JSON.stringify(res.json));
check((await api('POST', `/api/sessions/${s1}/command`, { name: 'usage' })).status === 200, 'a command is accepted');
run = await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'info' && e.data.sub === 'command' && e.data.command === 'usage'));
check(run.events.some((e) => e.kind === 'user' && e.data.text === '/usage' && e.data.command === true), 'the trace records what was typed');
check(run.events.find((e) => e.kind === 'info' && e.data.sub === 'command').data.text.includes('Turns:'), "the command's output lands in the trace");
await api('POST', `/api/sessions/${s1}/command`, { name: '/review', input: 'focus on tests' });
run = await eventsUntil(s1, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant' && e.data.text.includes('Review the changes. focus on tests')));
check(true, 'a command can start a turn of the agent');
await api('POST', `/api/sessions/${s1}/command`, { name: 'nonsense' });
run = await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'info' && e.data.command === 'nonsense'));
check(run.events.some((e) => e.kind === 'info' && /not available/.test(e.data.text)), 'an unknown command is reported in the trace');
check((await api('POST', `/api/sessions/${s1}/command`, { name: 'bad name!' })).status === 400, 'a malformed command name is refused');

console.log('steering and stopping');
res = await startIn(repo, { prompt: 'do something slow', title: 'Slow one' });
const s2 = res.json.id;
await eventsUntil(s2, (ev) => ev.some((e) => e.kind === 'tool_start' && String(e.data.intent).includes('step 1')));
check((await api('POST', `/api/sessions/${s2}/messages`, { text: 'use the other approach', mode: 'steer' })).status === 200, 'steering message accepted');
run = await eventsUntil(s2, (ev) => ev.some((e) => e.kind === 'assistant' && e.data.text.includes('adjusting course: use the other approach')));
check(lastState(run.events) === 'running', 'steering lands inside the running turn');
check((await api('POST', `/api/sessions/${s2}/abort`)).status === 200, 'stop accepted');
run = await eventsUntil(s2, reached('idle'));
check(run.events.some((e) => e.kind === 'info' && e.data.sub === 'abort'), 'the turn was stopped');
check(run.session.title === 'Slow one', 'a given title is kept');

console.log('permissions and questions');
res = await startIn(repo, { permission_mode: 'ask', prompt: 'this needs permission' });
const s3 = res.json.id;
run = await eventsUntil(s3, reached('waiting'));
const request = run.events.find((e) => e.kind === 'permission');
check(request && run.session.state_reason === 'permission', 'the session waits for approval');
check((await api('POST', `/api/sessions/${s3}/permission`, { request_id: request.data.id, allow: false })).status === 200, 'decision accepted');
run = await eventsUntil(s3, reached('idle'));
check(run.events.some((e) => e.kind === 'permission_done' && e.data.allow === false && e.data.by === 'user'), 'the denial is recorded');
check(run.events.some((e) => e.kind === 'tool_end' && e.data.ok === false), 'the denied tool did not run');

await api('POST', `/api/sessions/${s3}/messages`, { text: 'now ask me a question' });
run = await eventsUntil(s3, (ev) => lastState(ev) === 'waiting' && ev.some((e) => e.kind === 'question'));
const question = run.events.findLast((e) => e.kind === 'question');
// A message is a message: only an answer, which names its question, answers one.
await api('POST', `/api/sessions/${s3}/messages`, { text: 'and tidy up afterwards' });
run = await eventsUntil(s3, (ev) => ev.some((e) => e.kind === 'user' && e.data.text === 'and tidy up afterwards'));
check(lastState(run.events) === 'waiting' && !run.events.some((e) => e.kind === 'question_done'), 'a message does not answer the pending question');
check((await api('POST', `/api/sessions/${s3}/answer`, { request_id: question.data.id, answer: ' ' })).status === 400, 'an empty answer is refused');
check((await api('POST', `/api/sessions/${s3}/answer`, { request_id: question.data.id, answer: 'Proper refactor' })).status === 200, 'an answer is accepted');
run = await eventsUntil(s3, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant' && e.data.text.includes('You said: and tidy up afterwards')));
const given = run.events.find((e) => e.kind === 'question_done');
check(given?.data.answer === 'Proper refactor' && given.data.by === 'user', 'the answer that names the question answers it, and says whose it is', JSON.stringify(given?.data));
check(run.events.some((e) => e.kind === 'assistant' && e.data.text.includes('Going with: Proper refactor')), 'the agent goes on with the answer');
check(true, 'the message that waited is the next turn');

console.log('what was read');
// What the owner wrote and given they have read; how the turn ended after that is news.
check(run.session.read_seq >= given.seq && run.session.news_seq > run.session.read_seq, 'a turn that ended is unread until someone looks', JSON.stringify([run.session.read_seq, run.session.news_seq]));
res = await api('POST', '/api/sessions/read', { ids: [s3], upto: run.session.news_seq - 1 });
check(res.status === 200 && res.json.sessions.length === 0, 'a page that did not show the news does not mark it read', JSON.stringify(res.json));
res = await api('POST', '/api/sessions/read', { ids: [s3, 'ses_nope'], upto: run.session.news_seq });
check(res.json.sessions.length === 1 && res.json.sessions[0].read_seq === run.session.news_seq, 'a page that showed it marks it read', JSON.stringify(res.json));
check((await api('POST', '/api/sessions/read', { ids: [s3] })).json.sessions.length === 0, 'reading it twice changes nothing');
res = await api('POST', '/api/sessions/read', { ids: [s3], read: false });
check(res.json.sessions[0]?.news_seq > res.json.sessions[0]?.read_seq && res.json.sessions[0].read_seq > 0, 'it can be marked unread again, to come back to', JSON.stringify(res.json));
await api('POST', '/api/sessions/read', { ids: [s3] });
check((await api('POST', '/api/sessions/read', { ids: Array(1001).fill(s3) })).status === 400, 'a list of sessions has an end');

console.log('side questions');
res = await api('POST', `/api/sessions/${s1}/aside`, { question: 'why did you write that file?' });
check(res.status === 200 && /^as_/.test(res.json.id), 'a side question is accepted', JSON.stringify(res.json));
const asideId = res.json.id;
run = await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'aside_done' && e.data.id === asideId));
const asked = run.events.find((e) => e.kind === 'aside' && e.data.id === asideId);
const answered = run.events.find((e) => e.kind === 'aside_done' && e.data.id === asideId);
check(asked?.data.question === 'why did you write that file?' && /^Side answer/.test(answered.data.text), 'question and answer are in the trace', JSON.stringify(answered?.data));
{
  // It did not become a turn: no user message, no state change, and the agent's own count of turns is what it was.
  const between = run.events.filter((e) => e.seq > asked.seq && e.seq <= answered.seq).map((e) => e.kind);
  check(!between.includes('user') && !between.includes('state') && !between.includes('assistant'), 'it is not a turn of the conversation', between.join(','));
  const usageNow = async () => {
    const before = (await api('GET', `/api/sessions/${s1}/events?limit=1`)).json.session.last_seq;
    await api('POST', `/api/sessions/${s1}/command`, { name: 'usage' });
    const after = await eventsUntil(s1, (ev) => ev.some((e) => e.seq > before && e.kind === 'info' && e.data.sub === 'command'));
    return Number(/Turns: (\d+)/.exec(after.events.filter((e) => e.kind === 'info' && e.data.sub === 'command').at(-1).data.text)?.[1]);
  };
  const first = await usageNow();
  res = await api('POST', `/api/sessions/${s1}/aside`, { question: 'and once more?' });
  await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'aside_done' && e.data.id === res.json.id));
  check((await usageNow()) === first, 'and the agent does not remember it', String(first));
}
check((await api('POST', `/api/sessions/${s1}/aside`, { question: '  ' })).status === 503, 'an empty question is refused');

console.log('commands of the user');
{
  // A line that starts with `!` in the message box: run in the session's folder, as the user.
  const shell = `/api/sessions/${s1}/shell`;
  const before = (await api('GET', `/api/sessions/${s1}/events?limit=1`)).json.session;
  res = await api('POST', shell, { command: 'echo in $(basename "$PWD"); ls README.md; exit 4' });
  check(res.status === 200 && /^sh_/.test(res.json.id), 'a command for the session\'s folder is accepted', res.text);
  const step = res.json.id;
  run = await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'tool_end' && e.data.id === step));
  const started = run.events.find((e) => e.kind === 'tool_start' && e.data.id === step);
  const ended = run.events.find((e) => e.kind === 'tool_end' && e.data.id === step);
  check(started.data.by === 'user' && started.data.name === 'shell' && started.data.args.command.startsWith('echo in'), 'it is a step of the trace that says whose it is', JSON.stringify(started.data));
  check(ended.data.exit_code === 4 && ended.data.ok === false && ended.data.output === `in ${path.basename(repo)}\nREADME.md\n`, 'it ran in the folder: the trace has what it printed and how it ended', JSON.stringify(ended.data));
  const since = run.events.filter((e) => e.seq > before.last_seq).map((e) => e.kind);
  check(since.join() === 'tool_start,tool_end' && run.session.state === before.state && run.session.model_calls === before.model_calls, 'it is not a turn: no message, no change of state, no model call', since.join());

  // The agent hears of it with the next message, once; the trace keeps what was typed.
  const reply = async (text) => {
    const from = (await api('GET', `/api/sessions/${s1}/events?limit=1`)).json.session.last_seq;
    await api('POST', `/api/sessions/${s1}/messages`, { text });
    const turn = await eventsUntil(s1, (ev) => ev.some((e) => e.seq > from && e.kind === 'state' && e.data.state === 'idle'));
    const fresh = turn.events.filter((e) => e.seq > from);
    return { typed: fresh.find((e) => e.kind === 'user')?.data.text, heard: fresh.find((e) => e.kind === 'assistant')?.data.text };
  };
  let told = await reply('parrot this');
  check(told.typed === 'parrot this' && told.heard.includes('$ echo in') && told.heard.includes('README.md\n[exit code 4]') && told.heard.endsWith('parrot this'), 'the agent is told what was run and printed, with the next message', told.heard);
  told = await reply('parrot that');
  check(told.heard === 'parrot that', 'and only once', told.heard);

  // A command that goes on is stopped, with what it started.
  res = await api('POST', shell, { command: 'echo started; sleep 60' });
  const long = res.json.id;
  await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'tool_start' && e.data.id === long));
  const stream = await liveStream();
  await api('POST', `/api/live/${(await stream.next((m) => m.t === 'hello')).stream}/watch`, { session_id: s1, on: true });
  // Streamed as it prints, and said again for a page that came later.
  await stream.next((m) => m.t === 'live' && m.kind === 'tool_delta' && m.data.id === long && m.data.text.includes('started'));
  stream.close();
  check((await api('DELETE', `${shell}/${long}`)).status === 200, 'a running command can be stopped');
  run = await eventsUntil(s1, (ev) => ev.some((e) => e.kind === 'tool_end' && e.data.id === long));
  const stopped = run.events.find((e) => e.kind === 'tool_end' && e.data.id === long).data;
  check(stopped.ok === false && stopped.exit_code === null && stopped.output === 'started\n[stopped]\n', 'it ends there, and says so', JSON.stringify(stopped));

  check((await api('POST', shell, { command: '   ' })).status === 400 && (await api('POST', shell, { command: 'x'.repeat(9000) })).status === 400, 'what is no command is refused');
  check((await api('DELETE', `${shell}/..%2F..%2Fx`)).status !== 200, 'only a command can be stopped');
}

console.log('pictures with a message');
{
  const signature = Buffer.from('\x89PNG\r\n\x1a\n', 'latin1');
  const picture = Buffer.concat([signature, crypto.randomBytes(700_000)]);
  const pictures = `/api/sessions/${s1}/pictures`;
  res = await raw('POST', pictures, picture);
  const named = JSON.parse(res.bytes.toString());
  check(res.status === 200 && /^[0-9a-f]{32}$/.test(named.id) && named.mime === 'image/png' && named.size === picture.length, 'a picture for the next message is taken, and named after its bytes', res.bytes.toString().slice(0, 200));
  check((await raw('POST', pictures, Buffer.from('<svg onload=alert(1)>'))).status === 400, 'what is not a picture is refused, whatever it is called');
  check((await raw('POST', pictures, Buffer.concat([signature, Buffer.alloc(8 * 1024 * 1024)]))).status === 413, 'so is a picture that is too large');
  check((await raw('POST', '/api/sessions/ses_nope/pictures', picture)).status === 404, 'and one for a session that does not exist');

  const from = (await api('GET', `/api/sessions/${s1}/events?limit=1`)).json.session.last_seq;
  res = await api('POST', `/api/sessions/${s1}/messages`, { text: 'look at this', images: [named.id] });
  run = await eventsUntil(s1, (ev) => ev.some((e) => e.seq > from && e.kind === 'state' && e.data.state === 'idle'));
  const fresh = run.events.filter((e) => e.seq > from);
  const parts = fresh.filter((e) => e.kind === 'image');
  const said = fresh.find((e) => e.kind === 'user');
  check(parts.length === 2 && parts.every((part) => !('data' in part.data) && part.seq < said.seq) && parts[1].data.offset + parts[1].data.bytes === picture.length, 'the picture travels first, in parts, and its bytes stay out of the trace', JSON.stringify(parts.map((p) => p.data)));
  check(JSON.stringify(said.data.images) === JSON.stringify([named]) && said.data.text === 'look at this', 'the message names it', JSON.stringify(said.data));
  const got = fresh.find((e) => e.kind === 'assistant').data.text;
  check(got.endsWith(`look at this [with 1 image: image/png, ${picture.length} bytes]`), 'and the agent gets it', got);
  check(got.includes('$ echo started; sleep 60\nstarted\n[stopped]'), 'together with the command that was stopped before it');
  res = await raw('GET', `/api/sessions/${s1}/images/${named.id}`);
  check(res.status === 200 && res.bytes.equals(picture), 'it is kept with the trace, whole');

  // A picture goes with one message: naming it again sends nothing.
  const stream = await liveStream();
  await stream.next((m) => m.t === 'hello');
  res = await api('POST', `/api/sessions/${s1}/messages`, { text: 'and again', images: [named.id] });
  const notice = await stream.next((m) => m.t === 'notice' && m.session_id === s1);
  stream.close();
  check(res.status === 200 && notice.level === 'error' && notice.message.includes('was not sent'), 'a message whose picture is not there is not sent, and says so', JSON.stringify(notice));
  check((await api('GET', `/api/sessions/${s1}/events?limit=1`)).json.session.last_seq === run.session.last_seq, 'nothing of it is in the trace');
  check((await api('POST', `/api/sessions/${s1}/messages`, { text: 'x', images: ['../../etc/passwd'] })).status === 400, 'a picture is named by its id and nothing else');
  check((await api('POST', `/api/sessions/${s1}/messages`, { text: 'x', images: Array(9).fill(named.id) })).status === 400, 'a message takes a few pictures, not any number');
  check((await api('POST', `/api/sessions/${s1}/messages`, { text: ' ', images: [] })).status === 400, 'a message without words or pictures is still empty');
}

console.log('spending');
{
  // The scripted agent says what a turn cost when asked for an invoice: a
  // quarter of a dollar, a premium request and one and a half credits.
  const paidRepo = tempRepo();
  res = await startIn(paidRepo, { prompt: 'the first invoice' });
  const paid = res.json;
  await eventsUntil(paid.id, reached('idle'));
  await api('POST', `/api/sessions/${paid.id}/messages`, { text: 'the second invoice' });
  run = await eventsUntil(paid.id, (ev) => ev.filter((e) => e.kind === 'cost').length === 2 && lastState(ev) === 'idle');
  check(run.session.cost_usd === 0.5 && run.session.cost === 2 && run.session.credits_nano === 3e9, 'a session keeps the running totals its agent reports', JSON.stringify(run.session));

  res = await api('GET', '/api/spend?days=2');
  const today = res.json.days?.at(-1);
  check(res.status === 200 && res.json.days.length === 2 && /^\d{4}-\d\d-\d\d$/.test(today) && res.json.days[0] < today && res.json.timezone, 'spending is reported by day, in the owner\'s time zone', res.text.slice(0, 200));
  const spentBy = (rows) => rows.filter((row) => row.project_id === paid.project_id);
  const [row] = spentBy(res.json.rows);
  const same = (r) => r && r.usd === 0.5 && r.premium === 2 && r.credits_nano === 3e9 && r.calls === 2 && r.input === run.session.input_tokens && r.output === run.session.output_tokens && r.backend === 'mock' && r.model === 'mock-1';
  check(spentBy(res.json.rows).length === 1 && row.day === today && same(row), 'what a project spent today is what its sessions used: tokens, calls and cost in every unit', JSON.stringify(row));
  check(spentBy(res.json.total).length === 1 && same(spentBy(res.json.total)[0]) && !('day' in spentBy(res.json.total)[0]), 'and so is what it spent in all');

  // What was spent stays spent.
  await api('DELETE', `/api/sessions/${paid.id}`);
  res = await api('GET', '/api/spend?days=1');
  check(res.json.days.length === 1 && same(spentBy(res.json.rows)[0]) && same(spentBy(res.json.total)[0]), 'deleting the session does not take back what it spent');
  check((await api('GET', '/api/spend?days=100000')).json.days.length === 800 && (await api('GET', '/api/spend?days=-3')).json.days.length === 1, 'a report covers a bounded number of days');
  check((await api('GET', '/api/spend', undefined, { anonymous: true })).status === 401, 'and is for the owner only');
}

console.log('forking a conversation');
{
  const forkRepo = tempRepo();
  res = await startIn(forkRepo, { prompt: 'the first invoice', title: 'Forked' });
  const source = res.json;
  await eventsUntil(source.id, reached('idle'));
  await api('POST', `/api/sessions/${source.id}/messages`, { text: 'the second invoice' });
  run = await eventsUntil(source.id, (ev) => ev.filter((e) => e.kind === 'cost').length === 2 && lastState(ev) === 'idle');
  const [first, second] = run.events.filter((e) => e.kind === 'user');
  check(typeof second.data.id === 'string' && second.data.id && second.data.id !== first.data.id, 'a message that begins a turn has a name of its own', JSON.stringify(second.data));

  res = await api('POST', `/api/sessions/${source.id}/fork`, { seq: second.seq });
  const fork = res.json?.session;
  check(res.status === 200 && fork.title === 'Forked (fork)' && fork.project_id === source.project_id && fork.state === 'idle' && fork.id !== source.id, 'a session is forked above one of its messages', res.text);
  let copy = await eventsUntil(fork.id, (ev) => ev.some((e) => e.kind === 'info' && e.data.sub === 'fork' && e.data.session === source.id) && lastState(ev) === 'idle');
  const kinds = copy.events.map((e) => e.kind);
  const told = copy.events.filter((e) => e.kind === 'user').map((e) => e.data.text);
  check(copy.events.every((e, i) => e.seq === i + 1) && !kinds.includes('usage') && !kinds.includes('cost') && told.join() === 'the first invoice', 'its trace is the other one\'s up to there, numbered anew and without what was spent', kinds.join(' '));
  check(copy.session.cost_usd === 0 && copy.session.model_calls === 0 && copy.session.news_seq <= copy.session.read_seq, 'it has spent nothing and holds no news', JSON.stringify(copy.session));
  check((await api('GET', `/api/search?q=invoice&session=${fork.id}`)).json.hits?.length >= 1, 'what it holds is found by searching it');

  await api('POST', `/api/sessions/${fork.id}/messages`, { text: 'recall, with an invoice' });
  copy = await eventsUntil(fork.id, (ev) => ev.some((e) => e.kind === 'cost') && lastState(ev) === 'idle');
  check(copy.events.findLast((e) => e.kind === 'assistant').data.text === 'Before this you said: “the first invoice”.', 'its agent remembers what was said above the message, and nothing after');
  // The scripted agent counts on from the copy, as the real ones do: two invoices by now.
  check(copy.session.cost_usd === 0.25 && copy.session.cost === 1 && copy.session.credits_nano === 1.5e9, 'it counts what it spent itself, not what the copy had cost', JSON.stringify(copy.session));
  res = await api('GET', '/api/spend?days=1');
  const spent = res.json.total.find((row) => row.project_id === source.project_id);
  check(spent.usd === 0.75 && spent.premium === 3 && spent.calls === 3, 'and what was spent before the fork is counted once', JSON.stringify(spent));

  for (const [seq, what] of [[second.seq + 1, 'what is not a message'], [99999, 'what is not there']]) {
    res = await api('POST', `/api/sessions/${source.id}/fork`, { seq });
    check(res.status === 400 && res.json.error.includes('cannot be forked'), `it is not forked above ${what}`, res.text);
  }
  check((await api('POST', `/api/sessions/${source.id}/fork`, { seq: second.seq }, { anonymous: true })).status === 401, 'forking is for the owner');
  // A fork is a session of its own: it stays when the other one goes.
  await api('DELETE', `/api/sessions/${source.id}`);
  await api('POST', `/api/sessions/${fork.id}/messages`, { text: 'recall' });
  copy = await eventsUntil(fork.id, (ev) => ev.filter((e) => e.kind === 'assistant').length === 3 && lastState(ev) === 'idle');
  check(copy.events.findLast((e) => e.kind === 'assistant').data.text.includes('“the first invoice”, “recall, with an invoice”'), 'deleting the session it came from leaves it whole');
  await api('DELETE', `/api/sessions/${fork.id}`);
}

console.log('routines without a schedule: prompts that are kept');
{
  const stream = await liveStream();
  await stream.next((m) => m.t === 'hello');
  // No schedule and no project: it does not run, it is used — a slash and its name in a message box.
  res = await api('POST', '/api/routines', { name: '  Review PR! ', prompt: 'Review the changes.\r\nBe brief.  ' });
  check(res.status === 200 && res.json.schedule === '' && res.json.project_ids.length === 0 && res.json.next_run_at === null, 'a routine needs no schedule and no project', res.text);
  check(res.json.name === 'Review PR!' && res.json.slash === 'review-pr' && res.json.prompt === 'Review the changes.\nBe brief.', 'its name, as one word, is what is typed after a slash to get its prompt', res.text);
  const kept = res.json;
  check((await stream.next((m) => m.t === 'routine' && m.routine.id === kept.id)).routine.slash === 'review-pr', 'every open page hears of it');
  check((await api('GET', '/api/bootstrap')).json.routines.some((r) => r.id === kept.id && r.slash === 'review-pr'), 'and a page that opens later has it from the start');
  res = await api('POST', '/api/routines', { name: 'review  pr', prompt: 'another' });
  check(res.status === 400 && res.json.error.includes('/review-pr'), 'two routines cannot be typed the same way', res.text);
  check((await api('POST', '/api/routines', { name: 'Timed', prompt: 'x', schedule: '0 9 * * *' })).status === 400, 'a schedule needs a project to run in');
  res = await api('POST', '/api/routines', { name: 'Explain', prompt: 'Explain $ARGUMENTS to someone new.', schedule: '0 9 * * *', project_ids: [routineProject.id] });
  check(res.status === 400 && res.json.error.includes('$ARGUMENTS'), 'a prompt with a place to fill in cannot run by itself', res.text);
  check((await api('POST', '/api/routines', { name: 'Elsewhere', prompt: 'x', project_ids: [routineProject.id, 'prj_nope'] })).status === 400, 'a project that is named has to exist');

  // Run by hand it needs a project; with one, "run now" starts a session with its prompt.
  res = await api('POST', `/api/routines/${kept.id}/run`);
  check(res.status === 503 && res.json.error.includes('no project'), 'without a project it is not run from the server, and says so', res.text);
  const keptRepo = tempRepo();
  const keptProject = await projectFor(keptRepo);
  res = await api('PATCH', `/api/routines/${kept.id}`, { project_ids: [keptProject.id] });
  check(res.status === 200 && res.json.project_ids[0] === keptProject.id && res.json.schedule === '' && res.json.next_run_at === null, 'it is given a project and still has no schedule', res.text);
  res = await api('POST', `/api/routines/${kept.id}/run`);
  const keptRun = res.json.sessions?.[0];
  check(res.status === 200 && keptRun.routine_id === kept.id && keptRun.project_id === keptProject.id, 'and then runs when asked', res.text);
  run = await eventsUntil(keptRun.id, reached('idle'));
  check(run.events[0].kind === 'user' && run.events[0].data.text === 'Review the changes.\nBe brief.' && run.events[0].data.source === 'routine', 'with its prompt as the first message');
  // It never comes up by itself.
  check((await api('GET', '/api/routines')).json.routines.find((r) => r.id === kept.id).next_run_at === null, 'it has no next run');
  // Its project goes: a routine that was only kept stays, without one.
  await api('DELETE', `/api/sessions/${keptRun.id}`);
  res = await api('DELETE', `/api/projects/${keptProject.id}`);
  check(res.status === 200 && res.json.routines_removed === 0, 'a project that goes does not take a kept prompt with it', res.text);
  check((await api('GET', '/api/routines')).json.routines.find((r) => r.id === kept.id)?.project_ids.length === 0, 'it is without a project again');
  check((await api('DELETE', `/api/routines/${kept.id}`)).status === 200 && (await stream.next((m) => m.t === 'routine_removed' && m.id === kept.id)).id === kept.id, 'a routine is removed, and every page hears of that too');
  check((await api('GET', '/api/prompts')).status === 404, 'there is no second list of saved prompts');
  stream.close();
}

console.log('errors, search, housekeeping');
res = await startIn(repo, { prompt: 'please fail now' });
run = await eventsUntil(res.json.id, reached('error'));
check(run.session.state === 'error' && run.session.preview.startsWith('Error:'), 'a failed turn is visible as an error');
{
  // A project whose folder went away since it was added.
  const gone = tempRepo();
  const lost = await projectFor(gone);
  fs.rmSync(gone, { recursive: true, force: true });
  res = await api('POST', '/api/sessions', { backend: 'mock', project_id: lost.id, prompt: 'x' });
  run = await eventsUntil(res.json.id, reached('error'));
  check(run.events.some((e) => e.kind === 'error' && /not usable/.test(e.data.message)), 'a folder that is gone is reported, not swallowed');
  await api('DELETE', `/api/sessions/${res.json.id}`);
  await api('DELETE', `/api/projects/${lost.id}`);
}
check((await startIn(repo, { backend: 'nope', prompt: 'x' })).status === 400, 'an unknown agent is refused up front');

res = await api('GET', '/api/search?q=frobnic');
check(res.json.hits.length > 0 && res.json.hits.every((h) => h.session_id === s1), 'full-text search finds the session', JSON.stringify(res.json.hits.slice(0, 2)));
check((await api('GET', '/api/search?q=' + encodeURIComponent('") OR NEAR(*'))).status === 200, 'hostile search input is harmless');

check((await api('PATCH', `/api/sessions/${s2}`, { title: 'Renamed', archived: true })).json.archived_at > 0, 'rename and archive');
check((await api('DELETE', `/api/sessions/${s2}`)).status === 200 && (await api('GET', `/api/sessions/${s2}/events`)).status === 404, 'delete removes the session');

console.log('worktree isolation');
res = await startIn(repo, { worktree: true, prompt: 'write in isolation' });
const s4 = res.json.id;
run = await eventsUntil(s4, reached('idle'));
const wt = run.events.find((e) => e.kind === 'info' && e.data.sub === 'worktree');
check(wt && fs.existsSync(wt.data.path) && wt.data.path !== repo, 'the session got its own worktree');
check(fs.readdirSync(repo).filter((f) => f.startsWith('mock-')).length === 1, 'the main checkout was not touched by the isolated session');
res = await api('GET', `/api/sessions/${s4}/diff?mode=worktree`);
check(res.json.branch.startsWith('shepherd/') && res.json.files.length === 1, 'the isolated diff is on its own branch');
await api('DELETE', `/api/sessions/${s4}`);
check(await until(() => !fs.existsSync(wt.data.path)), 'deleting the session removes its worktree');

console.log('orchestrator');
res = await api('POST', '/api/sessions', { kind: 'orchestrator', backend: 'mock', prompt: 'list workers' });
check(res.status === 200 && res.json.kind === 'orchestrator' && res.json.worker_id === boot.local_worker && res.json.title === 'Shepherd', 'orchestrator conversation created', JSON.stringify(res.json));
check(!('system_prompt' in res.json.spec), 'its instructions are not stored with the session');
const orch = res.json.id;
run = await eventsUntil(orch, reached('idle'));
check((await api('POST', `/api/sessions/${orch}/shell`, { command: 'ls' })).status === 400, 'Shepherd has no folder to run a command in');
check(run.events.some((e) => e.kind === 'tool_start' && e.data.name === 'list_workers') && run.events.some((e) => e.kind === 'assistant' && e.data.text.includes('This server')),
  'the orchestrator uses its tools');
/** Say something to the orchestrator and return what it answers. */
const tell = async (text) => {
  const before = (await api('GET', `/api/sessions/${orch}/events?limit=1`)).json.session.last_seq;
  await api('POST', `/api/sessions/${orch}/messages`, { text });
  const after = await eventsUntil(orch, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.seq > before && e.kind === 'assistant'), 30000);
  return after.events.filter((e) => e.seq > before && e.kind === 'assistant').map((e) => e.data.text).join('\n');
};
await api('POST', `/api/sessions/${orch}/messages`, { text: `in ${project.id} start: write a file for the orchestrator` });
run = await eventsUntil(orch, (ev) => ev.some((e) => e.kind === 'user' && e.data.source === 'system'), 30000);
const started = run.events.find((e) => e.kind === 'tool_end' && /Started ".*" \((ses_[a-z0-9]+)\)/.test(e.data.output));
const child = started?.data.output.match(/ses_[a-z0-9]+/)[0];
res = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.id === child);
check(res && res.parent_id === orch && res.spec.cwd === repo && res.spec.backend === 'mock', 'the orchestrator starts a session that it owns', JSON.stringify(res));
const update = run.events.find((e) => e.kind === 'user' && e.data.source === 'system');
check(update.data.text.includes(child), 'it is told automatically when that session finishes');
check(/finished\. It said: "Done\. You said: write a file for the orchestrator"/.test(update.data.text) && update.data.text.split('\n').length === 2, 'the update says how the session ended, and nothing more', update.data.text);
run = await eventsUntil(orch, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant' && e.data.text.startsWith('Update:')));
check(true, 'and reports back');
check((await api('GET', '/api/sessions')).json.sessions.find((x) => x.id === orch).preview.startsWith('Update:'), 'an automatic update is not shown as the latest news of the conversation');
res = await api('GET', `/api/sessions/${orch}/commands`);
check(res.json.commands.length > 0, 'the orchestrator session offers commands too');

// While it answers an update and nobody has spoken since, its reach stays with that session.
// (Speaking to it again, as the checks below do, lifts that.)

// It can choose the model and the reasoning effort, and is told when the agent has no such thing.
let said = await tell(`in ${project.id} model mock-2 effort high start: think hard about it`);
let picked = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.title === 'think hard about it');
check(picked?.spec.model === 'mock-2' && picked.spec.effort === 'high', 'the orchestrator picks model and reasoning effort', JSON.stringify(picked?.spec) + said);
said = await tell(`in ${project.id} effort enormous start: this cannot start`);
check(/not "enormous"/.test(said), 'an effort the model does not have is refused with the ones it has', said);
said = await tell(`in ${project.id} model gpt-none start: this cannot start either`);
check(/has no model "gpt-none"; it offers: mock-1, mock-2/.test(said), 'so is a model the agent does not have', said);

// Lean answers: a diff is a list of files until one file is asked for.
said = await tell(`diff ${child}`);
check(/file\(s\) changed\.\n/.test(said) && /^A mock-\d+\.txt \(\+1 -0\)$/m.test(said) && !said.includes('@@'), 'a diff is the list of files, not the patch', said);

// A session it started is new to the owner until they open it.
res = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.id === child);
check(res.news_seq > 0 && res.read_seq === 0, 'a session the orchestrator started is unread, and never opened', JSON.stringify([res.read_seq, res.news_seq]));

// A question is the user's to answer. A message from the orchestrator does
// not answer it: it is refused, and shows the question.
await tell(`in ${project.id} start: ask me a question before you begin`);
const asking = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.title === 'ask me a question before you begin')?.id;
run = await eventsUntil(asking, reached('waiting'));
const open = run.events.find((e) => e.kind === 'question').data.id;
// An update may tell of several sessions at once: the one meant is a line of it. The orchestrator has answered it when it rests again.
const reported = (what) => (ev) => {
  const told = ev.findLastIndex((e) => e.kind === 'user' && e.data.source === 'system' && e.data.text.split('\n').some((line) => line.includes(asking) && line.includes(what)));
  return told >= 0 && lastState(ev) === 'idle' && ev.slice(told).some((e) => e.kind === 'assistant');
};
run = await eventsUntil(orch, reported('is waiting for its question'), 30000);
check(run.events.some((e) => e.kind === 'user' && e.data.source === 'system' && e.data.text.includes(`its question (request_id ${open}): "Which approach do you prefer?" Options: Quick fix | Proper refactor`)),
  'the orchestrator is told of the question, with the name an answer has to give');
said = await tell(`tell ${asking}: also add tests`);
check(said.includes(`is waiting for an answer to its question (request_id ${open})`) && said.includes('Your message was not sent'), 'a message to a session that asked something is refused, with the question', said);
run = await eventsUntil(asking, () => true);
check(lastState(run.events) === 'waiting' && !run.events.some((e) => e.kind === 'question_done' || (e.kind === 'user' && e.data.text === 'also add tests')), 'and the question is still open');
said = await tell(`answer ${asking}: q-none Quick fix`);
check(said.includes('has no open question q-none') && said.includes(`request_id ${open}`), 'an answer has to name the question that is open', said);
said = await tell(`answer ${asking}: ${open} Proper refactor`);
check(/^Answered "ask me a question before you begin"\.$/.test(said), 'the orchestrator answers the question it was shown', said);
run = await eventsUntil(asking, reached('idle'));
check(run.events.some((e) => e.kind === 'question_done' && e.data.answer === 'Proper refactor' && e.data.by === 'orchestrator'), 'and the trace says who answered');
check(run.session.read_seq === 0 && run.session.news_seq > 0, 'its answering is not the owner reading');
await eventsUntil(orch, reported('finished'), 30000);
said = await tell('what needs me');
check(said.includes(`${asking} "ask me a question before you begin" — idle, not read by the user yet`) && !said.includes(' — running in '), 'it can say what waits for the user', said);

console.log('skills');
res = await api('GET', '/api/skills');
check(res.status === 200 && ['delegate', 'review', 'ship'].every((n) => res.json.skills.some((k) => k.name === n && k.builtin && k.enabled && !k.modified)), 'the shipped skills are listed', JSON.stringify(res.json.skills?.map((k) => k.name)));
said = await tell('show instructions');
check(said.includes('what and why, never how') && said.includes('- delegate: How to hand work to a coding session') && !said.includes('Use this when the user asks for work'), 'its instructions list the skills by name and one line, without their text', said.slice(-400));
said = await tell('use skill delegate');
check(said.includes('Use this when the user asks for work in a project'), 'a skill is read when it is used', said.slice(0, 200));
res = await api('PUT', '/api/skills/release-notes', { description: 'How to write release notes; use it when the user asks for them.', body: 'Group the changes by kind.\nKeep it to ten lines.' });
check(res.status === 200 && res.json.skill.builtin === false, 'a skill of your own is created', JSON.stringify(res.json));
check((await api('PUT', `/api/skills/${encodeURIComponent('Bad Name')}`, { description: 'x', body: 'y' })).status === 400, 'a skill needs a usable name');
check((await api('PUT', '/api/skills/empty', { description: '', body: 'y' })).status === 400, 'and a description');
check((await api('PUT', '/api/skills/two', { description: 'Writes notes. Use it when asked.', body: 'y' })).status === 400, 'of one simple sentence');
said = await tell('use skill release-notes');
check(said.includes('Group the changes by kind.'), 'the orchestrator can use it at once', said);
check((await tell('show instructions')).includes('- release-notes: How to write release notes'), 'and its instructions list it from the next message on');
res = await api('PUT', '/api/skills/review', { description: 'How to check a session; use it when asked.', body: 'Always look at the tests first.' });
check(res.json.skill.modified === true && res.json.skill.builtin === true, 'a shipped skill can be changed', JSON.stringify(res.json));
check((await tell('use skill review')).includes('Always look at the tests first.'), 'the change is what the orchestrator reads');
res = await api('DELETE', '/api/skills/review');
check(res.json.skill.modified === false && res.json.skill.body.startsWith('Use this when'), 'and put back to the shipped text');
const ship = (await api('GET', '/api/skills')).json.skills.find((k) => k.name === 'ship');
res = await api('PUT', '/api/skills/ship', { description: ship.description, body: ship.body, enabled: false });
check(res.json.skill.enabled === false && res.json.skill.modified === false, 'a skill can be switched off without changing it', JSON.stringify(res.json.skill));
check(/there is no skill "ship"/.test(await tell('use skill ship')) && !(await tell('show instructions')).includes('- ship:'), 'a skill that is off is not offered');
await api('DELETE', '/api/skills/ship');
check((await api('DELETE', '/api/skills/release-notes')).json.skill === null && (await api('DELETE', '/api/skills/release-notes')).status === 404, 'a skill of your own is deleted');

console.log('settings');
res = await api('GET', '/api/settings');
check(res.status === 200 && res.json.settings.shepherd_context_limit === 60000 && res.json.settings.shepherd_may_approve === false, 'settings have safe defaults', JSON.stringify(res.json.settings));
const settings = res.json.settings;
res = await api('PUT', '/api/settings', { ...settings, session_model: 'mock-2', session_effort: 'high', shepherd_instructions: 'Always answer like a pirate.' });
check(res.status === 200 && res.json.settings.session_model === 'mock-2', 'settings are stored', JSON.stringify(res.json));
check((await api('GET', '/api/bootstrap')).json.defaults.session_model === 'mock-2', 'the defaults reach the UI');
res = await startIn(repo, { title: 'Default model' });
check(res.json.spec.model === 'mock-2' && res.json.spec.effort === 'high', 'a session started without a model gets the default', JSON.stringify(res.json.spec));
await api('DELETE', `/api/sessions/${res.json.id}`);
res = await startIn(repo, { title: 'Chosen', model: 'mock-1', defaults: false });
check(res.json.spec.model === 'mock-1' && res.json.spec.effort === undefined, 'what was chosen by hand is kept as it is', JSON.stringify(res.json.spec));
await api('DELETE', `/api/sessions/${res.json.id}`);
said = await tell(`in ${project.id} start: use the defaults`);
picked = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.title === 'use the defaults');
check(picked?.spec.model === 'mock-2' && picked.spec.effort === 'high', 'sessions the orchestrator starts get the default too', JSON.stringify(picked?.spec));
{
  // That session reports back when it is done. Wait for the update and for
  // what the orchestrator says to it: an update that arrives between the
  // checks below would be the turn they look at, and what the orchestrator
  // may do while it answers one is limited.
  const reported = (ev) => ev.findLastIndex((e) => e.kind === 'user' && e.data.source === 'system' && String(e.data.text).includes(picked.id));
  await eventsUntil(orch, (ev) => reported(ev) >= 0 && lastState(ev) === 'idle' && ev.findLastIndex((e) => e.kind === 'assistant') > reported(ev), 30000);
}
check((await tell('show instructions')).includes("The user's standing instructions\nAlways answer like a pirate."), 'standing instructions reach a conversation that is already open');
check((await api('PUT', '/api/settings', { ...settings, proxy: { https: 'socks5://proxy:1080' } })).status === 400, 'a proxy that cannot be used is refused');
check((await api('PUT', '/api/settings', { ...settings, shepherd_context_limit: 500 })).status === 400, 'so is a context limit that leaves no room');
{
  // A Shepherd conversation whose context grew past the limit is compacted when its turn is over.
  await api('PUT', '/api/settings', { ...settings, shepherd_context_limit: 10000 });
  await tell(`list projects ${'and all there is to say about them '.repeat(80)}`);
  run = await eventsUntil(orch, (ev) => ev.some((e) => e.kind === 'info' && e.data.sub === 'command' && e.data.command === 'compact'));
  // (What its context is now says nothing: an update about a session may have started its next turn already.)
  const at = run.events.findLastIndex((e) => e.kind === 'user' && e.data.command);
  const [ended, asked] = [run.events[at - 1], run.events[at]];
  check(asked.data.text === '/compact' && asked.data.source === 'system' && ended.kind === 'state' && ended.data.state === 'idle', 'a conversation that grew past the limit is compacted by itself, when its turn is over', JSON.stringify([ended, asked]));
}
res = await api('PUT', '/api/settings', { ...settings, proxy: { https: 'http://user:secret@proxy.invalid:3128', no_proxy: 'localhost,.internal' } });
check(res.status === 200 && res.json.settings.proxy.https.includes('secret'), 'a proxy is stored');
check((await api('GET', '/api/audit')).json.entries.every((e) => !e.detail.includes('secret')), 'its password does not end up in the security log');

// Routines are Shepherd's to make when asked.
said = await tell(`routine Nightly in ${project.id} at 0 3 * * *: update the dependencies`);
check(/Saved the routine "Nightly": 0 3 \* \* \* in Smoke project, next run \d{4}-\d\d-\d\d 03:00 \(UTC\)/.test(said), 'the orchestrator makes a routine', said);
said = await tell('list routines');
check(/- "Nightly" — 0 3 \* \* \* in Smoke project, next run/.test(said), 'and lists them', said);
said = await tell(`routine Nightly in ${project.id} at * * * * *: update the dependencies`);
check(/more often than every/.test(said) === false && /Saved the routine "Nightly": \* \* \* \* \*/.test(said), 'changing one by its name', said);
said = await tell(`routine Nightly in ${project.id} with gpt-none at 0 3 * * *: update the dependencies`);
check(/has no model "gpt-none"/.test(said), 'the model it names has to be one there is', said);
await tell(`routine Nightly in ${project.id} with mock-2 at 0 3 * * *: update the dependencies`);
said = await tell('list routines');
check(/- "Nightly" — 0 3 \* \* \* in Smoke project, model mock-2, next run/.test(said), 'and is what its runs work with', said);
const secondProject = await projectFor(tempRepo());
said = await tell(`routine Nightly in ${project.id}, ${secondProject.name} at 0 3 * * *: update the dependencies`);
check(said.includes(`in Smoke project, ${secondProject.name}, next run`), 'it can run in several projects', said);
await api('DELETE', `/api/projects/${secondProject.id}`);
said = await tell('remove routine Nightly');
check(/Removed the routine "Nightly"/.test(said) && (await api('GET', '/api/routines')).json.routines.every((r) => r.name !== 'Nightly'), 'and removes it', said);

// Approving a tool request stays with the owner unless they hand it over.
res = await startIn(repo, { permission_mode: 'ask', prompt: 'this needs permission', title: 'Wants approval' });
const wants = res.json.id;
run = await eventsUntil(wants, reached('waiting'));
const pendingRequest = run.events.find((e) => e.kind === 'permission').data.id;
said = await tell(`approve ${wants}: ${pendingRequest}`);
check(/the user's decision/.test(said) && (await api('GET', `/api/sessions/${wants}/events?limit=1`)).json.session.state === 'waiting', 'the orchestrator cannot approve requests by default', said);
await api('PUT', '/api/settings', { ...settings, shepherd_may_approve: true });
said = await tell(`approve ${wants}: ${pendingRequest}`);
run = await eventsUntil(wants, reached('idle'));
check(/Permission approved/.test(said) && run.events.some((e) => e.kind === 'permission_done' && e.data.allow === true && e.data.by === 'orchestrator'), 'and can once the owner allows it', said);
await api('PUT', '/api/settings', settings);

console.log('the mark of a spoken message, and the one Shepherd');
const byTitle = async (title) => (await api('GET', '/api/sessions')).json.sessions.find((x) => x.title === title);
await api('POST', `/api/sessions/${orch}/messages`, { text: `in ${project.id} start: [voice] say it aloud`, source: 'voice' });
const aloud = await until(() => byTitle('say it aloud'));
check(!!aloud, 'a spoken request starts a session');
run = await eventsUntil(aloud.id, reached('idle'));
const firstSaid = run.events.find((e) => e.kind === 'user');
check(firstSaid?.data.text === 'say it aloud' && firstSaid.data.source === 'orchestrator', 'the mark of a spoken message is not passed on to it', JSON.stringify(firstSaid?.data));
await api('POST', `/api/sessions/${aloud.id}/messages`, { text: 'parrot this', source: 'voice' });
run = await eventsUntil(aloud.id, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant' && e.data.text.includes('parrot')));
check(run.events.some((e) => e.kind === 'assistant' && e.data.text === 'parrot this') && run.events.some((e) => e.kind === 'user' && e.data.text === 'parrot this' && e.data.source === 'voice'),
  'nor does it come back in a reply', JSON.stringify(run.events.filter((e) => e.kind === 'assistant').map((e) => e.data.text)));

const openShepherds = async () => (await api('GET', '/api/sessions')).json.sessions.filter((x) => x.kind === 'orchestrator' && !x.archived_at).map((x) => x.id);
res = await api('POST', '/api/sessions', { kind: 'orchestrator', backend: 'mock' });
check(res.json.id === orch && (await openShepherds()).length === 1, 'asking for Shepherd gives the conversation that is open');
const both = await Promise.all([1, 2].map(() => api('POST', '/api/sessions', { kind: 'orchestrator', backend: 'mock', fresh: true })));
const openNow = await openShepherds();
check(both.every((r) => r.status === 200) && openNow.length === 1 && both.some((r) => r.json.id === openNow[0]), 'two fresh conversations at once leave one open', JSON.stringify(openNow));
check((await byTitle('say it aloud')).parent_id === openNow[0], 'the sessions the earlier conversation followed report to the open one');
res = await api('PATCH', `/api/sessions/${orch}`, { archived: false });
check(res.status === 200 && JSON.stringify(await openShepherds()) === JSON.stringify([orch]), 'restoring a conversation makes it the Shepherd again', JSON.stringify(await openShepherds()));
check((await byTitle('say it aloud')).parent_id === orch, 'and what is followed comes with it');
for (const r of both) await api('DELETE', `/api/sessions/${r.json.id}`);
await api('DELETE', `/api/sessions/${aloud.id}`);

for (const title of ['think hard about it', 'use the defaults', 'Wants approval']) {
  const gone = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.title === title);
  if (gone) await api('DELETE', `/api/sessions/${gone.id}`);
}
await api('DELETE', `/api/sessions/${child}`);

console.log('folder picker');
res = await api('GET', `/api/workers/${boot.local_worker}/dirs?path=${encodeURIComponent(path.dirname(repo))}`);
check(res.json.dirs.some((d) => d.name === path.basename(repo) && d.is_git), 'directories are listed with git markers');

console.log('remote worker');
res = await api('POST', '/api/workers/enroll', { name: 'smoke-remote' });
check(/^curl -fsSL \S+\/join\.sh \| sh -s -- --code [a-z0-9]{32}$/.test(res.json.command), 'install command generated', res.json.command);
const code = res.json.command.match(/--code ([a-z0-9]+)/)[1];
const fetched = res.json.command.match(/curl -fsSL (\S+)/)[1];
check(!fetched.includes(code), 'the one-time code is an argument, not part of the address that is fetched');
const script = await fetch(fetched).then((r) => r.text());
if (!WORKER_BIN) {
  console.log('  (set SHEPHERD_WORKER_BIN to also enroll and exercise a real remote worker)');
} else {
  check(script.includes('join --url') && !script.includes(code) && /want=[0-9a-f]{64}/.test(script), 'the install script holds the checksum and no secret');
  const dl = await fetch(`${URL_BASE}/dl/worker/linux-x86_64`);
  const sum = crypto.createHash('sha256').update(Buffer.from(await dl.arrayBuffer())).digest('hex');
  check(script.includes(sum), 'downloaded worker matches the checksum in the script');

  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-worker-'));
  const manifest = await fetch(`${URL_BASE}/dl/worker/linux-x86_64/manifest`).then((r) => r.json());
  check(manifest.sha256 === sum && manifest.version === boot.version && manifest.signature.length > 80, 'the update manifest vouches for that build', JSON.stringify(manifest));

  // A machine may name folders it wants as projects when it joins.
  const out = execFileSync(WORKER_BIN, ['join', '--url', URL_BASE, '--code', code, '--no-service', '--dir', dir, '--project', repo], { encoding: 'utf8' });
  const workerId = out.match(/ as (wrk_[a-z0-9]+)/)?.[1];
  check(workerId, 'worker enrolled with its own key pair', out);
  check(out.includes(`project ${fs.realpathSync(repo)}`), 'it says which folders it brings as projects', out);
  check((fs.statSync(path.join(dir, 'config', 'identity.key')).mode & 0o777) === 0o600, 'the private key is owner-only');
  let failed = false;
  try { execFileSync(WORKER_BIN, ['join', '--url', URL_BASE, '--code', code, '--no-service', '--dir', dir + '-2'], { stdio: 'pipe' }); } catch { failed = true; }
  fs.rmSync(dir + '-2', { recursive: true, force: true });
  check(failed, 'an enrollment code works exactly once');
  check(execFileSync(WORKER_BIN, ['join', '--url', URL_BASE, '--no-service', '--dir', dir], { encoding: 'utf8' }).includes('Already joined'), 'joining again is harmless');
  check(/up to date/.test(execFileSync(WORKER_BIN, ['update', '--dir', dir], { encoding: 'utf8' })), 'a worker of the server\'s version has nothing to update');

  let worker = spawn(WORKER_BIN, ['run', '--dir', dir, '--mock'], { stdio: 'ignore' });
  const online = (want) =>
    until(async () => {
      const w = (await api('GET', '/api/workers')).json.workers.find((x) => x.id === workerId);
      return w && w.online === want && (!want || w.info.backends.some((b) => b.name === 'mock')) && w;
    });
  const w = await online(true);
  check(w && w.name === 'smoke-remote' && w.kind === 'remote', 'the remote worker connects and authenticates');

  const remoteProject = (await api('GET', '/api/projects')).json.projects.find((p) => p.worker_id === workerId);
  check(remoteProject?.dir === fs.realpathSync(repo) && remoteProject.name === path.basename(repo), 'the folder named when joining is its first project', JSON.stringify(remoteProject));
  check(remoteProject.id !== project.id, 'the same folder on another worker is another project');
  res = await api('POST', '/api/sessions', { backend: 'mock', project_id: remoteProject.id, prompt: 'remote hello slow' });
  check(res.json.worker_id === workerId && res.json.spec.cwd === remoteProject.dir, 'a session runs where its project is', JSON.stringify(res.json));
  const s5 = res.json.id;
  await eventsUntil(s5, (ev) => ev.some((e) => e.kind === 'tool_start' && String(e.data.intent).includes('step 2')));
  // Kill the worker mid-turn, restart it: the trace must continue without gaps.
  worker.kill('SIGKILL');
  check(await online(false), 'the server notices the worker went away');
  check((await api('POST', `/api/sessions/${s5}/messages`, { text: 'are you there' })).status === 400, 'messages to an offline worker fail loudly');
  worker = spawn(WORKER_BIN, ['run', '--dir', dir, '--mock'], { stdio: 'ignore' });
  check(await online(true), 'the worker reconnects');
  run = await eventsUntil(s5, reached('idle'));
  check(run.events.every((e, i) => e.seq === i + 1), 'no gaps or duplicates after the crash');
  check(run.events.some((e) => e.kind === 'state' && /restarted/.test(e.data.reason || '')), 'the interrupted turn is reported');
  await api('POST', `/api/sessions/${s5}/messages`, { text: 'continue after restart' });
  run = await eventsUntil(s5, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant' && e.data.text.includes('continue after restart')));
  check(true, 'the session continues after the worker restart');

  // A fork is made by the worker that has the agent's record of the conversation.
  const asked = run.events.find((e) => e.kind === 'user' && e.data.text === 'continue after restart');
  res = await api('POST', `/api/sessions/${s5}/fork`, { seq: asked.seq });
  check(res.status === 200 && res.json.session.worker_id === workerId, 'a session on a remote worker is forked there', res.text);
  const forked = res.json.session.id;
  await api('POST', `/api/sessions/${forked}/messages`, { text: 'recall' });
  const recalled = (ev) => ev.findLastIndex((e) => e.kind === 'user' && e.data.text === 'recall');
  run = await eventsUntil(forked, (ev) => lastState(ev) === 'idle' && recalled(ev) >= 0 && ev.findLastIndex((e) => e.kind === 'assistant') > recalled(ev));
  check(run.events.every((e, i) => e.seq === i + 1) && run.events.some((e) => e.kind === 'info' && e.data.sub === 'fork'), 'its trace goes on from the copy without a gap', run.events.map((e) => e.seq).join(' '));
  // (The scripted agent remembers for as long as its worker runs: this one was restarted.)
  check(run.events.findLast((e) => e.kind === 'assistant').data.text === 'Nothing was said before this.', 'and its agent has what the agent of the other session had');

  // A picture of megabytes crosses the worker link as events, in parts.
  res = await api('POST', '/api/sessions', { backend: 'mock', project_id: remoteProject.id, prompt: 'look at the large picture twice' });
  const s6 = res.json.id;
  run = await eventsUntil(s6, reached('idle'));
  const shown = run.events.filter((e) => e.kind === 'tool_end' && e.data.images);
  const picture = shown[0]?.data.images[0];
  const parts = run.events.filter((e) => e.kind === 'image');
  check(shown.length === 2 && picture?.size > 2_800_000 && shown[1].data.images[0].id === picture.id, 'the trace names the picture an agent looked at', JSON.stringify(shown));
  check(parts.length === Math.ceil(picture.size / (512 * 1024)) && parts.every((e) => e.data.bytes <= 512 * 1024 && e.data.data === undefined), 'its bytes came in parts, once, and are not in the trace', JSON.stringify(parts));
  check(run.events.every((e, i) => e.seq === i + 1) && JSON.stringify(run.events).length < 50_000, 'the trace stays small');
  const bytes = Buffer.from(await (await fetch(`${URL_BASE}/api/sessions/${s6}/images/${picture.id}`, { headers: { cookie } })).arrayBuffer());
  check(bytes.length === picture.size && bytes.subarray(1, 4).toString() === 'PNG' && bytes.subarray(-8, -4).toString() === 'IEND', 'the server has all of it', `${bytes.length}`);
  check((await fetch(`${URL_BASE}/api/sessions/${s6}/images/${picture.id}`)).status === 401, 'a picture is for who is signed in');

  console.log('uninstalling a worker from the server');
  const stopped = new Promise((resolve) => worker.on('exit', resolve));
  res = await api('DELETE', `/api/workers/${workerId}`);
  check(res.status === 200 && res.json.uninstalling === true, 'removing a connected worker tells it to uninstall itself', res.text);
  check((await Promise.race([stopped, sleep(15000).then(() => 'still running')])) === 0, 'the worker stops by itself');
  check(!fs.existsSync(dir), 'and has removed its identity and its session records from the machine');
  check((await api('GET', '/api/workers')).json.workers.every((x) => x.id !== workerId), 'it is gone from the list');
  check((await api('GET', '/api/projects')).json.projects.every((p) => p.worker_id !== workerId), 'and so are its projects');
  const orphan = (await api('GET', '/api/sessions')).json.sessions.find((x) => x.id === s5);
  check(orphan?.archived_at > 0 && (await api('GET', `/api/sessions/${s5}/events`)).json.events.length > 0, 'its sessions are archived and stay readable');
  await api('DELETE', `/api/sessions/${s5}`);

  {
    // Removed while it is away: the order waits for it.
    res = await api('POST', '/api/workers/enroll', { name: 'smoke-away' });
    const awayDir = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-away-'));
    const joinedAway = execFileSync(WORKER_BIN, ['join', '--url', URL_BASE, '--code', res.json.command.match(/--code ([a-z0-9]+)/)[1], '--no-service', '--dir', awayDir], { encoding: 'utf8' });
    const awayId = joinedAway.match(/ as (wrk_[a-z0-9]+)/)?.[1];
    res = await api('DELETE', `/api/workers/${awayId}`);
    check(res.status === 200 && res.json.uninstalling === false, 'a worker that is away is removed from the server at once', res.text);
    check(fs.existsSync(path.join(awayDir, 'config', 'identity.key')), 'and is still installed on its machine');
    const back = spawnSync(WORKER_BIN, ['run', '--dir', awayDir], { encoding: 'utf8', timeout: 30000 });
    check(back.status === 0 && !fs.existsSync(awayDir), 'when it connects again it is told to uninstall, and does', `${back.status} ${back.stderr}`);
    const entries = (await api('GET', '/api/audit')).json.entries;
    check(entries.some((e) => e.action === 'worker.removed' && e.detail.includes(awayId)) && entries.some((e) => e.action === 'worker.uninstalled' && e.detail.includes(awayId)), 'both are in the security log');
  }

  console.log('one worker per machine (installed with the curl command)');
  {
    // A user of their own: home, data, configuration and state apart.
    const user = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-user-')));
    const env = { ...process.env, HOME: user, XDG_DATA_HOME: path.join(user, 'data'), XDG_CONFIG_HOME: path.join(user, 'config'), XDG_STATE_HOME: path.join(user, 'state') };
    const folder = (...parts) => {
      const made = path.join(user, ...parts);
      fs.mkdirSync(made, { recursive: true });
      return made;
    };
    const [code, shop, blog, elsewhere] = [folder('code'), folder('code', 'shop'), folder('code', 'blog'), folder('elsewhere')];
    res = await api('POST', '/api/workers/enroll', { name: '' });
    const install = (extra) => spawnSync('sh', ['-c', `${res.json.command}${extra} --mock --no-service`], { cwd: user, env, encoding: 'utf8' });
    const refusedHome = install(` --project ${user}`);
    check(refusedHome.status !== 0 && /not a project folder/.test(refusedHome.stderr), 'a home directory is never a project', refusedHome.stderr);
    const refusedOutside = install(` --root ${code} --project ${elsewhere}`);
    check(refusedOutside.status !== 0 && /limited to/.test(refusedOutside.stderr), 'nor a folder outside the ones the machine allows', refusedOutside.stderr);

    const first = install(` --root ${code} --project ${shop}`);
    const machineId = first.stdout.match(/ as (wrk_[a-z0-9]+)/)?.[1];
    const program = path.join(user, 'data', 'shepherd-worker', 'shepherd-worker');
    const identity = path.join(user, 'config', 'shepherd-worker', 'identity.key');
    check(machineId && fs.existsSync(identity) && fs.existsSync(program), 'the install script joins the machine: one worker, kept with its user', first.stdout + first.stderr);
    check(first.stdout.includes(`projects limited to ${code}`), 'and passes --root and --project to the worker', first.stdout);
    const machine = (want) =>
      until(async () => {
        const w = (await api('GET', '/api/workers')).json.workers.find((x) => x.id === machineId);
        return want(w) && (w ?? true);
      });
    check((await machine((w) => w))?.name === os.hostname(), 'it is named after the machine');
    check(spawnSync(program, ['join', '--url', URL_BASE, '--no-service'], { cwd: blog, env, encoding: 'utf8' }).stdout.includes(`Already joined ${URL_BASE} as ${machineId}`), 'joining again, from any folder, finds the same worker');
    const told = spawnSync(program, ['status'], { cwd: user, env, encoding: 'utf8' }).stdout;
    check(told.includes(machineId) && told.includes(`projects in:  ${code}`), 'status describes it', told);

    const running = spawn(program, ['run'], { env, stdio: 'ignore' });
    const ended = new Promise((resolve) => running.on('exit', resolve));
    check(await machine((w) => w?.online && w.info.backends.some((b) => b.name === 'mock')), 'it runs');
    const mine = async () => (await api('GET', '/api/projects')).json.projects.filter((p) => p.worker_id === machineId);
    check((await mine()).length === 1 && (await mine())[0].dir === shop, 'the folder named when joining is a project');
    res = await api('GET', `/api/workers/${machineId}/dirs?path=`);
    check(res.json.path === code && !res.json.parent, 'the folder picker opens in the allowed folder and does not leave it', JSON.stringify(res.json));
    res = await api('POST', '/api/projects', { worker_id: machineId, dir: elsewhere });
    check(res.status === 400 && /limited to/.test(res.json.error), 'a project outside the allowed folder is refused by the machine', res.text);
    res = await api('POST', '/api/projects', { worker_id: machineId, dir: blog, name: 'Blog' });
    check(res.status === 200 && (await mine()).length === 2, 'a second project on the machine needs no second worker', res.text);
    res = await api('POST', '/api/sessions', { backend: 'mock', project_id: res.json.id, prompt: 'machine hello' });
    check(res.json.spec.cwd === blog, 'a session starts in the folder of its project');
    const machineSession = res.json.id;
    run = await eventsUntil(machineSession, (ev) => lastState(ev) === 'idle' && ev.some((e) => e.kind === 'assistant'));
    check(true, 'and runs there');
    const second = spawn(program, ['run'], { env, stdio: ['ignore', 'pipe', 'ignore'] });
    const refused = await new Promise((resolve) => { let text = ''; second.stdout.on('data', (d) => (text += d)); second.on('exit', (exit) => resolve({ exit, text })); });
    check(refused.exit === 0 && /already running/.test(refused.text), 'a second copy of a running worker steps aside');

    // Uninstalled on the machine: gone there, and on the server.
    const removed = spawnSync(program, ['uninstall'], { cwd: user, env, encoding: 'utf8' });
    check(removed.status === 0 && removed.stdout.includes(`removed from ${URL_BASE}`), 'uninstalling on the machine tells the server', removed.stdout + removed.stderr);
    check((await Promise.race([ended, sleep(5000).then(() => 'still running')])) !== 'still running', 'it stops the worker that was running');
    check(!fs.existsSync(identity) && !fs.existsSync(path.join(user, 'state', 'shepherd-worker')), 'removes its identity and its session records');
    check(!fs.existsSync(program) && !fs.existsSync(path.join(user, 'data', 'shepherd-worker')), 'and the program, which no worker uses any more');
    check(await machine((w) => !w), 'the server forgets the worker');
    check((await mine()).length === 0, 'and its projects');
    check((await api('GET', '/api/audit')).json.entries.some((e) => e.action === 'worker.left' && e.actor === machineId), 'which the security log records');
    await api('DELETE', `/api/sessions/${machineSession}`);
    fs.rmSync(user, { recursive: true, force: true });
  }

  console.log('join keys (machines that come and go)');
  res = await api('POST', '/api/join-keys', { name: 'dev containers' });
  check(res.status === 200 && /^shk_[0-9a-z]{32}$/.test(res.json.key) && res.json.command.endsWith('/join.sh | sh'), 'a join key is created', JSON.stringify(res.json));
  const joinKey = res.json;
  check(!(await fetch(`${URL_BASE}/join.sh`).then((r) => r.text())).includes('shk_'), 'the join script carries no secret');
  check((await api('GET', '/api/join-keys')).json.keys.some((k) => k.id === joinKey.id && k.name === 'dev containers' && !('key' in k)), 'keys are listed without their secret');
  const joinDir = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-join-'));
  const root = tempRepo();
  const joinEnv = { ...process.env, SHEPHERD_JOIN_KEY: joinKey.key, SHEPHERD_MOCK_SIGNED_OUT: '1' };
  // What a dev container runs at every start: its workspace is its project.
  const join = (dirName) => execFileSync(WORKER_BIN, ['join', '--url', URL_BASE, '--name', 'webshop', '--project', root, '--mock', '--no-service', '--dir', path.join(joinDir, dirName)], { encoding: 'utf8', env: joinEnv });
  const firstId = join('a').match(/ as (wrk_[a-z0-9]+)/)?.[1];
  check(firstId, 'a machine joins with the key from its environment');
  worker = spawn(WORKER_BIN, ['run', '--dir', path.join(joinDir, 'a')], { stdio: 'ignore', env: joinEnv });
  const state = (id, want) =>
    until(async () => {
      const w = (await api('GET', '/api/workers')).json.workers.find((x) => x.id === id);
      return w && want(w) && w;
    });
  let joined = await state(firstId, (w) => w.online && w.info.backends.some((b) => b.name === 'mock'));
  const projectsOf = async (id) => (await api('GET', '/api/projects')).json.projects.filter((p) => p.worker_id === id);
  check(joined?.name === 'webshop' && (await projectsOf(firstId))[0]?.dir === fs.realpathSync(root), 'it shows up under its own name, with its workspace as a project', JSON.stringify(joined));

  console.log('agent sign-in from the UI');
  const mock = joined.info.backends.find((b) => b.name === 'mock');
  check(mock.ready === false && mock.can_login === true, 'an agent that needs a sign-in says so');
  res = await api('POST', `/api/workers/${firstId}/login`, { backend: 'mock' });
  check(res.status === 200 && res.json.user_code === 'MOCK-CODE' && res.json.verification_uri.startsWith('https://'), 'the sign-in code is handed to the owner', JSON.stringify(res.json));
  joined = await state(firstId, (w) => w.info.backends.some((b) => b.name === 'mock' && b.ready));
  check(joined, 'the worker reports the agent ready once signed in');
  check((await api('POST', `/api/workers/${firstId}/login`, { backend: 'nope' })).status === 503, 'an agent that cannot sign in this way is refused');

  // The container is rebuilt: same name, same key, a new identity.
  worker.kill('SIGKILL');
  check(await state(firstId, (w) => !w.online), 'the machine goes away');
  const secondId = join('b').match(/ as (wrk_[a-z0-9]+)/)?.[1];
  check(secondId === firstId, 'a machine that comes back under its name is the same worker', `${firstId} -> ${secondId}`);
  check((await projectsOf(firstId)).length === 1, 'and its workspace is still the one project it was');
  worker = spawn(WORKER_BIN, ['run', '--dir', path.join(joinDir, 'b')], { stdio: 'ignore', env: joinEnv });
  check(await state(firstId, (w) => w.online), 'and connects with its new identity');
  const stale = spawn(WORKER_BIN, ['run', '--dir', path.join(joinDir, 'a')], { stdio: 'ignore', env: joinEnv });
  const turnedAway = async () => (await api('GET', '/api/audit')).json.entries.some((e) => e.action === 'worker.auth_rejected' && e.detail.includes(firstId));
  check(await until(turnedAway), 'its old identity no longer works');
  stale.kill('SIGKILL');
  const twinId = join('c').match(/ as (wrk_[a-z0-9]+)/)?.[1];
  check(twinId !== firstId && (await api('GET', '/api/workers')).json.workers.find((w) => w.id === twinId)?.name === 'webshop-2', 'a second machine with a name in use gets its own entry');

  console.log('join key in an env file, and a worker behind a proxy');
  const envFile = path.join(root, '.env');
  fs.writeFileSync(envFile, `# not for the repository\nSHEPHERD_JOIN_KEY=${joinKey.key}\nPATH=/nonexistent\n`);
  const noKey = { ...process.env, SHEPHERD_MOCK_SIGNED_OUT: '' };
  delete noKey.SHEPHERD_JOIN_KEY;
  const viaFile = spawnSyncText(WORKER_BIN, ['join', '--url', URL_BASE, '--name', 'from-env-file', '--mock', '--no-service', '--dir', path.join(joinDir, 'e'), '--env-file', envFile], noKey);
  check(/ as wrk_/.test(viaFile.out) && viaFile.out.includes(`Read SHEPHERD_JOIN_KEY from ${envFile}`), 'a machine joins with the key from an env file', viaFile.out + viaFile.err);
  check(/not ignored by git/.test(viaFile.err), 'and is warned when git would commit that file', viaFile.err);
  fs.writeFileSync(path.join(root, '.gitignore'), '.env\n');
  const again = spawnSyncText(WORKER_BIN, ['join', '--url', URL_BASE, '--name', 'from-env-file-2', '--mock', '--no-service', '--dir', path.join(joinDir, 'f'), '--env-file', envFile], noKey);
  check(/ as wrk_/.test(again.out) && !/not ignored/.test(again.err), 'an ignored env file is fine', again.err);
  check(!spawnSyncText(WORKER_BIN, ['join', '--url', URL_BASE, '--no-service', '--dir', path.join(joinDir, 'g'), '--env-file', path.join(root, 'missing.env')], noKey).out.includes(' as wrk_'), 'without a key nothing joins');

  // A proxy that tunnels every CONNECT to this server, whatever name it is asked for.
  const tunnels = [];
  const serverPort = Number(new URL(URL_BASE).port);
  const proxy = net.createServer((client) => {
    client.once('data', (head) => {
      tunnels.push(head.toString().split('\r\n')[0]);
      const upstream = net.connect(serverPort, '127.0.0.1', () => {
        client.write('HTTP/1.1 200 Connection established\r\n\r\n');
        client.pipe(upstream);
        upstream.pipe(client);
      });
      upstream.on('error', () => client.destroy());
      client.on('error', () => upstream.destroy());
    });
  });
  await new Promise((resolve) => proxy.listen(0, '127.0.0.1', resolve));
  const far = `http://shepherd.far.test:${serverPort}`;
  const farArgs = ['join', '--url', far, '--name', 'behind-proxy', '--mock', '--no-service', '--dir', path.join(joinDir, 'p'), '--proxy', `http://127.0.0.1:${proxy.address().port}`];
  const plainHttp = spawnSyncText(WORKER_BIN, farArgs, joinEnv);
  check(/not an https address/.test(plainHttp.err) && !plainHttp.out.includes(' as wrk_'), 'a server that is not on this machine must be https, unless that is accepted', plainHttp.err);
  const proxied = await spawnText(WORKER_BIN, [...farArgs, '--insecure'], joinEnv);
  const proxiedId = proxied.out.match(/ as (wrk_[a-z0-9]+)/)?.[1];
  check(proxiedId && tunnels[0] === `CONNECT shepherd.far.test:${serverPort} HTTP/1.1`, 'a worker joins through the proxy it was given', proxied.out + proxied.err + tunnels.join(','));
  const proxiedWorker = spawn(WORKER_BIN, ['run', '--dir', path.join(joinDir, 'p')], { stdio: 'ignore', env: noKey });
  check(await state(proxiedId, (w) => w.online) && tunnels.length >= 2, 'and stays connected through it, without the proxy in its environment');
  check(/proxy:\s+http:\/\/127\.0\.0\.1/.test(execFileSync(WORKER_BIN, ['status', '--dir', path.join(joinDir, 'p')], { encoding: 'utf8' })), 'its status shows the proxy');
  proxiedWorker.kill('SIGKILL');
  proxy.close();
  for (const w of (await api('GET', '/api/workers')).json.workers.filter((x) => ['from-env-file', 'from-env-file-2', 'behind-proxy'].includes(x.name))) await api('DELETE', `/api/workers/${w.id}`);

  check((await api('DELETE', `/api/join-keys/${joinKey.id}`)).status === 200, 'the key is revoked');
  let rejected = false;
  try { join('d'); } catch { rejected = true; }
  check(rejected, 'a revoked key no longer admits machines');
  check((await api('GET', '/api/workers')).json.workers.find((w) => w.id === firstId)?.online, 'machines that joined before stay');
  worker.kill('SIGKILL');
  for (const id of [firstId, twinId]) await api('DELETE', `/api/workers/${id}`);
  fs.rmSync(joinDir, { recursive: true, force: true });
  fs.rmSync(root, { recursive: true, force: true });

  console.log('worker self-update');
  // A worker running an older build than the one its server hands out: the
  // same program with a few bytes appended, started from its own copy.
  const updDir = fs.mkdtempSync(path.join(os.tmpdir(), 'shepherd-smoke-update-'));
  const exe = path.join(updDir, 'shepherd-worker');
  fs.writeFileSync(exe, Buffer.concat([fs.readFileSync(WORKER_BIN), Buffer.from('\nan older build')]));
  fs.chmodSync(exe, 0o755);
  const sha = (file) => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  const offer = await fetch(`${URL_BASE}/dl/worker/linux-x86_64/manifest`).then((r) => r.json());
  check(sha(exe) !== offer.sha256 && offer.published > 0, 'the server offers a build that differs from the running one');
  res = await api('POST', '/api/workers/enroll', { name: 'smoke-update' });
  const updCode = res.json.command.match(/--code ([a-z0-9]+)/)[1];
  const updId = execFileSync(exe, ['join', '--url', URL_BASE, '--code', updCode, '--no-service', '--mock', '--dir', path.join(updDir, 'w')], { encoding: 'utf8' }).match(/ as (wrk_[a-z0-9]+)/)[1];
  const updating = spawn(exe, ['run', '--dir', path.join(updDir, 'w')], { stdio: 'ignore' });
  check(await until(() => sha(exe) === offer.sha256, 15000), 'a worker installs the newer build its server hands out');
  check(await state(updId, (w) => w.online), 'and is back online running it');
  const configFile = path.join(updDir, 'w', 'config', 'config.json');
  // The worker records the build right after it swapped the executable: wait for that write.
  const recorded = () => {
    try { return JSON.parse(fs.readFileSync(configFile, 'utf8')).installed_build === offer.published; } catch { return false; /* being replaced */ }
  };
  check(await until(recorded, 5000), 'it remembers which build it installed, so an old offer cannot be replayed');
  check(/up to date/.test(execFileSync(exe, ['update', '--dir', path.join(updDir, 'w')], { encoding: 'utf8' })), 'and has nothing more to update');
  // A manifest that is not signed by the worker's own server is refused.
  updating.kill('SIGKILL');
  const older = path.join(updDir, 'older-worker');
  fs.writeFileSync(older, Buffer.concat([fs.readFileSync(WORKER_BIN), Buffer.from('\nan older build')]));
  fs.chmodSync(older, 0o755);
  fs.writeFileSync(configFile, JSON.stringify({ ...JSON.parse(fs.readFileSync(configFile, 'utf8')), server_key: b64(crypto.randomBytes(32)), installed_build: 0 }));
  let unsigned = '';
  try { execFileSync(older, ['update', '--dir', path.join(updDir, 'w')], { stdio: 'pipe' }); } catch (e) { unsigned = String(e.stderr); }
  check(/not signed by this worker's server/.test(unsigned) && sha(older) !== offer.sha256, 'an update is only taken from the server the worker pinned', unsigned);
  await api('DELETE', `/api/workers/${updId}`);
  fs.rmSync(updDir, { recursive: true, force: true });
}

console.log('sign-ins');
{
  // A second browser signs in; "sign out everywhere else" ends it and keeps this one.
  const mine = cookie;
  res = await api('POST', '/api/auth/login/start', {}, { anonymous: true });
  cookie = '';
  await api('POST', '/api/auth/login/finish', { flow: res.json.flow, ...passkey.get(res.json.options) });
  const other = cookie;
  check(other && other !== mine && (await api('GET', '/api/bootstrap')).status === 200, 'a second browser is signed in');
  // It has its live updates open, as a browser does.
  const theirs = await fetch(`${URL_BASE}/api/live`, { headers: { cookie: other } });
  const reader = theirs.body.getReader();
  const hello = new TextDecoder().decode((await reader.read()).value);
  check(theirs.status === 200 && hello.includes('"hello"'), 'and receives live updates');
  const closed = (async () => {
    for (;;) if ((await reader.read()).done) return true;
  })().catch(() => true);
  cookie = mine;
  res = await api('POST', '/api/auth/logout-others');
  check(res.status === 200 && res.json.ended >= 1, 'other sign-ins can be ended', JSON.stringify(res.json));
  check((await Promise.race([closed, sleep(3000).then(() => false)])) === true, 'which also ends the live updates they were receiving');
  cookie = other;
  check((await api('GET', '/api/bootstrap')).status === 401, 'the other browser is signed out');
  cookie = mine;
  check((await api('GET', '/api/bootstrap')).status === 200, 'this one stays signed in');
}
{
  // Adding a passkey belongs to the sign-in that asked for it, and ends with it.
  const mine = cookie;
  res = await api('POST', '/api/auth/login/start', {}, { anonymous: true });
  cookie = '';
  await api('POST', '/api/auth/login/finish', { flow: res.json.flow, ...passkey.get(res.json.options) });
  const other = cookie;
  res = await api('POST', '/api/auth/passkeys/start', {});
  const second = new Passkey();
  const adding = { flow: res.json.flow, ...second.create(res.json.options), label: 'second key' };
  check(res.status === 200 && (await api('POST', '/api/auth/register/finish', adding, { anonymous: true, keepCookie: true })).status === 400, 'nobody without the sign-in can finish adding a passkey');
  cookie = mine;
  check((await api('POST', '/api/auth/passkeys/finish', adding)).status === 400, 'nor can another sign-in');
  cookie = other;
  await api('POST', '/api/auth/logout');
  cookie = other;
  check((await api('POST', '/api/auth/passkeys/finish', adding)).status === 401, 'nor the sign-in itself once it was ended');
  cookie = '';
  const late = await api('POST', '/api/auth/register/finish', adding, { keepCookie: true });
  check(late.status === 400 && !late.headers.get('set-cookie'), 'and what it started gives no way back in', `${late.status}`);
  cookie = mine;
  check((await api('GET', '/api/auth/passkeys')).json.passkeys.length === 1, 'no passkey was added by any of that');

  // The sign-in that asks, adds: once.
  res = await api('POST', '/api/auth/passkeys/start', {});
  const added = { flow: res.json.flow, ...second.create(res.json.options), label: 'second key' };
  check((await api('POST', '/api/auth/passkeys/finish', added)).status === 200 && cookie === mine, 'the sign-in that asked adds the passkey');
  check((await api('POST', '/api/auth/passkeys/finish', added)).status === 400, 'once');
  res = await api('GET', '/api/auth/passkeys');
  const extra = res.json.passkeys.find((p) => p.name === 'second key');
  check(res.json.passkeys.length === 2 && extra && (await api('DELETE', `/api/auth/passkeys/${extra.id}`)).status === 200, 'and can remove it again');
}
{
  // What a stranger sends and then leaves hanging does not stay.
  const hung = await stalled;
  check(!hung.open && hung.status === 408 && hung.seconds < 25, 'a request whose body never arrives is ended by the server', JSON.stringify(hung));
  // Many of them at once do not add up either: the ones that waited longest
  // make room, and everyone else is served as if nothing was going on.
  const many = Array.from({ length: 200 }, () => stalledRequest(3000));
  await sleep(1000);
  const before = Date.now();
  res = await api('POST', '/api/auth/register/start', { token: 'CCCC-CCCC-CCCC-CCCC', name: 'x' }, { anonymous: true });
  check(res.status === 403 && Date.now() - before < 1000, 'while hundreds of such requests are held, others are answered at once', `${res.status} after ${Date.now() - before} ms`);
  const held = await Promise.all(many);
  const ended = held.filter((h) => !h.open && h.status === 408).length;
  check(ended >= 130 && ended <= 140 && held.length - ended <= 64, 'and all but a bounded number were ended at once', `${ended} of ${held.length}`);

  // The worker link has a bounded number of places for sockets that have not
  // said who they are. Taking them all keeps nobody out: the newcomer gets
  // the place of whoever was silent longest.
  const silent = [];
  for (let i = 0; i < 300; i++) silent.push(await silentWorkerSocket());
  await sleep(300);
  const greeted = silent.filter((s) => s.said().includes('"challenge"')).length;
  const displaced = silent.filter((s) => s.closed);
  check(greeted === 300 && displaced.length >= 30 && displaced.length <= 60 && displaced.every((s) => s.said().includes('busy')), 'silent sockets on the worker link make room for newcomers', `greeted ${greeted}, displaced ${displaced.length}`);
  check(silent.slice(0, displaced.length).every((s) => s.closed) && !silent.at(-1).closed, 'the ones that waited longest first');
  silent.forEach((s) => s.end());
  await sleep(200);
  const fresh = await silentWorkerSocket();
  await sleep(200);
  check(!fresh.closed && fresh.said().includes('"challenge"') && !fresh.said().includes('busy'), 'and the link is as open as before');
  fresh.end();
}

console.log('a routine on its schedule');
{
  const ran = await ranOnSchedule;
  check(ran?.last_result === 'started' && ran.last_session_id, 'the routine ran when its minute came', JSON.stringify(ran));
  const session = (await api('GET', `/api/sessions/${ran.last_session_id}/events?limit=50`)).json;
  check(session.session.routine_id === everyMinute.id && session.session.title === 'say hello from the schedule' && session.events.some((e) => e.kind === 'user' && e.data.source === 'routine'),
    'as a session of its project, with its prompt', JSON.stringify(session.session));
  check(Math.abs(new Date(ran.last_run_at).getUTCSeconds() - 0) <= 5 || new Date(ran.last_run_at).getUTCSeconds() >= 58, 'at the start of that minute', new Date(ran.last_run_at).toISOString());
  await api('DELETE', `/api/routines/${everyMinute.id}`);
  await api('DELETE', `/api/projects/${routineProject.id}`);
  fs.rmSync(routineRepo, { recursive: true, force: true });
}

console.log('updates');
res = await api('GET', '/api/update');
check(res.status === 200 && res.json.current === boot.version && res.json.changelog.includes('## ['), 'the running version and the changelog are reported', JSON.stringify(res.json).slice(0, 200));
check(res.json.can_install === false, 'a copy that was not installed by the installer does not offer to update itself');

res = await api('GET', '/api/audit');
const actions = res.json.entries.map((e) => e.action);
const expected = ['passkey.created', 'login', 'login.rejected', 'worker.enrollment_created', 'settings.changed', 'skill.saved', 'skill.removed', ...(WORKER_BIN ? ['join_key.created', 'join_key.revoked', 'agent.login_started', 'worker.removed', 'worker.uninstalled', 'worker.left'] : [])];
check(expected.every((a) => actions.includes(a)), 'security events are in the audit log', [...new Set(actions)].join(','));

fs.rmSync(repo, { recursive: true, force: true });
console.log(`\nAll ${passed} checks passed.`);
