// Microphone capture, and the detector that says when someone speaks.
// Runs on the audio thread. Output is always 16 kHz mono 16-bit PCM.
//
// Modes (set with {type: 'mode', mode}):
//   'off'    – drop everything
//   'record' – forward all audio (push-to-talk dictation)
//   'vad'    – forward only speech, as utterances
//
// In 'vad' mode the detector answers one question, in two steps, because
// two things depend on it that want opposite things. Stopping our own voice
// when the person speaks has to be immediate; a turn must never be made of
// a cough, a key or the echo of our own voice.
//
//   {type: 'onset'}    something loud has begun (60 ms). The app turns its
//                      own voice down: cheap, undone without anyone noticing.
//   {type: 'speech'}   it goes on and has a pitch: a voice. The app stops
//                      talking, and the audio from before the onset follows.
//   {type: 'cancel'}   it was nothing after all: carry on as before.
//   {type: 'end'}      the utterance is complete (a pause, see `pause`).
//   {type: 'audio', pcm}   the utterance, in parts, between 'speech' and 'end'.
//   {type: 'level', rms, state}   for the meter, a few times a second.
//
// What counts as loud depends on what else is to be heard. In silence it is
// a few times the noise of the room, which is measured all the time. While
// the app is talking ({type: 'playback', level: 'full' | 'ducked' | 'none'})
// the browser's echo cancellation leaves a rest of our own voice in the
// microphone; that rest is measured too, and a voice has to be clearly over
// it. Turning the playback down at the onset doubles as a test: the echo
// drops with it, a person does not.

const RATE = 16000;
const FRAME = 320; // 20 ms

const TUNING = {
  /** The quietest thing that can be speech (RMS, full scale = 1). */
  minLevel: 0.01,
  /** How far over the noise of the room. */
  overNoise: 3.2,
  /** How far over what is left of our own voice. */
  overEcho: 2.5,
  /** What is left of that echo while playback is turned down. */
  duckedEcho: 0.3,
  /** Loud for this long: an onset (frames of 20 ms). */
  onsetFrames: 3,
  /** Loud for this long in all, */
  confirmFrames: 8,
  /** of which this long with a pitch: speech. */
  voicedFrames: 3,
  /** An onset that is not speech by then was not speech. */
  giveUpFrames: 40,
  /** Nor one that fell silent for this long. */
  onsetGapFrames: 10,
  /** Audio kept from before the onset, so that first sounds are not cut off. */
  preRollFrames: 20,
  /** A pitch is there when the signal repeats itself this well. */
  voicing: 0.55,
  /** The longest utterance: 60 s. */
  maxFrames: 3000,
  /** Audio is posted every 100 ms. */
  flushFrames: 5,
};

/** Says whether a frame has a pitch: whether it repeats itself at a period
 *  a voice can have (60 to 400 Hz). Works on the signal at a quarter of the
 *  rate, which keeps everything a pitch is made of. */
class Pitch {
  constructor() {
    this.history = new Float32Array(160); // 40 ms at 4 kHz
  }

  /** Take a frame of 320 samples in; returns how well it repeats, 0 to 1. */
  push(frame) {
    this.history.copyWithin(0, 80);
    for (let i = 0; i < 80; i++) this.history[80 + i] = (frame[4 * i] + frame[4 * i + 1] + frame[4 * i + 2] + frame[4 * i + 3]) / 4;
    const x = this.history;
    const span = 94;
    let energy = 0;
    for (let i = 0; i < span; i++) energy += x[i] * x[i];
    if (energy < 1e-9) return 0;
    let best = 0;
    for (let lag = 10; lag <= 66; lag++) {
      let cross = 0;
      let shifted = 0;
      for (let i = 0; i < span; i++) {
        cross += x[i] * x[i + lag];
        shifted += x[i + lag] * x[i + lag];
      }
      if (shifted < 1e-9) continue;
      const similarity = cross / Math.sqrt(energy * shifted);
      if (similarity > best) best = similarity;
    }
    return best;
  }
}

class Detector {
  /** `emit(type, extra)` is called for every message of the detector. */
  constructor(emit) {
    this.emit = emit;
    this.pitch = new Pitch();
    /** 'idle' | 'onset' | 'speech' */
    this.state = 'idle';
    this.playback = 'none';
    /** A pause this long ends an utterance (frames). */
    this.pause = 35;
    // What is always there: the noise of the room, and the rest of our own voice.
    this.noise = 0.004;
    this.echo = 0;
    /** Raised each time the echo passed for an onset; falls back slowly. */
    this.caution = 1;
    // A high-pass filter keeps rumble and bumps out of the measurement.
    this.before = 0;
    this.filtered = 0;
    this.reset();
  }

  reset() {
    this.state = 'idle';
    this.loudRun = 0;
    this.loud = 0;
    this.voiced = 0;
    this.quiet = 0;
    this.frames = 0;
    /** How loud the frames of an onset were, to learn from one that was nothing. */
    this.heardSum = 0;
    this.heardFrames = 0;
    this.preRoll = [];
    this.pending = [];
  }

  setPlayback(level) {
    this.playback = level;
  }

  /** How loud something has to be to count, right now. */
  threshold() {
    const echo = this.playback === 'full' ? this.echo : this.playback === 'ducked' ? this.echo * TUNING.duckedEcho : 0;
    return Math.max(TUNING.minLevel, this.noise * TUNING.overNoise, echo * TUNING.overEcho * this.caution);
  }

  /** The level of a frame, without what is below a voice. */
  level(frame) {
    let sum = 0;
    for (let i = 0; i < FRAME; i++) {
      this.filtered = 0.954 * (this.filtered + frame[i] - this.before);
      this.before = frame[i];
      sum += this.filtered * this.filtered;
    }
    return Math.sqrt(sum / FRAME);
  }

  flush() {
    if (this.pending.length === 0) return;
    const pcm = new Int16Array(this.pending.length * FRAME);
    this.pending.forEach((frame, i) => pcm.set(frame, i * FRAME));
    this.pending = [];
    this.emit('audio', { pcm });
  }

  /** Take one frame of 20 ms: float samples, and the same as 16-bit PCM. */
  push(frame, pcm) {
    const rms = this.level(frame);
    const pitch = this.pitch.push(frame);
    const threshold = this.threshold();
    const loud = rms > threshold;

    if (this.state === 'idle') {
      // Learn what is always there, from what is there when nobody speaks.
      if (this.playback === 'none') {
        // Follow drops quickly, rises slowly.
        this.noise = rms < this.noise ? this.noise * 0.9 + rms * 0.1 : this.noise * 0.995 + rms * 0.005;
      } else {
        const full = this.playback === 'ducked' ? rms / TUNING.duckedEcho : rms;
        this.echo += (full - this.echo) * (full > this.echo ? 0.03 : 0.005);
      }
      this.caution = Math.max(1, this.caution * 0.999);
      this.preRoll.push(pcm);
      if (this.preRoll.length > TUNING.preRollFrames) this.preRoll.shift();
      this.loudRun = loud ? this.loudRun + 1 : 0;
      this.voiced = loud && pitch > TUNING.voicing ? this.voiced + 1 : loud ? this.voiced : 0;
      if (this.loudRun >= TUNING.onsetFrames) {
        this.state = 'onset';
        this.loud = this.loudRun;
        this.quiet = 0;
        this.frames = this.loudRun;
        this.pending = this.preRoll;
        this.preRoll = [];
        this.emit('onset');
      }
      return rms;
    }

    this.pending.push(pcm);
    this.frames++;
    if (this.state === 'onset') {
      // As loud as it would have been with our voice at full volume.
      this.heardSum += this.playback === 'ducked' ? rms / TUNING.duckedEcho : rms;
      this.heardFrames++;
      if (loud) {
        this.loud++;
        this.quiet = 0;
        if (pitch > TUNING.voicing) this.voiced++;
      } else {
        this.quiet++;
      }
      if (this.loud >= TUNING.confirmFrames && this.voiced >= TUNING.voicedFrames) {
        this.state = 'speech';
        this.quiet = 0;
        this.emit('speech');
        this.flush();
      } else if (this.quiet >= TUNING.onsetGapFrames || this.frames >= TUNING.giveUpFrames) {
        // It was loud and it was nothing, so it is part of what is always
        // there: a noise that stays, or — while we are talking — our own
        // voice. Without this a steady noise would be an onset for ever.
        const heard = (this.heardSum / Math.max(1, this.heardFrames)) * 0.8;
        if (this.playback === 'none') {
          this.noise = Math.max(this.noise, heard);
        } else {
          this.echo = Math.max(this.echo, heard);
          // And be harder to convince for a while.
          this.caution = Math.min(6, this.caution * 1.5);
        }
        this.reset();
        this.emit('cancel');
      }
      return rms;
    }

    // Speech: it goes on until a pause.
    if (rms > threshold * 0.5) {
      this.quiet = 0;
      this.loud++;
    } else {
      this.quiet++;
    }
    if (this.pending.length >= TUNING.flushFrames) this.flush();
    // A word or two ("yes", "stop") is over sooner than a sentence someone is thinking about.
    const pause = this.loud < 30 ? Math.max(18, Math.round(this.pause * 0.6)) : this.pause;
    if (this.quiet >= pause || this.frames >= TUNING.maxFrames) {
      this.flush();
      this.reset();
      this.emit('end');
    }
    return rms;
  }

  /** Give up whatever is going on (the mode changed). */
  abandon() {
    const was = this.state;
    this.reset();
    if (was !== 'idle') this.emit('cancel');
  }
}

class Capture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.mode = 'off';
    this.frame = new Float32Array(FRAME);
    this.filled = 0;
    // Resampling state (input rate → 16 kHz), box-filtered.
    this.step = sampleRate / RATE;
    this.acc = 0;
    this.accCount = 0;
    this.phase = 0;
    this.recorded = [];
    this.sinceLevel = 0;
    this.detector = new Detector((type, extra) => {
      if (extra && extra.pcm) this.port.postMessage({ type, pcm: extra.pcm }, [extra.pcm.buffer]);
      else this.port.postMessage({ type });
    });
    this.port.onmessage = (event) => {
      const message = event.data;
      if (message.type === 'mode') {
        this.detector.abandon();
        this.mode = message.mode;
        this.recorded = [];
      } else if (message.type === 'playback') {
        this.detector.setPlayback(message.level);
      } else if (message.type === 'pause') {
        // Between 0.3 and 3 seconds of silence end an utterance.
        this.detector.pause = Math.max(15, Math.min(150, Math.round(message.ms / 20)));
      }
    };
  }

  onFrame(frame) {
    const pcm = new Int16Array(FRAME);
    for (let i = 0; i < FRAME; i++) pcm[i] = Math.max(-32768, Math.min(32767, Math.round(frame[i] * 32767)));
    let rms;
    if (this.mode === 'vad') {
      rms = this.detector.push(frame, pcm);
    } else {
      let sum = 0;
      for (let i = 0; i < FRAME; i++) sum += frame[i] * frame[i];
      rms = Math.sqrt(sum / FRAME);
      if (this.mode === 'record') {
        this.recorded.push(pcm);
        if (this.recorded.length >= TUNING.flushFrames) {
          const all = new Int16Array(this.recorded.length * FRAME);
          this.recorded.forEach((part, i) => all.set(part, i * FRAME));
          this.recorded = [];
          this.port.postMessage({ type: 'audio', pcm: all }, [all.buffer]);
        }
      }
    }
    if (++this.sinceLevel >= 4) {
      this.sinceLevel = 0;
      this.port.postMessage({ type: 'level', rms, state: this.mode === 'vad' ? this.detector.state : 'idle' });
    }
  }

  process(inputs) {
    const input = inputs[0] && inputs[0][0];
    if (!input) return true;
    for (let i = 0; i < input.length; i++) {
      // Average the input samples that fall into one output sample.
      this.acc += input[i];
      this.accCount++;
      this.phase += 1;
      if (this.phase >= this.step) {
        this.phase -= this.step;
        this.frame[this.filled++] = this.acc / this.accCount;
        this.acc = 0;
        this.accCount = 0;
        if (this.filled === FRAME) {
          this.onFrame(this.frame);
          this.filled = 0;
        }
      }
    }
    return true;
  }
}

registerProcessor('shepherd-capture', Capture);
