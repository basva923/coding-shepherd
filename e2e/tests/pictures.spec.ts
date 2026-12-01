// Pictures: what an agent was shown is in the conversation, a picture a
// text names is shown with it, and a picture that changed is in the diff
// as it was and as it is.
import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test';
import fs from 'node:fs';
import path from 'node:path';
import { api, makeRepo, openSession, png, send, startSession, waitForState } from '../support';

interface TraceEvent {
  seq: number;
  kind: string;
  data: any;
}

const trace = async (request: APIRequestContext, id: string): Promise<TraceEvent[]> => (await api(request, 'get', `/api/sessions/${id}/events?limit=500`)).events;
/** The size the browser drew a picture from: 0 while it is not there. */
const drawn = (image: Locator) => image.evaluate((img: HTMLImageElement) => `${img.naturalWidth}x${img.naturalHeight}`);
/** The requests for pictures the page makes from here on. */
function fetched(page: Page, part: string): string[] {
  const urls: string[] = [];
  page.on('request', (request) => request.url().includes(part) && urls.push(request.url()));
  return urls;
}

test.describe('pictures in a conversation', () => {
  let repo = '';
  test.beforeAll(() => {
    repo = makeRepo('pictures', {
      'logo.png': png(40, 30),
      'docs/guide.md': '# Guide\n\nThe start page:\n\n![The start page](img/start.png)\n\nAnd the logo: ![logo](../logo.png)\n\nSee `guide.md:1`.\n',
      'docs/img/start.png': png(64, 48, [20, 160, 90]),
      'notes.txt': 'not a picture\n',
    });
  });

  test('a picture the agent looked at is shown where it looked, and opens at full size', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'look at the picture', title: 'Looks at a picture' });
    await openSession(page, session.id);
    await expect(page.locator('.msg-assistant')).toContainText('Done. You said: look at the picture');
    // Under the step that read it, without opening the step.
    const step = page.locator('.tool').filter({ hasText: 'screenshot.png' });
    const picture = step.locator('.trace-pictures img');
    await expect(picture).toBeVisible();
    await expect.poll(() => drawn(picture)).toBe('240x160');
    await expect(step.locator('.tool-body')).toHaveCount(0);

    // At full size, with what it is; a click shows it at its own size.
    await step.getByRole('button', { name: 'Show screenshot.png at full size' }).click();
    const dialog = page.getByRole('dialog', { name: 'screenshot.png' });
    await expect(dialog.locator('img')).toBeVisible();
    await expect(dialog).toContainText(/240 × 160 · PNG · \d+ kB/);
    await expect(dialog.getByRole('link', { name: 'Download' })).toHaveAttribute('download', 'screenshot.png');
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);

    // The trace names the picture; its bytes are not in it.
    const events = await trace(request, session.id);
    const end = events.find((event) => event.kind === 'tool_end' && event.data.images)!;
    const [named] = end.data.images;
    expect(named).toEqual({ id: expect.stringMatching(/^[0-9a-f]{32}$/), mime: 'image/png', size: expect.any(Number) });
    const parts = events.filter((event) => event.kind === 'image');
    expect(parts.map((part) => part.data)).toEqual([{ id: named.id, mime: 'image/png', size: named.size, offset: 0, bytes: named.size }]);
    expect(parts[0]!.seq).toBeLessThan(end.seq);
    expect(JSON.stringify(events).length).toBeLessThan(20_000);
    // The whole trace shows that it arrived.
    await page.keyboard.press('t');
    await expect(page.locator('.rawrow').filter({ hasText: 'image' }).filter({ hasText: `${named.size} of ${named.size} bytes` })).toBeVisible();

    // It is handed out as a download that can never be a page of this site.
    const response = await request.get(`/api/sessions/${session.id}/images/${named.id}`);
    expect(response.status()).toBe(200);
    expect(response.headers()['content-type']).toBe('application/octet-stream');
    expect(response.headers()['content-security-policy']).toContain('sandbox');
    expect(response.headers()['content-disposition']).toContain('attachment');
    const bytes = await response.body();
    expect(bytes.length).toBe(named.size);
    expect(bytes.subarray(0, 8).toString('latin1')).toBe('\x89PNG\r\n\x1a\n');
    // Nothing but pictures of this session.
    for (const other of ['0'.repeat(32), 'nope', `${named.id}x`, '..%2F..%2Fsettings']) {
      expect((await request.get(`/api/sessions/${session.id}/images/${other}`)).status(), other).toBe(404);
    }
    const elsewhere = await startSession(request, { cwd: repo, title: 'Another session' });
    expect((await request.get(`/api/sessions/${elsewhere.id}/images/${named.id}`)).status()).toBe(404);

    // A picture goes with its session.
    await api(request, 'delete', `/api/sessions/${session.id}`);
    expect((await request.get(`/api/sessions/${session.id}/images/${named.id}`)).status()).toBe(404);
  });

  test('a large picture arrives in parts, and one looked at twice is kept once', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'look at the large picture twice', title: 'Looks twice' });
    await waitForState(request, session.id, 'idle');
    const events = await trace(request, session.id);
    const ends = events.filter((event) => event.kind === 'tool_end' && event.data.images);
    expect(ends).toHaveLength(2);
    const named = ends[0]!.data.images[0];
    expect(ends[1]!.data.images).toEqual([named]);
    expect(named.size).toBeGreaterThan(2_800_000);
    // Parts of half a megabyte, one after the other, once.
    const parts = events.filter((event) => event.kind === 'image').map((event) => event.data);
    expect(parts.length).toBe(Math.ceil(named.size / (512 * 1024)));
    expect(parts.map((part) => part.offset)).toEqual(parts.map((_, n) => n * 512 * 1024));
    expect(parts.reduce((sum, part) => sum + part.bytes, 0)).toBe(named.size);
    expect((await (await request.get(`/api/sessions/${session.id}/images/${named.id}`)).body()).length).toBe(named.size);

    await openSession(page, session.id);
    const pictures = page.locator('.trace-pictures img');
    await expect(pictures).toHaveCount(2);
    await expect.poll(() => drawn(pictures.first())).toBe('1200x800');
    // In the conversation it takes the room of a thumbnail, whatever its size.
    expect((await pictures.first().boundingBox())!.height).toBeLessThanOrEqual(170);
  });

  test('a picture is fetched when it comes on screen', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, prompt: 'look at the picture', title: 'Scrolled away' });
    await waitForState(request, session.id, 'idle');
    for (const more of ['tell me a story', 'tell me another story', 'and one more story']) {
      await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: more });
      await waitForState(request, session.id, 'idle');
    }
    const requests = fetched(page, '/images/');
    await page.setViewportSize({ width: 1100, height: 500 });
    await openSession(page, session.id);
    // The conversation opens at its end: the picture is far above.
    await expect(page.locator('.msg-assistant').last()).toContainText('never went looking for oats again');
    await expect(page.locator('.trace-pictures .picture')).toHaveCount(1);
    await page.waitForTimeout(300);
    expect(requests).toHaveLength(0);
    await page.locator('.trace-pictures').scrollIntoViewIfNeeded();
    await expect(page.locator('.trace-pictures img')).toBeVisible();
    expect(requests).toHaveLength(1);
  });

  test('a picture an agent names in its answer is shown when it is a file of the session', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, title: 'Names pictures' });
    await openSession(page, session.id);
    const elsewhere = fetched(page, 'example.com');
    await send(page, 'parrot Here it is: ![The logo](logo.png) and ![remote](https://example.com/track.png) and ![text](notes.txt) and ![out](../../etc/hosts.png) and ![gone](missing.png)');
    const answer = page.locator('.msg-assistant').last();
    const picture = answer.getByRole('img', { name: 'The logo' });
    await expect(picture).toBeVisible();
    await expect.poll(() => drawn(picture)).toBe('40x30');
    // A picture from elsewhere is a link: reading an answer fetches nothing from anywhere.
    await expect(answer.getByRole('link', { name: 'remote' })).toHaveAttribute('href', 'https://example.com/track.png');
    // What is no picture, or no file of the session, stays what was written.
    await expect(answer).toContainText('![text](notes.txt)');
    await expect(answer).toContainText('![out](../../etc/hosts.png)');
    // A picture that is not there says so, in the room it would have taken.
    await expect(answer.locator('.picture-failed')).toContainText(/No such file|missing\.png/);
    await expect(answer.locator('img')).toHaveCount(1);
    expect(elsewhere).toHaveLength(0);
  });

  test('the preview of a document shows the pictures next to it', async ({ page, request }) => {
    const session = await startSession(request, { cwd: repo, title: 'Reads the guide' });
    await openSession(page, session.id, 'files');
    await page.locator('.tree').getByRole('button', { name: 'docs', exact: true }).click();
    await page.locator('.tree').getByRole('button', { name: 'guide.md', exact: true }).click();
    await page.getByRole('button', { name: 'Preview' }).click();
    const preview = page.locator('.viewer-scroll');
    // Paths are the document's own: `img/start.png` is next to it, `../logo.png` one folder up.
    await expect.poll(() => drawn(preview.getByRole('img', { name: 'The start page' }))).toBe('64x48');
    await expect.poll(() => drawn(preview.getByRole('img', { name: 'logo' }))).toBe('40x30');
    // A file it names opens there.
    await expect(preview.locator('a.file-ref')).toHaveText('guide.md:1');

    // A picture file itself says what it is, and opens at its own size.
    await page.locator('.tree').getByRole('button', { name: 'img', exact: true }).click();
    await page.locator('.tree').getByRole('button', { name: 'start.png', exact: true }).click();
    const viewer = page.locator('.viewer-image');
    await expect.poll(() => drawn(viewer.locator('img'))).toBe('64x48');
    await expect(viewer.locator('.picture-info')).toHaveText(/^64 × 48 · PNG · \d+ B$/);
    // It is not drawn larger than it is.
    await viewer.getByRole('button', { name: /full size/ }).click();
    await expect(page.getByRole('dialog', { name: 'docs/img/start.png' })).toContainText('64 × 48');
  });
});

test.describe('pictures in the changes', () => {
  test('a picture that changed is shown as it was and as it is', async ({ page, request }) => {
    const repo = makeRepo('picture-changes', {
      'art/logo.png': png(40, 30),
      'art/old.png': png(20, 20),
      'art/moved.png': png(33, 22, [200, 40, 40]),
      'src/app.ts': 'export const a = 1;\n',
      'data.bin': Buffer.from([0, 1, 2, 3]),
    });
    fs.writeFileSync(path.join(repo, 'art/logo.png'), png(80, 60, [220, 120, 20]));
    fs.rmSync(path.join(repo, 'art/old.png'));
    fs.renameSync(path.join(repo, 'art/moved.png'), path.join(repo, 'art/renamed.png'));
    fs.appendFileSync(path.join(repo, 'art/renamed.png'), Buffer.alloc(8));
    fs.writeFileSync(path.join(repo, 'art/new.png'), png(16, 12));
    fs.writeFileSync(path.join(repo, 'src/app.ts'), 'export const a = 2;\n');
    fs.writeFileSync(path.join(repo, 'data.bin'), Buffer.from([0, 9, 9, 9]));
    // The session works in a folder of the repository: the diff is the repository's.
    const session = await startSession(request, { cwd: path.join(repo, 'src'), title: 'Changed pictures' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id, 'changes');
    const file = (name: string) => page.locator('.diff-file').filter({ has: page.locator('.diff-file-head code', { hasText: name }) });
    /** A picture of a file, once it is looked at: what is below the screen is not fetched. */
    const shown = async (name: string, which = 'img') => {
      await file(name).scrollIntoViewIfNeeded();
      return file(name).locator(which);
    };

    // Before and after, next to each other, each with its size.
    const changed = file('art/logo.png');
    await expect(changed.locator('figcaption')).toHaveText(['Before', 'After']);
    await expect.poll(() => drawn(changed.locator('.diff-picture-old img'))).toBe('40x30');
    await expect.poll(() => drawn(changed.locator('.diff-picture-new img'))).toBe('80x60');
    await expect(changed.locator('.diff-picture-old .picture-info')).toHaveText(/^40 × 30 · PNG/);
    await expect(changed.locator('.diff-picture-new .picture-info')).toHaveText(/^80 × 60 · PNG/);
    // Small pictures are not blown up.
    expect((await changed.locator('.diff-picture-new img').evaluate((img: HTMLImageElement) => getComputedStyle(img).objectFit))).toBe('scale-down');

    // One that is new has no before, one that is gone no after.
    const added = file('art/new.png');
    await expect(added.locator('figcaption')).toHaveText(['Added']);
    await expect.poll(async () => drawn(await shown('art/new.png'))).toBe('16x12');
    const removed = file('art/old.png');
    await expect(removed.locator('figcaption')).toHaveText(['Deleted']);
    await expect.poll(async () => drawn(await shown('art/old.png'))).toBe('20x20');

    // Other files are as they were: lines, or a word that they are binary.
    await expect(file('src/app.ts').locator('.diff-line.diff-add')).toContainText('export const a = 2;');
    await expect(file('data.bin')).toContainText('Binary files');
    await expect(file('data.bin').locator('img')).toHaveCount(0);

    // A picture opens at full size from here too, and folds like any file.
    await changed.scrollIntoViewIfNeeded();
    await changed.getByRole('button', { name: 'Show art/logo.png at full size' }).click();
    await expect(page.getByRole('dialog', { name: 'art/logo.png' })).toContainText('80 × 60');
    await page.keyboard.press('Escape');
    await changed.locator('.diff-file-head > button').click();
    await expect(changed.locator('.diff-pictures')).toHaveCount(0);

    // When the file changes again, so does what is shown.
    await changed.locator('.diff-file-head > button').click();
    fs.writeFileSync(path.join(repo, 'art/logo.png'), png(100, 50));
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await expect.poll(async () => drawn(await shown('art/logo.png', '.diff-picture-new img'))).toBe('100x50');
    await expect.poll(async () => drawn(await shown('art/logo.png', '.diff-picture-old img'))).toBe('40x30');

    // Only files of the repository, and of the commit compared with, are handed out.
    const base = (await api(request, 'get', `/api/sessions/${session.id}/diff?mode=worktree`)).base_id;
    const blob = (query: string) => request.get(`/api/sessions/${session.id}/diff/blob?${query}`);
    const old = await blob(`side=old&base=${base}&path=art/logo.png`);
    expect(old.status()).toBe(200);
    expect(old.headers()['content-type']).toBe('application/octet-stream');
    expect(old.headers()['content-security-policy']).toContain('sandbox');
    expect((await old.body()).equals(png(40, 30))).toBe(true);
    for (const query of [
      'side=old&base=HEAD&path=art/logo.png',
      `side=old&base=${base}&path=art/new.png`,
      `side=old&base=${base}&path=../../etc/hostname`,
      'side=new&path=../../etc/hostname',
      'side=new&path=/etc/hostname',
      'side=new&path=.git/config',
      'side=new&path=art/gone.png',
    ]) {
      expect((await blob(query)).status(), query).toBeGreaterThanOrEqual(400);
    }
  });
});
