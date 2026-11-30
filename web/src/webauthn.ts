// Passkey ceremonies: convert between the server's base64url JSON and the
// ArrayBuffers the WebAuthn browser API wants.

import { api } from './api';

const toBytes = (text: string): Uint8Array<ArrayBuffer> => {
  const padded = text.replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(text.length / 4) * 4, '=');
  const raw = atob(padded);
  const bytes = new Uint8Array(new ArrayBuffer(raw.length));
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes;
};

const toText = (buffer: ArrayBuffer): string => {
  let raw = '';
  for (const byte of new Uint8Array(buffer)) raw += String.fromCharCode(byte);
  return btoa(raw).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
};

export function passkeysSupported(): boolean {
  return typeof window.PublicKeyCredential === 'function' && window.isSecureContext;
}

/** WebAuthn errors are cryptic; say what actually happened. */
function explain(error: unknown): Error {
  if (error instanceof DOMException) {
    if (error.name === 'NotAllowedError') return new Error('The passkey prompt was dismissed or timed out.');
    if (error.name === 'InvalidStateError') return new Error('This device already has a passkey for this account.');
    if (error.name === 'SecurityError') return new Error('This address does not match the one the server is configured for.');
  }
  return error instanceof Error ? error : new Error(String(error));
}

interface CreationStart {
  flow: string;
  options: any;
}

async function createCredential(start: CreationStart): Promise<{ client_data: string; attestation: string }> {
  const options = start.options;
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.create({
      publicKey: {
        ...options,
        challenge: toBytes(options.challenge),
        user: { ...options.user, id: toBytes(options.user.id) },
        excludeCredentials: (options.excludeCredentials ?? []).map((c: any) => ({ ...c, id: toBytes(c.id) })),
      },
    });
  } catch (error) {
    throw explain(error);
  }
  if (!credential) throw new Error('No passkey was created.');
  const response = (credential as PublicKeyCredential).response as AuthenticatorAttestationResponse;
  return { client_data: toText(response.clientDataJSON), attestation: toText(response.attestationObject) };
}

function deviceLabel(): string {
  const ua = navigator.userAgent;
  const os = /Android/.test(ua) ? 'Android' : /iPhone|iPad/.test(ua) ? 'iOS' : /Mac OS X/.test(ua) ? 'macOS' : /Windows/.test(ua) ? 'Windows' : /Linux/.test(ua) ? 'Linux' : 'Device';
  const browser = /Edg\//.test(ua) ? 'Edge' : /Firefox\//.test(ua) ? 'Firefox' : /Chrome\//.test(ua) ? 'Chrome' : /Safari\//.test(ua) ? 'Safari' : 'Browser';
  return `${browser} on ${os}`;
}

/** First sign-up, or adding a device, with a registration token. */
export async function registerWithToken(token: string, name: string): Promise<void> {
  const start = await api.post<CreationStart>('/api/auth/register/start', { token, name });
  const created = await createCredential(start);
  await api.post('/api/auth/register/finish', { flow: start.flow, token, label: deviceLabel(), ...created });
}

/** Add a passkey to the signed-in account. */
export async function addPasskey(): Promise<void> {
  const start = await api.post<CreationStart>('/api/auth/passkeys/start');
  const created = await createCredential(start);
  await api.post('/api/auth/passkeys/finish', { flow: start.flow, label: deviceLabel(), ...created });
}

export async function signIn(): Promise<void> {
  const start = await api.post<{ flow: string; options: any }>('/api/auth/login/start');
  let credential: Credential | null;
  try {
    credential = await navigator.credentials.get({
      publicKey: { ...start.options, challenge: toBytes(start.options.challenge), allowCredentials: [] },
    });
  } catch (error) {
    throw explain(error);
  }
  if (!credential) throw new Error('No passkey was chosen.');
  const publicKey = credential as PublicKeyCredential;
  const response = publicKey.response as AuthenticatorAssertionResponse;
  await api.post('/api/auth/login/finish', {
    flow: start.flow,
    id: toText(publicKey.rawId),
    client_data: toText(response.clientDataJSON),
    authenticator_data: toText(response.authenticatorData),
    signature: toText(response.signature),
  });
}
