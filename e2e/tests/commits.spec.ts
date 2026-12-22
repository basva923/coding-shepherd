// What a session changed when it commits and pulls while it works: its own
// work without what came in, and the changes of each commit.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { api, idleSession, openSession, png, said } from '../support';

const git = (dir: string, who: string, ...args: string[]) => execFileSync('git', ['-c', `user.name=${who}`, '-c', `user.email=${who}@example.com`, ...args], { cwd: dir, encoding: 'utf8' }).trim();

function commit(dir: string, who: string, message: string, files: Record<string, string | Buffer>) {
  for (const [file, content] of Object.entries(files)) fs.writeFileSync(path.join(dir, file), content);
  git(dir, who, 'add', '-A');
  git(dir, who, 'commit', '-qm', message);
}

const picker = (page: Page) => page.getByRole('combobox', { name: 'Commit' });
const files = (page: Page) => page.locator('.diff-files a .diff-path, .diff-files a .diff-name');
/** Choose a commit by its message. */
async function look(page: Page, message: string) {
  const value = await picker(page).locator('option', { hasText: message }).getAttribute('value');
  await picker(page).selectOption(value!);
}

/** A session that committed twice, with a colleague's work pulled in between. */
async function busySession(request: Parameters<typeof idleSession>[0], name: string) {
  const session = await idleSession(request, name, { 'cart.ts': 'one\ntwo\nthree\nfour\nfive\nsix\nseven\n' });
  const elsewhere = `${session.cwd}-elsewhere`;
  execFileSync('git', ['clone', '-q', session.cwd, elsewhere]);
  commit(session.cwd, 'agent', 'Add the total', { 'total.ts': 'export const total = 1;\n' });
  commit(elsewhere, 'colleague', 'Rename the first item', { 'cart.ts': 'ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n', 'theirs.ts': 'theirs\n' });
  git(session.cwd, 'agent', 'pull', '-q', '--no-rebase', elsewhere, 'main');
  commit(session.cwd, 'agent', 'Round the total', { 'total.ts': 'export const total = 1.5;\n', 'logo.png': png(20, 10) });
  fs.writeFileSync(path.join(session.cwd, 'cart.ts'), 'ONE\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n');
  return session;
}

test('what was pulled in is not among the changes of the session, and can be looked at', async ({ page, request }) => {
  const session = await busySession(request, 'pulled');
  await openSession(page, session.id, 'changes');
  // The session's own work, committed or not. In a file both changed, only its lines.
  await expect(files(page)).toHaveText(['cart.ts', 'logo.png', 'total.ts']);
  const cart = page.locator('.diff-file', { hasText: 'cart.ts' });
  await expect(cart.locator('.diff-line.diff-add')).toHaveText(/\+SEVEN/);
  await expect(cart.locator('.diff-line.diff-del')).toHaveText(/−seven/);
  await expect(page.locator('.toolbar')).toContainText('without 1 commit pulled in');

  // Its commits come first, what was pulled in apart from them.
  await expect(picker(page).locator('optgroup')).toHaveCount(2);
  await expect(picker(page).locator('optgroup').first()).toHaveAttribute('label', 'Commits of this session (3)');
  await expect(picker(page).locator('optgroup').last()).toHaveAttribute('label', 'Pulled in, not part of all changes (1)');
  await expect(picker(page).locator('optgroup').last().locator('option')).toHaveText(/Rename the first item · colleague/);

  await look(page, 'Rename the first item');
  await expect(files(page)).toHaveText(['cart.ts', 'theirs.ts']);
  await expect(page.locator('.diff-line.diff-add')).toHaveText([/\+ONE/, /\+theirs/]);
  await expect(page.locator('.toolbar')).toContainText('colleague');
  // A merge is what it changed itself, not everything it brought in.
  await look(page, 'Merge branch');
  await expect(page.getByText('This merge changed nothing itself.')).toBeVisible();
  // The keyboard steps through them: the list stays where the focus is.
  await picker(page).focus();
  await page.keyboard.press('Home');
  await expect(files(page)).toHaveText(['cart.ts', 'logo.png', 'total.ts']);
  await page.keyboard.press('ArrowDown');
  await expect(files(page)).toHaveText(['logo.png', 'total.ts']);
  await expect(picker(page)).toBeFocused();
  // On a phone, where there is no room for the files beside the changes, it is there too.
  await page.setViewportSize({ width: 420, height: 800 });
  await expect(page.locator('.diff-files')).toBeHidden();
  await look(page, 'Add the total');
  await expect(page.locator('.diff-line.diff-add')).toHaveText(/total = 1;/);
});

test('each commit is shown as it was made', async ({ page, request }) => {
  const session = await busySession(request, 'each-commit');
  await openSession(page, session.id, 'changes');
  await look(page, 'Add the total');
  await expect(files(page)).toHaveText(['total.ts']);
  // Not as the file is now: a later commit changed it.
  await expect(page.locator('.diff-line.diff-add')).toHaveText(/total = 1;/);
  await look(page, 'Round the total');
  await expect(files(page)).toHaveText(['logo.png', 'total.ts']);
  await expect(page.locator('.diff-line.diff-del')).toHaveText(/total = 1;/);
  // The picture is that of the commit, also when it is gone since.
  fs.rmSync(path.join(session.cwd, 'logo.png'));
  await page.reload();
  await look(page, 'Round the total');
  const picture = page.locator('.diff-picture-new img');
  await expect(picture).toBeVisible();
  await expect.poll(() => picture.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(20);

  // The choice is kept while the page is there; another comparison ends it.
  await page.getByRole('tab', { name: 'Chat' }).click();
  await page.getByRole('tab', { name: 'Changes' }).click();
  await expect(files(page)).toHaveText(['logo.png', 'total.ts']);
  await page.getByRole('tab', { name: 'Uncommitted' }).click();
  await expect(files(page)).toHaveText(['cart.ts', 'logo.png']);
  await expect(picker(page)).toHaveCount(0);
  await page.getByRole('tab', { name: 'This session' }).click();
  await expect(picker(page)).toHaveValue('');

  // A commit that is rewritten since is said to be gone from the changes.
  await look(page, 'Round the total');
  await expect(files(page)).toHaveText(['logo.png', 'total.ts']);
  git(session.cwd, 'agent', 'commit', '-q', '--amend', '-m', 'Round it up');
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(picker(page).locator('option:checked')).toContainText('not in these changes any more');
  await expect(files(page)).toHaveText(['logo.png', 'total.ts']);
});

test('a comment on a commit names the commit', async ({ page, request }) => {
  const session = await busySession(request, 'commit-review');
  await openSession(page, session.id, 'changes');
  await look(page, 'Add the total');
  const line = page.locator('.diff-line.diff-add').filter({ hasText: 'total = 1;' });
  await line.hover();
  await line.getByRole('button', { name: 'Comment on total.ts:1', exact: true }).click();
  await page.locator('.comment-box textarea').fill('Why a constant?');
  await page.locator('.comment-box').getByRole('button', { name: 'Comment' }).click();
  await expect(page.locator('.comment-note')).toHaveCount(1);
  // It is about the line in that commit, so it is not on the line there is now.
  await picker(page).selectOption('');
  await expect(files(page)).toHaveText(['cart.ts', 'logo.png', 'total.ts']);
  await expect(page.locator('.comment-note')).toHaveCount(0);
  await page.getByRole('button', { name: 'Review · 1' }).click();
  const dialog = page.getByRole('dialog', { name: /Review/ });
  await expect(dialog.locator('.chip')).toHaveText(/^commit [0-9a-f]{8}$/);
  await dialog.getByRole('link', { name: 'total.ts:1' }).click();
  await expect(page.locator('.comment-note')).toHaveCount(1);
  await page.getByRole('button', { name: 'Review · 1' }).click();
  await dialog.getByRole('button', { name: 'Send review' }).click();
  await expect(said(page).last()).toContainText(/total\.ts:1 \(in commit [0-9a-f]{12}\)/);
  await expect(said(page).last().getByRole('link', { name: /^total\.ts:1/ })).toBeVisible();
});

test('only a commit can be asked for', async ({ request }) => {
  const session = await busySession(request, 'only-commits');
  for (const wrong of ['HEAD', '--output=/tmp/x', '0'.repeat(40)]) {
    const diff = await api(request, 'get', `/api/sessions/${session.id}/diff?mode=session&commit=${encodeURIComponent(wrong)}`);
    expect(diff.error, wrong).toBeTruthy();
    expect(diff.files).toEqual([]);
  }
});
