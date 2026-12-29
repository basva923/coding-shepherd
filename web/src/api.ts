// Thin fetch wrapper. Every failure becomes an ApiError with the server's
// own message, so the UI can show it as is.

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/**
 * What the app does about a sign-in that is no longer good. Sign-ins end
 * after a few hours, and that must not cost the person what they were doing:
 * a request that runs into the end waits here and is then made again.
 */
export interface SignInGate {
  /** Set while the sign-in has ended and the passkey is being asked for: resolves when there is a new one, rejects when the person signs out instead. */
  waiting(): Promise<void> | null;
  /** The server refused a request for want of a sign-in. As `waiting`; null when there is nothing to wait for. */
  refused(): Promise<void> | null;
}

let gate: SignInGate = { waiting: () => null, refused: () => null };
export function setSignInGate(to: SignInGate) {
  gate = to;
}

const signInNeeded = () => new ApiError(401, 'Sign in to continue.');

/**
 * Every request to the server goes through here, so that the end of a
 * sign-in is handled in one place and the same for all of them.
 *
 * - A request that changes something is something the person did. While
 *   the passkey is being asked for it waits, and happens once they are back.
 * - A request that only reads fails at once while waiting: pages refresh
 *   themselves on timers, and those must not pile up behind the prompt.
 * - A request that finds out (a 401) waits and is made once more.
 *
 * The sign-in endpoints themselves are exempt: they are how one gets in.
 */
async function send(path: string, init: RequestInit = {}): Promise<Response> {
  const open = path.startsWith('/api/auth/');
  const reads = !init.method || init.method === 'GET';
  for (let attempt = 0; ; attempt++) {
    const waiting = open ? null : gate.waiting();
    if (waiting) {
      if (reads && attempt === 0) throw signInNeeded();
      await waiting.catch(() => Promise.reject(signInNeeded()));
    }
    let response: Response;
    try {
      response = await fetch(path, { credentials: 'same-origin', ...init });
    } catch (error) {
      if (init.signal?.aborted) throw error;
      throw new ApiError(0, 'The server cannot be reached.');
    }
    if (response.status !== 401 || open) return response;
    const again = attempt === 0 ? gate.refused() : null;
    if (!again) return response;
    await again.catch(() => Promise.reject(signInNeeded()));
  }
}

/** The server's own message for a response that is not a success. */
async function failure(response: Response, fallback: string): Promise<ApiError> {
  const data = await response.json().catch(() => null);
  return new ApiError(response.status, data?.error ?? `${fallback} (${response.status})`);
}

const json = (body: unknown): RequestInit => ({ headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
const bytes = (body: BodyInit): RequestInit => ({ method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body });

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const response = await send(path, { method, ...(body === undefined ? {} : json(body)) });
  if (!response.ok) throw await failure(response, 'Request failed');
  // An empty answer is a valid one.
  return (await response.json().catch(() => null)) as T;
}

export const api = {
  get: <T>(path: string) => request<T>('GET', path),
  post: <T>(path: string, body: unknown = {}) => request<T>('POST', path, body),
  patch: <T>(path: string, body: unknown) => request<T>('PATCH', path, body),
  put: <T>(path: string, body: unknown) => request<T>('PUT', path, body),
  delete: <T>(path: string) => request<T>('DELETE', path),

  /** Upload a file as the raw request body. */
  async upload<T>(path: string, file: Blob): Promise<T> {
    const response = await send(path, bytes(file));
    if (!response.ok) throw await failure(response, 'Upload failed');
    return (await response.json()) as T;
  },

  /**
   * Fetch raw bytes (for previews; downloads use a plain link). At most
   * `max` of them: a download has no size up front, and a preview is not
   * worth any amount of memory.
   */
  async blob(path: string, type: string, max = Infinity, signal?: AbortSignal): Promise<Blob> {
    const response = await send(path, { signal });
    if (!response.ok) throw await failure(response, 'Request failed');
    const parts: BlobPart[] = [];
    const reader = response.body!.getReader();
    for (let size = 0; ; ) {
      // A download that breaks off half way is an error, not a short file.
      const { done, value } = await reader.read().catch(() => Promise.reject(new ApiError(0, 'The download was cut short.')));
      if (done) break;
      size += value.length;
      if (size > max) {
        void reader.cancel();
        throw new ApiError(413, 'This file is too large to show here.');
      }
      parts.push(value as BlobPart);
    }
    // The server sends every file as an opaque download; the type is ours.
    return new Blob(parts, { type });
  },

  /** An answer that goes on: for the caller to read, until `signal`. */
  async stream(path: string, signal: AbortSignal): Promise<Response> {
    const response = await send(path, { signal });
    if (!response.ok) throw await failure(response, 'Request failed');
    return response;
  },

  /** Raw 16 kHz mono PCM16 → transcript. */
  async transcribe(pcm: Int16Array): Promise<string> {
    const response = await send('/api/voice/stt', bytes(pcm.buffer as ArrayBuffer));
    if (!response.ok) throw await failure(response, 'Transcription failed');
    return (await response.json()).text as string;
  },

  /** Text → WAV bytes. */
  async speak(text: string, voice: string, speed: number): Promise<ArrayBuffer> {
    const response = await send('/api/voice/tts', { method: 'POST', ...json({ text, voice, speed }) });
    if (!response.ok) throw await failure(response, 'Speech synthesis failed');
    return response.arrayBuffer();
  },
};

export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}
