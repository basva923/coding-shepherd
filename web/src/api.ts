// Thin fetch wrapper. Every failure becomes an ApiError with the server's
// own message, so the UI can show it as is.

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

let onUnauthorized: () => void = () => {};
export function setUnauthorizedHandler(handler: () => void) {
  onUnauthorized = handler;
}

async function request<T>(method: string, path: string, body?: unknown, init?: RequestInit): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      method,
      credentials: 'same-origin',
      headers: body === undefined ? undefined : { 'content-type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      ...init,
    });
  } catch {
    throw new ApiError(0, 'The server cannot be reached.');
  }
  if (response.status === 401 && !path.startsWith('/api/auth/')) onUnauthorized();
  const text = await response.text();
  let data: any = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    /* non-JSON error page */
  }
  if (!response.ok) throw new ApiError(response.status, data?.error ?? `Request failed (${response.status})`);
  return data as T;
}

export const api = {
  get: <T>(path: string) => request<T>('GET', path),
  post: <T>(path: string, body: unknown = {}) => request<T>('POST', path, body),
  patch: <T>(path: string, body: unknown) => request<T>('PATCH', path, body),
  put: <T>(path: string, body: unknown) => request<T>('PUT', path, body),
  delete: <T>(path: string) => request<T>('DELETE', path),

  /** Upload a file as the raw request body. */
  async upload<T>(path: string, file: Blob): Promise<T> {
    let response: Response;
    try {
      response = await fetch(path, { method: 'POST', credentials: 'same-origin', headers: { 'content-type': 'application/octet-stream' }, body: file });
    } catch {
      throw new ApiError(0, 'The server cannot be reached.');
    }
    const data = await response.json().catch(() => null);
    if (!response.ok) throw new ApiError(response.status, data?.error ?? `Upload failed (${response.status})`);
    return data as T;
  },

  /**
   * Fetch raw bytes (for previews; downloads use a plain link). At most
   * `max` of them: a download has no size up front, and a preview is not
   * worth any amount of memory.
   */
  async blob(path: string, type: string, max = Infinity, signal?: AbortSignal): Promise<Blob> {
    let response: Response;
    try {
      response = await fetch(path, { credentials: 'same-origin', signal });
    } catch {
      throw new ApiError(0, 'The server cannot be reached.');
    }
    if (response.status === 401) onUnauthorized();
    if (!response.ok) {
      const data = await response.json().catch(() => null);
      throw new ApiError(response.status, data?.error ?? `Request failed (${response.status})`);
    }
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

  /** Raw 16 kHz mono PCM16 → transcript. */
  async transcribe(pcm: Int16Array): Promise<string> {
    const response = await fetch('/api/voice/stt', { method: 'POST', credentials: 'same-origin', headers: { 'content-type': 'application/octet-stream' }, body: pcm.buffer as ArrayBuffer });
    const data = await response.json().catch(() => null);
    if (!response.ok) throw new ApiError(response.status, data?.error ?? 'Transcription failed');
    return data.text as string;
  },

  /** Text → WAV bytes. */
  async speak(text: string, voice: string, speed: number): Promise<ArrayBuffer> {
    const response = await fetch('/api/voice/tts', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ text, voice, speed }),
    });
    if (!response.ok) {
      const data = await response.json().catch(() => null);
      throw new ApiError(response.status, data?.error ?? 'Speech synthesis failed');
    }
    return response.arrayBuffer();
  },
};

export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}
