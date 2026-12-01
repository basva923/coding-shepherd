// Dictation: record until told to stop, and get the text.

import { api } from '../api';
import { Mic, joinPcm } from './capture';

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
    const pcm = joinPcm(this.chunks);
    this.chunks = [];
    if (pcm.length < 16000 * 0.3) return '';
    return api.transcribe(pcm);
  }
}
