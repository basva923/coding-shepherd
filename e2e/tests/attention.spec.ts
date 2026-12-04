// What needs you: which sessions were read and which were not, the one
// list that says what to do next, and questions that only an answer answers.
import { expect, test } from '@playwright/test';
import { answer, api, composer, makeRepo, navRow, navigation, notice, openSession, projectFor, replies, said, send, sessionInfo, startSession, trace, waitForState } from '../support';

const FINISHED = 'Finished, not read yet';
const ASKS = 'Asks you something';

/** The sessions under a heading of the navigation ("Needs you", "Working", "Done"), by their titles. */
async function listed(page: import('@playwright/test').Page, heading: string): Promise<string[]> {
  return navigation(page).evaluate((nav, wanted) => {
    const titles: string[] = [];
    let inside = false;
    for (const element of nav.querySelectorAll('.nav-label, .nav-row')) {
      if (element.classList.contains('nav-label')) inside = (element.textContent ?? '').trim().startsWith(wanted);
      else if (inside) titles.push(element.querySelector('.nav-item-title')?.textContent ?? '');
    }
    return titles;
  }, heading);
}

/** What "Needs you" lists, but for the session these tests leave at work: it may finish, and is then something to read. */
const needing = async (page: import('@playwright/test').Page) => (await listed(page, 'Needs you')).filter((title) => title !== 'Leave me');

test.describe('what needs you', () => {
  // The lists can be narrowed to one project once there is more than one.
  test.beforeAll(async ({ request }) => {
    await projectFor(request, makeRepo('another-project'));
  });

  test('a turn that ended is unread until its conversation is looked at', async ({ page, request }) => {
    const project = await projectFor(request, makeRepo('reading'));
    const done = await startSession(request, { project_id: project.id, prompt: 'hello reader', title: 'Read me' });
    const asking = await startSession(request, { project_id: project.id, prompt: 'ask me a question', title: 'Answer me' });
    const working = await startSession(request, { project_id: project.id, prompt: 'do something slow', title: 'Leave me' });
    await waitForState(request, done.id, 'idle');
    await waitForState(request, asking.id, 'waiting');

    // A page that shows no conversation reads none.
    await page.goto('/#/projects');
    const nav = navigation(page);
    await nav.getByLabel('Project', { exact: true }).selectOption({ label: project.name });
    await expect(navRow(page, 'Read me', FINISHED)).toBeVisible();
    await expect(navRow(page, 'Answer me', ASKS)).toBeVisible();
    // One list says what to do next: who waits for you first, then what there is to read. What is at work needs nobody.
    expect(await needing(page)).toEqual(['Answer me', 'Read me']);
    expect(await listed(page, 'Working')).toEqual(['Leave me']);
    expect(await listed(page, 'Done')).toEqual([]);
    // Bold, as in a mailbox; and the tab says how much waits, for when another one is in front.
    await expect(navRow(page, 'Read me')).toHaveClass(/unread/);
    await expect(page).toHaveTitle(/^\(\d+\) Coding Shepherd$/);
    const before = await sessionInfo(request, done.id);
    expect(before.news_seq).toBeGreaterThan(before.read_seq);

    // Opening it reads it: it is done, and no longer asks for anything.
    await navRow(page, 'Read me').click();
    await expect(replies(page).filter({ hasText: 'Done. You said: hello reader' })).toBeVisible();
    await expect.poll(() => listed(page, 'Done')).toEqual(['Read me']);
    await expect(navRow(page, 'Read me')).not.toHaveClass(/unread/);
    const after = await sessionInfo(request, done.id);
    expect(after.read_seq).toBe(after.news_seq);

    // A question that was seen and not answered goes on needing you.
    await navRow(page, 'Answer me').click();
    await expect(page.locator('.tcard').filter({ hasText: 'The agent asks' })).toBeVisible();
    await expect(navRow(page, 'Answer me', ASKS)).toBeVisible();
    expect(await needing(page)).toEqual(['Answer me']);

    // What it says while you are not looking is news again.
    await api(request, 'post', `/api/sessions/${done.id}/messages`, { text: 'and once more', source: 'voice' });
    await expect(navRow(page, 'Read me', FINISHED)).toBeVisible();
    // "Mark read" deals with what there is to read; what waits for you stays.
    await nav.getByRole('button', { name: 'Mark read' }).click();
    await expect.poll(() => needing(page)).toEqual(['Answer me']);
    await expect(navRow(page, 'Read me')).not.toHaveClass(/unread/);

    await api(request, 'post', `/api/sessions/${working.id}/abort`);
    for (const id of [done.id, asking.id, working.id]) await api(request, 'delete', `/api/sessions/${id}`);
  });

  test('a session can be kept unread, to come back to', async ({ page, request }) => {
    const session = await startSession(request, { cwd: makeRepo('keeping'), prompt: 'hello keeper', title: 'Keep me' });
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    await expect(navRow(page, 'Keep me')).not.toHaveClass(/unread/);
    // Marked unread while it is open, it stays unread: the page does not read it again at once.
    await composer(page).press('Escape');
    await page.keyboard.press('Shift+U');
    await expect(navRow(page, 'Keep me', FINISHED)).toBeVisible();
    await page.goto('/#/projects');
    await expect(navRow(page, 'Keep me', FINISHED)).toBeVisible();
    expect((await sessionInfo(request, session.id)).read_seq).toBeLessThan((await sessionInfo(request, session.id)).news_seq);
    // "u" goes to what needs you next; looking at it reads it.
    await page.keyboard.press('u');
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await openSession(page, session.id);
    await expect(navRow(page, 'Keep me')).not.toHaveClass(/unread/);
    // The same key puts it back, and takes it off again.
    await composer(page).press('Escape');
    await page.keyboard.press('Shift+U');
    await expect(navRow(page, 'Keep me')).toHaveClass(/unread/);
    await page.keyboard.press('Shift+U');
    await expect(navRow(page, 'Keep me')).not.toHaveClass(/unread/);
    await api(request, 'delete', `/api/sessions/${session.id}`);
  });

  test('the board puts what needs you first, and a tile is read when you say so', async ({ page, request }) => {
    const project = await projectFor(request, makeRepo('glancing'));
    const first = await startSession(request, { project_id: project.id, prompt: 'hello board', title: 'Glance at me' });
    await waitForState(request, first.id, 'idle');
    await page.goto('/#/projects');
    await navigation(page).getByLabel('Project', { exact: true }).selectOption({ label: project.name });
    await page.goto('/#/board');
    const tile = page.getByRole('article', { name: 'Glance at me' });
    await expect(tile).toContainText(FINISHED);
    await expect(page.getByText('1 needs you')).toBeVisible();
    // What nobody read is not swept away with what is done.
    await expect(page.getByRole('button', { name: /^Archive done/ })).toHaveCount(0);
    // Seeing a tile is a glance: reading it is said.
    await expect(tile).toContainText('Done. You said: hello board');
    await expect(tile).toContainText(FINISHED);
    await tile.getByRole('button', { name: 'Mark “Glance at me” as read' }).click();
    await expect(tile).toContainText('Idle');
    await expect(page.getByText('1 needs you')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Archive done (1)' })).toBeVisible();
    // Answering from the tile is your own hand in the session: what was there is read.
    const reply = tile.getByRole('textbox', { name: 'Message Glance at me' });
    await reply.fill('ask me a question');
    await reply.press('Enter');
    await expect(tile).toContainText(ASKS);
    // What is typed in a tile that shows a question answers that question.
    await expect(reply).toHaveAttribute('placeholder', 'Answer…');
    await reply.fill('Neither of them');
    await reply.press('Enter');
    await expect(tile).toContainText('Going with: Neither of them');
    const events = await trace(request, first.id);
    expect(events.find((event) => event.kind === 'question_done')?.data).toMatchObject({ answer: 'Neither of them', by: 'user' });
    await api(request, 'delete', `/api/sessions/${first.id}`);
  });
});

test.describe('a question is answered by an answer', () => {
  test('what is typed while a question is open answers it, by name; a message waits its turn', async ({ page, request }) => {
    const session = await startSession(request, { cwd: makeRepo('answers'), prompt: 'ask me a question', title: 'Typed answer' });
    await waitForState(request, session.id, 'waiting');
    // A message that arrives from elsewhere — it did not see the question — is not its answer.
    await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: 'and write it down' });
    await openSession(page, session.id);
    await expect(said(page).filter({ hasText: 'and write it down' })).toBeVisible();
    const card = page.locator('.tcard').filter({ hasText: 'The agent asks' });
    await expect(card.locator('.tcard-answer')).toHaveCount(0);
    expect((await sessionInfo(request, session.id)).state).toBe('waiting');
    // The message box says what it will do, and does it.
    await expect(composer(page)).toHaveAttribute('placeholder', 'Type your answer…');
    await send(page, 'A bit of both');
    await expect(card.locator('.tcard-answer')).toHaveText('A bit of both');
    await expect(replies(page).filter({ hasText: 'Going with: A bit of both' })).toBeVisible();
    // The message that waited is the turn after.
    await expect(replies(page).filter({ hasText: 'Done. You said: and write it down' })).toBeVisible();
    await api(request, 'delete', `/api/sessions/${session.id}`);
  });

  test('Shepherd is shown a question instead of answering it with a message', async ({ page, request }) => {
    const project = await projectFor(request, makeRepo('asking'));
    const shepherd = await api(request, 'post', '/api/sessions', { kind: 'orchestrator', backend: 'mock', fresh: true });
    await openSession(page, shepherd.id);
    // Say something to Shepherd once it rests: a message typed into a turn steers it, which the scripted one ignores.
    const say = async (text: string) => {
      await waitForState(request, shepherd.id, 'idle');
      await send(page, text);
    };
    await say(`in ${project.name} start: ask me a question about the fence`);
    await expect(replies(page).filter({ hasText: 'Started "ask me a question about the fence"' })).toBeVisible();
    const child = (await api(request, 'get', '/api/sessions')).sessions.find((s: any) => s.title === 'ask me a question about the fence');
    await waitForState(request, child.id, 'waiting');
    const question = (await trace(request, child.id)).find((event) => event.kind === 'question')!.data.id as string;
    // It is told what the session asks, with the name an answer has to give.
    // (An update may tell of several sessions at once; the scripted Shepherd repeats its first line only.)
    const told = async () => (await trace(request, shepherd.id)).some((event) => event.kind === 'user' && event.data.source === 'system' && event.data.text.includes(`is waiting for its question (request_id ${question}): "Which approach do you prefer?"`));
    await expect.poll(told, { timeout: 20_000 }).toBe(true);
    await expect(replies(page).filter({ hasText: /^Update:/ }).last()).toBeVisible();
    // A session it started is new to you until you open it, and says that it asks something.
    await expect(navRow(page, 'ask me a question about the fence', ASKS)).toContainText('New');

    // Passing something on to that session does not answer its question: the message is refused, the question shown.
    await say('tell ask me a question about the fence: paint it green');
    await expect(replies(page).filter({ hasText: 'Your message was not sent' })).toContainText(`is waiting for an answer to its question (request_id ${question})`);
    const events = await trace(request, child.id);
    expect(events.some((event) => event.kind === 'question_done' || (event.kind === 'user' && event.data.text === 'paint it green'))).toBe(false);
    expect((await sessionInfo(request, child.id)).state).toBe('waiting');

    // With the question in front of it, it can give your answer; the conversation says who answered.
    await say(`answer ask me a question about the fence: ${question} Proper refactor`);
    await expect(replies(page).filter({ hasText: 'Answered "ask me a question about the fence".' })).toBeVisible();
    await waitForState(request, child.id, 'idle');
    await navRow(page, 'ask me a question about the fence').click();
    await expect(page.locator('.tcard-answer')).toContainText('Proper refactor');
    await expect(page.locator('.tcard-answer')).toContainText('answered by Shepherd');
    // Opened: no longer new.
    await expect(navRow(page, 'ask me a question about the fence')).not.toContainText('New');

    // And it can say what waits for you.
    const waiting = await startSession(request, { project_id: project.id, prompt: 'ask me a question', title: 'Still open' });
    await waitForState(request, waiting.id, 'waiting');
    await openSession(page, shepherd.id);
    await say('what needs me');
    await expect(replies(page).filter({ hasText: '"Still open" — waiting for an answer' })).toBeVisible();
    await answer(request, waiting.id, 'Quick fix');
    await waitForState(request, waiting.id, 'idle');
    for (const id of [child.id, waiting.id, shepherd.id]) await api(request, 'delete', `/api/sessions/${id}`);
  });

  test('nothing needs you: the key says so', async ({ page, request }) => {
    // Whatever other tests left waiting is read or answered here, so that the queue is empty.
    const sessions = (await api(request, 'get', '/api/sessions')).sessions as any[];
    const open = sessions.filter((s) => !s.archived_at);
    test.skip(open.some((s) => s.state === 'waiting' || s.state === 'error'), 'another test left a session waiting');
    await api(request, 'post', '/api/sessions/read', { ids: open.map((s) => s.id) });
    await page.goto('/#/projects');
    // (The title is this one too before the sessions are there: wait for them.)
    await expect(navigation(page).getByRole('button', { name: /^Shepherd/ })).toBeVisible();
    await expect(page).toHaveTitle('Coding Shepherd');
    await page.keyboard.press('u');
    await expect(notice(page, 'Nothing needs you right now.')).toBeVisible();
  });
});
