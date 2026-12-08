// The worktrees of the repository a session works in, and the one whose
// files and changes are looked at.
//
// A session works in one folder, but its repository may be checked out in
// more: the worktrees other sessions got, and those an agent made for
// itself. The Changes and Files views show one of them — the session's own
// until another is chosen — and they show the same one, so that a file
// opened from its changes is that file. The choice lasts as long as the page.

import { useEffect, useSyncExternalStore } from 'react';
import { api } from './api';
import type { Worktree } from './types';

interface Known {
  /** As the worker listed them last, the session's own first. */
  list: Worktree[];
  /** The folder of the worktree looked at; empty for the session's own. */
  chosen: string;
}

const NONE: Known = { list: [], chosen: '' };
const known = new Map<string, Known>();
const listeners = new Set<() => void>();

function set(sessionId: string, change: Partial<Known>) {
  const now = known.get(sessionId) ?? NONE;
  known.set(sessionId, { ...now, ...change });
  listeners.forEach((listener) => listener());
}

/** Look at another worktree of the session's repository (by its folder), or with '' at the session's own again. */
export function chooseWorktree(sessionId: string, path: string) {
  if ((known.get(sessionId) ?? NONE).chosen !== path) set(sessionId, { chosen: path });
}

async function load(sessionId: string) {
  let list: Worktree[];
  try {
    list = (await api.get<{ worktrees: Worktree[] }>(`/api/sessions/${sessionId}/worktrees`)).worktrees;
  } catch {
    // An offline worker: what was listed before still stands.
    return;
  }
  const { chosen } = known.get(sessionId) ?? NONE;
  // A worktree that is gone is not looked at any longer.
  set(sessionId, { list, chosen: list.some((tree) => !tree.current && tree.path === chosen) ? chosen : '' });
}

/**
 * The worktrees of a session's repository and the one that is looked at.
 * They are listed anew whenever `when` changes: an agent may have made one.
 */
export function useWorktrees(sessionId: string, when: unknown): Known {
  useEffect(() => {
    void load(sessionId);
  }, [sessionId, when]);
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => known.get(sessionId) ?? NONE,
  );
}

/** What a request about files or changes says to be about another worktree than the session's own. */
export const worktreeQuery = (worktree: string, lead: '?' | '&') => (worktree ? `${lead}worktree=${encodeURIComponent(worktree)}` : '');

const folderName = (path: string) => path.replace(/\/+$/, '').split('/').pop() || path;

/** What a worktree is called: its branch, or its folder and commit when it is on none. */
export const worktreeName = (tree: Worktree) => tree.branch || `${folderName(tree.path)} @ ${tree.head}`;

/** A short name for a worktree of which only the folder is known. */
export const worktreeFolder = folderName;
