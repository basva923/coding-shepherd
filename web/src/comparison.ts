// What the changes of a session are looked at as: all of them since some
// point, or those of one commit. Kept per session for as long as the page
// lasts, so that going to the conversation and back shows the same.

import { useSyncExternalStore } from 'react';
import type { DiffMode } from './types';

export interface Comparison {
  mode: DiffMode;
  /** The commit looked at (its full id); empty for all changes. */
  commit: string;
  /** The worktree that commit was chosen in: in another one it means nothing. */
  worktree: string;
}

const FIRST: Comparison = { mode: 'session', commit: '', worktree: '' };
const chosen = new Map<string, Comparison>();
const listeners = new Set<() => void>();

function set(sessionId: string, comparison: Comparison) {
  chosen.set(sessionId, comparison);
  listeners.forEach((listener) => listener());
}

/** Compare with another point: all changes since then. */
export const chooseMode = (sessionId: string, mode: DiffMode) => set(sessionId, { ...FIRST, mode });

/** Look at one commit of a worktree ('' for the session's own), or with an empty id at all changes again. */
export function chooseCommit(sessionId: string, commit: string, worktree: string) {
  const { mode } = chosen.get(sessionId) ?? FIRST;
  // There are no commits in what is not committed.
  set(sessionId, { mode: mode === 'worktree' ? 'session' : mode, commit, worktree });
}

export function useComparison(sessionId: string): Comparison {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => chosen.get(sessionId) ?? FIRST,
  );
}

/** A commit id short enough to read. */
export const shortId = (commit: string) => commit.slice(0, 8);
