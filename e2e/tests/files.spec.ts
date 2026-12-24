// The file browser and editor of a session's working copy.
import { expect, test, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { makeRepo, notice, openSession, startSession, waitForState } from '../support';

/** A valid 2×2 PNG. */
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFElEQVR4nGP8z8Dwn4GBgYGJAQoAHxcCAr7cO2QAAAAASUVORK5CYII=', 'base64');

const FILES: Record<string, string | Buffer> = {
  'src/app.ts': "export function greet(name: string): string {\n  // Say hello.\n  return `Hello, ${name}!`;\n}\n\nconst answer = 42;\n",
  'src/util/math.py': 'def add(a, b):\n    """Add two numbers."""\n    return a + b  # simple\n',
  'src/main.rs': 'fn main() {\n    let count: u32 = 3;\n    println!("{count}");\n}\n',
  'package.json': '{\n  "name": "demo",\n  "private": true,\n  "version": "1.0.0"\n}\n',
  'config.yml': 'server:\n  port: 8080 # the port\n  debug: true\n',
  'notes.md': '# Notes\n\nSome **bold** text and `code`.\n\n- one\n- two\n\nA sentence wrapped\nin the source.\n\nA line that ends hard  \nand a backslash\\\nhere.\n',
  'diagram.md': '# Flow\n\n```mermaid\nflowchart LR\n  A[Start] --> B{Ready?}\n  B -->|yes| C[Ship]\n```\n\n```mermaid\nthis is not a diagram\n```\n',
  'data.csv': 'id,name,score\n1,Ada,99\n2,Linus,87\n',
  'logo.png': PNG,
  'blob.bin': Buffer.from([0, 1, 2, 3, 0, 255, 254, 0]),
  'big.log': 'line\n'.repeat(260_000),
  'long.ts': Array.from({ length: 20_000 }, (_, i) => `export const value${i} = ${i}; // line ${i + 1}`).join('\n'),
};

const tree = (page: Page) => page.locator('.tree');
const openFile = async (page: Page, ...parts: string[]) => {
  for (const part of parts) await tree(page).getByRole('button', { name: part, exact: true }).click();
};
const editor = (page: Page) => page.getByRole('textbox', { name: 'File contents' });

test.describe('files', () => {
  let repo = '';
  let sessionId = '';
  test.beforeAll(async ({ request }) => {
    repo = makeRepo('files', FILES);
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Files' });
    sessionId = session.id;
    await waitForState(request, sessionId, 'idle');
  });
  test.beforeEach(async ({ page }) => {
    await openSession(page, sessionId, 'files');
  });

  test('the tree lists folders first and hides .git', async ({ page }) => {
    const rows = tree(page).locator('.tree-row');
    await expect(rows.first()).toHaveText('src');
    await expect(tree(page).getByRole('button', { name: 'README.md' })).toBeVisible();
    await expect(tree(page).getByText('.git', { exact: true })).toHaveCount(0);
    // Folders open one level at a time.
    await expect(tree(page).getByRole('button', { name: 'app.ts' })).toHaveCount(0);
    await openFile(page, 'src');
    await expect(tree(page).getByRole('button', { name: 'app.ts' })).toBeVisible();
    await openFile(page, 'util');
    await expect(tree(page).getByRole('button', { name: 'math.py' })).toBeVisible();
    await openFile(page, 'src');
    await expect(tree(page).getByRole('button', { name: 'app.ts' })).toHaveCount(0);
  });

  test('source files open with syntax colours', async ({ page }) => {
    const code = page.locator('.editor-code');
    await openFile(page, 'src', 'app.ts');
    await expect(editor(page)).toHaveValue(FILES['src/app.ts'] as string);
    await expect(code.locator('.t-k').first()).toHaveText('export');
    await expect(code.locator('.t-f').first()).toHaveText('greet');
    await expect(code.locator('.t-c')).toHaveText('// Say hello.');
    await expect(code.locator('.t-s')).toContainText('Hello,');
    await expect(code.locator('.t-n')).toHaveText('42');

    await openFile(page, 'util', 'math.py');
    await expect(code.locator('.t-k').first()).toHaveText('def');
    await expect(code.locator('.t-s')).toHaveText('"""Add two numbers."""');
    await expect(code.locator('.t-c')).toHaveText('# simple');

    await openFile(page, 'main.rs');
    await expect(code.locator('.t-k').first()).toHaveText('fn');
    await expect(code.locator('.t-t').first()).toHaveText('u32');
    await expect(code.locator('.t-f').filter({ hasText: 'println' })).toBeVisible();

    await openFile(page, 'package.json');
    await expect(code.locator('.t-p').first()).toHaveText('"name"');
    await expect(code.locator('.t-s').first()).toHaveText('"demo"');
    await expect(code.locator('.t-k')).toHaveText('true');

    await openFile(page, 'config.yml');
    await expect(code.locator('.t-p').first()).toHaveText('server');
    await expect(code.locator('.t-n')).toHaveText('8080');
    await expect(code.locator('.t-c')).toHaveText('# the port');

    await openFile(page, 'notes.md');
    await expect(code.locator('.t-h')).toHaveText('# Notes');
    await expect(code.locator('.t-b')).toHaveText('**bold**');

    await openFile(page, 'data.csv');
    await expect(code.locator('.editor-line').nth(1).locator('.t-0')).toHaveText('1');
    await expect(code.locator('.editor-line').nth(1).locator('.t-1')).toHaveText('Ada');
    await expect(code.locator('.editor-line').nth(1).locator('.t-2')).toHaveText('99');
  });

  test('a file can be edited and saved', async ({ page }) => {
    await openFile(page, 'src', 'app.ts');
    const save = page.getByRole('button', { name: 'Save' });
    await expect(save).toBeDisabled();
    await editor(page).click();
    await page.keyboard.press('Control+Home');
    await page.keyboard.type('// edited in the browser\n');
    await expect(page.getByTitle('Unsaved changes')).toBeVisible();
    await expect(page.locator('.editor-code .t-c').first()).toHaveText('// edited in the browser');
    await page.keyboard.press('Control+s');
    await expect(page.getByTitle('Unsaved changes')).toHaveCount(0);
    expect(fs.readFileSync(path.join(repo, 'src/app.ts'), 'utf8')).toBe(`// edited in the browser\n${FILES['src/app.ts']}`);

    // Tab indents; Enter keeps the indentation.
    await page.keyboard.press('Control+End');
    await page.keyboard.type('if (answer) {');
    await page.keyboard.press('Enter');
    await page.keyboard.press('Tab');
    await page.keyboard.type('greet("x");');
    await page.keyboard.press('Enter');
    await page.keyboard.type('done();');
    await page.keyboard.press('Control+s');
    await expect(save).toBeDisabled();
    expect(fs.readFileSync(path.join(repo, 'src/app.ts'), 'utf8')).toContain('if (answer) {\n  greet("x");\n  done();');
  });

  test('what is typed is saved by itself, and typing goes on meanwhile', async ({ page }) => {
    const file = path.join(repo, 'src/main.rs');
    const onDisk = () => fs.readFileSync(file, 'utf8');
    await openFile(page, 'src', 'main.rs');
    await editor(page).click();
    await page.keyboard.press('Control+End');

    // Typed while the save is under way: not lost, and saved after it.
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    let saves = 0;
    await page.route('**/files/text?*', async (route) => {
      if (route.request().method() === 'PUT' && ++saves === 1) await held;
      await route.continue();
    });
    await page.keyboard.type('// one');
    await expect.poll(() => saves).toBe(1);
    await page.keyboard.type(' two');
    release();
    await expect.poll(onDisk).toBe(`${FILES['src/main.rs']}// one two`);
    await expect(page.getByTitle('Unsaved changes')).toHaveCount(0);
    expect(saves).toBe(2);
    await expect(editor(page)).toBeFocused();

    // A save that fails says so, and the next one makes up for it.
    await page.unroute('**/files/text?*');
    await page.route('**/files/text?*', (route) => (route.request().method() === 'PUT' ? route.abort() : route.continue()));
    await page.keyboard.type(' three');
    await expect(page.getByText('Your changes are not saved')).toBeVisible();
    await expect(page.getByTitle('Unsaved changes')).toBeVisible();
    await page.unroute('**/files/text?*');
    await page.getByRole('button', { name: 'Try again' }).click();
    await expect(page.getByText('Your changes are not saved')).toHaveCount(0);
    expect(onDisk()).toBe(`${FILES['src/main.rs']}// one two three`);
  });

  test('a file that was deleted is not brought back by itself', async ({ page }) => {
    const file = path.join(repo, 'gone.txt');
    fs.writeFileSync(file, 'here\n');
    await tree(page).getByRole('button', { name: 'Refresh' }).click();
    await openFile(page, 'gone.txt');
    await expect(editor(page)).toHaveValue('here\n');
    fs.unlinkSync(file);
    await editor(page).click();
    await page.keyboard.type('mine ');
    await expect(page.getByText('This file changed on disk since you opened it')).toBeVisible();
    expect(fs.existsSync(file)).toBe(false);
  });

  test('saving over a file that changed on disk asks first', async ({ page }) => {
    await openFile(page, 'config.yml');
    await expect(editor(page)).toHaveValue(/port: 8080/);
    // The agent (here: the test) changes the file behind the editor's back.
    const file = path.join(repo, 'config.yml');
    fs.writeFileSync(file, 'server:\n  port: 9090\n');
    fs.utimesSync(file, new Date(), new Date(Date.now() + 5000));
    await editor(page).click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type('mine: true\n');
    await expect(page.getByText('This file changed on disk since you opened it')).toBeVisible();
    expect(fs.readFileSync(file, 'utf8')).toBe('server:\n  port: 9090\n');
    await page.getByRole('button', { name: 'overwrite it with yours' }).click();
    await expect(page.getByText('This file changed on disk')).toHaveCount(0);
    expect(fs.readFileSync(file, 'utf8')).toContain('mine: true');

    // The other way out: take the version on disk.
    fs.writeFileSync(file, 'theirs: true\n');
    fs.utimesSync(file, new Date(), new Date(Date.now() + 10_000));
    await editor(page).click();
    await page.keyboard.type('x');
    await page.keyboard.press('Control+s');
    await page.getByRole('button', { name: 'Load the new version' }).click();
    await expect(editor(page)).toHaveValue('theirs: true\n');
  });

  test('switching files saves the one that is left, and asks when it cannot', async ({ page }) => {
    const file = path.join(repo, 'data.csv');
    await openFile(page, 'data.csv');
    await editor(page).click();
    await page.keyboard.press('Control+Home');
    await page.keyboard.type('zzz');
    await openFile(page, 'notes.md');
    await expect(page.locator('.viewer-path')).toContainText('notes.md');
    expect(fs.readFileSync(file, 'utf8')).toBe(`zzz${FILES['data.csv']}`);

    // Somebody else changed it: nothing is overwritten or dropped unasked.
    await openFile(page, 'data.csv');
    await expect(editor(page)).toHaveValue(/^zzzid/);
    fs.writeFileSync(file, FILES['data.csv']!);
    fs.utimesSync(file, new Date(), new Date(Date.now() + 5000));
    await editor(page).click();
    await page.keyboard.type('yyy');
    // Asked once the save was refused, so a moment after the click.
    const asked = page.waitForEvent('dialog').then((dialog) => dialog.dismiss());
    await openFile(page, 'notes.md');
    await asked;
    await expect(page.locator('.viewer-path')).toContainText('data.csv');
    page.once('dialog', (dialog) => dialog.accept());
    await openFile(page, 'notes.md');
    await expect(page.locator('.viewer-path')).toContainText('notes.md');
    expect(fs.readFileSync(file, 'utf8')).toBe(FILES['data.csv']);
  });

  test('markdown has a rendered preview', async ({ page }) => {
    await openFile(page, 'notes.md');
    await page.getByRole('button', { name: 'Preview' }).click();
    const preview = page.locator('.viewer-scroll .md');
    await expect(preview.getByRole('heading', { name: 'Notes' })).toBeVisible();
    await expect(preview.locator('strong')).toHaveText('bold');
    await expect(preview.locator('li')).toHaveCount(2);
    // A single line break in a paragraph flows on; two spaces or a backslash break it.
    await expect(preview.locator('p', { hasText: 'wrapped' })).toHaveText('A sentence wrapped in the source.');
    await expect(preview.locator('p', { hasText: 'wrapped' }).locator('br')).toHaveCount(0);
    const hard = preview.locator('p', { hasText: 'ends hard' });
    await expect(hard.locator('br')).toHaveCount(2);
    await expect(hard).not.toContainText('\\');
    await page.getByRole('button', { name: 'Edit' }).click();
    await expect(editor(page)).toBeVisible();
  });

  test('mermaid blocks are drawn as diagrams', async ({ page }) => {
    await openFile(page, 'diagram.md');
    await page.getByRole('button', { name: 'Preview' }).click();
    const preview = page.locator('.viewer-scroll .md');
    // Drawn as a picture, never as markup in the page.
    const picture = preview.getByRole('img', { name: 'Diagram' });
    await expect(picture).toBeVisible();
    await expect.poll(() => picture.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(50);
    await expect(picture).toHaveAttribute('src', /^data:image\/svg\+xml/);
    await expect(preview.locator('svg')).toHaveCount(0);
    // Its source is a click away.
    const diagram = preview.locator('.diagram');
    await diagram.getByRole('button', { name: 'Code' }).click();
    await expect(diagram.locator('pre')).toContainText('A[Start] --> B{Ready?}');
    await diagram.getByRole('button', { name: 'Diagram' }).click();
    await expect(picture).toBeVisible();
    // What Mermaid cannot read stays code, with the reason.
    await expect(preview.locator('.diagram-failed')).toContainText('This diagram could not be drawn');
    await expect(preview.locator('.diagram-failed pre')).toContainText('this is not a diagram');
  });

  test('pictures are shown', async ({ page }) => {
    await openFile(page, 'logo.png');
    const image = page.locator('.viewer-image img');
    await expect(image).toBeVisible();
    await expect.poll(() => image.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(2);
    await expect(page.locator('.viewer-image .picture-info')).toHaveText('2 × 2 · PNG · 77 B');
    await expect(page.getByRole('button', { name: 'Save' })).toHaveCount(0);
  });

  test('big and binary files are not opened, only offered for download', async ({ page }) => {
    await openFile(page, 'big.log');
    await expect(page.getByText('This file is too large to open here.')).toBeVisible();
    await expect(editor(page)).toHaveCount(0);
    const [download] = await Promise.all([page.waitForEvent('download'), page.locator('.empty').getByRole('link', { name: 'Download' }).click()]);
    expect(download.suggestedFilename()).toBe('big.log');
    expect(fs.statSync(await download.path()).size).toBe(260_000 * 5);

    await openFile(page, 'blob.bin');
    await expect(page.getByText('This is a binary file.')).toBeVisible();
    const [binary] = await Promise.all([page.waitForEvent('download'), page.locator('.viewer-bar').getByRole('link', { name: 'Download' }).click()]);
    expect(fs.readFileSync(await binary.path()).equals(FILES['blob.bin'] as Buffer)).toBe(true);
  });

  test('files can be uploaded, created and deleted', async ({ page }) => {
    // Uploads go to the folder that was opened last.
    await openFile(page, 'src');
    const picture = Buffer.concat([PNG, Buffer.alloc(300_000, 7)]);
    await page.getByLabel('Upload files').setInputFiles([
      { name: 'upload.txt', mimeType: 'text/plain', buffer: Buffer.from('uploaded text\n') },
      { name: 'photo.png', mimeType: 'image/png', buffer: picture },
    ]);
    await expect(notice(page, 'Uploaded 2 files to src')).toBeVisible();
    await expect(tree(page).getByRole('button', { name: 'upload.txt' })).toBeVisible();
    expect(fs.readFileSync(path.join(repo, 'src/upload.txt'), 'utf8')).toBe('uploaded text\n');
    expect(fs.readFileSync(path.join(repo, 'src/photo.png')).equals(picture)).toBe(true);

    await page.getByRole('button', { name: /New file/ }).click();
    const dialog = page.getByRole('dialog', { name: 'New file' });
    await dialog.getByRole('textbox').fill('docs/plan.md');
    await dialog.getByRole('button', { name: 'Create' }).click();
    await expect(page.locator('.viewer-path')).toContainText('src/docs/plan.md');
    expect(fs.existsSync(path.join(repo, 'src/docs/plan.md'))).toBe(true);
    await editor(page).click();
    await page.keyboard.type('# Plan');
    await page.keyboard.press('Control+s');
    await expect(page.getByTitle('Unsaved changes')).toHaveCount(0);
    expect(fs.readFileSync(path.join(repo, 'src/docs/plan.md'), 'utf8')).toBe('# Plan');

    page.once('dialog', (dialog) => dialog.accept());
    await page.getByRole('button', { name: 'Delete this file' }).click();
    await expect(page.getByText('Pick a file')).toBeVisible();
    await expect(tree(page).getByRole('button', { name: 'plan.md' })).toHaveCount(0);
    expect(fs.existsSync(path.join(repo, 'src/docs/plan.md'))).toBe(false);
  });

  test('a large file stays fast: only the visible lines are drawn', async ({ page }) => {
    await openFile(page, 'long.ts');
    await expect(editor(page)).toHaveValue(/value19999/);
    const lines = page.locator('.editor-code .editor-line');
    expect(await lines.count()).toBeLessThan(200);
    await expect(page.locator('.editor-gutter .editor-line').first()).toHaveText('1');
    // Jump to the end: the last lines are drawn, the first are not.
    await editor(page).click();
    await page.keyboard.press('Control+End');
    await expect(page.locator('.editor-gutter .editor-line').last()).toHaveText('20000');
    await expect(lines.last().locator('.t-n')).toHaveText('19999');
    expect(await lines.count()).toBeLessThan(200);
    // Typing at the end is immediate.
    const started = Date.now();
    await page.keyboard.type('\nexport const last = true;');
    await expect(lines.last().locator('.t-k').first()).toHaveText('export');
    expect(Date.now() - started).toBeLessThan(4000);
    await expect(page.locator('.editor-gutter .editor-line').last()).toHaveText('20001');
  });

  test('the files of a session survive a visit to the conversation', async ({ page }) => {
    await openFile(page, 'data.csv');
    await editor(page).click();
    await page.keyboard.press('Control+End');
    await page.keyboard.type('3,Grace,100');
    await page.getByRole('tab', { name: 'Chat' }).click();
    await expect(page.locator('.composer')).toBeVisible();
    await page.getByRole('tab', { name: 'Files' }).click();
    await expect(editor(page)).toHaveValue(/3,Grace,100$/);
    // Leaving the view saved it, without waiting for a pause in the typing.
    await expect(page.getByTitle('Unsaved changes')).toHaveCount(0);
    expect(fs.readFileSync(path.join(repo, 'data.csv'), 'utf8')).toMatch(/3,Grace,100$/);
  });
});
