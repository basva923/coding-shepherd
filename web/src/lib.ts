// Formatting helpers and the hash router.

import { type RefObject, useEffect, useState, useSyncExternalStore } from 'react';
import type { ContextTier, Session, SessionState } from './types';

export function compact(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
  return `${(n / 1_000_000).toFixed(n < 10_000_000 ? 2 : 1)}M`;
}

/** A context window in a picker: its size where the agent says, otherwise its name. */
export function tierLabel(tier: ContextTier): string {
  if (tier.context) {
    const size = tier.context >= 1_000_000 ? `${+(tier.context / 1_000_000).toFixed(2)}M` : `${Math.round(tier.context / 1000)}k`;
    return `${size} tokens`;
  }
  return ({ default: 'Standard', long_context: 'Long context' } as Record<string, string>)[tier.id] ?? tier.id;
}

/** What an agent (a worker's backend) is called. */
export function agentLabel(name: string): string {
  return ({ copilot: 'GitHub Copilot', claude: 'Claude Code', mock: 'Test agent' } as Record<string, string>)[name] ?? name;
}

/** The agents Coding Shepherd knows, whether or not a worker offers them now. */
export const KNOWN_AGENTS = ['copilot', 'claude'];

/** Of a worker's agents, the one a new session gets when none is chosen:
 *  the preferred one when it is ready, else GitHub Copilot, Claude Code, any. */
export function defaultAgent<T extends { name: string; ready: boolean }>(agents: T[], preferred: string): T | undefined {
  const rank = (a: T) => (a.ready ? 0 : 10) + (a.name === preferred ? 0 : a.name === 'copilot' ? 1 : a.name === 'claude' ? 2 : 3);
  return [...agents].sort((a, b) => rank(a) - rank(b))[0];
}

/** Cost of a session as the backend reports it. */
export function costLabel(session: Session): string {
  const usd = session.cost_usd ?? 0;
  if (usd > 0) return usd < 0.01 ? '< $0.01' : `$${usd < 10 ? usd.toFixed(2) : usd.toFixed(1)}`;
  if (session.credits_nano > 0) {
    const credits = session.credits_nano / 1e9;
    return `${credits < 10 ? credits.toFixed(2) : credits.toFixed(1)} credits`;
  }
  if (session.cost > 0) return `${session.cost} req`;
  return '';
}

export function timeAgo(ts: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ts) / 1000));
  if (s < 45) return 'now';
  if (s < 3600) return `${Math.round(s / 60)}m`;
  if (s < 86400) return `${Math.round(s / 3600)}h`;
  if (s < 86400 * 14) return `${Math.round(s / 86400)}d`;
  return dayOfYear.format(ts);
}

// Made once: a formatter costs more than what it formats, and a trace has hundreds of times.
const timeOfDay = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });
const dayOfYear = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

/** The time of day; with the date too when it was not today (imported conversations can be old). */
export function clock(ts: number): string {
  const when = new Date(ts);
  const time = timeOfDay.format(when);
  if (when.toDateString() === new Date().toDateString()) return time;
  return `${dayOfYear.format(when)} ${time}`;
}

export function shortPath(path: string, home = ''): string {
  const p = home && path.startsWith(home) ? `~${path.slice(home.length)}` : path;
  const parts = p.split('/').filter(Boolean);
  return parts.length <= 3 ? p : `…/${parts.slice(-2).join('/')}`;
}

export const stateLabel: Record<SessionState, string> = {
  starting: 'Starting',
  running: 'Working',
  waiting: 'Needs you',
  idle: 'Idle',
  error: 'Error',
  closed: 'Closed',
};

export const isActive = (state: SessionState) => state === 'starting' || state === 'running' || state === 'waiting';

/** How long something takes, as short as it can be said. */
export function duration(ms: number): string {
  const seconds = Math.max(0, ms) / 1000;
  if (seconds < 10) return `${seconds.toFixed(1)}s`;
  if (seconds < 60) return `${Math.floor(seconds)}s`;
  return `${Math.floor(seconds / 60)}m ${Math.floor(seconds % 60)}s`;
}

/** Re-render periodically so relative times stay fresh. */
export function useNow(intervalMs = 30_000): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs]);
  return now;
}

// ---- hash router -------------------------------------------------------------------

/** What a session's main area shows. */
/** Whether a browser sees distance inside something that scrolls, not only to the window. */
const knowsDistance = 'scrollMargin' in IntersectionObserver.prototype;

/**
 * Whether an element is on screen or close to it: from `near` pixels away
 * until it is `far` away again, so that what is expensive is there when it is
 * looked at and gone when it is not. With `keep` it stays, wherever it is.
 */
export function useNear(ref: RefObject<Element | null>, near: number, far: number, keep = false): boolean {
  const [is, setIs] = useState(false);
  useEffect(() => {
    // Without distance, "far" would be "just off screen": then it stays.
    if (!ref.current || (is && (keep || !knowsDistance))) return;
    const margin = `${is ? far : near}px`;
    const observer = new IntersectionObserver((entries) => setIs(entries.at(-1)!.isIntersecting), { rootMargin: margin, scrollMargin: margin } as IntersectionObserverInit);
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [ref, near, far, keep, is]);
  return is;
}

export type SessionView = 'chat' | 'files' | 'changes' | 'terminal';

/** A place in a file: what a link from a review comment points at. */
export interface FileTarget {
  path: string;
  line?: number;
}

export type Route =
  | { page: 'home' }
  | { page: 'session'; id: string; view: SessionView; file?: FileTarget }
  | { page: 'board' }
  | { page: 'projects' }
  | { page: 'routines' }
  | { page: 'workers' }
  | { page: 'skills'; name?: string }
  | { page: 'settings'; section?: 'spending' | 'secrets' };

const decode = (part: string) => {
  try {
    return decodeURIComponent(part);
  } catch {
    return part;
  }
};

export function parseRoute(hash: string): Route {
  const [, page, id, view, file, line] = hash.replace(/^#/, '').split('/');
  if (page === 's' && id) {
    const route: Route = { page: 'session', id, view: view === 'files' || view === 'changes' || view === 'terminal' ? view : 'chat' };
    // `#/s/<id>/files/<path>/<line>` opens a file, at a line.
    if (route.view === 'files' && file) route.file = { path: decode(file), line: Number(line) > 0 ? Number(line) : undefined };
    return route;
  }
  if (page === 'board') return { page: 'board' };
  if (page === 'projects') return { page: 'projects' };
  if (page === 'routines') return { page: 'routines' };
  if (page === 'workers') return { page: 'workers' };
  if (page === 'skills') return { page: 'skills', name: id ? decode(id) : undefined };
  if (page === 'settings') return { page: 'settings', section: id === 'spending' || id === 'secrets' ? id : undefined };
  return { page: 'home' };
}

const subscribeHash = (listener: () => void) => {
  window.addEventListener('hashchange', listener);
  return () => window.removeEventListener('hashchange', listener);
};

export function useRoute(): Route {
  const hash = useSyncExternalStore(subscribeHash, () => location.hash);
  return parseRoute(hash);
}

export function navigate(path: string) {
  location.hash = path;
}

export const sessionPath = (id: string, view: SessionView = 'chat') => (view === 'chat' ? `/s/${id}` : `/s/${id}/${view}`);

// Walking through the sessions with the keyboard looks at them; it must not
// land in the message box of each, where the next key would be typed.
let glanced = '';
/** Open a session without giving its message box the focus. */
export function glance(id: string) {
  glanced = id;
  navigate(sessionPath(id));
}
/** Whether `id` was opened by `glance`; asked once, by the message box. */
export function wasGlanced(id: string): boolean {
  const yes = glanced === id;
  glanced = '';
  return yes;
}

/** The address of a file (and line) in a session's Files view. */
export const filePath = (id: string, path: string, line?: number) => `/s/${id}/files/${encodeURIComponent(path)}${line ? `/${line}` : ''}`;

export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
/** The name of the "command" modifier on this machine. */
export const modKey = isMac ? '⌘' : 'Ctrl';

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** The files that are shown as pictures, by what their name ends in. */
const PICTURE_TYPES: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  avif: 'image/avif',
  bmp: 'image/bmp',
  ico: 'image/x-icon',
  svg: 'image/svg+xml',
};

/** The type a file is drawn as when it is a picture, going by its name. */
export function pictureType(path: string): string | undefined {
  const name = path.slice(path.lastIndexOf('/') + 1);
  return name.includes('.') ? PICTURE_TYPES[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] : undefined;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} kB`;
  return `${(bytes / 1024 / 1024).toFixed(bytes < 10 * 1024 * 1024 ? 1 : 0)} MB`;
}

/** What is not one cell wide: tabs and wide characters. */
const UNEVEN = /[\t\u1100-\uffff]/;

/** Width of a line in character cells (tabs and wide characters count for more). */
export function cells(line: string): number {
  // Nearly every line; a file has them by the thousand, for every key that is typed.
  if (!UNEVEN.test(line)) return line.length;
  let width = 0;
  for (let i = 0; i < line.length; i++) {
    const code = line.charCodeAt(i);
    width += code === 9 ? 4 : code >= 0x1100 ? 2 : 1;
  }
  return width;
}

// ---- preferences (this browser only) ---------------------------------------------------

export interface Prefs {
  theme: 'system' | 'light' | 'dark';
  /** Enter sends and Shift+Enter breaks the line; off swaps them (Ctrl+Enter sends). */
  enterSends: boolean;
  /** The navigation drawer is reduced to a rail. */
  navCollapsed: boolean;
  /** The session panel is reduced to a rail. */
  panelCollapsed: boolean;
  /** The project whose sessions the navigation and the board show; '' = all of them. */
  project: string;
  /** The changed files are listed as a tree of folders. */
  diffTree: boolean;
  /** Diffs show old and new side by side. */
  diffSplit: boolean;
  /** Long lines are wrapped, in diffs and in files. */
  wrapLines: boolean;
}

const PREFS_KEY = 'shepherd.prefs';
const defaults: Prefs = { theme: 'system', enterSends: true, navCollapsed: false, panelCollapsed: window.innerWidth < 1280, project: '', diffTree: false, diffSplit: false, wrapLines: false };

function readPrefs(): Prefs {
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem(PREFS_KEY) ?? '{}') };
  } catch {
    return defaults;
  }
}

let prefs = readPrefs();
const prefListeners = new Set<() => void>();

export function setPrefs(patch: Partial<Prefs>) {
  prefs = { ...prefs, ...patch };
  localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  applyTheme();
  prefListeners.forEach((listener) => listener());
}

export function usePrefs(): Prefs {
  return useSyncExternalStore(
    (listener) => {
      prefListeners.add(listener);
      return () => prefListeners.delete(listener);
    },
    () => prefs,
  );
}

/** The stylesheet follows the system unless a theme is forced on <html>. */
export function applyTheme() {
  if (prefs.theme === 'system') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = prefs.theme;
}

/** True when the page is dark: forced, or following a dark system. */
export function useDarkTheme(): boolean {
  const { theme } = usePrefs();
  const query = '(prefers-color-scheme: dark)';
  const system = useSyncExternalStore(
    (listener) => {
      const media = window.matchMedia(query);
      media.addEventListener('change', listener);
      return () => media.removeEventListener('change', listener);
    },
    () => window.matchMedia(query).matches,
  );
  return theme === 'dark' || (theme === 'system' && system);
}

/** True below the width where the side panels become overlays. */
export function useNarrow(): boolean {
  const query = '(max-width: 900px)';
  return useSyncExternalStore(
    (listener) => {
      const media = window.matchMedia(query);
      media.addEventListener('change', listener);
      return () => media.removeEventListener('change', listener);
    },
    () => window.matchMedia(query).matches,
  );
}
