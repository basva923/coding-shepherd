// Forking a conversation above one of its messages, and changing a message
// that was sent. A fork is a session of its own: its conversation is the
// other one's up to that message, and its agent remembers it so. Changing a
// message is a fork with the message sent again as it should have been; the
// session it was said in stays as it is.
import { execFileSync } from 'node:child_process';
import { expect, test, type Page } from '@playwright/test';
import { api, fork, forkRefused, idleSession, lastReply, makeRepo, navigation, openSession, png, replies, said, send, sessionInfo, startSession, tell, tellWithPicture, trace, waitForState } from '../support';

/** A title of its own: the tests share a server, and a try that is repeated finds what the first one left. */
const named = (what: string) => `${what} ${Date.now().toString(36)}`;
const forkButton = 'Fork above this message';
const editButton = 'Edit this message';
/** The session a page is on. */
const shown = (page: Page) => /ses_[a-z0-9]+/.exec(page.url())?.[0] ?? '';
const worktrees = (repo: string) => execFileSync('git', ['worktree', 'list'], { cwd: repo, encoding: 'utf8' }).trim().split('\n').length;

test.describe('forking a conversation', () => {
  test('a fork above a message has the conversation up to there, and its agent remembers that much', async ({ page, request }) => {
    const title = named('Forked here');
    const source = await idleSession(request, title);
    await tell(request, source.id, 'the colour is teal');
    await tell(request, source.id, 'the shape is a hexagon');
    await openSession(page, source.id);

    const second = said(page).filter({ hasText: 'the shape is a hexagon' });
    await second.hover();
    await second.getByRole('button', { name: forkButton }).click();
    // The fork is a session of its own, opened at once.
    await expect(page).not.toHaveURL(new RegExp(source.id));
    await expect(navigation(page).getByRole('link', { name: `${title} (fork)` })).toBeVisible();
    const forked = shown(page);
    // Its conversation is the other one's, up to above the message.
    await expect(said(page)).toHaveText([/the colour is teal/]);
    await expect(replies(page)).toHaveText([/Done\. You said: the colour is teal/]);
    // It says where it came from, and leads back there.
    const note = page.getByText(/^Forked from/);
    await expect(note).toContainText('The files are as they are now');
    await expect(note.getByRole('link', { name: title })).toHaveAttribute('href', `#/s/${source.id}`);

    // What its agent remembers is what the conversation shows.
    await send(page, 'recall');
    await expect(replies(page).last()).toContainText('Before this you said: “the colour is teal”.');

    // Its trace is numbered without holes, and what the other session spent stayed there.
    const events = await trace(request, forked);
    expect(events.map((event) => event.seq)).toEqual(events.map((_, index) => index + 1));
    expect(events.filter((event) => event.kind === 'usage')).toHaveLength(1);
    expect((await sessionInfo(request, forked)).model_calls).toBe(1);
    expect((await sessionInfo(request, source.id)).model_calls).toBe(2);
    // The session it came from is as it was, and goes on by itself.
    await tell(request, source.id, 'recall');
    expect(await lastReply(request, source.id)).toBe('Before this you said: “the colour is teal”, “the shape is a hexagon”.');
  });

  test('a message is changed by sending it again in a fork', async ({ page, request }) => {
    const source = await idleSession(request, named('Changed'));
    await tell(request, source.id, 'the colour is teal');
    await tell(request, source.id, 'the shape is a hexagn');
    await openSession(page, source.id);

    const typo = said(page).filter({ hasText: 'hexagn' });
    await typo.hover();
    await typo.getByRole('button', { name: editButton }).click();
    const box = page.getByRole('textbox', { name: 'The message, changed' });
    await expect(box).toHaveValue('the shape is a hexagn');
    await expect(box).toBeFocused();
    await expect(page.getByText(/this session stays as it is, and so do the files/)).toBeVisible();
    // Escape leaves everything as it was.
    await box.press('Escape');
    await expect(box).toHaveCount(0);
    await expect(typo).toBeVisible();

    await typo.hover();
    await typo.getByRole('button', { name: editButton }).click();
    await box.fill('the shape is a hexagon. recall');
    await box.press('Enter');
    await expect(page).not.toHaveURL(new RegExp(source.id));
    // The fork has what was said before, and the message as it is now.
    await expect(said(page)).toHaveText([/the colour is teal/, /the shape is a hexagon\. recall/]);
    await expect(replies(page).last()).toContainText('Before this you said: “the colour is teal”.');
    // What was said in the session it came from stays said.
    const texts = (await trace(request, source.id)).filter((event) => event.kind === 'user').map((event) => event.data.text);
    expect(texts).toEqual(['the colour is teal', 'the shape is a hexagn']);
  });

  test('the first message can be changed: the fork starts with nothing said', async ({ page, request }) => {
    const title = named('From the top');
    const source = await startSession(request, { cwd: makeRepo('fork-first'), title, prompt: 'recall the plan' });
    await waitForState(request, source.id, 'idle');
    await openSession(page, source.id);
    await said(page).first().hover();
    await said(page).first().getByRole('button', { name: editButton }).click();
    await page.getByRole('textbox', { name: 'The message, changed' }).fill('recall the better plan');
    await page.getByRole('button', { name: 'Send in a fork' }).click();
    await expect(page).not.toHaveURL(new RegExp(source.id));
    await expect(said(page)).toHaveText([/recall the better plan/]);
    await expect(replies(page)).toHaveText([/^Nothing was said before this\./]);
    await expect(page.getByText(/^Forked from/)).toBeVisible();
  });

  test('the pictures of a message go with it when it is changed', async ({ page, request }) => {
    const source = await idleSession(request, named('Shown again'));
    await tellWithPicture(request, source.id, 'what is this', png(40, 30));
    await openSession(page, source.id);
    const message = said(page).filter({ hasText: 'what is this' });
    await message.hover();
    await message.getByRole('button', { name: editButton }).click();
    const box = page.getByRole('textbox', { name: 'The message, changed' });
    await box.fill('what colour is this');
    await box.press('Enter');
    await expect(page).not.toHaveURL(new RegExp(source.id));
    await expect(replies(page).last()).toContainText('You said: what colour is this [with 1 image: image/png');
    await expect(said(page).last().getByRole('button', { name: /Show Picture with this message/ })).toBeVisible();
  });

  test('only a message that began a turn can be forked above', async ({ page, request }) => {
    const session = await startSession(request, { cwd: makeRepo('fork-not'), title: named('Not everywhere'), prompt: 'slow work' });
    await waitForState(request, session.id, 'running');
    await api(request, 'post', `/api/sessions/${session.id}/messages`, { text: 'use the other approach', mode: 'steer' });
    await api(request, 'post', `/api/sessions/${session.id}/abort`);
    await waitForState(request, session.id, 'idle');
    await openSession(page, session.id);
    // What joined a running turn has no place of its own in the conversation.
    const steered = said(page).filter({ hasText: 'use the other approach' });
    await steered.hover();
    await expect(steered.getByRole('button', { name: 'Keep as a routine' })).toBeVisible();
    await expect(steered.getByRole('button', { name: forkButton })).toHaveCount(0);
    await expect(steered.getByRole('button', { name: editButton })).toHaveCount(0);
    const first = said(page).filter({ hasText: 'slow work' });
    await first.hover();
    await expect(first.getByRole('button', { name: forkButton })).toBeVisible();

    // Asked for all the same, it is refused with the reason, and nothing is made.
    const events = await trace(request, session.id);
    const before = (await api(request, 'get', '/api/sessions')).sessions.length;
    for (const kind of ['tool_start', 'state']) {
      const [status, reason] = await forkRefused(request, session.id, events.find((event) => event.kind === kind)!.seq);
      expect([status, reason]).toEqual([400, expect.stringContaining('cannot be forked')]);
    }
    const [status, reason] = await forkRefused(request, session.id, events.find((event) => event.data.mode === 'steer')!.seq);
    expect([status, reason]).toEqual([400, expect.stringContaining('not a message that began a turn')]);
    expect((await api(request, 'get', '/api/sessions')).sessions).toHaveLength(before);
  });

  test('there is one Shepherd: its conversation is not forked', async ({ page, request }) => {
    const shepherd = await startSession(request, { kind: 'orchestrator', fresh: true, prompt: 'list workers', title: named('Shepherd, unforked') });
    await waitForState(request, shepherd.id, 'idle');
    await openSession(page, shepherd.id);
    await said(page).first().hover();
    await expect(said(page).first().getByRole('button', { name: 'Keep as a routine' })).toBeVisible();
    await expect(page.getByRole('button', { name: forkButton })).toHaveCount(0);
    const message = (await trace(request, shepherd.id)).find((event) => event.kind === 'user')!;
    expect(await forkRefused(request, shepherd.id, message.seq)).toEqual([400, expect.stringContaining('there is one Shepherd')]);
    await api(request, 'delete', `/api/sessions/${shepherd.id}`);
  });

  test('a fork works in the worktree of the session it came from, which stays while one of them does', async ({ request }) => {
    const repo = makeRepo('fork-worktree');
    const source = await startSession(request, { cwd: repo, title: named('Shared worktree'), prompt: 'hello there', worktree: true });
    await waitForState(request, source.id, 'idle');
    expect(worktrees(repo)).toBe(2);
    // The first message was said while the worktree was made, and can be forked above.
    const forked = await fork(request, source.id, 'hello there');
    await waitForState(request, forked.id, 'idle');
    expect(worktrees(repo), 'no worktree of its own').toBe(2);

    await api(request, 'delete', `/api/sessions/${source.id}`);
    // The fork still has where it works.
    await tell(request, forked.id, 'write a note');
    const written = (await trace(request, forked.id)).findLast((event) => event.kind === 'tool_end')!;
    expect(written.data).toMatchObject({ ok: true, output: 'file created' });
    expect(worktrees(repo)).toBe(2);
    await api(request, 'delete', `/api/sessions/${forked.id}`);
    await expect.poll(() => worktrees(repo)).toBe(1);
  });

  test('Claude Code copies its own conversation up to the message, and counts only what the fork spends', async ({ request }) => {
    const source = await startSession(request, { backend: 'claude', cwd: makeRepo('fork-claude'), title: named('Claude forked'), prompt: 'the colour is teal' });
    await waitForState(request, source.id, 'idle');
    await tell(request, source.id, 'the shape is a hexagon');
    expect((await sessionInfo(request, source.id)).cost_usd).toBeCloseTo(0.0246, 4);

    const forked = await fork(request, source.id, 'the shape is a hexagon');
    await tell(request, forked.id, 'recall');
    expect(await lastReply(request, forked.id)).toBe('Before this you said: “the colour is teal”.');
    // Its process counts on from what the conversation had cost: none of that was spent here.
    expect((await sessionInfo(request, forked.id)).cost_usd).toBeCloseTo(0.0123, 4);
    // Above the first message nothing was said, and nothing is copied.
    const fresh = await fork(request, source.id, 'the colour is teal');
    await tell(request, fresh.id, 'recall');
    expect(await lastReply(request, fresh.id)).toBe('Nothing was said before this.');
    // The conversation it came from was not touched.
    await tell(request, source.id, 'recall');
    expect(await lastReply(request, source.id)).toBe('Before this you said: “the colour is teal”, “the shape is a hexagon”.');
  });
});
