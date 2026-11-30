// What a session changed: the diff views.
import { execFileSync } from 'node:child_process';
import { mkdirSync, renameSync, rmSync, writeFileSync } from 'node:fs';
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

test('the file being read is marked in the file list', async ({ page, request }) => {
  const repo = makeRepo('changes-current');
  const session = await startSession(request, { cwd: repo, title: 'Current file' });
  const count = 60;
  const name = (n: number) => `file-${String(n).padStart(2, '0')}.txt`;
  for (let n = 0; n < count; n++) writeFileSync(join(repo, name(n)), 'a line\n'.repeat(n === 30 ? 120 : 6));
  await openSession(page, session.id, 'changes');
  await expect(page.locator('.diff-file')).toHaveCount(count);

  const content = page.locator('.diff-content');
  const current = page.locator('.diff-files a[aria-current]');
  const scrollTo = (n: number, offset: number) =>
    content.evaluate((el, [id, by]) => {
      const block = document.getElementById(id as string)!;
      el.scrollTop += block.getBoundingClientRect().top - el.getBoundingClientRect().top + (by as number);
    }, [`diff-${name(n)}`, offset]);
  const expectCurrent = async (n: number) => {
    await expect(current).toHaveCount(1);
    await expect(current).toContainText(name(n));
    // The list follows when it is longer than the window.
    await expect(current).toBeInViewport({ ratio: 1 });
  };

  // It follows the scrolling, also halfway down a long file.
  await expectCurrent(0);
  await scrollTo(20, 0);
  await expectCurrent(20);
  await scrollTo(30, 1000);
  await expectCurrent(30);

  // Folding the file being read brings up the next ones.
  await scrollTo(10, 0);
  await expectCurrent(10);
  await page.locator(`[id="diff-${name(10)}"] .diff-file-head > button`).click();
  await expectCurrent(10);
  await scrollTo(11, 0);
  await expectCurrent(11);

  // The last files never reach the top, yet each gets its turn.
  await content.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await expectCurrent(count - 1);
  const seen = await content.evaluate(async (el) => {
    const paths = new Set<string>();
    for (let top = el.scrollHeight - 3 * el.clientHeight; top <= el.scrollHeight - el.clientHeight + 10; top += 10) {
      el.scrollTop = top;
      await new Promise((done) => requestAnimationFrame(() => setTimeout(done)));
      paths.add(document.querySelector('.diff-files a[aria-current] .diff-path')!.textContent!);
    }
    return [...paths].sort();
  });
  expect(seen.slice(-12)).toEqual(Array.from({ length: 12 }, (_, n) => name(count - 12 + n)));

  // A file picked from the list is the current one, even where it cannot reach the top...
  for (const n of [5, count - 3]) {
    await page.locator('.diff-files a').filter({ hasText: name(n) }).click();
    await expect(page.locator(`[id="diff-${name(n)}"]`)).toBeInViewport();
    await expectCurrent(n);
  }
  // ...until the diff is scrolled.
  await content.evaluate((el) => { el.scrollTop = 0; });
  await expectCurrent(0);
});

test('a very large diff opens fast, and all of it can be reached', async ({ page, request }) => {
  const lines = (count: number, text: string) => Array.from({ length: count }, (_, n) => `${text} ${n}\n`).join('');
  const repo = makeRepo('changes-huge', { 'huge.txt': 'one line\n', 'z-edited.txt': lines(50, 'before') });
  const session = await startSession(request, { cwd: repo, title: 'Huge changes' });
  const folders = 30;
  for (let folder = 0; folder < folders; folder++) {
    const dir = join(repo, 'src', `part-${String(folder).padStart(2, '0')}`);
    mkdirSync(dir, { recursive: true });
    for (let n = 0; n < 100; n++) writeFileSync(join(dir, `file-${String(n).padStart(2, '0')}.txt`), lines(20, `text of ${folder}/${n}:`));
  }
  // Several megabytes of changes in one file, and a line no screen can hold.
  const huge = 150_000;
  writeFileSync(join(repo, 'huge.txt'), lines(huge, 'a line of the huge file, number'));
  writeFileSync(join(repo, 'minified.js'), `${'x'.repeat(3_000_000)}\n`);
  writeFileSync(join(repo, 'z-edited.txt'), lines(50, 'before').replace('before 25\n', 'after 25\n'));

  const answers: number[] = [];
  page.on('response', async (response) => {
    if (response.url().includes('/diff')) answers.push((await response.body().catch(() => Buffer.alloc(0))).length);
  });
  await openSession(page, session.id, 'changes');
  const content = page.locator('.diff-content');
  await expect(page.locator('.toolbar')).toContainText('3003 files');
  await expect(page.locator('.diff-line').first()).toBeVisible();
  await expect(page.locator('[id="diff-src/part-00/file-00.txt"]')).toContainText('text of 0/0: 19');
  // What is drawn does not depend on the size of the diff.
  const drawn = () => page.locator('.diff-line, .diff-entry').count();
  expect(await drawn()).toBeLessThan(500);

  // Anywhere in it, and through to the end.
  for (const part of [0.3, 0.75, 1]) {
    await content.evaluate((el, to) => { el.scrollTop = el.scrollHeight * to; }, part);
    await expect(page.getByText('Loading…')).toHaveCount(0);
    expect(await drawn()).toBeLessThan(500);
  }
  await expect(page.locator('.diff-files a[aria-current]')).toContainText('z-edited.txt');
  const edited = page.locator('[id="diff-z-edited.txt"]');
  await expect(edited.locator('.diff-del')).toContainText(['', 'before 25']);
  await expect(edited.locator('.diff-line.diff-add')).toContainText('after 25');
  // A line that is far too long is cut short, and says so.
  await expect(page.locator('[id="diff-minified.js"] .diff-line.diff-add')).toContainText('more bytes in this line');

  // Only what was looked at was fetched.
  expect(answers.reduce((sum, size) => sum + size, 0)).toBeLessThan(3_000_000);

  // A huge file starts folded. Opened, it is read in parts, down to its last line.
  const file = page.locator('[id="diff-huge.txt"]');
  await expect(file.locator('.diff-line')).toHaveCount(0);
  await file.locator('.diff-file-head > button').click();
  await expect(file.locator('.diff-line.diff-add').first()).toBeVisible();
  await page.locator('.diff-files a').filter({ hasText: 'minified.js' }).click();
  await content.evaluate((el) => { el.scrollTop -= 300; });
  await expect(file).toContainText(`a line of the huge file, number ${huge - 1}`, { timeout: 30_000 });
  expect(await drawn()).toBeLessThan(500);
});

test('the changes follow the files while they are looked at', async ({ page, request }) => {
  const repo = makeRepo('changes-refresh', { 'a.txt': 'one\n', 'b.txt': 'one\n', 'old name.txt': 'same\n'.repeat(30) });
  const session = await startSession(request, { cwd: repo, title: 'Refreshed changes' });
  writeFileSync(join(repo, 'a.txt'), 'one\ntwo\n');
  writeFileSync(join(repo, 'b.txt'), 'one\nb\n');
  writeFileSync(join(repo, 'picture.bin'), Buffer.from([0, 1, 2, 0]));
  renameSync(join(repo, 'old name.txt'), join(repo, 'new name.txt'));
  execFileSync('git', ['add', '-A'], { cwd: repo });
  const fetched: string[] = [];
  page.on('request', (sent) => {
    if (sent.url().endsWith('/diff/patches')) fetched.push(...(sent.postDataJSON() as { files: { path: string }[] }).files.map((file) => file.path));
  });
  await openSession(page, session.id, 'changes');
  const added = (path: string) => page.locator(`[id="diff-${path}"] .diff-line.diff-add`);
  await expect(added('a.txt')).toHaveText(['2+two']);
  await expect(page.locator('[id="diff-picture.bin"]')).toContainText('Binary files');
  await expect(page.locator('[id="diff-new name.txt"]')).toContainText('rename from old name.txt');
  // A comment being written outlives the refresh; only what changed is fetched again.
  await page.locator('[id="diff-b.txt"]').getByRole('button', { name: 'Comment on b.txt:2' }).click({ force: true });
  await page.locator('.comment-box textarea').fill('Half a thought');
  fetched.length = 0;
  writeFileSync(join(repo, 'a.txt'), 'one\ntwo\nthree\n');
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(added('a.txt')).toHaveText(['2+two', '3+three']);
  expect(fetched).toEqual(['a.txt']);
  await expect(page.locator('.comment-box textarea')).toHaveValue('Half a thought');

  // What cannot be fetched says so, and can be tried again.
  writeFileSync(join(repo, 'a.txt'), 'four\n');
  await page.route('**/diff/patches', (route) => route.fulfill({ status: 503, json: { error: 'The worker is offline.' } }));
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  const block = page.locator('[id="diff-a.txt"]');
  await expect(block).toContainText('The worker is offline.');
  await page.unroute('**/diff/patches');
  await block.getByRole('button', { name: 'Try again' }).click();
  await expect(added('a.txt')).toHaveText(['1+four']);
});

test('a comment being written is not lost when it is scrolled away from', async ({ page, request }) => {
  const repo = makeRepo('changes-comment');
  const session = await startSession(request, { cwd: repo, title: 'Comment and scroll' });
  for (const name of ['a.txt', 'b.txt', 'c.txt']) writeFileSync(join(repo, name), Array.from({ length: 3000 }, (_, n) => `${name} ${n}\n`).join(''));
  await openSession(page, session.id, 'changes');
  const content = page.locator('.diff-content');
  await page.getByRole('button', { name: 'Comment on a.txt:3', exact: true }).click({ force: true });
  const box = page.locator('.comment-box textarea');
  await box.fill('This should stay');
  // The lines below make room for the box.
  const below = page.locator('[id="diff-a.txt"] .diff-line').filter({ hasText: /\+a\.txt 3$/ });
  expect((await below.boundingBox())!.y).toBeGreaterThanOrEqual(await page.locator('.diff-notes').evaluate((el) => el.getBoundingClientRect().bottom) - 1);
  await content.evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await expect(page.locator('.diff-line').filter({ hasText: 'c.txt 2999' })).toBeVisible();
  await expect(box).toHaveCount(1);
  await content.evaluate((el) => { el.scrollTop = 0; });
  await expect(box).toHaveValue('This should stay');
  await expect(box).toBeFocused();
});

test('the changed files can be listed as a tree', async ({ page, request }) => {
  const repo = makeRepo('changes-tree');
  const session = await startSession(request, { cwd: repo, title: 'Tree of changes' });
  const files = ['zebra.txt', 'web/src/components/Button.tsx', 'web/src/components/Dialog.tsx', 'web/src/main.tsx', 'docs/only/deep/guide.md'];
  for (const file of files) {
    mkdirSync(join(repo, file, '..'), { recursive: true });
    writeFileSync(join(repo, file), 'line\n'.repeat(30));
  }
  await openSession(page, session.id, 'changes');
  const rows = page.locator('.diff-entry');
  await expect(rows).toHaveCount(files.length);
  // The diff itself is in the order of the tree: folders first.
  const order = ['docs/only/deep/guide.md', 'web/src/components/Button.tsx', 'web/src/components/Dialog.tsx', 'web/src/main.tsx', 'zebra.txt'];
  await expect(page.locator('.diff-file-head code')).toHaveText(order);

  await page.getByRole('button', { name: 'Show the files as a tree' }).click();
  const names = page.locator('.diff-entry .diff-name');
  // A folder that only holds another is shown as one with it.
  await expect(names).toHaveText(['docs/only/deep', 'guide.md', 'web/src', 'components', 'Button.tsx', 'Dialog.tsx', 'main.tsx', 'zebra.txt']);
  const folder = (name: string) => page.locator('.diff-folder').filter({ hasText: name });
  await expect(folder('web/src')).toContainText('+90');
  await expect(folder('components')).toContainText('+60');

  // The file being read is marked, or the collapsed folder it is in.
  const current = page.locator('.diff-entry[aria-current]');
  await page.locator('.diff-entry').filter({ hasText: 'Dialog.tsx' }).click();
  await expect(current).toContainText('Dialog.tsx');
  await folder('components').click();
  await expect(folder('components')).toHaveAttribute('aria-expanded', 'false');
  await expect(names).toHaveText(['docs/only/deep', 'guide.md', 'web/src', 'components', 'main.tsx', 'zebra.txt']);
  await expect(current).toContainText('components');
  await page.locator('.diff-entry').filter({ hasText: 'zebra.txt' }).click();
  await expect(current).toContainText('zebra.txt');

  // All at once, and the choice is remembered.
  await page.getByRole('button', { name: 'Expand all folders' }).click();
  await expect(rows).toHaveCount(8);
  await page.getByRole('button', { name: 'Collapse all folders' }).click();
  await expect(names).toHaveText(['docs/only/deep', 'web/src', 'zebra.txt']);
  await page.reload();
  await expect(names).toHaveCount(8);
  await page.getByRole('button', { name: 'Show the files as a tree' }).click();
  await expect(page.locator('.diff-folder')).toHaveCount(0);
});

test('old and new can be shown side by side', async ({ page, request }) => {
  const numbered = (from: number, to: number, text = 'line') => Array.from({ length: to - from + 1 }, (_, n) => `${text} ${from + n}\n`).join('');
  const repo = makeRepo('changes-split', { 'edited.txt': `${numbered(1, 10)}last`, 'gone.txt': 'bye\n', 'long.txt': numbered(1, 2000, 'old') });
  const session = await startSession(request, { cwd: repo, title: 'Side by side' });
  // Two lines replaced by three, one added, and the last line changed (neither ends in a newline).
  writeFileSync(join(repo, 'edited.txt'), `${numbered(1, 3)}new 4\nnew 5\nnew 5b\n${numbered(6, 10)}extra\nthe end`);
  writeFileSync(join(repo, 'added.txt'), `${'wide '.repeat(100)}\n`);
  writeFileSync(join(repo, 'long.txt'), numbered(1, 2000, 'new'));
  rmSync(join(repo, 'gone.txt'));
  await openSession(page, session.id, 'changes');
  const edited = page.locator('[id="diff-edited.txt"]');
  await expect(edited.locator('.diff-line').first()).toBeVisible();
  await expect(page.locator('.diff-sides')).toHaveCount(0);
  const toggle = page.getByRole('button', { name: 'Show old and new side by side' });
  await toggle.click();
  const left = edited.locator('.diff-old .diff-line');
  const right = edited.locator('.diff-new .diff-line');
  const rows = await Promise.all([left, right].map((side) => side.evaluateAll((lines) => lines.map((line) => (line as HTMLElement).innerText.replace(/\s+/g, ' ').trim()))));
  expect(rows[0]!.length).toBe(rows[1]!.length);
  const pair = (text: string) => rows[0]!.map((old, n) => [old, rows[1]![n]]).find((both) => both.some((side) => side!.endsWith(text)));
  expect(pair('new 4')).toEqual(['4 −line 4', '4 +new 4']);
  expect(pair('new 5')).toEqual(['5 −line 5', '5 +new 5']);
  expect(pair('new 5b')).toEqual(['', '6 +new 5b']);
  expect(pair('line 7')).toEqual(['7 line 7', '8 line 7']);
  expect(pair('extra')).toEqual(['11 −last', '12 +extra']);
  expect(pair('the end')?.[1]).toBe('13 +the end');
  // The two halves of a row are level.
  const level = async (text: string) => Promise.all([left, right].map(async (side) => (await side.filter({ hasText: text }).first().boundingBox())!.y));
  const [oldY, newY] = await level('line 7');
  expect(oldY).toBe(newY);

  // Comments go on either side, and leave room on both.
  await edited.getByRole('button', { name: 'Comment on edited.txt:5 (removed line)' }).click({ force: true });
  await page.locator('.comment-box textarea').fill('Why?');
  // Switching views does not lose what is being typed.
  await toggle.click();
  await expect(page.locator('.diff-sides')).toHaveCount(0);
  await expect(page.locator('.comment-box textarea')).toHaveValue('Why?');
  await toggle.click();
  await expect(edited.locator('.diff-old .comment-box textarea')).toHaveValue('Why?');
  await page.locator('.comment-box textarea').press('Control+Enter');
  await edited.getByRole('button', { name: 'Comment on edited.txt:5', exact: true }).click({ force: true });
  await page.locator('.comment-box textarea').fill('Better');
  await page.locator('.comment-box textarea').press('Control+Enter');
  await expect(edited.locator('.diff-old .comment-note')).toHaveText('Why?');
  await expect(edited.locator('.diff-new .comment-note')).toHaveText('Better');
  const [oldNow, newNow] = await level('line 7');
  expect(oldNow).toBe(newNow);
  expect(oldNow!).toBeGreaterThan(oldY! + 30);
  const box = (await edited.locator('.diff-old .comment-note').boundingBox())!;
  const half = (await edited.locator('.diff-old').boundingBox())!;
  expect(box.x + box.width).toBeLessThanOrEqual(half.x + half.width);

  // A file that is new or gone has one empty side; long lines scroll together.
  await expect(page.locator('[id="diff-gone.txt"] .diff-new .diff-add')).toHaveCount(0);
  const added = page.locator('[id="diff-added.txt"]');
  await added.locator('.diff-new').evaluate((el) => { el.scrollLeft = 120; });
  await expect.poll(() => added.locator('.diff-old').evaluate((el) => el.scrollLeft)).toBe(120);

  // Switching stays at the line that is being read.
  const content = page.locator('.diff-content');
  await page.locator('.diff-files a').filter({ hasText: 'long.txt' }).click();
  await content.evaluate((el) => { el.scrollTop += 1500 * 19; });
  const topLine = () => content.evaluate((el) => {
    const top = el.getBoundingClientRect().top;
    const line = [...el.querySelectorAll('[id="diff-long.txt"] .diff-line')].find((row) => row.getBoundingClientRect().bottom > top + 1);
    // Right after a jump there is nothing yet.
    return line ? Number(/(\d+)\s*$/.exec((line as HTMLElement).innerText)?.[1] ?? 0) : 0;
  });
  await expect.poll(topLine).toBeGreaterThan(1400);
  const reading = await topLine();
  await toggle.click();
  await expect(page.locator('.diff-sides')).toHaveCount(0);
  await expect.poll(async () => Math.abs((await topLine()) - reading)).toBeLessThanOrEqual(2);
  await toggle.click();
  await expect.poll(async () => Math.abs((await topLine()) - reading)).toBeLessThanOrEqual(2);

  // The choice is remembered; where there is no room the diff is inline.
  await page.reload();
  await expect(page.locator('.diff-sides').first()).toBeVisible();
  await page.setViewportSize({ width: 420, height: 800 });
  await expect(page.locator('.diff-sides')).toHaveCount(0);
  await expect(page.locator('.diff-line').first()).toBeVisible();
});

test('a folder that is not a repository has no changes view', async ({ page, request }) => {
  const session = await startSession(request, { cwd: '/tmp', title: 'No repository' });
  await openSession(page, session.id, 'changes');
  await expect(page.getByText('Not a git repository')).toBeVisible();
});
