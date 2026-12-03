// Signing in: passkeys only. These tests use their own browser state and a
// virtual authenticator, so they do not disturb the shared login.
import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import { navigation } from '../support';
import { registrationToken } from '../global-setup';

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
