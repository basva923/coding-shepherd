// The detector that says when someone speaks (web/public/vad-worklet.js),
// on its own: the sounds are made here, so there is no browser, no
// microphone and no room in this test. What it guards is what a live voice
// conversation stands on — a voice is heard at once, also over our own, and
// nothing else is taken for one.
import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { ROOT } from '../playwright.config';

const RATE = 16000;

interface Message {
  type: string;
  pcm?: Int16Array;
  state?: string;
}

interface Capture {
  port: { sent: Message[]; onmessage: (event: { data: unknown }) => void };
  process(inputs: Float32Array[][]): boolean;
}

const WORKLET = fs.readFileSync(path.join(ROOT, '../web/public/vad-worklet.js'), 'utf8');

/** The capture processor of the worklet, outside an audio thread. */
function capture(): Capture {
  let registered: (new () => Capture) | undefined;
  class Processor {
    port = { sent: [] as Message[], postMessage: (message: Message) => this.port.sent.push(message), onmessage: () => {} };
  }
  // The file is a script for an audio thread: it gets the three names such a thread has.
  new Function('sampleRate', 'AudioWorkletProcessor', 'registerProcessor', WORKLET)(RATE, Processor, (_name: string, processor: new () => Capture) => (registered = processor));
  const made = new registered!();
  made.port.onmessage({ data: { type: 'mode', mode: 'vad' } });
  return made;
}

// A random source that is the same every run.
let seed = 1;
const random = () => {
  seed = (seed * 1103515245 + 12345) & 0x7fffffff;
  return seed / 0x7fffffff;
};

const samples = (seconds: number) => Math.round(seconds * RATE);

/** Noise without a pitch: a room, a fan, a hiss. */
function noise(seconds: number, level: number): Float32Array {
  // Uniform noise of amplitude a has an RMS of a / √3.
  return Float32Array.from({ length: samples(seconds) }, () => (random() * 2 - 1) * level * Math.sqrt(3));
}

/** Something like a voice: a pitch with overtones, in syllables. */
function voice(seconds: number, level: number, pitch = 140): Float32Array {
  const out = new Float32Array(samples(seconds));
  for (let i = 0; i < out.length; i++) {
    const t = i / RATE;
    let value = 0;
    for (let harmonic = 1; harmonic <= 8; harmonic++) value += Math.sin(2 * Math.PI * pitch * harmonic * t) / harmonic;
    const syllable = 0.75 + 0.25 * Math.sin(2 * Math.PI * 4 * t);
    out[i] = value * syllable * level * 1.15;
  }
  return out;
}

const mix = (a: Float32Array, b: Float32Array) => a.map((value, i) => value + (b[i] ?? 0));
const join = (...parts: Float32Array[]) => {
  const out = new Float32Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
};
/** A quiet room. */
const room = (seconds: number) => noise(seconds, 0.001);

/** Play `sound` into the detector; `react` sees each message as it comes (as the app would). */
function hear(detector: Capture, sound: Float32Array, react: (message: Message, at: number) => void = () => {}): string[] {
  const types: string[] = [];
  let seen = detector.port.sent.length;
  for (let at = 0; at + 128 <= sound.length; at += 128) {
    detector.process([[sound.subarray(at, at + 128)]]);
    for (; seen < detector.port.sent.length; seen++) {
      const message = detector.port.sent[seen]!;
      if (message.type === 'level') continue;
      react(message, at / RATE);
      if (message.type !== 'audio') types.push(message.type);
    }
  }
  return types;
}

const seconds = (messages: Message[]) => messages.filter((m) => m.type === 'audio').reduce((sum, m) => sum + m.pcm!.length, 0) / RATE;

test.describe('the speech detector', () => {
  test.beforeEach(() => {
    seed = 1;
  });

  test('a voice is an utterance: heard at once, whole, and over when it pauses', () => {
    const detector = capture();
    const times: Record<string, number> = {};
    const heard = hear(detector, join(room(1), mix(voice(1.2, 0.08), room(1.2)), room(1.5)), (message, at) => (times[message.type] ??= at));
    expect(heard).toEqual(['onset', 'speech', 'end']);
    // Something is noticed within a tenth of a second, and known to be a voice within a quarter.
    expect(times.onset! - 1).toBeLessThan(0.1);
    expect(times.speech! - 1).toBeLessThan(0.25);
    // The turn is over 0.7 s after the last word.
    expect(times.end! - 2.2).toBeGreaterThan(0.6);
    expect(times.end! - 2.2).toBeLessThan(0.85);
    // The audio starts before the onset, so the first sound is not cut off, and holds all that was said.
    expect(seconds(detector.port.sent)).toBeGreaterThan(1.2 + 0.3 + 0.6);
    expect(seconds(detector.port.sent)).toBeLessThan(1.2 + 0.5 + 0.9);
  });

  test('a short answer is over sooner, and the pause can be chosen', () => {
    const ended = (pause: number | null, spoken: number) => {
      const detector = capture();
      if (pause) detector.port.onmessage({ data: { type: 'pause', ms: pause } });
      let end = 0;
      hear(detector, join(room(1), mix(voice(spoken, 0.08), room(spoken)), room(3)), (message, at) => message.type === 'end' && (end = at));
      return end - 1 - spoken;
    };
    // "Yes." does not wait as long as a sentence someone may be thinking about.
    expect(ended(null, 0.35)).toBeLessThan(0.55);
    expect(ended(null, 0.35)).toBeGreaterThan(0.3);
    expect(ended(1100, 2)).toBeGreaterThan(1);
    expect(ended(1100, 2)).toBeLessThan(1.3);
    expect(ended(500, 2)).toBeLessThan(0.65);
  });

  test('a click, a hiss and a noise that stays are not a voice', () => {
    const detector = capture();
    // A key, a door: over before it counts.
    expect(hear(detector, join(room(1), noise(0.02, 0.4), room(1)))).toEqual([]);
    // A cough, a sigh: loud for long enough to make us listen, but it has no pitch.
    expect(hear(detector, join(noise(0.4, 0.1), room(1.5)))).toEqual(['onset', 'cancel']);
    // A fan that is switched on: noticed once, then it is the room.
    const fan = hear(detector, noise(8, 0.03));
    expect(fan.filter((type) => type === 'speech' || type === 'end')).toEqual([]);
    expect(fan.filter((type) => type === 'onset').length).toBeLessThanOrEqual(2);
    // And a voice over that fan is still a voice.
    expect(hear(detector, join(mix(voice(1, 0.15), noise(1, 0.03)), noise(1.5, 0.03)))).toEqual(['onset', 'speech', 'end']);
    expect(detector.port.sent.every((m) => m.type !== 'audio' || m.pcm!.length > 0)).toBeTruthy();
  });

  test('our own voice in the microphone is not the person', () => {
    const detector = capture();
    hear(detector, room(1));
    // What the echo cancellation leaves of our own voice is a voice too.
    // The app turns itself down when something begins, and the echo goes
    // down with it: that is how the two are told apart.
    let playback = 'full';
    const set = (level: string) => detector.port.onmessage({ data: { type: 'playback', level: (playback = level) } });
    set('full');
    const heard: string[] = [];
    const speaking = (sound: Float32Array, person: Float32Array | null = null) => {
      for (let at = 0; at + 320 <= sound.length; at += 320) {
        const ours = sound.subarray(at, at + 320).map((value) => value * (playback === 'ducked' ? 0.25 : playback === 'full' ? 1 : 0));
        const frame = mix(person ? mix(ours, person.subarray(at, at + 320)) : ours, room(0.02));
        hear(detector, frame, (message) => {
          if (message.type !== 'audio') heard.push(message.type);
          if (message.type === 'onset') set('ducked');
          if (message.type === 'cancel') set('full');
          if (message.type === 'speech') set('none');
        });
      }
    };
    speaking(voice(10, 0.03, 180));
    // At worst our voice dips once or twice while the detector learns the room; it never stops for itself.
    expect(heard.filter((type) => type === 'speech')).toEqual([]);
    expect(heard.filter((type) => type === 'onset').length).toBeLessThanOrEqual(2);
    // The person speaks over it: heard, although we are talking.
    heard.length = 0;
    speaking(voice(1.5, 0.03, 180), voice(1.5, 0.2, 120));
    expect(heard.slice(0, 2)).toEqual(['onset', 'speech']);
  });

  test('recording takes everything, and off takes nothing', () => {
    const detector = capture();
    detector.port.onmessage({ data: { type: 'mode', mode: 'record' } });
    hear(detector, join(room(0.5), voice(0.5, 0.1)));
    expect(seconds(detector.port.sent)).toBeGreaterThan(0.85);
    detector.port.sent.length = 0;
    detector.port.onmessage({ data: { type: 'mode', mode: 'off' } });
    expect(hear(detector, voice(1, 0.2))).toEqual([]);
    expect(seconds(detector.port.sent)).toBe(0);
    // The meter moves in every mode.
    expect(detector.port.sent.some((m) => m.type === 'level')).toBeTruthy();
  });
});
