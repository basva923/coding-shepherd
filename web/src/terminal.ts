// The page's end of a terminal (see `crates/server/src/terminal.rs`): what
// is printed comes in as one long answer, what is typed goes out as requests.
//
// A link is kept per session, outside the view: going to the conversation
// and back shows the terminal as it was. It is only connected while it is
// shown — a browser has few connections to one server — and goes on at the
// byte where it stopped.
//
// Two things are never done here. What was typed is not sent again after a
// failure: it may have arrived, and a command must not run twice. And
// nothing opens a terminal but `open`, which a button calls.

import { useSyncExternalStore } from 'react';
import { api, ApiError, errorMessage } from './api';
import { Screen } from './screen';

export interface LinkState {
  phase: 'looking' | 'none' | 'opening' | 'live' | 'ended';
  /** Whether what is printed comes in. */
  connected: boolean;
  /** Why it ended, or why it did not open. */
  reason: string;
  /** What went wrong with what was typed. */
  problem: string;
}

interface Found {
  terminal: { id: string; ended: string | null } | null;
}

/** Characters in one request; in UTF-8 that stays under what the server takes. */
const AT_ONCE = 16_000;
/** What may wait to be sent. A longer paste belongs in a file. */
export const MAX_WAITING = 256_000;
/** The server says something every 15 seconds. */
const SILENCE = 40_000;

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

export class Link {
  state: LinkState = { phase: 'looking', connected: false, reason: '', problem: '' };
  screen: Screen;
  /** Called when there is something else to draw. */
  onDraw: () => void = () => {};

  private id = '';
  /** Bytes read so far; -1 before the first. */
  private at = -1;
  /** What was printed before this page was there does not get an answer again. */
  private replayed = 0;
  private decoder = new TextDecoder();
  private listeners = new Set<() => void>();
  private shown = 0;
  private stream: AbortController | null = null;
  private following = false;
  private typed = '';
  private sending = false;
  private size = { cols: 80, rows: 24 };
  private told = '';

  constructor(private sessionId: string) {
    this.screen = new Screen(80, 24, (text) => {
      // One page answers: the one that is looked at.
      if (this.at >= this.replayed && document.visibilityState === 'visible') this.type(text);
    });
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  };
  now = () => this.state;

  private set(change: Partial<LinkState>) {
    this.state = { ...this.state, ...change };
    this.listeners.forEach((listener) => listener());
  }

  private get url() {
    return `/api/terminals/${this.id}`;
  }

  /** The view is there: follow what is printed until the returned function is called. */
  show(): () => void {
    this.shown++;
    if (this.state.phase === 'live') void this.follow();
    else if (this.state.phase !== 'opening') void this.look();
    return () => {
      this.shown--;
      if (!this.shown) this.stream?.abort();
    };
  }

  /** Ask whether there is one, and how it is. Answers false when nobody could say. */
  private async look(): Promise<boolean> {
    try {
      const { terminal } = await api.get<Found>(`/api/sessions/${this.sessionId}/terminal`);
      if (this.state.phase === 'opening') return true;
      if (terminal && terminal.ended === null) this.live(terminal.id);
      else if (this.id) this.over(terminal?.id === this.id ? terminal.ended! : 'it is not there any more');
      else this.set({ phase: 'none' });
      return true;
    } catch (error) {
      // It belonged to the sign-in, and ended with it.
      if (error instanceof ApiError && error.status === 401 && this.id) this.over('the sign-in it was opened with ended');
      else if (!this.id) this.set({ phase: 'none' });
      else return false;
      return true;
    }
  }

  async open() {
    if (this.state.phase === 'opening' || this.state.phase === 'live') return;
    this.set({ phase: 'opening', reason: '', problem: '' });
    try {
      const { terminal } = await api.post<Found>(`/api/sessions/${this.sessionId}/terminal`, this.size);
      this.set({ phase: 'none' });
      this.live(terminal!.id);
    } catch (error) {
      this.id = '';
      this.set({ phase: 'none', reason: errorMessage(error) });
    }
  }

  async close() {
    await api.delete(this.url);
    this.over('closed');
  }

  private live(id: string) {
    if (id !== this.id) {
      this.id = id;
      this.at = -1;
      this.told = '';
      this.typed = '';
      this.screen.reset();
      this.onDraw();
    }
    if (this.state.phase !== 'live') this.set({ phase: 'live', reason: '', problem: '' });
    void this.follow();
  }

  private over(reason: string) {
    this.typed = '';
    this.set({ phase: 'ended', connected: false, reason });
    this.stream?.abort();
  }

  /** Read what is printed for as long as it is shown, over as many connections as it takes. */
  private async follow() {
    if (this.following) return;
    this.following = true;
    for (let failed = 0; this.shown && this.state.phase === 'live'; failed++) {
      if (failed) await wait(Math.min(10_000, 250 * 2 ** failed));
      if (!this.shown || this.state.phase !== 'live') break;
      const stream = new AbortController();
      this.stream = stream;
      try {
        if (await this.read(stream)) failed = 0;
      } catch {
        // Whatever it was: ask what became of the terminal, or try again.
      }
      this.stream = null;
      if (this.state.phase !== 'live') break;
      this.set({ connected: false });
      if (this.shown) await this.look();
    }
    this.following = false;
  }

  /** One connection. Answers whether anything came. */
  private async read(stream: AbortController): Promise<boolean> {
    let silence = setTimeout(() => stream.abort(), SILENCE);
    let came = false;
    try {
      const response = await api.stream(`${this.url}/output${this.at < 0 ? '' : `?from=${this.at}`}`, stream.signal);
      const from = Number(response.headers.get('x-terminal-from'));
      if (from !== this.at) {
        // The first time, or what was missed is not kept any more.
        this.at = from;
        this.replayed = Number(response.headers.get('x-terminal-end'));
        this.decoder = new TextDecoder();
        this.screen.reset();
      }
      this.set({ connected: true });
      this.tellSize();
      const reader = response.body!.getReader();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) return came;
        came = true;
        clearTimeout(silence);
        silence = setTimeout(() => stream.abort(), SILENCE);
        // A NUL only says that the connection lives.
        const bytes = value.includes(0) ? value.filter((byte) => byte !== 0) : value;
        // Up to where it was when this page came, and what is new.
        const old = Math.min(bytes.length, Math.max(0, this.replayed - this.at));
        for (const part of [bytes.subarray(0, old), bytes.subarray(old)]) {
          if (!part.length) continue;
          this.screen.write(this.decoder.decode(part, { stream: true }));
          this.at += part.length;
        }
        if (bytes.length) this.onDraw();
      }
    } finally {
      clearTimeout(silence);
      stream.abort();
    }
  }

  /** Type into the terminal. Answers false when it is too much at once. */
  type(text: string): boolean {
    if (this.state.phase !== 'live') return true;
    if (this.typed.length + text.length > MAX_WAITING) return false;
    this.typed += text;
    void this.send();
    return true;
  }

  /** One request at a time, so that it arrives in the order it was typed. */
  private async send() {
    if (this.sending) return;
    this.sending = true;
    while (this.typed && this.state.phase === 'live') {
      let end = Math.min(this.typed.length, AT_ONCE);
      // Not in the middle of a character.
      if (/[\ud800-\udbff]/.test(this.typed[end - 1]!) && end < this.typed.length) end--;
      const data = this.typed.slice(0, end);
      this.typed = this.typed.slice(end);
      try {
        await api.post(`${this.url}/input`, { data });
        if (this.state.problem) this.set({ problem: '' });
      } catch (error) {
        this.typed = '';
        if (error instanceof ApiError && error.status === 404) await this.look();
        else this.set({ problem: `What you typed last may not have arrived: ${errorMessage(error)}` });
      }
    }
    this.sending = false;
  }

  resize(cols: number, rows: number) {
    this.size = { cols, rows };
    this.screen.resize(cols, rows);
    this.onDraw();
    this.tellSize();
  }

  private tellSize() {
    const { cols, rows } = this.size;
    const size = `${this.id} ${cols} ${rows}`;
    if (!this.state.connected || this.told === size) return;
    this.told = size;
    void api.post(`${this.url}/size`, this.size).catch(() => (this.told = ''));
  }
}

const links = new Map<string, Link>();
export function linkOf(sessionId: string): Link {
  let link = links.get(sessionId);
  if (!link) links.set(sessionId, (link = new Link(sessionId)));
  return link;
}

/** Signed out: nothing of what was on the screens stays in the page. */
export function forgetTerminals() {
  links.clear();
}

export const useLink = (link: Link) => useSyncExternalStore(link.subscribe, link.now);
