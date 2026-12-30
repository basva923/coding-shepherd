// Routines used by hand: a routine is a prompt that is kept, and one without
// a schedule is nothing else. A slash and its name puts the prompt in a
// message box. (Routines that run by themselves are in routines.spec.ts.)
import { expect, test, type APIRequestContext } from '@playwright/test';
import path from 'node:path';
import { BASE_URL } from '../playwright.config';
import { api, projectChip, composer, idleSession, notice, openSession, replies, said, send, sessionInfo } from '../support';

interface Routine {
  id: string;
  name: string;
  prompt: string;
  schedule: string;
  project_id: string;
  slash: string;
}

const routines = async (request: APIRequestContext): Promise<Routine[]> => (await api(request, 'get', '/api/routines')).routines;
const keep = (request: APIRequestContext, name: string, prompt: string) => api<Routine>(request, 'post', '/api/routines', { name, prompt });

test.describe('routines used by hand', () => {
  // Names of this run only: whatever else is kept on the server stays out of the way.
  const tag = Date.now().toString(36);
  const checks = 'Run the checks before a merge.\nSay which of them did not pass.';
  const merge = 'Get this branch ready for a merge.\nList what is still open.';
  let sessionId = '';
  let project = { id: '', name: '' };

  test.beforeAll(async ({ request }) => {
    const session = await idleSession(request, 'prompts');
    sessionId = session.id;
    // A project is called after its folder.
    project = { id: (await sessionInfo(request, sessionId)).project_id, name: path.basename(session.cwd) };
    // One that is there for every test here.
    await keep(request, `Checks ${tag}`, checks);
  });
  test.afterAll(async ({ request }) => {
    for (const routine of await routines(request)) if (routine.name.endsWith(tag) || routine.name === 'Settings') await api(request, 'delete', `/api/routines/${routine.id}`);
  });

  test('a routine without a schedule is kept on the Routines page and found with a slash in a message box', async ({ page, request }) => {
    await page.goto('/#/routines');
    await page.getByRole('button', { name: 'New routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'New routine' });
    await dialog.getByLabel('What should the agent do?').fill(merge);
    await dialog.getByLabel('Name').fill(`Merge ${tag}`);
    // No schedule: it does not run by itself, and needs no project.
    await dialog.getByRole('button', { name: 'No schedule' }).click();
    await expect(dialog.getByRole('textbox', { name: 'Schedule' })).toHaveValue('');
    await expect(dialog.getByRole('status', { name: 'When it runs' })).toHaveText('Does not run by itself.');
    await expect(dialog.getByRole('group', { name: 'Projects' }).getByRole('button', { pressed: true })).toHaveCount(0);
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    // Its name, as one word, is what is typed to have it.
    await expect(notice(page, `Type /merge-${tag} in a message box`)).toBeVisible();
    const card = page.getByRole('article', { name: `Merge ${tag}`, exact: true });
    await expect(card).toContainText(`/merge-${tag}`);
    await expect(card).toContainText('no schedule: used by hand');
    await expect(card).toContainText('Get this branch ready for a merge.');
    // Nothing to switch on or off, and nowhere to run from here.
    await expect(card.getByRole('switch')).toHaveCount(0);
    await expect(card.getByRole('button', { name: 'Run now' })).toBeDisabled();
    expect((await routines(request)).find((r) => r.name === `Merge ${tag}`)).toMatchObject({ schedule: '', project_ids: [], slash: `merge-${tag}`, prompt: merge });

    // In a conversation: the menu has it, marked as yours, with its first words.
    await openSession(page, sessionId);
    await composer(page).fill('/merge-');
    const option = page.getByRole('listbox', { name: 'Commands' }).getByRole('option', { name: `/merge-${tag}` });
    await expect(option).toContainText('Get this branch ready for a merge.');
    await expect(option).toContainText('yours');
    await composer(page).fill(`/merge-${tag}`);
    // Choosing it puts the prompt in the box: to read, to add to, and then to send.
    await composer(page).press('Enter');
    await expect(composer(page)).toHaveValue(merge);
    await expect(said(page)).toHaveCount(0);
    await composer(page).press('End');
    await composer(page).pressSequentially(' Start now.');
    await composer(page).press('Enter');
    await expect(said(page).last()).toHaveText(new RegExp(`^${merge.split('\n')[0]}`));
    await expect(replies(page).last()).toContainText('List what is still open. Start now.');
  });

  test('what is typed after the name goes where the prompt says', async ({ page, request }) => {
    await keep(request, `Explain ${tag}`, 'Explain $ARGUMENTS to someone new to this code.');
    await openSession(page, sessionId);
    // Such a prompt is completed to its name, like a command that takes something.
    await composer(page).fill(`/explain-${tag}`);
    await expect(page.getByRole('option', { name: `/explain-${tag}` })).toContainText('what to fill in');
    await composer(page).press('Tab');
    await expect(composer(page)).toHaveValue(`/explain-${tag} `);
    await composer(page).pressSequentially('the shopping cart');
    await composer(page).press('Enter');
    await expect(said(page).last()).toHaveText(/^Explain the shopping cart to someone new to this code\./);
    // Typed out in full, a prompt without such a place gets what follows after it.
    await send(page, `/checks-${tag} And be quick.`);
    await expect(said(page).last()).toContainText('Say which of them did not pass.\n\nAnd be quick.');

    // A prompt that has to be filled in cannot run by itself: a schedule is refused, here and by the server.
    await page.goto('/#/routines');
    await page.getByRole('article', { name: `Explain ${tag}`, exact: true }).getByRole('button', { name: 'Change this routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'Change the routine' });
    await dialog.getByRole('button', { name: 'Every day at 9:00' }).click();
    await expect(dialog.getByRole('status', { name: 'When it runs' })).toContainText('cannot run by itself');
    await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
    const explain = (await routines(request)).find((r) => r.name === `Explain ${tag}`)!;
    const refused = await request.patch(`/api/routines/${explain.id}`, { headers: { origin: BASE_URL }, data: { schedule: '0 9 * * *', project_ids: [project.id] } });
    expect([refused.status(), (await refused.json()).error]).toEqual([400, expect.stringContaining('cannot run by itself')]);
  });

  test('given a project it runs when asked; given a schedule it is a routine like any other', async ({ page, request }) => {
    await keep(request, `Tidy up ${tag}`, 'Tidy up what the last change left behind.');
    await page.goto('/#/routines');
    const card = page.getByRole('article', { name: `Tidy up ${tag}`, exact: true });
    await expect(card.getByRole('button', { name: 'Run now' })).toBeDisabled();
    await card.getByRole('button', { name: 'Change this routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'Change the routine' });
    await projectChip(dialog, project.name).click();
    await dialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(card).toContainText(`in ${project.name}`);
    // Run now: a session with its prompt, in its project.
    await card.getByRole('button', { name: 'Run now' }).click();
    await notice(page, `“Tidy up ${tag}” started.`).getByRole('button', { name: 'Open' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await expect(said(page).first()).toContainText('Tidy up what the last change left behind.');
    await expect(replies(page).last()).toContainText('Done. You said: Tidy up what the last change left behind.');
    await api(request, 'delete', `/api/sessions/${page.url().split('/s/')[1]}`);

    // With a schedule it runs by itself as well, and is still a slash away.
    await page.goto('/#/routines');
    await card.getByRole('button', { name: 'Change this routine' }).click();
    await dialog.getByRole('button', { name: 'Mondays at 9:00' }).click();
    await expect(dialog.getByRole('status', { name: 'When it runs' })).toContainText('Runs next:');
    await dialog.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(card).toContainText('0 9 * * 1');
    await expect(card.getByRole('switch', { name: 'On' })).toBeChecked();
    await openSession(page, sessionId);
    await composer(page).fill(`/tidy-up-${tag}`);
    await expect(page.getByRole('option', { name: `/tidy-up-${tag}` })).toBeVisible();
    await composer(page).fill('');
  });

  test('a message that was sent is kept as a routine from the conversation', async ({ page, request }) => {
    await openSession(page, sessionId);
    await send(page, 'Summarise the open work in three lines.');
    const message = said(page).filter({ hasText: 'Summarise the open work in three lines.' }).last();
    await message.hover();
    await message.getByRole('button', { name: 'Keep as a routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'New routine' });
    // It starts as what the message was: a prompt, without a schedule or a project.
    await expect(dialog.getByLabel('What should the agent do?')).toHaveValue('Summarise the open work in three lines.');
    await expect(dialog.getByRole('textbox', { name: 'Schedule' })).toHaveValue('');
    await expect(dialog.getByRole('group', { name: 'Projects' }).getByRole('button', { pressed: true })).toHaveCount(0);
    await dialog.getByLabel('Name').fill(`Summary ${tag}`);
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    await expect(dialog).toHaveCount(0);
    expect((await routines(request)).find((r) => r.name === `Summary ${tag}`)).toMatchObject({ prompt: 'Summarise the open work in three lines.', schedule: '', slash: `summary-${tag}` });
  });

  test('two routines are not typed the same way, and a name the app uses says so', async ({ page, request }) => {
    // Capitals and punctuation do not tell names apart after a slash.
    const twin = await request.post('/api/routines', { headers: { origin: BASE_URL }, data: { name: `checks: ${tag}!`, prompt: 'Twice.' } });
    expect(twin.status()).toBe(400);
    expect((await twin.json()).error).toContain(`/checks-${tag}`);
    // The app's own command answers to its name: the routine is kept, and says that it is not reached that way.
    const settings = await keep(request, 'Settings', `What the settings are for ${tag}`);
    await page.goto('/#/routines');
    const card = page.getByRole('article', { name: 'Settings', exact: true });
    await expect(card.getByTitle(/\/settings is a command of Coding Shepherd/)).toBeVisible();
    await openSession(page, sessionId);
    await composer(page).fill('/settings');
    await expect(page.getByRole('option', { name: '/settings' })).toHaveCount(1);
    await expect(page.getByRole('option', { name: '/settings' })).not.toContainText('yours');
    await composer(page).fill('');
    await api(request, 'delete', `/api/routines/${settings.id}`);
  });

  test('a routine kept elsewhere appears by itself, and its prompt starts a new session', async ({ page, request }) => {
    await page.goto('/#/routines');
    await expect(page.getByRole('heading', { name: 'Routines', exact: true })).toBeVisible();
    // Another tab, another device, Shepherd: this page hears of it.
    await keep(request, `Notes ${tag}`, 'Draft the release notes for what changed since the last tag.');
    await expect(page.getByRole('article', { name: `Notes ${tag}`, exact: true })).toBeVisible();

    // The first message of a session can be the prompt of a routine too.
    await page.getByRole('button', { name: 'New session' }).click();
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await dialog.getByLabel('Prompt of a routine').selectOption({ label: `/notes-${tag}` });
    await expect(dialog.getByLabel('What should the agent do?')).toHaveValue('Draft the release notes for what changed since the last tag.');
    // And so can its name, typed.
    await dialog.getByLabel('What should the agent do?').fill(`/notes-${tag}`);
    await dialog.getByRole('button', { name: 'Start' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await expect(said(page).first()).toContainText('Draft the release notes for what changed since the last tag.');
    await api(request, 'delete', `/api/sessions/${page.url().split('/s/')[1]}`);
  });
});
