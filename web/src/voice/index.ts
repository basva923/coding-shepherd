// Voice in the browser: microphone capture (capture.ts), dictation
// (dictation.ts), playback of speech (playback.ts) and the hands-free live
// conversation (live.ts). The heavy lifting — recognising and making
// speech, and deciding whose turn it is — happens on the server.

export { Dictation } from './dictation';
export { LIVE_LABEL, currentLive, endLive, interruptLive, muteLive, speak, startLive, stopSpeaking, useLive, type Live, type LivePhase, type LiveSnapshot } from './live';
export { PAUSES, loadPrefs, savePrefs, type VoicePrefs } from './prefs';
