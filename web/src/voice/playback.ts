// Playback of speech: sentences in a queue that can be turned down, held
// and dropped at any moment — and that knows how far it got, because that
// is what the agent is told when it is interrupted.

/** One spoken sentence. `epoch` is the floor it belongs to (see
 *  `crates/server/src/voice/dialogue.rs`), `seq` its number on that floor. */
export interface Sentence {
  epoch: number;
  seq: number;
  text: string;
  audio: AudioBuffer;
}

/** How far playback got on a floor. */
export interface Position {
  /** The number of the last sentence that was played to its end. */
  played: number;
  /** How much of the sentence after it was played, 0 to 1. */
  part: number;
  /** Whether something was being played, or waiting to be. */
  speaking: boolean;
}

/** After a hold, playback goes back this far: the words that were drowned out. */
const REWIND = 0.35;
/** How loud our voice stays when someone may have started to speak. */
const DUCKED = 0.25;

export class Player {
  private context: AudioContext | null = null;
  private volume: GainNode | null = null;
  private queue: Sentence[] = [];
  private current: { sentence: Sentence; source: AudioBufferSourceNode; startedAt: number } | null = null;
  /** The sentence that was playing when playback was held, and how far it was. */
  private paused: { sentence: Sentence; at: number } | null = null;
  private held = false;
  /** The last sentence that was played to its end. */
  private done = { epoch: 0, seq: 0 };
  /** Called whenever what is audible changes. */
  onChange: () => void = () => {};

  private ensure(): AudioContext {
    if (!this.context) {
      this.context = new AudioContext({ latencyHint: 'interactive' });
      this.volume = this.context.createGain();
      this.volume.connect(this.context.destination);
      // A browser can stop a context by itself (a phone call, a new output
      // device); whoever shows the state should know.
      this.context.onstatechange = () => this.onChange();
    }
    return this.context;
  }

  /** Call from a user gesture so that playback is allowed (and allowed again). */
  unlock() {
    void this.ensure().resume();
  }

  /** The browser will not play although there is something to play. */
  get blocked(): boolean {
    return !!this.context && this.context.state !== 'running' && (!!this.current || this.queue.length > 0);
  }

  decode(wav: ArrayBuffer): Promise<AudioBuffer> {
    return this.ensure().decodeAudioData(wav);
  }

  enqueue(sentence: Sentence) {
    this.queue.push(sentence);
    if (!this.current && !this.held) this.next();
  }

  /** Something is audible right now. */
  get speaking(): boolean {
    return this.current !== null;
  }

  /** The sentence being played, or the one that will go on when the hold ends. */
  get sentence(): Sentence | null {
    return this.current?.sentence ?? this.paused?.sentence ?? null;
  }

  /** Sentences that are here and not played yet. */
  get waiting(): number {
    return this.queue.length + (this.paused ? 1 : 0);
  }

  private start(sentence: Sentence, from: number) {
    const context = this.ensure();
    if (context.state !== 'running') void context.resume();
    const source = context.createBufferSource();
    source.buffer = sentence.audio;
    source.connect(this.volume!);
    source.onended = () => {
      if (this.current?.source !== source) return;
      this.done = { epoch: sentence.epoch, seq: sentence.seq };
      this.current = null;
      this.next();
    };
    this.current = { sentence, source, startedAt: context.currentTime - from };
    // Everything before it counts as played: a sentence that could not be fetched leaves no hole.
    this.done = { epoch: sentence.epoch, seq: sentence.seq - 1 };
    source.start(0, Math.min(from, Math.max(0, sentence.audio.duration - 0.05)));
    this.onChange();
  }

  private next() {
    if (this.held || this.current) return;
    if (this.paused) {
      const { sentence, at } = this.paused;
      this.paused = null;
      this.start(sentence, Math.max(0, at - REWIND));
      return;
    }
    const sentence = this.queue.shift();
    if (sentence) this.start(sentence, 0);
    else this.onChange();
  }

  private silence() {
    const playing = this.current;
    this.current = null;
    if (!playing) return;
    playing.source.onended = null;
    try {
      playing.source.stop();
    } catch {
      /* already stopped */
    }
  }

  /** Turn our voice down (someone may be speaking) or back up. */
  duck(down: boolean) {
    if (!this.context || !this.volume) return;
    const now = this.context.currentTime;
    this.volume.gain.cancelScheduledValues(now);
    this.volume.gain.setTargetAtTime(down ? DUCKED : 1, now, down ? 0.012 : 0.05);
  }

  /** Stop talking, and remember where: `release` goes on from there. */
  hold() {
    if (this.held) return;
    this.held = true;
    if (this.current && this.context) {
      this.paused = { sentence: this.current.sentence, at: this.context.currentTime - this.current.startedAt };
      this.silence();
    }
    this.onChange();
  }

  /** Go on after a hold, with whatever is still to be said. */
  release() {
    this.duck(false);
    if (!this.held) return;
    this.held = false;
    this.next();
  }

  /** Drop every sentence of a floor before `epoch`, playing or not. */
  drop(epoch: number) {
    this.queue = this.queue.filter((sentence) => sentence.epoch >= epoch);
    if (this.paused && this.paused.sentence.epoch < epoch) this.paused = null;
    if (this.current && this.current.sentence.epoch < epoch) {
      this.silence();
      this.next();
    }
    this.onChange();
  }

  /** Stop, and forget everything. */
  clear() {
    this.queue = [];
    this.paused = null;
    this.held = false;
    this.silence();
    this.duck(false);
    this.onChange();
  }

  /** How far playback got on floor `epoch`. */
  position(epoch: number): Position {
    const sentence = this.sentence;
    let part = 0;
    if (sentence && sentence.epoch === epoch && sentence.audio.duration > 0) {
      const at = this.current && this.context ? this.context.currentTime - this.current.startedAt : (this.paused?.at ?? 0);
      part = Math.min(1, Math.max(0, at / sentence.audio.duration));
    }
    return { played: this.done.epoch === epoch ? this.done.seq : 0, part, speaking: !!sentence || this.queue.length > 0 };
  }

  /** A short tone that needs no words: what you said was taken in, or something went wrong. */
  chime(kind: 'heard' | 'error') {
    const context = this.ensure();
    if (context.state !== 'running') return;
    const notes = kind === 'heard' ? [660, 880] : [196];
    const length = kind === 'heard' ? 0.045 : 0.14;
    notes.forEach((frequency, index) => {
      const start = context.currentTime + index * (length + 0.015);
      const tone = context.createOscillator();
      const envelope = context.createGain();
      tone.frequency.value = frequency;
      // Quiet, and too short for the detector to take it for a voice.
      envelope.gain.setValueAtTime(0, start);
      envelope.gain.linearRampToValueAtTime(0.05, start + 0.008);
      envelope.gain.linearRampToValueAtTime(0, start + length);
      tone.connect(envelope).connect(context.destination);
      tone.start(start);
      tone.stop(start + length + 0.01);
    });
  }
}
