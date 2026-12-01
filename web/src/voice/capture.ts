// The microphone: capture, and the detector on the audio thread that says
// when someone speaks (`public/vad-worklet.js`, which documents its messages).

export type MicMessage =
  | { type: 'audio'; pcm: Int16Array }
  | { type: 'onset' }
  | { type: 'speech' }
  | { type: 'cancel' }
  | { type: 'end' }
  | { type: 'level'; rms: number; state: 'idle' | 'onset' | 'speech' };

/** How loud our own voice is right now, for the detector: its echo is in the microphone. */
export type PlaybackLevel = 'none' | 'full' | 'ducked';

export class Mic {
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

  /** `off`: hear nothing. `record`: everything. `vad`: utterances. */
  setMode(mode: 'off' | 'record' | 'vad') {
    this.node?.port.postMessage({ type: 'mode', mode });
  }

  setPlayback(level: PlaybackLevel) {
    this.node?.port.postMessage({ type: 'playback', level });
  }

  /** How long a pause ends an utterance. */
  setPause(ms: number) {
    this.node?.port.postMessage({ type: 'pause', ms });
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

/** The parts of a recording as one. */
export function joinPcm(chunks: Int16Array[]): Int16Array {
  const pcm = new Int16Array(chunks.reduce((sum, chunk) => sum + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    pcm.set(chunk, offset);
    offset += chunk.length;
  }
  return pcm;
}
