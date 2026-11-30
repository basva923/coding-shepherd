// Microphone capture with a small energy-based voice activity detector.
// Runs on the audio thread. Output is always 16 kHz mono 16-bit PCM.
//
// Modes (set with {type: 'mode', mode}):
//   'off'    – drop everything
//   'record' – forward all audio (push-to-talk dictation)
//   'vad'    – forward only speech, framed by 'start' / 'end' messages
//
// While the app is playing speech ({type: 'playing', value: true}) the
// detector is made less sensitive so that residual echo of our own voice
// does not count as the user interrupting.

const TARGET_RATE = 16000;
const FRAME = 320; // 20 ms at 16 kHz
const PRE_ROLL_FRAMES = 15; // 300 ms kept from before speech was detected
const HANG_FRAMES = 40; // 800 ms of silence ends an utterance
const MIN_SPEECH_FRAMES = 12; // utterances under 240 ms are noise
const MAX_FRAMES = 50 * 60; // 60 s hard limit
const FLUSH_FRAMES = 5; // post audio every 100 ms

class Capture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.mode = 'off';
    this.playing = false;
    this.frame = new Float32Array(FRAME);
    this.filled = 0;
    // Resampling state (input rate → 16 kHz), box-filtered.
    this.step = sampleRate / TARGET_RATE;
    this.acc = 0;
    this.accCount = 0;
    this.phase = 0;
    // Detector state.
    this.floor = 0.004;
    this.speaking = false;
    this.onset = 0;
    this.silence = 0;
    this.speechFrames = 0;
    this.totalFrames = 0;
    this.preRoll = [];
    this.pending = [];
    this.sinceLevel = 0;
    this.port.onmessage = (event) => {
      const message = event.data;
      if (message.type === 'mode') {
        if (this.speaking) this.finish(true);
        this.mode = message.mode;
        this.preRoll = [];
        this.pending = [];
      } else if (message.type === 'playing') {
        this.playing = message.value;
      }
    };
  }

  flush() {
    if (this.pending.length === 0) return;
    const pcm = new Int16Array(this.pending.length * FRAME);
    this.pending.forEach((frame, i) => pcm.set(frame, i * FRAME));
    this.pending = [];
    this.port.postMessage({ type: 'audio', pcm }, [pcm.buffer]);
  }

  finish(discard) {
    const tooShort = this.speechFrames < MIN_SPEECH_FRAMES;
    if (discard || tooShort) {
      this.pending = [];
      this.port.postMessage({ type: 'discard' });
    } else {
      this.flush();
      this.port.postMessage({ type: 'end' });
    }
    this.speaking = false;
    this.onset = 0;
    this.silence = 0;
    this.speechFrames = 0;
    this.totalFrames = 0;
  }

  onFrame(frame) {
    let sum = 0;
    for (let i = 0; i < FRAME; i++) sum += frame[i] * frame[i];
    const rms = Math.sqrt(sum / FRAME);

    if (++this.sinceLevel >= 4) {
      this.sinceLevel = 0;
      this.port.postMessage({ type: 'level', rms, speaking: this.speaking });
    }
    if (this.mode === 'off') return;

    const pcm = new Int16Array(FRAME);
    for (let i = 0; i < FRAME; i++) pcm[i] = Math.max(-32768, Math.min(32767, Math.round(frame[i] * 32767)));

    if (this.mode === 'record') {
      this.pending.push(pcm);
      if (this.pending.length >= FLUSH_FRAMES) this.flush();
      return;
    }

    // --- vad ---
    const threshold = Math.max(0.012, this.floor * 3.2) * (this.playing ? 2.4 : 1);
    if (!this.speaking) {
      // Track the room's noise floor: follow drops quickly, rises slowly.
      this.floor = rms < this.floor ? this.floor * 0.9 + rms * 0.1 : this.floor * 0.995 + rms * 0.005;
      this.preRoll.push(pcm);
      if (this.preRoll.length > PRE_ROLL_FRAMES) this.preRoll.shift();
      this.onset = rms > threshold ? this.onset + 1 : 0;
      if (this.onset >= (this.playing ? 9 : 3)) {
        this.speaking = true;
        this.silence = 0;
        this.speechFrames = this.onset;
        this.totalFrames = this.preRoll.length;
        this.pending = this.preRoll;
        this.preRoll = [];
        this.port.postMessage({ type: 'start' });
      }
      return;
    }
    this.pending.push(pcm);
    this.totalFrames++;
    if (rms > threshold * 0.6) {
      this.silence = 0;
      this.speechFrames++;
    } else {
      this.silence++;
    }
    if (this.pending.length >= FLUSH_FRAMES) this.flush();
    if (this.silence >= HANG_FRAMES || this.totalFrames >= MAX_FRAMES) this.finish(false);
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
