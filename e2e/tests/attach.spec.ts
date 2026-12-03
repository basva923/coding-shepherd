// Pictures sent with a message: a screenshot pasted into the message box, a
// file dropped on it or chosen. The agent gets the picture, and the
// conversation shows it with the message.
import { expect, test, type Locator } from '@playwright/test';
import { composer, idleSession, notice, openSession, paste, png, replies, said, send, sessionInfo, trace } from '../support';

/** A two by two bitmap: a picture, but not of a kind that is sent as it is. */
function bmp(): Buffer {
  const header = Buffer.alloc(54);
  header.write('BM');
  header.writeUInt32LE(70, 2);
  header.writeUInt32LE(54, 10);
  header.writeUInt32LE(40, 14);
  header.writeInt32LE(2, 18);
  header.writeInt32LE(2, 22);
  header.writeUInt16LE(1, 26);
  header.writeUInt16LE(24, 28);
  header.writeUInt32LE(16, 34);
  return Buffer.concat([header, Buffer.alloc(16, 0x80)]);
}

/** The size the browser drew a picture from. */
const drawn = (image: Locator) => image.evaluate((img: HTMLImageElement) => `${img.naturalWidth}x${img.naturalHeight}`);

test.describe('pictures sent with a message', () => {
  const screenshot = png(64, 48, [20, 160, 90]);
  let sessionId = '';
  test.beforeAll(async ({ request }) => {
    sessionId = (await idleSession(request, 'attach')).id;
  });
  test.beforeEach(async ({ page }) => {
    await openSession(page, sessionId);
  });
  const waiting = (page: import('@playwright/test').Page) => page.getByRole('list', { name: 'Pictures to send' });

  test('a pasted screenshot goes with the message, and the agent gets it', async ({ page, request }) => {
    const before = (await sessionInfo(request, sessionId)).last_seq as number;
    await composer(page).fill('what is on this');
    await paste(page, [{ name: 'image.png', type: 'image/png', bytes: screenshot }]);
    // It waits in the box, where it can be seen; the text is still there.
    await expect(waiting(page).getByRole('img')).toHaveCount(1);
    await expect.poll(() => drawn(waiting(page).getByRole('img'))).toBe('64x48');
    await expect(composer(page)).toHaveValue('what is on this');
    await composer(page).press('Enter');

    await expect(replies(page).last()).toContainText(`Done. You said: what is on this [with 1 image: image/png, ${screenshot.length} bytes]`);
    await expect(waiting(page)).toHaveCount(0);
    await expect(composer(page)).toHaveValue('');
    // The conversation shows the picture with the message it came with.
    const message = said(page).filter({ hasText: 'what is on this' }).last();
    await expect.poll(() => drawn(message.getByRole('img'))).toBe('64x48');
    // In the trace the message names the picture; its bytes came before it and are not in it.
    const events = (await trace(request, sessionId)).filter((event) => event.seq > before);
    expect(events.slice(0, 2).map((event) => event.kind)).toEqual(['image', 'user']);
    expect(events[1]!.data.images).toEqual([{ id: expect.stringMatching(/^[0-9a-f]{32}$/), mime: 'image/png', size: screenshot.length }]);
    expect(JSON.stringify(events)).not.toContain(screenshot.toString('base64').slice(0, 40));
  });

  test('pictures are chosen from files, taken away again, and sent without a word', async ({ page }) => {
    await page.getByLabel('Pictures to add').setInputFiles([
      { name: 'one.png', mimeType: 'image/png', buffer: png(10, 10) },
      { name: 'two.png', mimeType: 'image/png', buffer: png(20, 10, [200, 40, 40]) },
    ]);
    await expect(waiting(page).getByRole('img')).toHaveCount(2);
    await waiting(page).getByRole('button', { name: 'Remove picture 1' }).click();
    await expect(waiting(page).getByRole('img')).toHaveCount(1);
    await expect.poll(() => drawn(waiting(page).getByRole('img'))).toBe('20x10');
    // A picture is a message: there is something to send.
    await page.getByRole('button', { name: 'Send', exact: true }).click();
    await expect(replies(page).last()).toContainText('[with 1 image: image/png');
    await expect(waiting(page)).toHaveCount(0);
  });

  test('a picture of another kind is drawn again as one that can be sent', async ({ page, request }) => {
    const before = (await sessionInfo(request, sessionId)).last_seq as number;
    await paste(page, [{ name: 'old.bmp', type: 'image/bmp', bytes: bmp() }]);
    await expect.poll(() => drawn(waiting(page).getByRole('img'))).toBe('2x2');
    await send(page, 'and this one');
    await expect(replies(page).last()).toContainText('and this one [with 1 image: image/png');
    const sent = (await trace(request, sessionId)).find((event) => event.seq > before && event.kind === 'user')!;
    expect(sent.data.images).toEqual([expect.objectContaining({ mime: 'image/png' })]);
  });

  test('what is not a picture is refused, and nothing of the message is lost', async ({ page, request }) => {
    const before = (await sessionInfo(request, sessionId)).last_seq as number;
    // Called a picture, and not one: the server goes by the bytes.
    await page.getByLabel('Pictures to add').setInputFiles({ name: 'fake.png', mimeType: 'image/png', buffer: Buffer.from('<svg onload="alert(1)"/>') });
    await expect(waiting(page).getByRole('listitem')).toHaveCount(1);
    await composer(page).fill('look at my page');
    await composer(page).press('Enter');
    await expect(notice(page, 'this is not a picture that can be sent')).toBeVisible();
    await expect(composer(page)).toHaveValue('look at my page');
    await expect(waiting(page).getByRole('listitem')).toHaveCount(1);
    expect((await sessionInfo(request, sessionId)).last_seq).toBe(before);
    // A file that is no picture at all is not taken into the box.
    await waiting(page).getByRole('button', { name: 'Remove picture 1' }).click();
    await paste(page, [{ name: 'notes.txt', type: 'text/plain', bytes: Buffer.from('just text') }]);
    await expect(waiting(page)).toHaveCount(0);
  });

  test('pictures wait with the draft of their session', async ({ page, request }) => {
    const other = await idleSession(request, 'attach-other');
    await paste(page, [{ name: 'image.png', type: 'image/png', bytes: screenshot }]);
    await composer(page).fill('a draft');
    await expect(waiting(page).getByRole('img')).toHaveCount(1);
    // Looking at another session does not take them along, nor lose them.
    await openSession(page, other.id);
    await expect(composer(page)).toHaveValue('');
    await expect(waiting(page)).toHaveCount(0);
    await openSession(page, sessionId);
    await expect(composer(page)).toHaveValue('a draft');
    await expect(waiting(page).getByRole('img')).toHaveCount(1);
    await waiting(page).getByRole('button', { name: 'Remove picture 1' }).click();
    await composer(page).fill('');
  });
});
