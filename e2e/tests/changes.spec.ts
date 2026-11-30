// What a session changed: the diff views.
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

test('a folder that is not a repository has no changes view', async ({ page, request }) => {
  const session = await startSession(request, { cwd: '/tmp', title: 'No repository' });
  await openSession(page, session.id, 'changes');
  await expect(page.getByText('Not a git repository')).toBeVisible();
});
