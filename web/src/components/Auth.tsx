// Sign-in and first-time registration, and signing in again when a sign-in
// ran out under someone who was working.

import { useEffect, useRef, useState } from 'react';
import { errorMessage } from '../api';
import { continueSignIn, signOut, start, useStore } from '../store';
import { Banner, Button, Field } from '../ui';
import { passkeysSupported, registerWithToken, signIn } from '../webauthn';

export function Auth() {
  const auth = useStore((s) => s.auth);
  const serverOrigin = useStore((s) => s.serverOrigin);
  const [mode, setMode] = useState<'default' | 'token'>('default');
  const [token, setToken] = useState('');
  const [name, setName] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const setup = auth === 'setup';
  const showToken = setup || mode === 'token';
  // Passkeys are bound to one address; using another cannot work.
  const wrongOrigin = serverOrigin && serverOrigin !== location.origin.toLowerCase();

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError('');
    try {
      await action();
      await start();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="auth">
      <div className="auth-card">
        <img src="/favicon.svg" alt="" width="56" height="56" />
        <h1>Coding Shepherd</h1>
        {wrongOrigin ? (
          <Banner kind="error">
            This server is configured for <a href={serverOrigin}>{serverOrigin}</a>. Open it there — passkeys are tied to that address. (To use this address instead, restart the server with <code>--public-url {location.origin}</code>.)
          </Banner>
        ) : !passkeysSupported() ? (
          <Banner kind="error">This browser cannot use passkeys here. Passkeys need a current browser and HTTPS (or localhost).</Banner>
        ) : showToken ? (
          <form
            onSubmit={(event) => {
              event.preventDefault();
              void run(() => registerWithToken(token, name));
            }}
          >
            <p className="muted">
              {setup
                ? 'Welcome. To create the owner account, enter the registration token shown in the server’s terminal, then create a passkey.'
                : 'Add this device with a registration token. Create one by running “shepherd token” on the server.'}
            </p>
            <Field label="Registration token">
              <input value={token} onChange={(event) => setToken(event.target.value)} placeholder="XXXX-XXXX-XXXX-XXXX" autoFocus autoComplete="off" spellCheck={false} className="token-input" />
            </Field>
            {setup && (
              <Field label="Your name">
                <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Shown on your passkey" autoComplete="name" />
              </Field>
            )}
            <Button variant="filled" type="submit" icon="key" busy={busy} disabled={token.replace(/[^a-z0-9]/gi, '').length < 16}>
              Create passkey
            </Button>
            {!setup && (
              <button type="button" className="link" onClick={() => setMode('default')}>
                Back to sign-in
              </button>
            )}
          </form>
        ) : (
          <>
            <p className="muted">Sign in with the passkey on this device.</p>
            <Button variant="filled" icon="key" busy={busy} onClick={() => run(signIn)} autoFocus>
              Sign in with passkey
            </Button>
            <button type="button" className="link" onClick={() => setMode('token')}>
              New device? Use a registration token
            </button>
          </>
        )}
        {error && <Banner kind="error">{error}</Banner>}
      </div>
    </div>
  );
}

/**
 * The sign-in ran out while the app was open. A small prompt on top of the
 * app, which stays as it was: nothing is covered or cleared, a text being
 * written can be finished, and whatever is done meanwhile happens once the
 * passkey has been shown.
 *
 * Not a modal dialog on purpose: it must not take the keyboard away from
 * someone in the middle of a sentence.
 */
export function SignInAgain() {
  const ended = useStore((s) => s.signInEnded);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const button = useRef<HTMLDivElement>(null);
  useEffect(() => {
    setError('');
    // The keyboard goes to the prompt only when it was nowhere else.
    if (ended && (!document.activeElement || document.activeElement === document.body)) button.current?.querySelector('button')?.focus();
  }, [ended]);
  if (!ended) return null;

  const again = async () => {
    setBusy(true);
    setError('');
    try {
      await continueSignIn();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="sign-in-again" role="dialog" aria-label="Sign in again">
      <div className="sign-in-again-text">
        <strong>Your sign-in has ended</strong>
        <span className="muted">Everything is as you left it. Use your passkey to carry on.</span>
      </div>
      <div className="sign-in-again-actions" ref={button}>
        <Button variant="filled" icon="key" busy={busy} onClick={() => void again()}>
          Continue
        </Button>
        <button type="button" className="link" onClick={() => void signOut()}>
          Sign out
        </button>
      </div>
      {error && <Banner kind="error">{error}</Banner>}
    </div>
  );
}
