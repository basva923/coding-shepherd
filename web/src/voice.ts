// Voice in the browser: microphone capture, dictation, a hands-free live
// conversation, and playback of synthesized speech.
//
// The heavy lifting (speech recognition and synthesis) happens on the
// server; the browser only detects when someone is speaking and plays audio.

import { useSyncExternalStore } from 'react';
import { api } from './api';

export interface VoicePrefs {
  voice: string;
  speed: number;
}

export function loadPrefs(): VoicePrefs {
  try {
    return { voice: '', speed: 1, ...JSON.parse(localStorage.getItem('shepherd.voice') ?? '{}') };
  } catch {
    return { voice: '', speed: 1 };
  }
}

export function savePrefs(prefs: VoicePrefs) {
  localStorage.setItem('shepherd.voice', JSON.stringify(prefs));
}

// ---- microphone ----------------------------------------------------------------

type MicMessage = { type: 'audio'; pcm: Int16Array } | { type: 'start' } | { type: 'end' } | { type: 'discard' } | { type: 'level'; rms: number; speaking: boolean };

class Mic {
  private context: AudioContext | null = null;
  private stream: MediaStream | null = null;
  private node: AudioWorkletNode | null = null;
  onMessage: (message: MicMessage) => void = () => {};

  async open() {
    if (this.node) return;
    if (!navigator.mediaDevices?.getUserMedia) throw new Error('This browser cannot access a microphone here (HTTPS is required).');
    try {
      this.stream = await navigator.mediaDevices.getUserMedia({
        // Echo cancellation is what lets you interrupt the assistant on speakers.
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 },
      });
    } catch {
      throw new Error('Microphone access was denied.');
    }
    // Ask for 16 kHz; the worklet resamples if the browser picks another rate.
    this.context = new AudioContext({ sampleRate: 16000, latencyHint: 'interactive' });
    await this.context.audioWorklet.addModule('/vad-worklet.js');
    this.node = new AudioWorkletNode(this.context, 'shepherd-capture', { numberOfInputs: 1, numberOfOutputs: 0, channelCount: 1 });
    this.node.port.onmessage = (event) => this.onMessage(event.data as MicMessage);
    this.context.createMediaStreamSource(this.stream).connect(this.node);
    await this.context.resume();
  }

  setMode(mode: 'off' | 'record' | 'vad') {
    this.node?.port.postMessage({ type: 'mode', mode });
  }

  setPlaying(value: boolean) {
    this.node?.port.postMessage({ type: 'playing', value });
  }

  close() {
    this.node?.disconnect();
    this.stream?.getTracks().forEach((track) => track.stop());
    void this.context?.close();
    this.node = null;
    this.stream = null;
    this.context = null;
  }
}

// ---- playback --------------------------------------------------------------------

class Player {
  private context: AudioContext | null = null;
  private queue: AudioBuffer[] = [];
  private current: AudioBufferSourceNode | null = null;
  onChange: (playing: boolean) => void = () => {};

  private ensure(): AudioContext {
    this.context ??= new AudioContext({ latencyHint: 'interactive' });
    void this.context.resume();
    return this.context;
  }

  /** Call from a user gesture so later playback is allowed (mobile Safari). */
  unlock() {
    this.ensure();
  }

  async enqueue(wav: ArrayBuffer) {
    const buffer = await this.ensure().decodeAudioData(wav);
    this.queue.push(buffer);
    if (!this.current) this.next();
  }

  private next() {
    const buffer = this.queue.shift();
    if (!buffer || !this.context) {
      this.current = null;
      this.onChange(false);
      return;
    }
    const source = this.context.createBufferSource();
    source.buffer = buffer;
    source.connect(this.context.destination);
    source.onended = () => {
      if (this.current === source) this.next();
    };
    this.current = source;
    this.onChange(true);
    source.start();
  }

  get playing() {
    return this.current !== null;
  }

  stop() {
    this.queue = [];
    const source = this.current;
    this.current = null;
    try {
      source?.stop();
    } catch {
      /* already stopped */
    }
    this.onChange(false);
  }
}

const player = new Player();

/** Read a text aloud once (the speaker button on a message). */
export async function speak(text: string): Promise<void> {
  const prefs = loadPrefs();
  player.unlock();
  player.stop();
  await player.enqueue(await api.speak(text, prefs.voice, prefs.speed));
}

export function stopSpeaking() {
  player.stop();
}

// ---- dictation (asynchronous voice) -------------------------------------------------

/** Push-to-talk: record until `stop()` and return the transcript. */
export class Dictation {
  private mic = new Mic();
  private chunks: Int16Array[] = [];
  onLevel: (rms: number) => void = () => {};

  async start() {
    this.mic.onMessage = (message) => {
      if (message.type === 'audio') this.chunks.push(message.pcm);
      if (message.type === 'level') this.onLevel(message.rms);
    };
    await this.mic.open();
    this.mic.setMode('record');
  }

  cancel() {
    this.mic.close();
    this.chunks = [];
  }

  async stop(): Promise<string> {
    this.mic.setMode('off');
    // Give the audio thread a moment to hand over its last chunk.
    await new Promise((resolve) => setTimeout(resolve, 160));
    this.mic.close();
    const total = this.chunks.reduce((sum, chunk) => sum + chunk.length, 0);
    const pcm = new Int16Array(total);
    let offset = 0;
    for (const chunk of this.chunks) {
      pcm.set(chunk, offset);
      offset += chunk.length;
    }
    this.chunks = [];
    if (total < 16000 * 0.3) return '';
    return api.transcribe(pcm);
  }
}

// ---- live conversation ---------------------------------------------------------------

export type LivePhase = 'connecting' | 'listening' | 'hearing' | 'thinking' | 'speaking' | 'error';

export interface LiveSnapshot {
  phase: LivePhase;
  /** Microphone level, 0..1. */
  level: number;
  /** What was last heard or is being said. */
  caption: string;
  error: string;
}

/**
 * A hands-free conversation with one session.
 *
 * It uses the page's own connection, like the rest of the app: an event
 * stream brings what happens, each utterance is an upload, each spoken
 * sentence a download. Nothing here needs a connection of its own, so it
 * works wherever the app itself works.
 */
export class LiveVoice {
  private mic = new Mic();
  private stream: EventSource | null = null;
  /** The server's name for this conversation, once it is open. */
  private id = '';
  private closed = false;
  private awaitingReply = false;
  /** The utterance being spoken, chunk by chunk. */
  private utterance: Int16Array[] = [];
  /** Bumped when the user interrupts: sentences fetched for an older turn are dropped. */
  private turn = 0;
  /** Sentences play in the order they were announced, however the downloads finish. */
  private playback: Promise<void> = Promise.resolve();
  snapshot: LiveSnapshot = { phase: 'connecting', level: 0, caption: '', error: '' };
  onChange: (snapshot: LiveSnapshot) => void = () => {};

  constructor(private sessionId: string) {}

  private update(patch: Partial<LiveSnapshot>) {
    this.snapshot = { ...this.snapshot, ...patch };
    this.onChange(this.snapshot);
  }

  private async post(action: 'utterance' | 'cancel', body?: BodyInit) {
    if (!this.id || this.closed) return;
    try {
      const response = await fetch(`/api/voice/live/${this.id}/${action}`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'content-type': body ? 'application/octet-stream' : 'application/json' },
        body: body ?? '{}',
      });
      if (!response.ok) throw new Error((await response.json().catch(() => null))?.error ?? `The server answered ${response.status}`);
    } catch (error) {
      if (!this.closed) this.update({ phase: 'listening', error: error instanceof Error ? error.message : String(error) });
      this.awaitingReply = false;
    }
  }

  private fail(message: string) {
    this.mic.setMode('off');
    this.stream?.close();
    this.stream = null;
    if (!this.closed) this.update({ phase: 'error', error: message });
  }

  async start() {
    const prefs = loadPrefs();
    player.unlock();
    player.onChange = (playing) => {
      this.mic.setPlaying(playing);
      if (this.closed) return;
      if (playing) this.update({ phase: 'speaking' });
      else if (this.snapshot.phase === 'speaking') this.update({ phase: this.awaitingReply ? 'thinking' : 'listening' });
    };
    try {
      await this.mic.open();
    } catch (error) {
      this.update({ phase: 'error', error: error instanceof Error ? error.message : String(error) });
      return;
    }
    if (this.closed) return this.mic.close();
    this.mic.onMessage = (message) => {
      switch (message.type) {
        case 'level':
          // Square-root scaling makes quiet speech visible on the meter.
          this.update({ level: Math.min(1, Math.sqrt(message.rms) * 2.2) });
          break;
        case 'start':
          // Barge-in: the user talks, we stop talking.
          if (player.playing || this.awaitingReply) {
            this.turn++;
            player.stop();
            void this.post('cancel');
          }
          this.utterance = [];
          this.update({ phase: 'hearing', caption: '', error: '' });
          break;
        case 'audio':
          this.utterance.push(message.pcm);
          break;
        case 'end': {
          const total = this.utterance.reduce((sum, chunk) => sum + chunk.length, 0);
          const pcm = new Int16Array(total);
          let offset = 0;
          for (const chunk of this.utterance) {
            pcm.set(chunk, offset);
            offset += chunk.length;
          }
          this.utterance = [];
          this.awaitingReply = true;
          this.update({ phase: 'thinking' });
          void this.post('utterance', pcm.buffer as ArrayBuffer);
          break;
        }
        case 'discard':
          this.utterance = [];
          this.update({ phase: player.playing ? 'speaking' : this.awaitingReply ? 'thinking' : 'listening' });
          break;
      }
    };

    const query = new URLSearchParams({ session_id: this.sessionId, voice: prefs.voice, speed: String(prefs.speed) });
    const stream = new EventSource(`/api/voice/live?${query}`);
    this.stream = stream;
    stream.onmessage = (event) => {
      let message: any;
      try {
        message = JSON.parse(event.data);
      } catch {
        return;
      }
      switch (message.t) {
        case 'ready':
          this.id = message.id;
          this.mic.setMode('vad');
          this.update({ phase: 'listening' });
          break;
        case 'transcript':
          if (message.text) {
            this.update({ caption: message.text });
          } else {
            // Nothing intelligible was said.
            this.awaitingReply = false;
            this.update({ phase: 'listening' });
          }
          break;
        case 'speaking': {
          const turn = this.turn;
          const audio = fetch(`/api/voice/live/${this.id}/audio/${message.clip}`, { credentials: 'same-origin' }).then((response) => (response.ok ? response.arrayBuffer() : null));
          // Download at once, play in turn.
          this.playback = this.playback
            .then(() => audio)
            .then(async (wav) => {
              if (!wav || turn !== this.turn || this.closed) return;
              this.update({ caption: message.text });
              await player.enqueue(wav);
            })
            .catch(() => {});
          break;
        }
        case 'idle':
          this.awaitingReply = false;
          void this.playback.then(() => {
            if (!player.playing && !this.closed && this.snapshot.phase !== 'hearing') this.update({ phase: 'listening' });
          });
          break;
        case 'error':
          this.awaitingReply = false;
          this.update({ phase: 'listening', error: message.message });
          break;
      }
    };
    stream.onerror = () => {
      if (this.closed || this.stream !== stream) return;
      // The browser cannot say why a stream failed; the server can.
      const opened = !!this.id;
      stream.close();
      void api
        .get<{ state: string; error?: string }>('/api/voice/status')
        .then((status) => this.fail(status.state !== 'ready' ? (status.error ?? 'Voice is not ready on the server.') : opened ? 'The voice conversation was interrupted. End it and start again.' : 'The voice conversation could not be started.'))
        .catch(() => this.fail('The server cannot be reached.'));
    };
  }

  stop() {
    this.closed = true;
    this.turn++;
    player.onChange = () => {};
    player.stop();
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
  speaking: 'Speaking — talk to interrupt',
  error: 'Voice unavailable',
};
