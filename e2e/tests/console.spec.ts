// The terminal of a session: your own shell in its folder, in the page.
// (terminal.spec.ts is about conversations started in a terminal elsewhere.)
import { expect, test, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { api, composer, idleSession, openSession, trace } from '../support';
import { registrationToken } from '../global-setup';

const term = (page: Page) => page.locator('.term');
const lines = (page: Page) => page.locator('.term-line');
const keys = (page: Page) => page.getByRole('textbox', { name: 'Terminal' });

async function open(page: Page) {
  await page.getByRole('button', { name: 'Open a terminal' }).click();
  await expect(term(page)).toContainText('$');
}
async function run(page: Page, command: string) {
  await keys(page).focus();
  await page.keyboard.type(command);
  await page.keyboard.press('Enter');
}

/** Terminals still open when a test ends are closed: a server has a bounded number of them. */
const opened: string[] = [];
const session = async (...args: Parameters<typeof idleSession>) => {
  const made = await idleSession(...args);
  opened.push(made.id);
  return made;
};
test.afterEach(async ({ request }) => {
  for (const id of opened.splice(0)) {
    const { terminal } = await api<{ terminal: { id: string } | null }>(request, 'get', `/api/sessions/${id}/terminal`);
    if (terminal) await api(request, 'delete', `/api/terminals/${terminal.id}`);
  }
});

test('nothing opens a terminal but the button', async ({ page, request }) => {
  const { id } = await session(request, 'closed');
  await openSession(page, id, 'terminal');
  await expect(page.getByRole('button', { name: 'Open a terminal' })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('button', { name: 'Open a terminal' })).toBeVisible();
  await page.getByRole('tab', { name: 'Chat' }).click();
  await composer(page).fill('/terminal');
  await composer(page).press('Enter');
  await expect(page.getByRole('button', { name: 'Open a terminal' })).toBeVisible();
  expect((await api(request, 'get', `/api/sessions/${id}/terminal`)).terminal).toBeNull();
});

test('a shell in the folder of the session: typing, colours, control keys', async ({ page, request }) => {
  const { id, cwd } = await session(request, 'shell', { 'hello.txt': 'from a file\n' });
  await openSession(page, id, 'terminal');
  await open(page);
  await run(page, 'pwd; cat hello.txt');
  await expect(lines(page).filter({ hasText: 'from a file' })).toBeVisible();
  await expect(term(page)).toContainText(path.basename(cwd));

  // What is typed is for the shell: "g b" and "n" do nothing to the page.
  await run(page, 'echo g b n > made.txt');
  await expect.poll(() => fs.existsSync(path.join(cwd, 'made.txt')) && fs.readFileSync(path.join(cwd, 'made.txt'), 'utf8')).toBe('g b n\n');
  await expect(page).toHaveURL(/terminal$/);

  await run(page, "printf '\\033[1;31mred\\033[0m \\033[48;5;21mblue\\033[0m \\303\\251\\346\\274\\242!\\n'");
  await expect(lines(page).getByText('red', { exact: true }).last()).toHaveCSS('color', 'rgb(255, 146, 152)');
  await expect(lines(page).getByText('blue', { exact: true }).last()).toHaveCSS('background-color', 'rgb(0, 0, 255)');
  await expect(lines(page).filter({ hasText: 'é漢!' })).toBeVisible();

  // Ctrl+C ends what runs, not the shell.
  await run(page, 'sleep 100');
  await page.waitForTimeout(200);
  await page.keyboard.press('Control+c');
  await run(page, 'echo still $((40 + 2))');
  await expect(lines(page).filter({ hasText: 'still 42' })).toBeVisible();

  // Nothing of it is in the conversation, which is what the agent gets.
  expect(JSON.stringify(await trace(request, id))).not.toContain('from a file');
  const { entries } = await api<{ entries: { action: string; detail: string }[] }>(request, 'get', '/api/audit');
  expect(entries.some((entry) => entry.action === 'terminal.opened' && entry.detail.includes(id))).toBe(true);
  expect(JSON.stringify(entries)).not.toContain('hello.txt');
});

test('the shell knows the size of the window', async ({ page, request }) => {
  const { id } = await session(request, 'size');
  await openSession(page, id, 'terminal');
  await open(page);
  let asked = 0;
  const size = async () => {
    asked++;
    await run(page, `echo size-${asked}: $(stty size)`);
    const line = lines(page).filter({ hasText: new RegExp(`^size-${asked}: \\d`) });
    await expect(line).toHaveCount(1);
    return (await line.textContent())!.split(' ').slice(1).map(Number) as [number, number];
  };
  const [rows, cols] = await size();
  expect(await lines(page).count()).toBe(rows);
  expect(cols).toBeGreaterThan(90);
  await page.setViewportSize({ width: 1100, height: 600 });
  await expect.poll(() => lines(page).count()).toBeLessThan(rows);
  await page.waitForTimeout(200);
  const [fewer, narrower] = await size();
  expect(fewer).toBeLessThan(rows);
  expect(narrower).toBeLessThan(cols);
});

test('it goes on while another view or a reload is in between', async ({ page, request }) => {
  const { id } = await session(request, 'stays');
  await openSession(page, id, 'terminal');
  await open(page);
  await run(page, 'mark=kept; echo first-$mark');
  await expect(lines(page).filter({ hasText: /^first-kept/ })).toBeVisible();
  await page.getByRole('tab', { name: 'Chat' }).click();
  await expect(composer(page)).toBeVisible();
  await page.getByRole('tab', { name: 'Terminal' }).click();
  await run(page, 'echo second-$mark');
  await expect(lines(page).filter({ hasText: /^second-kept/ })).toHaveCount(1);
  await expect(lines(page).filter({ hasText: /^first-kept/ })).toHaveCount(1);

  await page.reload();
  await expect(lines(page).filter({ hasText: /^first-kept/ })).toHaveCount(1);
  await run(page, 'echo third-$mark');
  await expect(lines(page).filter({ hasText: /^third-kept/ })).toHaveCount(1);
});

test('what a program asked before is not answered again after a reload', async ({ page, request }) => {
  const { id } = await session(request, 'asked');
  await openSession(page, id, 'terminal');
  await open(page);
  // Asks where the cursor is; the answer is typed to `cat`, which shows it.
  await run(page, "printf '\\033[6n'; cat -v");
  await expect(term(page)).toContainText(/\^\[\[\d+;\d+R/);
  let typed = 0;
  page.on('request', (sent) => void (sent.url().endsWith('/input') && typed++));
  await page.reload();
  await expect(term(page)).toContainText(/\^\[\[\d+;\d+R/);
  await page.waitForTimeout(500);
  expect(typed).toBe(0);
});

test('a lot of output is drawn in time, and only the end of it is kept', async ({ page, request }) => {
  const { id } = await session(request, 'much');
  await openSession(page, id, 'terminal');
  await open(page);
  await run(page, 'seq 1 200000; echo all-$((1 + 1))-done');
  await expect(lines(page).filter({ hasText: /^all-2-done/ })).toBeVisible({ timeout: 20_000 });
  await expect(lines(page).filter({ hasText: /^200000$/ })).toHaveCount(1);
  expect(await lines(page).count()).toBeLessThan(2700);
  // Back up, and down again with the next key.
  const box = term(page);
  await page.keyboard.press('Shift+PageUp');
  await expect.poll(() => box.evaluate((el) => el.scrollHeight - el.clientHeight - el.scrollTop)).toBeGreaterThan(100);
  await page.keyboard.type('x');
  await expect.poll(() => box.evaluate((el) => el.scrollHeight - el.clientHeight - el.scrollTop)).toBeLessThan(5);
});

test('what a program prints is text, whatever it is', async ({ page, request }) => {
  const evil = [
    '<img src=x onerror="window.hacked=1"><script>window.hacked=1</script>\n',
    // The clipboard, the title, a link.
    '\x1b]52;c;aGFja2Vk\x07\x1b]0;hacked\x07\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07\n',
    // Questions whose answers would be typed: the title, a status string.
    '\x1b[21t\x1bP$q"p\x1b\\\x1b[>q\n',
    // Text that reads the other way round.
    'safe \u202egnp.exe\n',
    '\x1b[99999;99999H\x1b[99999Bend-of-it\n',
  ].join('');
  const { id } = await session(request, 'hostile', { 'evil.txt': evil });
  await openSession(page, id, 'terminal');
  await open(page);
  const sent: string[] = [];
  await run(page, 'cat evil.txt; echo over-$((1 + 1))');
  page.on('request', (one) => void (one.url().endsWith('/input') && sent.push(one.postData() ?? '')));
  await expect(lines(page).filter({ hasText: 'over-2' })).toBeVisible();
  await expect(lines(page).filter({ hasText: '<img src=x' })).toBeVisible();
  await expect(term(page).locator('img, script, a')).toHaveCount(0);
  await expect(term(page)).toContainText('safe gnp.exe');
  expect(await page.evaluate(() => (window as any).hacked)).toBeUndefined();
  expect(await page.title()).not.toContain('hacked');
  await page.waitForTimeout(300);
  expect(sent.filter((data) => data.includes('\\u001b'))).toEqual([]);
});

test('pasting: lines that would run at once are asked about', async ({ page, request }) => {
  const { id, cwd } = await session(request, 'paste');
  await openSession(page, id, 'terminal');
  await open(page);
  const paste = (text: string) =>
    keys(page).evaluate((el, pasted) => {
      const data = new DataTransfer();
      data.setData('text/plain', pasted);
      el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
    }, text);
  page.once('dialog', (dialog) => dialog.dismiss());
  await paste('touch refused\ntouch refused2\n');
  // One line waits for Enter, without the escape sequences it came with.
  await paste('touch \x1b[201~pasted');
  await page.keyboard.press('Enter');
  await expect.poll(() => fs.existsSync(path.join(cwd, '[201~pasted'))).toBe(true);
  page.once('dialog', (dialog) => dialog.accept());
  await paste('touch one\ntouch two\n');
  await expect.poll(() => fs.existsSync(path.join(cwd, 'one')) && fs.existsSync(path.join(cwd, 'two'))).toBe(true);
  expect(fs.existsSync(path.join(cwd, 'refused'))).toBe(false);
});

test('it is over when the shell is, or when it is closed with what runs in it', async ({ page, request }) => {
  const { id, cwd } = await session(request, 'over');
  await openSession(page, id, 'terminal');
  await open(page);
  await run(page, 'exit');
  await expect(page.getByText('This terminal is over')).toBeVisible();
  await page.getByRole('button', { name: 'Open another' }).click();
  await expect(page.getByText('This terminal is over')).toHaveCount(0);
  await expect(term(page)).toContainText('$');

  await run(page, 'echo $$ > pid; exec sleep 300');
  await expect.poll(() => fs.existsSync(path.join(cwd, 'pid')) && fs.readFileSync(path.join(cwd, 'pid'), 'utf8')).toMatch(/^\d+\n$/);
  const pid = Number(fs.readFileSync(path.join(cwd, 'pid'), 'utf8'));
  const runs = () => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };
  expect(runs()).toBe(true);
  page.once('dialog', (dialog) => dialog.accept());
  await page.getByRole('button', { name: 'Close this terminal' }).click();
  await expect(page.getByText('This terminal is over: closed.')).toBeVisible();
  await expect.poll(runs).toBe(false);
});

test('an archived session has no terminal', async ({ page, request }) => {
  const { id, cwd } = await session(request, 'put away');
  await openSession(page, id, 'terminal');
  await open(page);
  await run(page, 'echo $$ > pid; exec sleep 300');
  await expect.poll(() => fs.existsSync(path.join(cwd, 'pid'))).toBe(true);
  await api(request, 'patch', `/api/sessions/${id}`, { archived: true });
  await expect(page.getByText('This terminal is over: the session was put away.')).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole('button', { name: 'Open another' })).toBeDisabled();
});

test.describe('with a sign-in of its own', () => {
  test.use({ storageState: { cookies: [], origins: [] } });
  test('signing out ends the terminal and what runs in it, and nobody else sees it', async ({ page, context, browser }) => {
    const { STATE_FILE } = await import('../playwright.config');
    const owner = await browser.newContext({ storageState: STATE_FILE });
    const { id, cwd } = await idleSession(owner.request, 'signed out');
    const cdp = await context.newCDPSession(page);
    await cdp.send('WebAuthn.enable');
    await cdp.send('WebAuthn.addVirtualAuthenticator', { options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
    await page.goto('/');
    await page.getByRole('button', { name: 'New device? Use a registration token' }).click();
    await page.getByLabel('Registration token').fill(registrationToken());
    await page.getByRole('button', { name: 'Create passkey' }).click();
    await openSession(page, id, 'terminal');
    await open(page);
    await run(page, 'echo $$ > pid; exec sleep 300');
    await expect.poll(() => fs.existsSync(path.join(cwd, 'pid')) && fs.readFileSync(path.join(cwd, 'pid'), 'utf8')).toMatch(/^\d+\n$/);
    const pid = Number(fs.readFileSync(path.join(cwd, 'pid'), 'utf8'));

    // The other sign-in, of the same owner, has none, and cannot reach this one.
    const mine = (await api(page.request, 'get', `/api/sessions/${id}/terminal`)).terminal;
    expect((await api(owner.request, 'get', `/api/sessions/${id}/terminal`)).terminal).toBeNull();
    expect((await owner.request.get(`/api/terminals/${mine.id}/output`)).status()).toBe(404);

    await page.goto('/#/settings');
    await page.getByRole('button', { name: 'Sign out', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Sign in with passkey' })).toBeVisible();
    await expect
      .poll(() => {
        try {
          process.kill(pid, 0);
          return 'runs';
        } catch {
          return 'gone';
        }
      })
      .toBe('gone');
    const { passkeys } = await api<{ passkeys: { id: string; name: string }[] }>(owner.request, 'get', '/api/auth/passkeys');
    for (const passkey of passkeys) if (passkey.name !== 'software key') await api(owner.request, 'delete', `/api/auth/passkeys/${passkey.id}`);
    await owner.close();
  });
});
