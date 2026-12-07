// Signing in: passkeys only. These tests use their own browser state and a
// virtual authenticator, so they do not disturb the shared login.
import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import { composer, idleSession, navigation, openSession, said } from '../support';
import { registrationToken } from '../global-setup';
import { STATE_FILE } from '../playwright.config';

test.use({ storageState: { cookies: [], origins: [] } });

async function withAuthenticator(context: BrowserContext, page: Page) {
  const cdp = await context.newCDPSession(page);
  await cdp.send('WebAuthn.enable');
  await cdp.send('WebAuthn.addVirtualAuthenticator', {
    options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
}

test('the app and its API are closed to visitors', async ({ page, request }) => {
  expect((await request.get('/api/bootstrap')).status()).toBe(401);
  expect((await request.get('/api/live')).status()).toBe(401);
  expect((await request.get('/api/sessions')).status()).toBe(401);
  await page.goto('/#/settings');
  await expect(page.getByRole('heading', { name: 'Coding Shepherd' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
  await expect(page.getByRole('complementary')).toHaveCount(0);
});

test('a new device registers with a token, signs out and signs in again', async ({ page, context }) => {
  await withAuthenticator(context, page);
  await page.goto('/');
  await page.getByRole('button', { name: 'New device? Use a registration token' }).click();

  // A wrong token is refused.
  await page.getByLabel('Registration token').fill('AAAA-AAAA-AAAA-AAAA');
  await page.getByRole('button', { name: 'Create passkey' }).click();
  await expect(page.getByRole('alert')).toContainText('that registration token is not valid');

  await page.getByLabel('Registration token').fill(registrationToken());
  await page.getByRole('button', { name: 'Create passkey' }).click();
  await expect(navigation(page)).toBeVisible();

  // The new passkey is listed, and can be removed since it is not the only one.
  await page.goto('/#/settings');
  const passkeys = page.getByRole('region', { name: 'Passkeys' });
  await expect(passkeys.locator('li')).toHaveCount(2);
  await expect(passkeys.getByRole('button', { name: 'Remove this passkey' }).first()).toBeEnabled();

  await page.getByRole('button', { name: 'Sign out', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
  expect((await page.request.get('/api/bootstrap')).status()).toBe(401);

  await page.getByRole('button', { name: 'Sign in with passkey' }).click();
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();

  // The passkey this browser signed in with is marked. Removing it ends the
  // sign-in at once: the page, and what the server was still sending it.
  const own = passkeys.locator('li').filter({ hasText: 'this sign-in' });
  await expect(own).toHaveCount(1);
  await expect(own).toContainText('last used');
  const live = await page.evaluate(async () => {
    const response = await fetch('/api/live');
    const reader = response.body!.getReader();
    await reader.read();
    // Resolves when the server ends the stream.
    (window as any).liveEnded = (async () => {
      for (;;) if ((await reader.read()).done) return true;
    })();
    return response.status;
  });
  expect(live).toBe(200);
  let question = '';
  page.once('dialog', (dialog) => {
    question = dialog.message();
    void dialog.accept();
  });
  await own.getByRole('button', { name: 'Remove this passkey' }).click();
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
  expect(question).toContain('you will be signed out');
  expect(await page.evaluate(() => (window as any).liveEnded)).toBe(true);
  expect((await page.request.get('/api/bootstrap')).status()).toBe(401);
});

test('a sign-in that runs out asks for the passkey and work carries on where it was', async ({ page, context, browser }) => {
  // A session to work in, made with the shared sign-in.
  const owner = await browser.newContext({ storageState: STATE_FILE });
  const session = await idleSession(owner.request, 'sign-in-ends');
  await owner.close();

  await withAuthenticator(context, page);
  await page.clock.install();
  await page.goto('/');
  await page.getByRole('button', { name: 'New device? Use a registration token' }).click();
  await page.getByLabel('Registration token').fill(registrationToken());
  await page.getByRole('button', { name: 'Create passkey' }).click();
  await expect(navigation(page)).toBeVisible();
  const prompt = page.getByRole('dialog', { name: 'Sign in again' });
  const cookie = async () => (await context.cookies()).find((c) => c.name === 'shepherd_session')!;
  const first = await cookie();
  // Time is the page's own here, so the server has to be told: when four
  // hours have really passed, the browser has dropped the cookie by itself.
  const forget = () => context.clearCookies({ name: 'shepherd_session' });
  // The browser forgets the cookie when the sign-in ends: four hours.
  expect(first.expires - Date.now() / 1000).toBeGreaterThan(4 * 3600 - 120);
  expect(first.expires - Date.now() / 1000).toBeLessThanOrEqual(4 * 3600);

  // Half-way through a message when the four hours are over.
  await openSession(page, session.id);
  await composer(page).fill('half a thought');
  await page.clock.fastForward('03:59:00');
  await expect(prompt).toHaveCount(0);
  await page.clock.fastForward('02:00');
  await forget();
  await expect(prompt).toBeVisible();
  await expect(prompt).toContainText('Everything is as you left it');
  // Nothing went away, and the keyboard is still in the message.
  await expect(navigation(page)).toBeVisible();
  await expect(composer(page)).toBeFocused();
  await expect(composer(page)).toHaveValue('half a thought');

  // The message is finished and sent: it waits for the passkey, and goes.
  await page.keyboard.type(', finished');
  await composer(page).press('Enter');
  await expect(prompt).toBeVisible();
  await expect(said(page).filter({ hasText: 'half a thought, finished' })).toHaveCount(0);
  await prompt.getByRole('button', { name: 'Continue' }).click();
  await expect(prompt).toHaveCount(0);
  await expect(said(page).filter({ hasText: 'half a thought, finished' })).toHaveCount(1);
  // It is a new sign-in, and updates flow again.
  const second = await cookie();
  expect(second.value).not.toBe(first.value);
  await expect(page.locator('.conn-live')).toBeVisible();

  // The machine slept through the end (no timer fired) and the server said
  // no to what was done next: the same prompt, and the same happy end.
  await page.clock.setSystemTime(await page.evaluate(() => Date.now() + 5 * 3600e3));
  await forget();
  await composer(page).fill('after a long sleep');
  await composer(page).press('Enter');
  await expect(prompt).toBeVisible();
  // A passkey prompt that is dismissed is said, and can be tried again.
  await page.evaluate(() => {
    const real = navigator.credentials.get.bind(navigator.credentials);
    navigator.credentials.get = () => {
      navigator.credentials.get = real;
      return Promise.reject(new DOMException('no', 'NotAllowedError'));
    };
  });
  await prompt.getByRole('button', { name: 'Continue' }).click();
  await expect(prompt.getByRole('alert')).toContainText('dismissed or timed out');
  await prompt.getByRole('button', { name: 'Continue' }).click();
  await expect(prompt).toHaveCount(0);
  await expect(said(page).filter({ hasText: 'after a long sleep' })).toHaveCount(1);

  // Another tab that was waiting too carries on without a passkey of its
  // own. (The clock is the browser's: it runs for both tabs.)
  const other = await context.newPage();
  await other.goto('/#/settings');
  await expect(other.getByRole('heading', { name: 'Settings' })).toBeVisible();
  const otherPrompt = other.getByRole('dialog', { name: 'Sign in again' });
  await page.clock.fastForward('04:01:00');
  await forget();
  await expect(otherPrompt).toBeVisible();
  await expect(prompt).toBeVisible();
  await prompt.getByRole('button', { name: 'Continue' }).click();
  await expect(prompt).toHaveCount(0);
  await expect(otherPrompt).toHaveCount(0);

  // Being signed out from elsewhere is not running out: the app goes away.
  await other.close();
  await page.request.post('/api/auth/logout', { headers: { origin: new URL(page.url()).origin } });
  await composer(page).fill('too late');
  await composer(page).press('Enter');
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
  await expect(prompt).toHaveCount(0);

  // "Sign out" on the prompt does the same, for who is done for the day.
  await page.getByRole('button', { name: 'Sign in with passkey' }).click();
  await expect(navigation(page)).toBeVisible();
  await page.clock.fastForward('04:01:00');
  await forget();
  await prompt.getByRole('button', { name: 'Sign out' }).click();
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();

  // Leave the account as it was found: without this test's passkey.
  await page.getByRole('button', { name: 'Sign in with passkey' }).click();
  await page.goto('/#/settings');
  page.once('dialog', (dialog) => void dialog.accept());
  await page.getByRole('region', { name: 'Passkeys' }).locator('li').filter({ hasText: 'this sign-in' }).getByRole('button', { name: 'Remove this passkey' }).click();
  await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
});
