// Creates the owner account on the throwaway server (with a software
// passkey, over the API) and saves the signed-in browser state every test
// starts from. The sign-in pages themselves are tested in auth.spec.ts.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { BASE_URL, BIN_DIR, DATA_DIR, STATE_FILE } from './playwright.config';
// A plain JavaScript module, shared with scripts/smoke.mjs.
import { Passkey } from '../scripts/passkey.mjs';

export function registrationToken(): string {
  const out = execFileSync(`${BIN_DIR}/shepherd`, ['token', '--data-dir', DATA_DIR], { encoding: 'utf8' });
  const token = /[A-Z0-9]{4}(-[A-Z0-9]{4}){3}/.exec(out)?.[0];
  if (!token) throw new Error(`no registration token in: ${out}`);
  return token;
}

export default async function globalSetup() {
  const token = registrationToken();
  const passkey = new Passkey(BASE_URL);
  const post = async (path: string, body: unknown) => {
    const response = await fetch(BASE_URL + path, { method: 'POST', headers: { origin: BASE_URL, 'content-type': 'application/json' }, body: JSON.stringify(body) });
    if (!response.ok) throw new Error(`${path}: ${response.status} ${await response.text()}`);
    return { json: await response.json(), cookie: response.headers.get('set-cookie') };
  };
  const started = await post('/api/auth/register/start', { token, name: 'Tester' });
  const finished = await post('/api/auth/register/finish', { flow: started.json.flow, token, ...passkey.create(started.json.options), label: 'software key' });
  const [name, value] = finished.cookie!.split(';')[0]!.split('=');
  const state = {
    cookies: [{ name: name!, value: value!, domain: 'localhost', path: '/', expires: Date.now() / 1000 + 86400, httpOnly: true, secure: false, sameSite: 'Strict' as const }],
    origins: [],
  };
  fs.writeFileSync(STATE_FILE, JSON.stringify(state));

  // The built-in worker also offers a scripted Claude Code (fake-claude.mjs);
  // the tests that are not about an agent use the scripted mock agent.
  const cookie = `${name}=${value}`;
  const settings = await (await fetch(`${BASE_URL}/api/settings`, { headers: { cookie } })).json();
  const saved = await fetch(`${BASE_URL}/api/settings`, {
    method: 'PUT',
    headers: { cookie, origin: BASE_URL, 'content-type': 'application/json' },
    body: JSON.stringify({ ...settings.settings, session_agent: 'mock', shepherd_agent: 'mock' }),
  });
  if (!saved.ok) throw new Error(`settings: ${saved.status} ${await saved.text()}`);
}
