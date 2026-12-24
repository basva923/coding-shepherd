// The file open in the editor of a working copy, and its saving.
//
// What is typed is saved by itself: shortly after the last keystroke, and at
// once when the file, the view or the page is left. That can outlast the
// view, so the file lives here and not in the component: a save that ends
// after someone left (or left and came back) still arrives where it belongs.
//
// A save never overwrites what somebody else wrote: it names the version the
// edit was based on, and is refused when the file is another one by now.
// Nothing is saved by itself from then on, until the person chose.

import { useSyncExternalStore } from 'react';
import { ApiError, api, errorMessage } from './api';
import { formatBytes, pictureType } from './lib';
import type { FsEntry } from './types';
import { worktreeQuery } from './worktrees';

/** How long after the last keystroke a file is saved. */
const PAUSE = 1000;

/** Pictures larger than this are offered for download instead of shown. */
const MAX_IMAGE = 12 * 1024 * 1024;

/** The file open in the viewer. */
export type Doc =
  | { kind: 'loading'; path: string }
  | { kind: 'text'; path: string; text: string; saved: string; mtime: number }
  | { kind: 'image'; path: string; type: string; mtime: number }
  | { kind: 'closed'; path: string; reason: string };

export interface OpenState {
  doc: Doc | null;
  /** The file changed on disk since it was opened: the person has to choose. */
  conflict: boolean;
  /** Why the last save failed otherwise; empty when it did not. */
  problem: string;
}

const isDirty = (doc: Doc | null) => doc?.kind === 'text' && doc.text !== doc.saved;

export class OpenFile {
  private state: OpenState = { doc: null, conflict: false, problem: '' };
  private listeners = new Set<() => void>();
  private timer: ReturnType<typeof setTimeout> | undefined;
  private saving: Promise<void> | null = null;
  /** Counts what was opened, so that an answer about an earlier file is known as such. */
  private opening = 0;

  constructor(
    private sessionId: string,
    private worktree: string,
  ) {}

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  now = () => this.state;

  private set(change: Partial<OpenState>) {
    this.state = { ...this.state, ...change };
    this.listeners.forEach((listener) => listener());
  }

  /** The address of a file, or of what else there is to ask about one (`/text`, `/raw`). */
  url = (path: string, what = '') => `/api/sessions/${this.sessionId}/files${what}?path=${encodeURIComponent(path)}${worktreeQuery(this.worktree, '&')}`;

  get dirty() {
    return isDirty(this.state.doc);
  }

  /** Show a file, or nothing. What was not saved of the one before is gone: see `settle`. */
  private show(doc: Doc | null): number {
    clearTimeout(this.timer);
    const opening = ++this.opening;
    this.set({ doc, conflict: false, problem: '' });
    return opening;
  }

  close() {
    this.show(null);
  }

  async open(path: string, entry?: FsEntry) {
    const type = pictureType(path);
    if (type) {
      // The picture fetches itself; it is another one when the file changed.
      if (entry && entry.size > MAX_IMAGE) this.show({ kind: 'closed', path, reason: `This picture is too large to show here (${formatBytes(entry.size)}).` });
      else this.show({ kind: 'image', path, type, mtime: entry?.mtime ?? Date.now() });
      return;
    }
    const opening = this.show({ kind: 'loading', path });
    const doc = await this.fetch(path);
    if (this.opening === opening) this.set({ doc });
  }

  private async fetch(path: string): Promise<Doc> {
    try {
      const file = await api.get<{ text: string; mtime: number }>(this.url(path, '/text'));
      return { kind: 'text', path, text: file.text, saved: file.text, mtime: file.mtime };
    } catch (error) {
      const status = error instanceof ApiError ? error.status : 0;
      const reason = status === 413 ? 'This file is too large to open here.' : status === 415 ? 'This is a binary file.' : errorMessage(error);
      return { kind: 'closed', path, reason };
    }
  }

  /** Look whether the file is another one by now. Leaves the editor alone when it is not, and when something was typed. */
  async refresh() {
    const before = this.state.doc;
    if (before?.kind === 'image') return this.open(before.path);
    if (before?.kind !== 'text' || this.dirty || this.saving) return;
    const doc = await this.fetch(before.path);
    if (this.state.doc !== before) return;
    if (doc.kind !== 'text' || doc.mtime !== before.mtime) this.set({ doc });
  }

  edit(text: string) {
    const { doc } = this.state;
    if (doc?.kind !== 'text') return;
    this.set({ doc: { ...doc, text } });
    this.saveSoon();
  }

  /** Save after a pause in the typing. */
  saveSoon() {
    clearTimeout(this.timer);
    if (this.dirty && !this.state.conflict) this.timer = setTimeout(() => void this.save(), PAUSE);
  }

  /** Save now what is not saved, `overwrite` also over a version of somebody else. */
  async save(overwrite = false) {
    clearTimeout(this.timer);
    // One at a time: the next one builds on the version this one makes.
    while (this.saving) await this.saving;
    if (!this.dirty && !overwrite) return;
    this.saving = this.write(overwrite).finally(() => {
      this.saving = null;
    });
    await this.saving;
  }

  private async write(overwrite: boolean) {
    const { doc } = this.state;
    if (doc?.kind !== 'text') return;
    const opening = this.opening;
    let change: Partial<OpenState>;
    try {
      const written = await api.put<{ mtime: number }>(this.url(doc.path, '/text'), { text: doc.text, mtime: overwrite ? undefined : doc.mtime });
      // Whatever was typed meanwhile stays, and is saved by its own timer.
      const latest = this.state.doc;
      change = { conflict: false, problem: '', doc: latest?.kind === 'text' ? { ...latest, saved: doc.text, mtime: written.mtime } : latest };
    } catch (error) {
      change = error instanceof ApiError && error.status === 409 ? { conflict: true, problem: '' } : { problem: errorMessage(error) };
    }
    if (this.opening === opening) this.set(change);
  }

  /** Save what can be saved before the file is left. False when something is left unsaved. */
  async settle(): Promise<boolean> {
    // More may be typed while a save is under way.
    while (this.dirty && !this.state.conflict) {
      await this.save();
      if (this.state.problem) break;
    }
    return !this.dirty;
  }

  /** Delete the file from disk, once nothing is being written to it any more. */
  async remove() {
    const { doc } = this.state;
    if (!doc) return;
    clearTimeout(this.timer);
    while (this.saving) await this.saving;
    await api.delete(this.url(doc.path));
    if (this.state.doc?.path === doc.path) this.close();
  }
}

const files = new Map<string, OpenFile>();

/** The open file of a session's working copy, or of another worktree; remembered while the app is open. */
export function openFileOf(sessionId: string, worktree: string): OpenFile {
  const key = `${sessionId}\n${worktree}`;
  let file = files.get(key);
  if (!file) {
    file = new OpenFile(sessionId, worktree);
    files.set(key, file);
  }
  return file;
}

export const useOpenFile = (file: OpenFile) => useSyncExternalStore(file.subscribe, file.now);

// The page is put away or closed: do not wait for the pause. A page that is
// closed may take the request with it, so the browser asks first.
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') for (const file of files.values()) void file.settle();
});
window.addEventListener('beforeunload', (event) => {
  for (const file of files.values()) {
    if (!file.dirty) continue;
    event.preventDefault();
    void file.settle();
  }
});
