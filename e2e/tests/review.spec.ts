// Reviewing a session's work: comments on lines of the diff and of files,
// sent to the agent as one message that links to each place.
import { expect, test, type BrowserContext, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { makeRepo, openSession, startSession, waitForState } from '../support';

test.describe('review', () => {
  test.describe.configure({ mode: 'serial' });
  let sessionId = '';
  // One browser for the whole review: a review is kept in the browser it is written in.
  let context: BrowserContext;
  let page: Page;
  test.afterAll(() => context.close());
  test.beforeAll(async ({ browser, request }) => {
    context = await browser.newContext();
    page = await context.newPage();
    const repo = makeRepo('review', {
      'src/cart.ts': 'export function total(items: number[]): number {\n  let sum = 0;\n  for (const item of items) sum += item;\n  return sum;\n}\n',
      'README.md': '# Shop\n\nA small shop.\n',
    });
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Review me' });
    sessionId = session.id;
    await waitForState(request, sessionId, 'idle');
    // What "the agent" changed: one line replaced, lines added.
    fs.writeFileSync(path.join(repo, 'src/cart.ts'), 'export function total(items: number[]): number {\n  return items.reduce((sum, item) => sum + item, 0);\n}\n\nexport const TAX = 0.21;\n');
  });

  test('lines of the diff are commented on', async () => {
    await openSession(page, sessionId, 'changes');
    // With nothing to send yet, the button explains how a review works.
    await page.getByRole('button', { name: 'Review', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'Review' });
    await expect(dialog).toContainText('Comment on a line to start a review');
    await dialog.getByRole('button', { name: 'Close' }).last().click();

    // An added line.
    const added = page.locator('.diff-line.diff-add').filter({ hasText: 'items.reduce' });
    await added.hover();
    await added.getByRole('button', { name: 'Comment on src/cart.ts:2', exact: true }).click();
    const box = page.locator('.comment-box');
    await expect(box.getByRole('textbox')).toBeFocused();
    await expect(box.getByRole('button', { name: 'Comment' })).toBeDisabled();
    await box.getByRole('textbox').fill('An empty cart should cost nothing: say so in a test.');
    await box.getByRole('textbox').press('Control+Enter');
    await expect(page.locator('.comment-note')).toHaveText('An empty cart should cost nothing: say so in a test.');
    await expect(page.locator('.diff-file-head').filter({ hasText: 'src/cart.ts' }).locator('.chip')).toHaveText('1');

    // A removed line: it only exists before the change.
    const removed = page.locator('.diff-line.diff-del').filter({ hasText: 'let sum = 0' });
    await removed.hover();
    await removed.getByRole('button', { name: 'Comment on src/cart.ts:2 (removed line)' }).click();
    await page.locator('.comment-box textarea').fill('Why was the loop removed?');
    await page.locator('.comment-box').getByRole('button', { name: 'Comment' }).click();
    await expect(page.locator('.comment-note')).toHaveCount(2);
    await expect(page.getByRole('button', { name: 'Review · 2' })).toBeVisible();

    // A comment is changed by clicking it; Escape leaves it alone.
    await page.locator('.comment-note').filter({ hasText: 'Why was the loop removed?' }).click();
    await page.locator('.comment-box textarea').fill('Why was the loop replaced?');
    await page.locator('.comment-box textarea').press('Escape');
    await expect(page.locator('.comment-note').filter({ hasText: 'Why was the loop removed?' })).toBeVisible();
    await page.locator('.comment-note').filter({ hasText: 'Why was the loop removed?' }).click();
    await page.locator('.comment-box textarea').fill('Why was the loop replaced?');
    await page.locator('.comment-box').getByRole('button', { name: 'Save' }).click();
    await expect(page.locator('.comment-note').filter({ hasText: 'Why was the loop replaced?' })).toBeVisible();
  });

  test('lines of a file are commented on, and the review outlives its tab', async () => {
    // A review takes a while: closing the tab does not lose it.
    await page.close();
    page = await context.newPage();
    await openSession(page, sessionId, 'changes');
    await expect(page.getByRole('button', { name: 'Review · 2' })).toBeVisible();
    await expect(page.locator('.comment-note')).toHaveCount(2);
    // From the diff straight to the file.
    await page.getByRole('link', { name: 'Open README.md' }).or(page.getByRole('link', { name: 'Open src/cart.ts' })).first().click();
    await expect(page).toHaveURL(/\/files\/src%2Fcart\.ts$/);
    await expect(page.getByRole('textbox', { name: 'File contents' })).toHaveValue(/export const TAX/);
    // The line commented on in the diff carries a mark here.
    await expect(page.getByRole('button', { name: 'Comment on line 2' })).toHaveClass(/marked/);
    await expect(page.getByRole('button', { name: 'Comment on line 5' })).not.toHaveClass(/marked/);

    // Click a line number to comment on that line.
    await page.getByRole('button', { name: 'Comment on line 5' }).click();
    const box = page.locator('.editor-widget .comment-box');
    await expect(box).toContainText('src/cart.ts:5');
    await box.getByRole('textbox').fill('Take the rate from the settings.');
    await box.getByRole('button', { name: 'Comment' }).click();
    await expect(page.getByRole('button', { name: 'Comment on line 5' })).toHaveClass(/marked/);
    await expect(box).toHaveCount(0);

    // Several lines at once: select them and press Ctrl+Shift+M.
    const editor = page.getByRole('textbox', { name: 'File contents' });
    await editor.focus();
    await editor.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(0, el.value.indexOf('}') + 1));
    await editor.press('Control+Shift+M');
    await expect(box).toContainText('src/cart.ts:1-3');
    await box.getByRole('textbox').fill('Document what total returns.');
    await box.getByRole('textbox').press('Control+Enter');
    await expect(page.locator('.tree-head').getByRole('button', { name: 'Review: 4 comments to send' })).toBeVisible();

    // Clicking a marked line opens its comment again.
    await page.getByRole('button', { name: 'Comment on line 5' }).click();
    await expect(box.getByRole('textbox')).toHaveValue('Take the rate from the settings.');
    await box.getByRole('button', { name: 'Cancel' }).click();
  });

  test('the review is sent as one message that links to every line', async () => {
    // The diff in one tab, the files in another: both show the one review.
    const other = await context.newPage();
    await openSession(other, sessionId, 'changes');
    await expect(other.getByRole('button', { name: 'Review · 4' })).toBeVisible();

    await openSession(page, sessionId, 'files');
    await page.locator('.tree-head').getByRole('button', { name: /^Review/ }).click();
    const dialog = page.getByRole('dialog', { name: /^Review · \d comments$/ });
    await expect(dialog.getByRole('heading', { name: 'Review · 4 comments' })).toBeVisible();
    await expect(dialog.locator('.review-list li')).toHaveCount(4);
    await expect(dialog.locator('.review-list li').first()).toContainText('src/cart.ts:1-3');
    await expect(dialog.getByText('removed line')).toBeVisible();
    // One too many: take it out.
    await dialog.getByRole('button', { name: 'Remove the comment on src/cart.ts:1-3' }).click();
    await expect(dialog.locator('.review-list li')).toHaveCount(3);
    await expect(other.getByRole('button', { name: 'Review · 3' })).toBeVisible();
    await dialog.getByLabel('Overall (optional)').fill('Nice and short. Two things before it can go in.');
    await page.getByRole('button', { name: 'Send review' }).click();

    // Back in the conversation: one message, with the file and line of each comment.
    await expect(page).toHaveURL(new RegExp(`#/s/${sessionId}$`));
    const bubble = page.locator('.msg-review .bubble');
    await expect(bubble).toHaveCount(1);
    const text = await bubble.evaluate((el) => (el as HTMLElement).innerText);
    expect(text).toContain('Code review — 3 comments');
    expect(text).toContain('Nice and short. Two things before it can go in.');
    // The line is quoted as it stands in the file, indentation included.
    expect(text).toContain('src/cart.ts:2\n  return items.reduce((sum, item) => sum + item, 0);\nAn empty cart should cost nothing: say so in a test.');
    expect(text).toContain('src/cart.ts:2 (before the change)\n  let sum = 0;\nWhy was the loop replaced?');
    expect(text).toContain('src/cart.ts:5\nexport const TAX = 0.21;\nTake the rate from the settings.');
    // The agent got exactly that.
    await expect(page.locator('.msg-assistant').last()).toContainText('Done. You said: Code review — 3 comments');
    // Nothing is left to send, in either tab.
    await expect(other.getByRole('button', { name: 'Review', exact: true })).toBeVisible();
    await expect(other.locator('.comment-note')).toHaveCount(0);
    await other.close();
    await page.getByRole('tab', { name: 'Changes' }).click();
    await expect(page.getByRole('button', { name: 'Review', exact: true })).toBeVisible();
    await expect(page.locator('.comment-note')).toHaveCount(0);

    // Each reference in the message leads to its line.
    await page.getByRole('tab', { name: 'Chat' }).click();
    await bubble.getByRole('link', { name: 'src/cart.ts:5' }).click();
    await expect(page).toHaveURL(/\/files\/src%2Fcart\.ts\/5$/);
    await expect(page.getByRole('textbox', { name: 'File contents' })).toHaveValue(/export const TAX/);
    await expect(page.locator('.editor-flash')).toBeVisible();
    await page.goBack();
    await bubble.getByRole('link', { name: 'src/cart.ts:2 (before the change)' }).click();
    await expect(page).toHaveURL(/\/changes$/);
  });

  test('a file and line the agent mentions is a link too', async ({ page, request }) => {
    const session = await startSession(request, { cwd: makeRepo('refs', { 'src/app.py': 'a = 1\nb = 2\nc = 3\n' }), prompt: 'look at `src/app.py:2` and `localhost:8080`', title: 'References' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    const reply = page.locator('.msg-assistant');
    await expect(reply.getByRole('link', { name: 'src/app.py:2' })).toBeVisible();
    // An address with a port is not a file.
    await expect(reply.getByRole('link', { name: 'localhost:8080' })).toHaveCount(0);
    await reply.getByRole('link', { name: 'src/app.py:2' }).click();
    await expect(page.getByRole('textbox', { name: 'File contents' })).toHaveValue('a = 1\nb = 2\nc = 3\n');
    await expect(page.locator('.tree-row.active')).toHaveText('app.py');
  });
});
