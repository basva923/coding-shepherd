// Long lines wrapped, in the changes and in the files of a session.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { makeRepo, openSession, startSession } from '../support';

const WORDS = Array.from({ length: 80 }, (_, n) => `word${n}`).join(' ');
const toggle = (page: Page) => page.getByRole('button', { name: 'Wrap long lines' });

/** Files whose rows overlap, have a gap between them, or hold text that does not fit. */
const misplaced = (page: Page) =>
  page.evaluate(() => {
    const wrong: string[] = [];
    for (const column of document.querySelectorAll('.diff-sizer')) {
      let end: number | null = null;
      for (const line of column.querySelectorAll(':scope > .diff-line')) {
        const box = line.getBoundingClientRect();
        if (end !== null && Math.abs(box.top - end) > 0.5) wrong.push(`${box.top} after ${end}: ${line.textContent!.slice(0, 40)}`);
        end = box.bottom;
        const text = line.querySelector('.diff-text');
        if (text && (text.scrollHeight > box.height + 1 || text.scrollWidth > text.clientWidth)) wrong.push(`does not fit: ${line.textContent!.slice(0, 40)}`);
      }
      if (column.scrollWidth > column.parentElement!.clientWidth) wrong.push('wider than the window');
    }
    return wrong;
  });

test('long lines of a diff can be wrapped', async ({ page, request }) => {
  const numbered = (text: string) => Array.from({ length: 3000 }, (_, n) => `${text} ${n} ${n % 3 ? '' : WORDS}\n`).join('');
  const repo = makeRepo('wrap-changes', { 'a.txt': `same\n${WORDS}\nend\n`, 'z-long.txt': numbered('old') });
  const session = await startSession(request, { cwd: repo, title: 'Wrapped changes' });
  const awkward = [`\tindented ${'x'.repeat(700)}`, `日本語${'漢字'.repeat(200)}`, '🎉'.repeat(200), `${'  '.repeat(20)}deep ${WORDS}`, 'tab\t'.repeat(90)];
  writeFileSync(join(repo, 'a.txt'), `same\n${WORDS} more\n${awkward.join('\n')}\nend\n`);
  writeFileSync(join(repo, 'z-long.txt'), numbered('new'));
  await openSession(page, session.id, 'changes');
  const file = page.locator('[id="diff-a.txt"]');
  const added = file.locator('.diff-line.diff-add').first();
  await expect(added).toContainText('word79 more');
  expect((await added.boundingBox())!.height).toBe(19);
  await expect(toggle(page)).toHaveAttribute('aria-pressed', 'false');

  await toggle(page).click();
  await expect(toggle(page)).toHaveAttribute('aria-pressed', 'true');
  await expect.poll(async () => (await added.boundingBox())!.height).toBeGreaterThan(19);
  expect(await misplaced(page)).toEqual([]);

  // Breaks are at words, and are not in what is copied.
  await expect(added.locator('.diff-row').first()).toHaveText(/word\d+ $/);
  const copied = await added.locator('.diff-text').evaluate((el) => {
    getSelection()!.selectAllChildren(el);
    return getSelection()!.toString();
  });
  expect(copied).toBe(`+${WORDS} more`);

  // A comment goes below the whole line.
  await file.getByRole('button', { name: 'Comment on a.txt:2', exact: true }).click({ force: true });
  await page.locator('.comment-box textarea').fill('Long');
  const line = (await added.boundingBox())!;
  expect(Math.abs((await file.locator('.diff-notes').boundingBox())!.y - line.y - line.height)).toBeLessThan(2);
  await page.locator('.comment-box textarea').press('Escape');

  // Side by side too: the halves of a row stay level.
  const columns = page.getByRole('button', { name: 'Show old and new side by side' });
  await columns.click();
  await expect(page.locator('.diff-sides').first()).toBeVisible();
  expect(await misplaced(page)).toEqual([]);
  const level = await file.evaluate((el) => ['.diff-old', '.diff-new'].map((side) => [...el.querySelectorAll(`${side} .diff-line`)].map((row) => row.getBoundingClientRect().top)));
  expect(level[0]).toEqual(level[1]);
  await columns.click();

  // Through a long file, staying at the line being read when the rows change.
  const content = page.locator('.diff-content');
  await page.locator('.diff-files a').filter({ hasText: 'z-long.txt' }).click();
  await expect(page.locator('[id="diff-z-long.txt"] .diff-line').first()).toBeVisible();
  await content.evaluate((el) => { el.scrollTop += 4000 * 19; });
  const topLine = () => content.evaluate((el) => {
    const top = el.getBoundingClientRect().top;
    const row = [...el.querySelectorAll('[id="diff-z-long.txt"] .diff-line')].find((r) => r.getBoundingClientRect().bottom > top + 1);
    return row ? Number(/(?:old|new) (\d+)/.exec(row.textContent!)?.[1] ?? 0) : 0;
  });
  await expect.poll(topLine).toBeGreaterThan(500);
  expect(await misplaced(page)).toEqual([]);
  const reading = await topLine();
  for (const change of [() => toggle(page).click(), () => toggle(page).click(), () => page.setViewportSize({ width: 1180, height: 700 })]) {
    await change();
    await expect.poll(async () => Math.abs((await topLine()) - reading)).toBeLessThanOrEqual(2);
    if ((await toggle(page).getAttribute('aria-pressed')) === 'true') await expect.poll(() => misplaced(page)).toEqual([]);
  }
  expect(await page.locator('.diff-line').count()).toBeLessThan(500);
  // Where there is next to no room the text can still be scrolled to.
  const lines = page.locator('[id="diff-z-long.txt"] .diff-lines');
  await page.setViewportSize({ width: 1000, height: 700 });
  await expect.poll(() => lines.evaluate((el) => el.scrollWidth > el.clientWidth)).toBe(true);
  expect(await page.locator('.diff-text').evaluateAll((all) => all.filter((el) => el.scrollWidth > el.clientWidth || el.scrollHeight > el.parentElement!.clientHeight + 1).length)).toBe(0);
  await page.setViewportSize({ width: 1280, height: 800 });
  // The last line can be reached: the end moves on while the file is read in parts.
  const last = page.locator('[id="diff-z-long.txt"] .diff-line').last();
  await expect(async () => {
    await content.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    await expect(last).toContainText('new 2999', { timeout: 500 });
  }).toPass({ timeout: 15_000 });
  await expect(last).toBeInViewport({ ratio: 1 });
  expect(await misplaced(page)).toEqual([]);

  // The choice is remembered.
  await page.reload();
  await expect(toggle(page)).toHaveAttribute('aria-pressed', 'true');
});

test('long lines of a file can be wrapped while it is edited', async ({ page, request }) => {
  const lines = Array.from({ length: 2000 }, (_, n) => (n % 4 ? `const value${n} = ${n};` : `\t// ${n} ${WORDS} ${'漢字'.repeat(n % 7)}`));
  const repo = makeRepo('wrap-files', { 'long.ts': lines.join('\n') });
  const session = await startSession(request, { cwd: repo, title: 'Wrapped files' });
  await openSession(page, session.id, 'files');
  await page.locator('.tree').getByRole('button', { name: 'long.ts', exact: true }).click();
  const area = page.getByRole('textbox', { name: 'File contents' });
  await expect(area).toHaveValue(/value1999/);
  const editor = page.locator('.editor');
  const sideways = () => editor.evaluate((el) => el.scrollWidth > el.clientWidth);
  expect(await sideways()).toBe(true);

  await toggle(page).click();
  await expect.poll(sideways).toBe(false);
  const first = page.locator('.editor-code .editor-line').first();
  expect((await first.boundingBox())!.height).toBeGreaterThan(20);
  // The textarea is as high as its coloured copy thinks: they wrap alike, and so does the gutter.
  const heights = () => page.evaluate(() => {
    const area = document.querySelector<HTMLTextAreaElement>('.editor-sizer > textarea')!;
    const kept = area.style.height;
    area.style.height = '0';
    const text = area.scrollHeight;
    area.style.height = kept;
    return text - (document.querySelector<HTMLElement>('.editor-sizer')!.offsetHeight - 120);
  });
  expect(await heights()).toBe(0);
  const wrong = () => page.evaluate(() => {
    const numbers = [...document.querySelectorAll('.editor-gutter .editor-line')];
    return [...document.querySelectorAll('.editor-code .editor-line')].flatMap((line, n) =>
      line.scrollHeight > line.clientHeight || line.scrollWidth > line.clientWidth || numbers[n]!.getBoundingClientRect().top !== line.getBoundingClientRect().top ? [line.textContent] : [],
    );
  });
  expect(await wrong()).toEqual([]);
  // The number is on the first row.
  const number = await page.locator('.editor-gutter .editor-line').first().evaluate((el) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    return range.getBoundingClientRect().top - el.getBoundingClientRect().top;
  });
  expect(number).toBeLessThan(10);

  // Editing: the line grows as it is typed, and the caret stays in view.
  await area.click();
  await page.keyboard.press('Control+End');
  await page.keyboard.type(` ${WORDS}`);
  await page.keyboard.press('Shift');
  expect(await heights()).toBe(0);
  expect(await wrong()).toEqual([]);
  const last = page.locator('.editor-code .editor-line').last();
  await expect(last).toContainText('word79');
  const [end, box] = [(await last.boundingBox())!, (await editor.boundingBox())!];
  expect(end.y + end.height).toBeLessThanOrEqual(box.y + box.height + 1);

  // It stays at the line being read, also when the window becomes narrower.
  await editor.evaluate((el) => { el.scrollTop = el.scrollHeight / 2; });
  const topLine = () => editor.evaluate((el) => {
    const top = el.getBoundingClientRect().top;
    return Number([...el.querySelectorAll('.editor-gutter .editor-line')].find((line) => line.getBoundingClientRect().bottom > top + 1)?.textContent ?? 0);
  });
  await expect.poll(topLine).toBeGreaterThan(500);
  const reading = await topLine();
  for (const change of [() => page.setViewportSize({ width: 1000, height: 700 }), () => toggle(page).click(), () => toggle(page).click()]) {
    await change();
    await expect.poll(async () => Math.abs((await topLine()) - reading)).toBeLessThanOrEqual(1);
  }
  expect(await heights()).toBe(0);
  expect(await page.locator('.editor-code .editor-line').count()).toBeLessThan(200);

  // A comment opens below the line, and the setting is the one of the changes.
  const at = await topLine();
  await page.getByRole('button', { name: `Comment on line ${at + 3}`, exact: true }).click();
  const commented = (await page.getByRole('button', { name: `Comment on line ${at + 3}`, exact: true }).boundingBox())!;
  expect(Math.abs((await page.locator('.editor-widget').boundingBox())!.y - commented.y - commented.height - 2)).toBeLessThan(1.5);
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem('shepherd.prefs')!).wrapLines)).toBe(true);
});

test('a link to a line of a wrapped file opens at that line', async ({ page, request }) => {
  const repo = makeRepo('wrap-link', { 'long.txt': Array.from({ length: 1000 }, (_, n) => `${n + 1} ${WORDS}`).join('\n') });
  const session = await startSession(request, { cwd: repo, title: 'Wrapped link' });
  await openSession(page, session.id, 'files');
  await page.evaluate(() => localStorage.setItem('shepherd.prefs', JSON.stringify({ wrapLines: true })));
  await page.goto(`/#/s/${session.id}/files/long.txt/700`);
  await page.reload();
  await expect(page.locator('.editor-code .editor-line').filter({ hasText: /^700 / })).toBeInViewport();
  await expect(page.locator('.editor-gutter .editor-line').filter({ hasText: /^700$/ })).toBeInViewport();
});
