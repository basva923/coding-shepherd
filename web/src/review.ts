// A code review in the making: comments on lines of a session's files,
// collected while reading the diff or the files, and sent to the agent as
// one message.
//
// The comments are kept per session in this browser until the review is
// sent: a review can take a while, be written across the Changes and Files
// views — in more than one tab — and must not be lost with the tab. What
// belongs to a session that no longer exists is thrown away.

import { useSyncExternalStore } from 'react';
import { movedPath } from './paths';

export interface ReviewComment {
  id: string;
  /** The worktree the file is in (its folder), when it is not the session's own. */
  worktree?: string;
  /** The commit whose changes were looked at (its id): the line is where it is in that commit. */
  commit?: string;
  path: string;
  /** 1-based; with `endLine` a range. */
  line: number;
  endLine?: number;
  /** `old` for a line the change removed, which only exists before it. */
  side: 'new' | 'old';
  /** The text of the line(s) commented on. */
  quote: string;
  text: string;
}

const PREFIX = 'shepherd.review.';
const key = (sessionId: string) => PREFIX + sessionId;
const cache = new Map<string, ReviewComment[]>();
const listeners = new Set<() => void>();
const EMPTY: ReviewComment[] = [];
const changed = () => listeners.forEach((listener) => listener());

/** What was stored, trusted no further than its shape. */
function parse(stored: string | null): ReviewComment[] {
  try {
    const list: unknown = JSON.parse(stored ?? '[]');
    if (!Array.isArray(list)) return [];
    return list.filter(
      (c): c is ReviewComment =>
        !!c && typeof c.id === 'string' && (c.worktree === undefined || typeof c.worktree === 'string') && (c.commit === undefined || typeof c.commit === 'string') && typeof c.path === 'string' && Number.isInteger(c.line) && (c.side === 'new' || c.side === 'old') && typeof c.quote === 'string' && typeof c.text === 'string',
    );
  } catch {
    return [];
  }
}

function read(sessionId: string): ReviewComment[] {
  let list = cache.get(sessionId);
  if (!list) {
    try {
      list = parse(localStorage.getItem(key(sessionId)));
    } catch {
      list = [];
    }
    cache.set(sessionId, list.length ? list : EMPTY);
  }
  return cache.get(sessionId)!;
}

function write(sessionId: string, list: ReviewComment[]) {
  cache.set(sessionId, list.length ? list : EMPTY);
  try {
    if (list.length) localStorage.setItem(key(sessionId), JSON.stringify(list));
    else localStorage.removeItem(key(sessionId));
  } catch {
    /* storage full or unavailable: the review still lives in memory */
  }
  changed();
}

// Another tab of this browser changed a review: show what it wrote.
window.addEventListener('storage', (event) => {
  if (event.key !== null && !event.key.startsWith(PREFIX)) return;
  if (event.key === null) cache.clear();
  else cache.delete(event.key.slice(PREFIX.length));
  changed();
});

/** Drop the reviews of sessions that are gone; `exists` knows every session there is. */
export function pruneReviews(exists: (sessionId: string) => boolean) {
  try {
    const stale: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const name = localStorage.key(i);
      if (name?.startsWith(PREFIX) && !exists(name.slice(PREFIX.length))) stale.push(name);
    }
    for (const name of stale) {
      localStorage.removeItem(name);
      cache.delete(name.slice(PREFIX.length));
    }
    if (stale.length) changed();
  } catch {
    /* storage unavailable */
  }
}

export function useReview(sessionId: string): ReviewComment[] {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => read(sessionId),
  );
}

/** Add a comment, or change the one with the same id. An empty text removes it. */
export function saveComment(sessionId: string, comment: Omit<ReviewComment, 'id'> & { id?: string }) {
  const list = read(sessionId);
  const text = comment.text.trim();
  const id = comment.id ?? `c${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
  const without = list.filter((c) => c.id !== id);
  if (!text) return write(sessionId, without);
  const next = [...without, { ...comment, id, text }];
  // In reading order: the session's own files first, then by file and by line.
  next.sort((a, b) => (a.worktree ?? '').localeCompare(b.worktree ?? '') || a.path.localeCompare(b.path) || a.line - b.line || a.id.localeCompare(b.id));
  write(sessionId, next);
}

export function removeComment(sessionId: string, id: string) {
  write(
    sessionId,
    read(sessionId).filter((c) => c.id !== id),
  );
}

/** A file or folder got another path: the comments on what it holds go along. Those on a commit are about how it was. */
export function moveComments(sessionId: string, worktree: string, from: string, to: string) {
  const list = read(sessionId);
  const moved = list.map((c) => {
    const path = (c.worktree ?? '') === worktree && !c.commit && c.side === 'new' ? movedPath(c.path, from, to) : c.path;
    return path === c.path ? c : { ...c, path };
  });
  if (moved.some((c, index) => c !== list[index])) write(sessionId, moved);
}

export function clearReview(sessionId: string) {
  write(sessionId, []);
}

/** `src/app.py:12`, `src/app.py:12-18`. */
export function reference(comment: Pick<ReviewComment, 'path' | 'line' | 'endLine'>): string {
  return `${comment.path}:${comment.line}${comment.endLine && comment.endLine !== comment.line ? `-${comment.endLine}` : ''}`;
}

/** The comments on the files of one worktree ('' for the session's own): as they are now, or as they are in a commit. */
export const commentsIn = (comments: ReviewComment[], worktree: string, commit = '') => comments.filter((c) => (c.worktree ?? '') === worktree && (c.commit ?? '') === commit);

const OLD_NOTE = ' (before the change)';
const COMMIT_NOTE = / \((in|before) commit [0-9a-f]{7,64}\)$/;
const WORKTREE_NOTE = /^In the worktree (.+):$/;
/** The first line of every review message; the trace recognises reviews by it. */
export const REVIEW_HEADING = 'Code review';

/** What follows a file and line when that is not where the line is now. */
function when({ side, commit }: ReviewComment): string {
  if (commit) return ` (${side === 'old' ? 'before' : 'in'} commit ${commit.slice(0, 12)})`;
  return side === 'old' ? OLD_NOTE : '';
}

/**
 * The review as one message for the agent: every comment with the file and
 * line it is about and the line itself, so it can be found without guessing.
 * Comments on another worktree than the session's own come after a line
 * that names it.
 */
export function reviewMessage(comments: ReviewComment[], summary: string): string {
  const parts = [`${REVIEW_HEADING} — ${comments.length} comment${comments.length === 1 ? '' : 's'}`];
  if (summary.trim()) parts.push(summary.trim());
  let worktree = '';
  for (const comment of [...comments.filter((c) => !c.worktree), ...comments.filter((c) => c.worktree)]) {
    if ((comment.worktree ?? '') !== worktree) {
      worktree = comment.worktree ?? '';
      parts.push(`In the worktree ${worktree}:`);
    }
    // The line itself, so the place can be found even after the file moved on.
    const quote = comment.quote
      .split('\n')
      .slice(0, 6)
      .filter((line) => line.trim())
      .map((line) => `> ${line}`);
    parts.push([`${reference(comment)}${when(comment)}`, ...quote, comment.text].join('\n'));
  }
  return parts.join('\n\n');
}

/** The worktree a line of a review message says the comments after it are about, if it is such a line. */
export function parseWorktreeNote(line: string): string | null {
  return WORKTREE_NOTE.exec(line)?.[1] ?? null;
}

/** A line of a review message that names a file and line, if it is one. */
export function parseReference(line: string): { path: string; line: number; old: boolean } | null {
  const commit = COMMIT_NOTE.exec(line);
  const old = commit ? commit[1] === 'before' : line.endsWith(OLD_NOTE);
  const note = commit ? commit[0].length : old ? OLD_NOTE.length : 0;
  const found = /^(.+?):(\d+)(?:-\d+)?$/.exec(line.slice(0, line.length - note));
  if (!found || /\s$/.test(found[1]!)) return null;
  return { path: found[1]!, line: Number(found[2]), old };
}
