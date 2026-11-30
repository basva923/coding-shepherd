// What a session changed: the diff views.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, test } from '@playwright/test';
import { makeRepo, openSession, startSession, waitForState } from '../support';

test('the changes of a session are shown as a diff', async ({ page, request }) => {
  const repo = makeRepo('changes');
  const session = await startSession(request, { cwd: repo, prompt: 'please write a file for the diff', title: 'Changes' });
  await waitForState(request, session.id, 'idle');
  await openSession(page, session.id);
  await page.getByRole('tab', { name: 'Changes' }).click();
  await expect(page).toHaveURL(/\/changes$/);

  const file = page.locator('.diff-file');
  await expect(file.locator('.diff-file-head')).toContainText(/mock-\d+\.txt/);
  await expect(file.locator('.diff-line.diff-add')).toContainText('written by the mock agent for: please write a file for the diff');
  await expect(page.locator('.diff-files a')).toContainText(/A\s*mock-\d+\.txt/);
  await expect(page.locator('.toolbar')).toContainText('1 file');
  await expect(page.locator('.toolbar')).toContainText('main @');

  // The same change is uncommitted; the branch has not moved.
  await page.getByRole('tab', { name: 'Uncommitted' }).click();
  await expect(file.locator('.diff-file-head')).toContainText(/mock-\d+\.txt/);
  await page.locator('.diff-file-head').click();
  await expect(page.locator('.diff-line')).toHaveCount(0);
  await page.getByRole('button', { name: 'Refresh' }).click();
  await expect(file).toBeVisible();
});

test('every line of every file can be reached when the changes do not fit the screen', async ({ page, request }) => {
  const repo = makeRepo('changes-many');
  const session = await startSession(request, { cwd: repo, title: 'Many changes' });
  // One long file among many short ones: together far taller than the window.
  const count = 30;
  for (let n = 0; n < count; n++) writeFileSync(join(repo, `short-${n}.txt`), 'one\ntwo\nthree\n');
  writeFileSync(join(repo, 'long.txt'), Array.from({ length: 200 }, (_, n) => `line ${n}\n`).join(''));
  await openSession(page, session.id, 'changes');
  await expect(page.locator('.diff-file')).toHaveCount(count + 1);

  // No block is smaller than the lines in it.
  const cut = await page.locator('.diff-file').evaluateAll((files) => files.filter((file) => file.scrollHeight > file.clientHeight + 1).map((file) => file.id));
  expect(cut).toEqual([]);

  // The list scrolls to the last line of a short file and of the long one.
  for (const [name, lines, text] of [['short-7.txt', 3, 'three'], ['long.txt', 200, 'line 199']] as const) {
    const added = page.locator(`[id="diff-${name}"] .diff-line.diff-add`);
    await expect(added).toHaveCount(lines);
    await added.last().scrollIntoViewIfNeeded();
    await expect(added.last()).toContainText(text);
    await expect(added.last()).toBeInViewport({ ratio: 1 });
  }
});

test('a folder that is not a repository has no changes view', async ({ page, request }) => {
  const session = await startSession(request, { cwd: '/tmp', title: 'No repository' });
  await openSession(page, session.id, 'changes');
  await expect(page.getByText('Not a git repository')).toBeVisible();
});
