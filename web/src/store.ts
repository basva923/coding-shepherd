// Client state: one small external store, kept in sync by a live stream.
//
// The server pushes session summaries, project and worker changes to everyone, and
// trace events only for sessions this tab has asked to watch. The stream is
// a server-sent event stream, so it shares the page's own connection. After
// a reconnect (or when the server says we fell behind) the store reloads the
// summaries and fetches whatever each watched trace missed, by sequence
// number — so the view always converges without a page reload. A trace is
// kept while it is on screen (see trace.ts for what of it).
//
// The stream is an optimisation, never a requirement: every action applies
// the server's answer right away, and while the stream is down the store
// polls, so the app keeps working (just less lively).

import { useSyncExternalStore } from 'react';
import { ApiError, api, errorMessage, setSignInGate } from './api';
import { openVaultWithPasskey, signIn, type VaultOpener } from './webauthn';
import { groups, unread } from './attention';
import { clearReview, pruneReviews } from './review';
import { forgetTerminals } from './terminal';
import { applyLive, dropBefore, emptyTrace, gapAfter, keepLatest, mergeEvents, type Trace } from './trace';
import type { Bootstrap, Defaults, Delivery, Forwarding, Project, Routine, RoutineRun, Session, TraceEvent, Vault, VoiceStatus, Worker } from './types';

export interface Notice {
  id: number;
  level: 'error' | 'warn' | 'info';
  message: string;
  /** A button on the notice, such as "Undo". */
  action?: { label: string; run: () => void };
}

export interface State {
  auth: 'loading' | 'setup' | 'signed-out' | 'signed-in';
  /**
   * The sign-in ran out while the app was open. The app stays as it is,
   * with a small prompt for the passkey; `auth` is still `signed-in`.
   */
  signInEnded: boolean;
  serverOrigin: string;
  user: { id: string; name: string } | null;
  version: string;
  publicUrl: string;
  localWorker: string;
  workers: Record<string, Worker>;
  projects: Record<string, Project>;
  routines: Record<string, Routine>;
  /** Forwarded ports and the computers that only forward: always the whole list. */
  forwarding: Forwarding;
  /** The projects' secrets, without their values. */
  vault: Vault;
  /** The owner's time zone: the one schedules are in, and days of spending. */
  timezone: string;
  sessions: Record<string, Session>;
  traces: Record<string, Trace>;
  voice: VoiceStatus;
  /** The owner's default model and reasoning effort for new conversations. */
  defaults: Defaults;
  /** `live`: updates are pushed. `polling`: the stream is down, the store asks. */
  connection: 'connecting' | 'live' | 'polling';
  /** Why the server cannot store anything right now (its disk is full), when it cannot. */
  storageError: string | null;
  notices: Notice[];
}

const PAGE = 400;

const NO_VAULT: Vault = { exists: false, open: false, until: null, hours: 8, passkeys: [], secrets: [], wanted: null };

let state: State = {
  auth: 'loading',
  signInEnded: false,
  serverOrigin: '',
  user: null,
  version: '',
  publicUrl: '',
  localWorker: 'local',
  workers: {},
  projects: {},
  routines: {},
  forwarding: { forwards: [], forwarders: [] },
  vault: NO_VAULT,
  timezone: 'UTC',
  sessions: {},
  traces: {},
  voice: { available: false, state: 'off' },
  defaults: { shepherd_agent: '', session_agent: '', shepherd_model: '', shepherd_effort: '', shepherd_context_tier: '', session_model: '', session_effort: '', session_context_tier: '' },
  connection: 'connecting',
  storageError: null,
  notices: [],
};

const listeners = new Set<() => void>();
let frame = 0;
let timer: number | undefined;

function tell() {
  cancelAnimationFrame(frame);
  clearTimeout(timer);
  timer = undefined;
  listeners.forEach((listener) => listener());
}

/**
 * Replace the state. The page is drawn once per frame, however many updates
 * arrive; a page in the background has no frames, and follows a little later.
 */
function set(patch: Partial<State>) {
  state = { ...state, ...patch };
  if (timer !== undefined) return;
  frame = requestAnimationFrame(tell);
  timer = window.setTimeout(tell, 250);
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useStore<T>(selector: (state: State) => T): T {
  return useSyncExternalStore(subscribe, () => selector(state));
}

export const getState = () => state;

// ---- notices ---------------------------------------------------------------------

let noticeId = 0;
export function notify(level: Notice['level'], message: string, action?: Notice['action']) {
  // The same message twice in a row is one message.
  if (!action && state.notices.at(-1)?.message === message) return;
  const notice = { id: ++noticeId, level, message, action };
  set({ notices: [...state.notices.slice(-2), notice] });
  setTimeout(() => dismiss(notice.id), level === 'error' ? 9000 : 5000);
}
export function dismiss(id: number) {
  set({ notices: state.notices.filter((n) => n.id !== id) });
}
/** Run an action and surface its failure as a notice. */
export async function attempt<T>(action: () => Promise<T>): Promise<T | undefined> {
  try {
    return await action();
  } catch (error) {
    notify('error', errorMessage(error));
    return undefined;
  }
}

// ---- sessions --------------------------------------------------------------------

/** Apply a session the server just returned, without waiting for the stream. */
export function upsertSession(session: Session) {
  const known = state.sessions[session.id];
  // Never let an older answer overwrite newer pushed state.
  if (known && known.last_seq > session.last_seq) return;
  set({ sessions: { ...state.sessions, [session.id]: session } });
}

function removeSession(id: string) {
  const { [id]: _gone, ...sessions } = state.sessions;
  const { [id]: _trace, ...traces } = state.traces;
  set({ sessions, traces });
  clearReview(id);
}

export async function createSession(body: object): Promise<Session> {
  const session = await api.post<Session>('/api/sessions', body);
  upsertSession(session);
  return session;
}

/** Send a message to a session, with its pictures: they go first, the message names them. */
export async function sendMessage(sessionId: string, text: string, mode: Delivery, pictures: Blob[] = [], source = 'user') {
  const images: string[] = [];
  for (const picture of pictures) images.push((await api.upload<{ id: string }>(`/api/sessions/${sessionId}/pictures`, picture)).id);
  await api.post(`/api/sessions/${sessionId}/messages`, { text, mode, source, images });
}

/**
 * Fork a session above one of its messages (the event `seq` of its trace):
 * a new session whose conversation is this one up to that message.
 */
export async function forkSession(id: string, seq: number): Promise<Session> {
  const { session } = await api.post<{ session: Session }>(`/api/sessions/${id}/fork`, { seq });
  upsertSession(session);
  return session;
}

export async function patchSession(id: string, body: object) {
  upsertSession(await api.patch<Session>(`/api/sessions/${id}`, body));
}

/** Archive (or restore) sessions; busy ones are skipped by the server.
 *  `done` archives every finished coding session. Offers to undo. */
export async function archiveSessions(target: { ids: string[] } | { done: true }, archived = true) {
  const { ids } = await api.post<{ ids: string[] }>('/api/sessions/archive', { ...target, archived });
  const now = Date.now();
  for (const id of ids) {
    const session = state.sessions[id];
    if (session) upsertSession({ ...session, archived_at: archived ? now : null });
  }
  if (!archived) return ids;
  if (ids.length === 0) {
    notify('info', 'Nothing to archive: busy sessions stay where they are.');
  } else {
    const what = ids.length === 1 ? `“${state.sessions[ids[0]!]?.title ?? 'Session'}” archived` : `${ids.length} sessions archived`;
    notify('info', what, { label: 'Undo', run: () => void attempt(() => archiveSessions({ ids }, false)) });
  }
  return ids;
}

/** Archive the finished sessions that were read — what "Done" lists — of
 *  every project, or of one. What was not read yet stays: archiving it
 *  would hide work nobody looked at. */
export function archiveDone(only = '') {
  const done = groups(Object.values(state.sessions), only).done;
  return archiveSessions({ ids: done.slice(0, 1000).map((s) => s.id) });
}

// ---- what was read -----------------------------------------------------------------

/** A session that was marked unread while it is open: it stays unread
 *  until something new happens in it, or it is opened again. */
let heldUnread: { id: string; news: number | null } | null = null;

/** Tell the server what was read (`upto`: how far the page showed it), or
 *  mark sessions unread again, to come back to. */
export async function markRead(ids: string[], read = true, upto?: number) {
  if (ids.length === 0) return;
  const { sessions } = await api.post<{ sessions: Session[] }>('/api/sessions/read', { ids, read, upto });
  // Applied at once: the lists should not wait for the stream to say the same.
  sessions.forEach(upsertSession);
}

/** A conversation is on screen: what it shows was read. */
export function reportRead(session: Session) {
  if (!unread(session) || document.visibilityState !== 'visible') return;
  if (heldUnread?.id === session.id && (heldUnread.news === null || heldUnread.news === session.news_seq)) return;
  void markRead([session.id], true, session.news_seq).catch(() => {
    /* the next change of the session, or the next look at it, says it again */
  });
}

/** Mark the session that is open unread: it stays so while it is looked at. */
export async function keepUnread(session: Session) {
  // Held before it is asked for: the page must not read it again in between.
  heldUnread = { id: session.id, news: null };
  const { sessions } = await api.post<{ sessions: Session[] }>('/api/sessions/read', { ids: [session.id], read: false });
  // The server may have moved the mark to make the session unread.
  sessions.forEach(upsertSession);
  heldUnread = { id: session.id, news: state.sessions[session.id]?.news_seq ?? session.news_seq };
}

/** The conversation `id` is no longer on screen: the next look at it reads it. */
export function leftSession(id: string) {
  if (heldUnread?.id === id) heldUnread = null;
}

export async function deleteSession(id: string) {
  await api.delete(`/api/sessions/${id}`);
  removeSession(id);
}

// ---- projects --------------------------------------------------------------------

function upsertProject(project: Project) {
  set({ projects: { ...state.projects, [project.id]: project } });
}

function dropProject(id: string) {
  const { [id]: _gone, ...projects } = state.projects;
  set({ projects });
}

/** Make a folder on a worker a project (the one that is there, when it is one already). */
export async function createProject(body: { worker_id: string; dir: string; name?: string }): Promise<Project> {
  const project = await api.post<Project>('/api/projects', body);
  upsertProject(project);
  return project;
}

export async function renameProject(id: string, name: string) {
  upsertProject(await api.patch<Project>(`/api/projects/${id}`, { name }));
}

export async function removeProject(id: string) {
  await api.delete(`/api/projects/${id}`);
  dropProject(id);
  // Routines no longer run there; one that could run nowhere else went with it.
  const routines = Object.values(state.routines)
    .filter((routine) => !endsWithProject(routine, id))
    .map((routine) => (routine.project_ids.includes(id) ? { ...routine, project_ids: routine.project_ids.filter((other) => other !== id) } : routine));
  set({ routines: Object.fromEntries(routines.map((routine) => [routine.id, routine])) });
}

// ---- routines --------------------------------------------------------------------

/** Whether a routine is removed with a project: it has a schedule, and nowhere else to run. */
export const endsWithProject = (routine: Routine, projectId: string) => routine.schedule !== '' && routine.project_ids.length === 1 && routine.project_ids[0] === projectId;

function upsertRoutine(routine: Routine) {
  set({ routines: { ...state.routines, [routine.id]: routine } });
}

function dropRoutine(id: string) {
  const { [id]: _gone, ...routines } = state.routines;
  set({ routines });
}

/** What a routine is made of; all of it when one is made, any of it when one is changed. */
export type RoutineInput = Partial<Pick<Routine, 'name' | 'prompt' | 'schedule' | 'project_ids' | 'agent' | 'model' | 'effort' | 'context_tier' | 'worktree' | 'enabled'>>;

/** Make a routine (`id` empty) or change one. */
export async function saveRoutine(id: string, input: RoutineInput): Promise<Routine> {
  const routine = id ? await api.patch<Routine>(`/api/routines/${id}`, input) : await api.post<Routine>('/api/routines', input);
  upsertRoutine(routine);
  return routine;
}

export async function removeRoutine(id: string) {
  await api.delete(`/api/routines/${id}`);
  dropRoutine(id);
}

/** Run a routine now, whatever its schedule says: a session in each of its projects. */
export async function runRoutine(id: string): Promise<RoutineRun> {
  const run = await api.post<RoutineRun>(`/api/routines/${id}/run`);
  for (const session of run.sessions) upsertSession(session);
  return run;
}

// ---- secrets ---------------------------------------------------------------------

/** Set in a browser whose passkey opens the vault: signing in with it then does so too. */
const VAULT_KEY = 'shepherd.vault';
const vaultHere = (here?: boolean): boolean => {
  try {
    if (here !== undefined) here ? localStorage.setItem(VAULT_KEY, '1') : localStorage.removeItem(VAULT_KEY);
    return localStorage.getItem(VAULT_KEY) === '1';
  } catch {
    return false;
  }
};

function setVault(vault: Vault) {
  news++;
  set({ vault });
}

/** Make the vault. Answers with the recovery code, which is shown this once. */
export async function createVault(withPasskey: boolean): Promise<string> {
  const { recovery, vault } = await api.post<{ recovery: string; vault: Vault }>('/api/vault', withPasskey ? await openVaultWithPasskey() : {});
  if (withPasskey) vaultHere(true);
  setVault(vault);
  return recovery;
}

/** Unlock with the recovery code, or without one with a passkey. */
export async function unlockVault(recovery?: string) {
  setVault(await api.post<Vault>('/api/vault/unlock', recovery ? { recovery } : await openVaultWithPasskey(state.vault.passkeys)));
  if (!recovery) vaultHere(true);
}

/** Let one more passkey unlock the secrets. */
export async function addVaultPasskey() {
  setVault(await api.post<Vault>('/api/vault/passkeys', await openVaultWithPasskey()));
  vaultHere(true);
}

/** Change something about the secrets; the answer is, or holds, how they are now. */
export async function changeVault<T = unknown>(method: 'post' | 'patch' | 'delete', path: string, body: object = {}): Promise<T> {
  const answer = await (method === 'delete' ? api.delete<any>(`/api/vault${path}`) : api[method]<any>(`/api/vault${path}`, body));
  setVault(answer.vault ?? answer);
  if (!state.vault.exists) vaultHere(false);
  return answer;
}

/** The passkey was used to sign in: that unlocks the secrets as well. */
async function unlockAfterSignIn(opener: VaultOpener | null) {
  // A passkey that is not let in is no reason to complain about signing in.
  if (opener) await api.post<Vault>('/api/vault/unlock', opener).then(setVault, () => {});
}

/** Sign in, and unlock the secrets with the same touch where this browser's passkey does. */
export async function enter() {
  await unlockAfterSignIn(await signIn(vaultHere()));
}

/** The time zone schedules are in, after it was changed in the settings. */
export function setTimezone(timezone: string) {
  news++;
  set({ timezone: timezone || 'UTC' });
}

// ---- traces ----------------------------------------------------------------------

/** Session id → what a page of it needs, for as long as it is on screen. */
interface Watched {
  /** The number of components watching it. */
  count: number;
  /** Events asked for at first, and how many are kept while more come in (0: the view decides, see `forget`). */
  page: number;
  keep: number;
}
const watched = new Map<string, Watched>();

/** Sessions that were on screen a moment ago, the latest first: their traces are kept for going back and forth. */
let recent: string[] = [];
const RECENT = 3;
/** Away for longer than this many events, a trace starts afresh instead of catching up. */
const CATCH_UP = 1000;

function updateTrace(sessionId: string, change: (trace: Trace) => Trace) {
  const current = state.traces[sessionId];
  // News that was on its way when the page left the session: nobody needs it.
  if (!current && !watched.has(sessionId)) return;
  set({ traces: { ...state.traces, [sessionId]: change(current ?? emptyTrace()) } });
}

function dropTrace(sessionId: string) {
  const { [sessionId]: _gone, ...traces } = state.traces;
  set({ traces });
}

/** Let go of the events before `seq`, which are far from what is on screen. */
export function forget(sessionId: string, seq: number) {
  // A page on its way joins on to the first event there is now.
  if (!state.traces[sessionId]?.loading) updateTrace(sessionId, (t) => dropBefore(t, seq));
}

/** Where the events of a session are. The long texts of steps are left out: `loadEvent` has them. */
const eventsUrl = (sessionId: string, query: string) => `/api/sessions/${sessionId}/events?brief=true&${query}`;

/** One event with all of its text. */
export async function loadEvent(sessionId: string, seq: number): Promise<TraceEvent> {
  const { events } = await api.get<{ events: TraceEvent[] }>(`/api/sessions/${sessionId}/events?after=${seq - 1}&limit=1`);
  if (events[0]?.seq !== seq) throw new ApiError(404, 'It is no longer there.');
  return events[0];
}

/** Fetch the events after `seq`: what a trace turned out to miss. */
async function loadAfter(sessionId: string, seq: number) {
  try {
    const page = await api.get<{ events: TraceEvent[]; session: Session }>(eventsUrl(sessionId, `after=${seq}&limit=2000`));
    updateTrace(sessionId, (t) => mergeEvents(t, page.events));
    if (page.session) upsertSession(page.session);
  } catch {
    /* the next push, poll or reconnect finds it missing again */
  }
}

async function loadLatest(sessionId: string, quiet = false) {
  if (!quiet) updateTrace(sessionId, (t) => ({ ...t, loading: true }));
  try {
    const last = state.traces[sessionId]?.events.at(-1)?.seq;
    // Catch up from where we are, or start with the newest page.
    const query = last ? `after=${last}&limit=2000` : `limit=${watched.get(sessionId)?.page ?? PAGE}`;
    const page = await api.get<{ events: TraceEvent[]; session: Session }>(eventsUrl(sessionId, query));
    updateTrace(sessionId, (t) => ({ ...mergeEvents(t, page.events), loading: false, complete: t.complete || (!last && (page.events.length === 0 || page.events[0]?.seq === 1)) }));
    // An answer computed before the latest push must not undo it.
    if (page.session) upsertSession(page.session);
    // Events pushed while this was on its way may have left a hole behind them.
    const gap = gapAfter(state.traces[sessionId] ?? emptyTrace());
    if (gap !== null) void loadAfter(sessionId, gap);
  } catch (error) {
    updateTrace(sessionId, (t) => ({ ...t, loading: false }));
    // A session deleted elsewhere is not an error worth a message.
    if (error instanceof ApiError && error.status === 404) removeSession(sessionId);
    else if (!quiet) notify('error', errorMessage(error));
  }
}

/** Load the page of events before the oldest one we have. False when that did not work. */
export async function loadOlder(sessionId: string): Promise<boolean> {
  const trace = state.traces[sessionId];
  if (!trace || trace.loading || trace.complete || trace.events.length === 0) return true;
  const first = trace.events[0]!.seq;
  updateTrace(sessionId, (t) => ({ ...t, loading: true }));
  try {
    const page = await api.get<{ events: TraceEvent[] }>(eventsUrl(sessionId, `before=${first}&limit=${PAGE}`));
    updateTrace(sessionId, (t) => {
      // The trace was let go of and loaded anew meanwhile: this page does not join on to it.
      if (t.events[0]?.seq !== first) return { ...t, loading: false };
      return { ...mergeEvents(t, page.events), loading: false, complete: page.events.length === 0 || page.events[0]?.seq === 1 };
    });
    return true;
  } catch (error) {
    updateTrace(sessionId, (t) => ({ ...t, loading: false }));
    notify('error', errorMessage(error));
    return false;
  }
}

// ---- desktop notifications ---------------------------------------------------------

export const notificationsEnabled = () => 'Notification' in window && Notification.permission === 'granted' && localStorage.getItem('shepherd.notify') === '1';

/** Ask for permission (must be called from a click) and remember the choice. */
export async function setNotifications(enabled: boolean): Promise<boolean> {
  if (!enabled || !('Notification' in window)) {
    localStorage.removeItem('shepherd.notify');
    return false;
  }
  const permission = Notification.permission === 'granted' ? 'granted' : await Notification.requestPermission();
  if (permission !== 'granted') return false;
  localStorage.setItem('shepherd.notify', '1');
  return true;
}

/** Tell the user, when they are looking elsewhere, that a session settled. */
function announce(before: Session | undefined, after: Session) {
  if (!before || before.state === after.state || !document.hidden || !notificationsEnabled()) return;
  const text: Partial<Record<Session['state'], string>> = {
    waiting: after.state_reason === 'question' ? 'has a question for you' : 'needs your approval',
    error: 'stopped with an error',
    idle: 'finished',
  };
  const what = text[after.state];
  // "Finished" is only news if it was working before.
  if (!what || (after.state === 'idle' && before.state !== 'running')) return;
  const notification = new Notification(after.title, { body: `${what[0]!.toUpperCase()}${what.slice(1)}. ${after.preview}`.trim(), tag: after.id, icon: '/favicon.svg' });
  notification.onclick = () => {
    window.focus();
    location.hash = `/s/${after.id}`;
    notification.close();
  };
}

// ---- live stream -----------------------------------------------------------------

/** The server sends something (at least a ping) every 15 s. */
const SILENCE_LIMIT = 40_000;
const POLL_EVERY = 4_000;

let source: EventSource | null = null;
/** Id of the open stream, needed to tell the server what to watch. */
let streamId = '';
let lastHeard = 0;
let reconnectDelay = 500;
let reconnectTimer: number | undefined;
let pollTimer: number | undefined;

function sendWatch(sessionId: string, on: boolean) {
  if (!streamId) return; // sent for every watched session once the stream is up
  api.post(`/api/live/${streamId}/watch`, { session_id: sessionId, on }).catch((error) => {
    // The server no longer knows this stream: start a new one.
    if (error instanceof ApiError && error.status === 404) reconnect();
  });
}

/**
 * Watch a session's trace for as long as the returned function is not
 * called. `tail`: only its last events are wanted, about so many.
 */
export function watch(sessionId: string, tail = 0): () => void {
  const known = watched.get(sessionId);
  if (known) known.count++;
  else {
    watched.set(sessionId, { count: 1, page: tail || PAGE, keep: tail });
    recent = recent.filter((id) => id !== sessionId);
    const last = state.traces[sessionId]?.events.at(-1)?.seq;
    if (last && (state.sessions[sessionId]?.last_seq ?? 0) > last + CATCH_UP) dropTrace(sessionId);
    sendWatch(sessionId, true);
    void loadLatest(sessionId);
  }
  return () => {
    const entry = watched.get(sessionId);
    if (!entry || --entry.count > 0) return;
    watched.delete(sessionId);
    sendWatch(sessionId, false);
    // What nobody looks at is not worth much memory: its end, for a moment.
    updateTrace(sessionId, (t) => keepLatest(t, PAGE));
    recent = [sessionId, ...recent];
    for (const id of recent.splice(RECENT)) dropTrace(id);
  };
}

function onMessage(raw: string) {
  let message: any;
  try {
    message = JSON.parse(raw);
  } catch {
    return;
  }
  if (LISTED.has(message.t)) news++;
  switch (message.t) {
    case 'hello':
      streamId = message.stream;
      reconnectDelay = 500;
      stopPolling();
      set({ connection: 'live' });
      for (const id of watched.keys()) sendWatch(id, true);
      // Anything that happened while we were away.
      void resync();
      break;
    case 'session': {
      announce(state.sessions[message.session.id], message.session);
      set({ sessions: { ...state.sessions, [message.session.id]: message.session } });
      // A summary follows the events it sums up. One that is ahead of a
      // trace on screen means those events were not pushed here: fetch them.
      const trace = watched.has(message.session.id) ? state.traces[message.session.id] : undefined;
      const last = trace?.events.at(-1)?.seq ?? 0;
      if (trace && !trace.loading && message.session.last_seq > last && (last > 0 || trace.complete)) void loadAfter(message.session.id, last);
      break;
    }
    case 'session_removed':
      removeSession(message.id);
      break;
    case 'events': {
      const trace = state.traces[message.session_id];
      const last = trace?.events.at(-1)?.seq ?? 0;
      const keep = watched.get(message.session_id)?.keep ?? 0;
      updateTrace(message.session_id, (t) => {
        const merged = mergeEvents(t, message.events);
        // Not at every event: rows would go one by one.
        return keep && merged.events.length > keep * 2 ? keepLatest(merged, keep) : merged;
      });
      // A gap means we missed a batch: fetch what lies between. (While the
      // first page is still loading, its arrival checks for holes.)
      if (trace && message.events[0]?.seq > last + 1 && (last > 0 || trace.complete)) void loadAfter(message.session_id, last);
      break;
    }
    case 'live':
      updateTrace(message.session_id, (t) => applyLive(t, message.kind, message.data));
      break;
    case 'worker':
      set({ workers: { ...state.workers, [message.worker.id]: message.worker } });
      break;
    case 'project':
      upsertProject(message.project);
      break;
    case 'project_removed':
      dropProject(message.id);
      break;
    case 'routine':
      upsertRoutine(message.routine);
      break;
    case 'routine_removed':
      dropRoutine(message.id);
      break;
    case 'forwards':
      set({ forwarding: { forwards: message.forwards ?? [], forwarders: message.forwarders ?? [] } });
      break;
    case 'vault':
      set({ vault: message.vault });
      break;
    case 'worker_removed': {
      const { [message.id as string]: _gone, ...workers } = state.workers;
      set({ workers });
      break;
    }
    case 'notice':
      if (message.level === 'voice') void refreshVoice();
      else notify(message.level === 'info' || message.level === 'warn' ? message.level : 'error', message.message);
      break;
    case 'storage':
      set({ storageError: message.error ?? null });
      break;
    case 'resync':
      void resync();
      break;
  }
}

function closeStream() {
  source?.close();
  source = null;
  streamId = '';
}

function connect() {
  if (source || state.auth !== 'signed-in' || state.signInEnded) return;
  clearTimeout(reconnectTimer);
  const stream = new EventSource('/api/live');
  source = stream;
  lastHeard = Date.now();
  stream.onmessage = (event) => {
    lastHeard = Date.now();
    onMessage(event.data);
  };
  stream.onerror = () => {
    if (source !== stream) return;
    // Reconnecting is ours to pace, not the browser's.
    closeStream();
    lost();
  };
}

/** The stream went away: keep the app working by polling, and try again. */
function lost() {
  if (state.auth !== 'signed-in' || state.signInEnded) return;
  set({ connection: 'polling' });
  startPolling();
  clearTimeout(reconnectTimer);
  reconnectTimer = window.setTimeout(connect, reconnectDelay);
  reconnectDelay = Math.min(reconnectDelay * 2, 10_000);
}

function reconnect() {
  closeStream();
  reconnectDelay = 500;
  connect();
}

function startPolling() {
  if (pollTimer !== undefined) return;
  pollTimer = window.setInterval(() => {
    if (document.visibilityState === 'visible') void resync(true);
  }, POLL_EVERY);
}

function stopPolling() {
  clearInterval(pollTimer);
  pollTimer = undefined;
}

// A stream can die without an error (a sleeping laptop, a silent proxy).
setInterval(() => {
  if (source && Date.now() - lastHeard > SILENCE_LIMIT) {
    closeStream();
    lost();
  }
}, 10_000);

/** Stream messages that change what a snapshot lists. */
const LISTED = new Set(['session', 'worker', 'worker_removed', 'project', 'project_removed', 'routine', 'routine_removed', 'forwards', 'vault']);
/** How often what a snapshot lists has changed: by those, and by settings this page stored (the stream does not tell of them). */
let news = 0;

async function resync(quiet = false) {
  try {
    // A snapshot that news arrived during may be older than that news (a
    // worker that went away while it travelled would be online again): take
    // another. Not for ever: on a busy server there is always news.
    let boot: Bootstrap;
    for (let attempt = 0; ; attempt++) {
      const before = news;
      boot = await api.get<Bootstrap>('/api/bootstrap');
      if (before === news || attempt === 3) break;
    }
    applyBootstrap(boot);
    await Promise.all([...watched.keys()].map((id) => loadLatest(id, quiet)));
  } catch {
    /* the next poll or reconnect retries */
  }
}

function applyBootstrap(boot: Bootstrap) {
  set({
    auth: 'signed-in',
    user: boot.user,
    version: boot.version,
    publicUrl: boot.public_url,
    localWorker: boot.local_worker,
    storageError: boot.storage_error ?? null,
    workers: Object.fromEntries(boot.workers.map((w) => [w.id, w])),
    projects: Object.fromEntries((boot.projects ?? []).map((p) => [p.id, p])),
    routines: Object.fromEntries((boot.routines ?? []).map((r) => [r.id, r])),
    forwarding: boot.forwarding ?? { forwards: [], forwarders: [] },
    vault: boot.vault ?? NO_VAULT,
    timezone: boot.timezone || 'UTC',
    sessions: Object.fromEntries(boot.sessions.map((s) => [s.id, s])),
    voice: boot.voice,
    defaults: boot.defaults ?? state.defaults,
  });
  // The list is complete, so a review of anything else has lost its session.
  pruneReviews((id) => id in state.sessions);
}

/** Apply defaults the server just stored, without waiting for the next reload. */
export function setDefaults(defaults: Defaults) {
  news++;
  set({
    defaults: {
      shepherd_agent: defaults.shepherd_agent,
      session_agent: defaults.session_agent,
      shepherd_model: defaults.shepherd_model,
      shepherd_effort: defaults.shepherd_effort,
      shepherd_context_tier: defaults.shepherd_context_tier,
      session_model: defaults.session_model,
      session_effort: defaults.session_effort,
      session_context_tier: defaults.session_context_tier,
    },
  });
}

export async function refreshVoice() {
  try {
    set({ voice: await api.get<VoiceStatus>('/api/voice/status') });
  } catch {
    /* not critical */
  }
}

// ---- sign-in lifecycle -------------------------------------------------------------
//
// A sign-in lasts a few hours (the server decides how many) and nothing
// extends it. When it runs out under someone who is working, the app does
// not go away: everything stays on screen, a small prompt asks for the
// passkey, and what they were doing carries on afterwards — including the
// request that ran into the end (see `send` in api.ts).
//
//   signed-in ──(runs out)──▶ signed-in + signInEnded ──(passkey)──▶ signed-in
//       │                              │
//       └──(signed out, here or from elsewhere)──▶ signed-out
//
// Running out is told apart from being signed out by the time: the page
// knows when its sign-in ends. A refusal before that means the sign-in was
// ended on purpose (signed out elsewhere, passkey removed), and then the
// app does go away.

interface AuthState {
  setup_needed: boolean;
  authenticated: boolean;
  origin: string;
  /** How long the sign-in still lasts. A duration: our clock need not be the server's. */
  expires_in_ms: number | null;
}

/** When the sign-in runs out, by this page's clock. */
let signInEnds = Infinity;
let signInTimer: number | undefined;
/** A refusal this close to the end is the end: the answer took time to get here. */
const END_SLACK = 30_000;
/** Timers do not go further than this (24.8 days). */
const LONGEST_TIMER = 2 ** 31 - 1;

/** Pending while the passkey is being asked for; see `SignInGate`. */
let back: { promise: Promise<void>; resolve: () => void; reject: (reason: Error) => void } | null = null;

/** Other tabs of this browser share the cookie, so a new sign-in in one is a new sign-in in all. */
const tabs = typeof BroadcastChannel === 'function' ? new BroadcastChannel('shepherd-sign-in') : null;

function signedInFor(ms: number | null) {
  clearTimeout(signInTimer);
  signInEnds = ms === null ? Infinity : Date.now() + ms;
  if (ms !== null) signInTimer = window.setTimeout(checkSignIn, Math.min(Math.max(ms, 0) + 1000, LONGEST_TIMER));
}

/** The timer, or a look at the clock after the machine slept through it. */
function checkSignIn() {
  if (state.auth !== 'signed-in' || state.signInEnded) return;
  if (Date.now() >= signInEnds) signInRanOut();
  else signedInFor(signInEnds - Date.now());
}

function stopLive() {
  closeStream();
  stopPolling();
  clearTimeout(reconnectTimer);
}

function signInRanOut(): Promise<void> {
  if (!back) {
    let resolve!: () => void, reject!: (reason: Error) => void;
    const promise = new Promise<void>((yes, no) => ((resolve = yes), (reject = no)));
    // Nobody may be waiting; that is not an error.
    promise.catch(() => {});
    back = { promise, resolve, reject };
    clearTimeout(signInTimer);
    stopLive();
    set({ signInEnded: true, connection: 'connecting' });
  }
  return back.promise;
}

setSignInGate({
  waiting: () => back?.promise ?? null,
  refused() {
    if (state.auth !== 'signed-in') return null;
    if (back || Date.now() >= signInEnds - END_SLACK) return signInRanOut();
    // Ended on purpose, from somewhere else.
    signedOut();
    return null;
  },
});

/** There is a sign-in again: let go of what waited, and catch up. */
function signedInAgain(auth: AuthState) {
  signedInFor(auth.expires_in_ms);
  const waited = back;
  back = null;
  set({ signInEnded: false });
  waited?.resolve();
  // The stream belonged to the sign-in that is gone; a new one catches up.
  reconnect();
}

/** Ask for the passkey and carry on. Throws what the prompt should show. */
export async function continueSignIn() {
  const opener = await signIn(vaultHere());
  const auth = await api.get<AuthState>('/api/auth/state');
  if (!auth.authenticated) throw new Error('Signing in did not work; please try again.');
  signedInAgain(auth);
  tabs?.postMessage('signed-in');
  await unlockAfterSignIn(opener);
}

/** Another tab may have signed in (again): see what that means here. */
async function lookAgain() {
  if (state.auth !== 'signed-in') return;
  const auth = await api.get<AuthState>('/api/auth/state').catch(() => null);
  if (!auth?.authenticated || state.auth !== 'signed-in') return;
  if (state.signInEnded) signedInAgain(auth);
  else signedInFor(auth.expires_in_ms);
}
if (tabs) tabs.onmessage = () => void lookAgain();

/** Find out who we are and, if signed in, load everything and go live. */
export async function start() {
  try {
    const auth = await api.get<AuthState>('/api/auth/state');
    set({ serverOrigin: auth.origin });
    if (!auth.authenticated) {
      set({ auth: auth.setup_needed ? 'setup' : 'signed-out' });
      return;
    }
    signedInFor(auth.expires_in_ms);
    applyBootstrap(await api.get<Bootstrap>('/api/bootstrap'));
    connect();
  } catch (error) {
    notify('error', errorMessage(error));
    window.setTimeout(start, 3000);
  }
}

/** The sign-in is gone for good: nothing of the account stays in the page. */
function signedOut() {
  stopLive();
  clearTimeout(signInTimer);
  signInEnds = Infinity;
  const waited = back;
  back = null;
  forgetTerminals();
  set({ auth: 'signed-out', signInEnded: false, sessions: {}, traces: {}, workers: {}, projects: {}, routines: {}, forwarding: { forwards: [], forwarders: [] }, vault: NO_VAULT, user: null });
  waited?.reject(new Error('signed out'));
}

export async function signOut() {
  await api.post('/api/auth/logout').catch(() => {});
  signedOut();
}

// Back from the background or from offline: reconnect promptly — or find
// that the sign-in ran out meanwhile, or that another tab renewed it.
const wake = () => {
  if (document.visibilityState !== 'visible' || state.auth !== 'signed-in') return;
  if (state.signInEnded) return void lookAgain();
  checkSignIn();
  if (!state.signInEnded && !source) {
    reconnectDelay = 500;
    connect();
  }
};
document.addEventListener('visibilitychange', wake);
window.addEventListener('online', wake);
