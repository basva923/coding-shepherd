// A long conversation is a window on what the server stored: what is not
// looked at is not in the page, and is there when it is looked for.
import { expect, test, type Page } from '@playwright/test';
import { api, lastReply, makeRepo, navigation, openSession, png, replies, startSession, tell, trace, waitForState, type SessionInfo } from '../support';

const scroller = (page: Page) => page.locator('.trace');
const earlier = (page: Page) => page.getByRole('button', { name: 'Show earlier messages' });
/** How many events the page asks for or is sent does not show; how many rows it holds does. */
const rows = (page: Page) => page.locator('.trace-row').count();
const wheelUp = async (page: Page, by = 3000) => {
  await scroller(page).hover();
  await page.mouse.wheel(0, -by);
};

test.describe('a long conversation', () => {
  test.describe.configure({ mode: 'serial' });
  let session: SessionInfo;
  test.beforeAll(async ({ request }) => {
    session = await startSession(request, { cwd: makeRepo('marathon'), prompt: 'run a marathon', title: 'Marathon' });
    await waitForState(request, session.id, 'idle');
  });

  test('its steps come without their long output, which is there when one is opened', async ({ page, request }) => {
    const pages: { events: { kind: string; data: Record<string, any> }[] }[] = [];
    page.on('response', async (response) => {
      if (response.url().includes(`${session.id}/events?`) && response.url().includes('brief=true')) pages.push(await response.json());
    });
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText('Done. You said: run a marathon');
    const ends = pages[0]!.events.filter((event) => event.kind === 'tool_end');
    expect(ends.length).toBeGreaterThan(50);
    for (const { data } of ends) {
      expect(data.cut).toBe(true);
      expect(data.output.length).toBeLessThan(2000);
    }
    // What is stored, and what everyone else is given, is whole.
    const stored = (await trace(request, session.id)).filter((event) => event.kind === 'tool_end');
    expect(stored.every((event) => !event.data.cut && event.data.output.length > 5900)).toBe(true);

    const step = page.locator('.tool').filter({ hasText: 'make leg-40 step-12' });
    await step.getByRole('button').first().click();
    const output = step.locator('.tool-output');
    await expect(output).toContainText('leg 40 step 12 begins');
    await expect(output).toContainText('leg 40 step 12 ends');
    expect((await output.textContent())!.length).toBeGreaterThan(5900);
    await expect(step.getByText('Loading the rest…')).toHaveCount(0);
  });

  test('a step whose output cannot be fetched says so', async ({ page }) => {
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText('Done. You said: run a marathon');
    await page.route('**/events?*', (route) => route.abort());
    const step = page.locator('.tool').filter({ hasText: 'make leg-40 step-11' });
    await step.getByRole('button').first().click();
    await expect(step).toContainText('The rest could not be loaded');
    // What did come is shown.
    await expect(step.locator('.tool-output')).toContainText('leg 40 step 11 begins');
  });

  test('older messages come when they are scrolled to, and what is read stays in its place', async ({ page }) => {
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText('Done. You said: run a marathon');
    await expect(earlier(page)).toHaveCount(1);
    await expect(replies(page).filter({ hasText: 'Leg 1 of 40' })).toHaveCount(0);

    // The next page is held back, to see what its arrival does to what is on screen.
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    await page.route('**/events?*before=*', async (route) => {
      await held;
      await route.continue();
    });
    await scroller(page).evaluate((el) => (el.scrollTop = 60));
    await expect(page.getByText('Loading earlier messages…')).toBeVisible();
    const first = replies(page).first();
    const text = (await first.textContent())!.match(/Leg \d+ of 40/)![0];
    const mark = replies(page).filter({ hasText: text });
    const before = (await mark.boundingBox())!.y;
    const had = await rows(page);
    release();
    await expect.poll(() => rows(page)).toBeGreaterThan(had);
    await expect.poll(async () => Math.abs((await mark.boundingBox())!.y - before)).toBeLessThan(2);

    // On to the very start.
    await expect(async () => {
      await wheelUp(page, 20_000);
      await expect(page.locator('.msg-user .bubble').first()).toBeInViewport({ timeout: 500 });
    }).toPass();
    await expect(earlier(page)).toHaveCount(0);
    for (let leg = 1; leg <= 40; leg++) await expect(replies(page).filter({ hasText: `Leg ${leg} of 40` })).toHaveCount(1);
  });

  test('while it goes on, what is far above its end is let go of, and can be read again', async ({ page, request }) => {
    test.setTimeout(90_000);
    await openSession(page, session.id);
    await expect(replies(page).last()).toContainText('Done. You said: run a marathon');
    const counts: number[] = [];
    for (const message of ['a second marathon', 'a third marathon', 'a fourth marathon']) {
      await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: message });
      await expect(replies(page).last()).toContainText(`Done. You said: ${message}`, { timeout: 20_000 });
      counts.push(await rows(page));
    }
    // 80 rows more every time, if everything stayed.
    expect(Math.max(...counts)).toBeLessThan(200);
    await expect(earlier(page)).toHaveCount(1);
    // At the end, where the reader was.
    await expect(replies(page).last()).toBeInViewport();

    await expect(async () => {
      await wheelUp(page, 20_000);
      await expect(page.locator('.msg-user .bubble').filter({ hasText: /^run a marathon/ })).toBeInViewport({ timeout: 500 });
    }).toPass({ timeout: 30_000 });
    await expect(page.locator('.msg-user .bubble')).toHaveCount(4);
    await expect(replies(page).filter({ hasText: 'Leg 7 of 40' })).toHaveCount(4);
  });
});

test('a tile of the board that is out of sight follows its session when it comes on screen', async ({ page, request }) => {
  const repo = makeRepo('tiles');
  // The least recent of a board that is full.
  const last = await startSession(request, { cwd: repo, prompt: 'the lowest tile', title: 'Lowest tile' });
  await waitForState(request, last.id, 'idle');
  const others: SessionInfo[] = [];
  for (let i = 0; i < 9; i++) others.push(await startSession(request, { cwd: repo, prompt: `tile ${i}`, title: `Tile ${i}` }));
  for (const { id } of others) await waitForState(request, id, 'idle');
  await page.goto(`/#/projects`);
  await navigation(page).waitFor();
  const project = (await api(request, 'get', `/api/sessions/${last.id}/events?limit=1`)).session.project_id;
  await page.evaluate((id) => localStorage.setItem('shepherd.prefs', JSON.stringify({ ...JSON.parse(localStorage.getItem('shepherd.prefs') ?? '{}'), project: id })), project);
  await page.reload();
  await page.goto('/#/board');
  const tiles = page.locator('.tile');
  await expect(tiles).toHaveCount(10);
  await expect(tiles.first().locator('.msg-assistant')).toBeVisible();
  const lowest = tiles.last();
  await expect(lowest.locator('.trace-row')).toHaveCount(0);
  await lowest.scrollIntoViewIfNeeded();
  await expect(lowest.locator('.msg-assistant')).toBeInViewport();
  // And the first, now far away, rests.
  await expect(tiles.first().locator('.trace-row')).toHaveCount(0);
  for (const { id } of [last, ...others]) await api(request, 'delete', `/api/sessions/${id}`);
});

test('a tile shows the end of a long trace, and stays there as it grows', async ({ page, request }) => {
  const session = await startSession(request, { cwd: makeRepo('tile-end'), prompt: 'run a marathon', title: 'Tile at its end' });
  await waitForState(request, session.id, 'idle');
  await page.goto('/#/board');
  const tile = page.getByRole('article', { name: 'Tile at its end' });
  await tile.scrollIntoViewIfNeeded();
  await expect(tile.locator('.msg-assistant').last()).toBeInViewport();
  await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: 'tell me a story' });
  await expect(tile.locator('.msg-assistant').last()).toContainText('never went looking for oats again', { timeout: 20_000 });
  await expect(tile.locator('.msg-assistant').last()).toBeInViewport();
  const end = await tile.locator('.tile-trace').evaluate((el) => el.getBoundingClientRect().bottom - el.querySelector('.tile-rows')!.getBoundingClientRect().bottom);
  expect(Math.abs(end)).toBeLessThan(10);
  await api(request, 'delete', `/api/sessions/${session.id}`);
});

test('a picture far from the screen is let go of, and comes back', async ({ page, request }) => {
  const session = await startSession(request, { cwd: makeRepo('far-picture', { 'a.png': png(40, 30) }), prompt: 'look at the picture', title: 'Far picture' });
  await waitForState(request, session.id, 'idle');
  // Long answers push it more than its distance away.
  for (let i = 0; i < 2; i++) {
    await tell(request, session.id, `run marathon ${i}`);
    await expect.poll(() => lastReply(request, session.id), { timeout: 20_000 }).toContain(`Done. You said: run marathon ${i}`);
  }
  await openSession(page, session.id);
  const picture = page.locator('.trace-pictures img').first();
  const up = async () =>
    expect(async () => {
      await wheelUp(page, 20_000);
      await expect(picture).toBeInViewport({ timeout: 500 });
    }).toPass({ timeout: 30_000 });
  await up();
  await scroller(page).evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(page.locator('.trace-pictures img')).toHaveCount(0);
  await up();
  await expect.poll(() => picture.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(0);
});
