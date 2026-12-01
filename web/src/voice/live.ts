// A live voice conversation, in the browser.
//
// The browser's part is to hear and to play; what is said, and whose turn
// it is, is decided on the server (crates/server/src/voice). Three things
// are decided here, because only here are they immediate:
//
// - **A voice stops ours.** The detector on the audio thread says when
//   something begins (`onset`: our voice is turned down) and when it is
//   speech (`speech`: our voice stops, and remembers where). Nobody is asked.
// - **Stopping is not dropping.** Whether what was heard is a turn is the
//   server's answer (`heard`). Until then playback is only held: a cough, a
//   key, "mm-hmm" — and the reply goes on where it was.
// - **Sentences belong to a floor.** Each has the number of the floor it was
//   made for; when the person takes the floor, everything of earlier floors
//   is dropped here at once, and whatever of it still arrives is ignored.
//
// The conversation uses the page's own connection, like the rest of the
// app: an event stream brings what happens, each utterance is an upload,
// each spoken sentence a download. The stream may break and come back: the
// events are numbered, and it goes on after the last one it had.

import { useSyncExternalStore } from 'react';
import { ApiError, api, errorMessage } from '../api';
import { Mic, joinPcm, type MicMessage } from './capture';
import { Player, type Position } from './playback';
import { loadPrefs } from './prefs';

export type LivePhase = 'connecting' | 'listening' | 'hearing' | 'thinking' | 'speaking' | 'muted' | 'reconnecting' | 'error';

export interface LiveSnapshot {
  phase: LivePhase;
  /** Microphone level, 0..1. */
  level: number;
  /** What was last heard or is being said. */
  caption: string;
  error: string;
  /** The microphone is off: nothing is heard until it is turned on again. */
  muted: boolean;
  /** The browser refuses to play sound until the page is touched. */
  blocked: boolean;
}

/** Sentences fetched ahead of the one being played. */
const AHEAD = 3;
const FETCH_TIMEOUT = 10_000;
/** How long playback is held for the server's word on what was heard. */
const HEARD_TIMEOUT = 12_000;
/** The server sends something (at least a ping) every 15 s. */
const SILENCE_LIMIT = 40_000;
/** How long a lost conversation is tried to be reached again. */
const GIVE_UP_AFTER = 60_000;

/** A sentence the server has ready. */
interface Announced {
  epoch: number;
  seq: number;
  clip: number;
  text: string;
}

/** Reads a message aloud (the speaker button); not part of a conversation. */
const reader = new Player();

/** Read a text aloud once. */
export async function speak(text: string): Promise<void> {
  const prefs = loadPrefs();
  reader.unlock();
  reader.clear();
  const audio = await reader.decode(await api.speak(text, prefs.voice, prefs.speed));
  reader.enqueue({ epoch: 0, seq: 1, text, audio });
}

export function stopSpeaking() {
  reader.clear();
}

/** A hands-free conversation with one session. */
export class LiveVoice {
  private mic = new Mic();
  private player = new Player();
  private prefs = loadPrefs();
  /** The server's name for this conversation, once it is open. */
  private id = '';
  /** The number of the last event that arrived. */
  private after = 0;
  /** The floor: sentences of earlier ones are not played. */
  private epoch = 0;
  private stream: EventSource | null = null;
  private connected = false;
  private closed = false;
  private failed = false;
  private muted = false;
  private lastEvent = 0;
  /** Since when the conversation cannot be reached; 0 when it can. */
  private lostAt = 0;
  private retryDelay = 500;
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private watchdog: ReturnType<typeof setInterval> | undefined;

  /** The detector hears speech right now. */
  private hearing = false;
  /** Our voice is turned down because something began. */
  private ducked = false;
  /** Where playback stood when what is being heard began. */
  private at: Position & { epoch: number } = { epoch: 0, played: 0, part: 0, speaking: false };
  /** The utterance being spoken, in parts. */
  private chunks: Int16Array[] = [];
  private utterances = 0;
  /** Utterances the server has not answered yet, with the timer that stops waiting. */
  private pending = new Map<number, ReturnType<typeof setTimeout>>();

  /** The session is at work, and what we said was taken in and not answered yet. */
  private busy = false;
  private awaiting = false;
  /** Sentences that are ready on the server and not fetched yet. */
  private announced: Announced[] = [];
  private fetching = false;
  private heardText = '';

  snapshot: LiveSnapshot = { phase: 'connecting', level: 0, caption: '', error: '', muted: false, blocked: false };
  onChange: (snapshot: LiveSnapshot) => void = () => {};

  constructor(private sessionId: string) {}

  // ---- what is shown ----------------------------------------------------------------

  private update(patch: Partial<LiveSnapshot> = {}) {
    if (this.closed) return;
    const waiting = this.pending.size > 0 || this.awaiting || this.busy || this.announced.length > 0 || this.player.waiting > 0;
    const phase: LivePhase = this.failed
      ? 'error'
      : !this.connected
        ? this.lostAt
          ? 'reconnecting'
          : 'connecting'
        : this.hearing
          ? 'hearing'
          : this.player.speaking
            ? 'speaking'
            : waiting
              ? 'thinking'
              : this.muted
                ? 'muted'
                : 'listening';
    const caption = this.player.speaking ? (this.player.sentence?.text ?? '') : this.heardText;
    this.snapshot = { ...this.snapshot, phase, caption, muted: this.muted, blocked: this.player.blocked, ...patch };
    this.onChange(this.snapshot);
  }

  private fail(message: string) {
    this.failed = true;
    this.connected = false;
    this.mic.setMode('off');
    this.stream?.close();
    this.stream = null;
    this.player.clear();
    this.update({ error: message });
  }

  private later(run: () => void, ms: number) {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      if (!this.closed) run();
    }, ms);
    this.timers.add(timer);
    return timer;
  }

  // ---- the conversation on the server ------------------------------------------------------

  private async request(path: string, init: RequestInit): Promise<void> {
    let response: Response;
    try {
      response = await fetch(`/api/voice/live/${this.id}${path}`, { credentials: 'same-origin', ...init });
    } catch {
      throw new ApiError(0, 'The server cannot be reached.');
    }
    if (!response.ok) throw new ApiError(response.status, (await response.json().catch(() => null))?.error ?? `The server answered ${response.status}`);
  }

  async start() {
    this.player.unlock();
    reader.clear();
    this.player.onChange = () => {
      this.tellMic();
      void this.pump();
      this.update();
    };
    try {
      await this.mic.open();
    } catch (error) {
      this.failed = true;
      this.update({ error: errorMessage(error) });
      return;
    }
    if (this.closed) return this.mic.close();
    this.mic.setPause(this.prefs.pause);
    this.mic.onMessage = (message) => this.onMic(message);
    this.watchdog = setInterval(() => {
      // A stream can die without an error (a sleeping laptop, a silent proxy).
      if (this.stream && this.connected && Date.now() - this.lastEvent > SILENCE_LIMIT) this.lost();
    }, 10_000);
    await this.open();
  }

  /** The detector has to know how loud we are: our echo is in the microphone. */
  private tellMic() {
    this.mic.setPlayback(this.player.speaking ? (this.ducked ? 'ducked' : 'full') : 'none');
  }

  /** Open a conversation on the server, and listen to it. */
  private async open() {
    try {
      const opened = await api.post<{ id: string }>('/api/voice/live', { session_id: this.sessionId, voice: this.prefs.voice, speed: this.prefs.speed });
      if (this.closed) return;
      this.id = opened.id;
    } catch (error) {
      // No session, no voice, no sign-in: trying again changes nothing.
      if (error instanceof ApiError && error.status !== 0 && error.status < 500 && error.status !== 429) return this.fail(error.message);
      return this.lost();
    }
    // A new conversation starts counting again.
    this.after = 0;
    this.epoch = 0;
    this.announced = [];
    this.player.clear();
    this.forget();
    this.connect();
  }

  private connect() {
    const stream = new EventSource(`/api/voice/live/${this.id}/events?after=${this.after}`);
    this.stream = stream;
    this.lastEvent = Date.now();
    let opened = false;
    stream.onopen = () => {
      opened = true;
      this.connected = true;
      this.lostAt = 0;
      this.retryDelay = 500;
      this.mic.setMode(this.muted ? 'off' : 'vad');
      this.update();
    };
    stream.onmessage = (event) => {
      this.lastEvent = Date.now();
      try {
        this.onEvent(JSON.parse(event.data));
      } catch {
        /* not ours to understand */
      }
    };
    stream.onerror = () => {
      if (this.closed || this.stream !== stream) return;
      // Refused outright: the server no longer has this conversation
      // (it was restarted, or nobody listened for too long).
      const gone = !opened && stream.readyState === EventSource.CLOSED;
      this.lost(gone);
    };
  }

  /** The stream is gone: keep the conversation, and come back to it. */
  private lost(gone = false) {
    if (this.closed || this.failed) return;
    this.stream?.close();
    this.stream = null;
    this.connected = false;
    // Nothing that is said now could be sent.
    this.mic.setMode('off');
    this.hearing = false;
    this.lostAt ||= Date.now();
    if (Date.now() - this.lostAt > GIVE_UP_AFTER) return this.fail('The voice conversation was lost: the server cannot be reached.');
    this.update();
    const delay = this.retryDelay;
    this.retryDelay = Math.min(this.retryDelay * 2, 5000);
    this.later(() => void this.reconnect(gone), delay);
  }

  private async reconnect(gone: boolean) {
    // The browser cannot say why a stream failed; the server can.
    try {
      const status = await api.get<{ state: string; error?: string }>('/api/voice/status');
      if (status.state !== 'ready') return this.fail(status.error ?? 'Voice is not ready on the server.');
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) return this.fail('You are signed out.');
      return this.lost(gone);
    }
    if (this.closed) return;
    if (gone || !this.id) await this.open();
    else this.connect();
  }

  private onEvent(event: any) {
    if (typeof event.n === 'number') this.after = Math.max(this.after, event.n);
    switch (event.t) {
      case 'ready':
        this.floor(event.epoch);
        this.busy = !!event.busy;
        break;
      case 'busy':
        this.busy = true;
        break;
      case 'idle':
        this.busy = false;
        this.awaiting = false;
        break;
      case 'say':
        if (event.epoch >= this.epoch) {
          this.announced.push({ epoch: event.epoch, seq: event.seq, clip: event.clip, text: event.text });
          void this.pump();
        }
        break;
      case 'heard':
        // What was said took the floor: nothing of before is played.
        this.floor(event.epoch);
        if (event.text) this.heardText = event.text;
        if (event.accepted) {
          this.awaiting = true;
          if (this.prefs.sounds) this.player.chime('heard');
        }
        this.answered(event.utterance);
        return;
      case 'floor':
        this.floor(event.epoch);
        break;
      case 'error':
        if (this.prefs.sounds) this.player.chime('error');
        this.update({ error: event.message });
        return;
      case 'reset':
        // Events were missed for good: what is here may be out of date.
        this.announced = [];
        this.player.clear();
        this.forget();
        break;
      case 'closed':
        return this.fail('The voice conversation has ended.');
      default:
        return;
    }
    this.update();
  }

  /** The floor is `epoch` now: sentences of earlier ones are dropped. */
  private floor(epoch: number) {
    if (typeof epoch !== 'number' || epoch <= this.epoch) return;
    this.epoch = epoch;
    this.announced = this.announced.filter((sentence) => sentence.epoch >= epoch);
    this.player.drop(epoch);
  }

  // ---- playing ---------------------------------------------------------------------------

  private async fetchClip(clip: number): Promise<AudioBuffer | null> {
    for (let attempt = 0; attempt < 2; attempt++) {
      const abort = new AbortController();
      const timer = setTimeout(() => abort.abort(), FETCH_TIMEOUT);
      try {
        const response = await fetch(`/api/voice/live/${this.id}/audio/${clip}`, { credentials: 'same-origin', signal: abort.signal });
        // Gone: the floor moved on, or the conversation did.
        if (response.status === 404) return null;
        if (response.ok) return await this.player.decode(await response.arrayBuffer());
      } catch {
        /* tried again once */
      } finally {
        clearTimeout(timer);
      }
    }
    return null;
  }

  /** Fetch what is announced, a few sentences ahead of what is played. A
   *  sentence that cannot be fetched is skipped: it never holds up the rest. */
  private async pump() {
    if (this.fetching) return;
    this.fetching = true;
    try {
      while (!this.closed && this.announced.length > 0 && this.player.waiting + Number(this.player.speaking) < AHEAD) {
        const next = this.announced.shift()!;
        if (next.epoch < this.epoch) continue;
        const audio = await this.fetchClip(next.clip);
        if (audio && next.epoch >= this.epoch && !this.closed) this.player.enqueue({ epoch: next.epoch, seq: next.seq, text: next.text, audio });
      }
    } finally {
      this.fetching = false;
    }
    this.update();
  }

  // ---- hearing ---------------------------------------------------------------------------

  private onMic(message: MicMessage) {
    switch (message.type) {
      case 'level':
        // Square-root scaling makes quiet speech visible on the meter.
        this.update({ level: Math.min(1, Math.sqrt(message.rms) * 2.2) });
        break;
      case 'onset':
        // Something begins. Remember where we were, and turn our voice
        // down: if it is a person, they are heard better; if it was our
        // own echo, it is gone with the volume.
        this.at = { epoch: this.epoch, ...this.player.position(this.epoch) };
        if (this.player.speaking) {
          this.ducked = true;
          this.player.duck(true);
          this.tellMic();
        }
        break;
      case 'speech':
        // It is a voice: stop talking. Whether it is a turn comes later.
        this.hearing = true;
        this.ducked = false;
        this.chunks = [];
        this.player.hold();
        this.update({ error: '' });
        break;
      case 'cancel':
        this.ducked = false;
        this.hearing = false;
        this.chunks = [];
        this.resume();
        this.update();
        break;
      case 'audio':
        if (this.hearing) this.chunks.push(message.pcm);
        break;
      case 'end': {
        this.hearing = false;
        const pcm = joinPcm(this.chunks);
        this.chunks = [];
        void this.said(pcm, this.at);
        break;
      }
    }
  }

  /** Send what was said, and hold playback until the server says what it heard. */
  private async said(pcm: Int16Array, at: Position & { epoch: number }) {
    const utterance = ++this.utterances;
    this.pending.set(
      utterance,
      this.later(() => this.answered(utterance), HEARD_TIMEOUT),
    );
    this.update();
    const query = new URLSearchParams({ n: String(utterance), epoch: String(at.epoch), played: String(at.played), part: at.part.toFixed(3), speaking: at.speaking ? '1' : '0' });
    try {
      await this.request(`/utterance?${query}`, { method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: pcm.buffer as ArrayBuffer });
    } catch (error) {
      this.answered(utterance);
      this.update({ error: errorMessage(error) });
    }
  }

  /** The server answered utterance `utterance` (or will not): stop waiting for it. */
  private answered(utterance: number) {
    const timer = this.pending.get(utterance);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.timers.delete(timer);
      this.pending.delete(utterance);
    }
    this.resume();
    this.update();
  }

  /** Go on talking, unless someone is speaking or we do not know yet what they said. */
  private resume() {
    if (this.hearing || this.pending.size > 0) return;
    this.ducked = false;
    this.player.release();
    this.tellMic();
  }

  private forget() {
    this.pending.forEach((timer) => clearTimeout(timer));
    this.pending.clear();
    this.hearing = false;
    this.ducked = false;
    this.awaiting = false;
    this.busy = false;
  }

  // ---- what the person does by hand ----------------------------------------------------------

  /** Stop reading the reply, now. For when speaking over it is not possible, or not heard. */
  interrupt() {
    if (!this.id || this.closed) return;
    const at = this.player.position(this.epoch);
    if (!at.speaking && this.announced.length === 0) return;
    const before = this.epoch;
    // Here at once; the server follows.
    this.floor(before + 1);
    this.update();
    this.request('/interrupt', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ epoch: before, played: at.played, part: at.part, speaking: true }) }).catch(() => {
      // The server never heard of it: its floor is still the old one.
      if (this.epoch === before + 1) this.epoch = before;
    });
  }

  /** Turn the microphone off or on. The reply is still read. */
  mute(muted: boolean) {
    this.muted = muted;
    if (this.connected) this.mic.setMode(muted ? 'off' : 'vad');
    if (muted) {
      this.hearing = false;
      this.resume();
    }
    this.update();
  }

  /** The page was touched: sound may play (again). */
  unlock() {
    this.player.unlock();
  }

  stop() {
    if (this.id && !this.closed) void fetch(`/api/voice/live/${this.id}`, { method: 'DELETE', credentials: 'same-origin', keepalive: true }).catch(() => {});
    this.closed = true;
    this.timers.forEach((timer) => clearTimeout(timer));
    clearInterval(this.watchdog);
    this.player.onChange = () => {};
    this.player.clear();
    this.mic.close();
    this.stream?.close();
    this.stream = null;
  }
}

// ---- the one live conversation ----------------------------------------------------------

/** The live conversation that is going on: with which session, and how it stands. */
export interface Live {
  sessionId: string;
  snapshot: LiveSnapshot;
}

// The conversation belongs to the app, not to the page it was started on:
// looking at another session, the board or the settings leaves it running.
// There is one microphone, so there is one conversation.
let conversation: LiveVoice | null = null;
let live: Live | null = null;
const watchers = new Set<() => void>();

function publish(next: Live | null) {
  live = next;
  watchers.forEach((watcher) => watcher());
}

/** Start talking with a session; a conversation with another one ends. */
export function startLive(sessionId: string) {
  if (live?.sessionId === sessionId) return;
  endLive();
  const started = new LiveVoice(sessionId);
  conversation = started;
  started.onChange = (snapshot) => {
    if (conversation === started) publish({ sessionId, snapshot });
  };
  publish({ sessionId, snapshot: started.snapshot });
  void started.start();
}

export function endLive() {
  conversation?.stop();
  conversation = null;
  if (live) publish(null);
}

/** Stop the reply that is being read. */
export function interruptLive() {
  conversation?.unlock();
  conversation?.interrupt();
}

/** Turn the microphone of the conversation off or on. */
export function muteLive(muted: boolean) {
  conversation?.unlock();
  conversation?.mute(muted);
}

export const currentLive = () => live;

/** The live conversation, for a component that shows it. */
export function useLive(): Live | null {
  return useSyncExternalStore(
    (watcher) => {
      watchers.add(watcher);
      return () => watchers.delete(watcher);
    },
    () => live,
  );
}

export const LIVE_LABEL: Record<LivePhase, string> = {
  connecting: 'Connecting…',
  listening: 'Listening — just talk',
  hearing: 'Hearing you…',
  thinking: 'Thinking…',
  speaking: 'Speaking — talk or tap to interrupt',
  muted: 'Microphone off',
  reconnecting: 'Reconnecting…',
  error: 'Voice unavailable',
};
