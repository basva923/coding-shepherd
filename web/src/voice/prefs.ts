// How voice sounds and behaves in this browser.

export interface VoicePrefs {
  voice: string;
  speed: number;
  /** How long a pause ends your turn, in milliseconds. */
  pause: number;
  /** A soft tone when what you said was taken in. */
  sounds: boolean;
}

/** The pauses that can be chosen: how long you may think before your turn is over. */
export const PAUSES: { ms: number; label: string }[] = [
  { ms: 500, label: 'Quick' },
  { ms: 700, label: 'Normal' },
  { ms: 1100, label: 'Patient' },
];

const DEFAULTS: VoicePrefs = { voice: '', speed: 1, pause: 700, sounds: true };

export function loadPrefs(): VoicePrefs {
  try {
    return { ...DEFAULTS, ...JSON.parse(localStorage.getItem('shepherd.voice') ?? '{}') };
  } catch {
    return DEFAULTS;
  }
}

export function savePrefs(prefs: VoicePrefs) {
  localStorage.setItem('shepherd.voice', JSON.stringify(prefs));
}
