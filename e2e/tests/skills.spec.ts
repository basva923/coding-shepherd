// Shepherd's skills: the instructions it reads when a request calls for
// them, shown where they can be changed and added to.
import { expect, test } from '@playwright/test';
import { api, composer, navigation, openSession, replies, startSession, waitForState } from '../support';

test.describe('skills', () => {
  test.describe.configure({ mode: 'serial' });

  // A conversation that is open, and in use, before any skill changes:
  // what is written here has to reach it.
  let shepherd = '';
  test.beforeAll(async ({ request }) => {
    shepherd = (await startSession(request, { kind: 'orchestrator', fresh: true, prompt: 'list workers', title: 'Skills' })).id;
    await waitForState(request, shepherd, 'idle');
  });
  test.afterAll(({ request }) => api(request, 'delete', `/api/sessions/${shepherd}`));

  /** Ask Shepherd something and return its answer. */
  const askShepherd = async (page: import('@playwright/test').Page, text: string) => {
    await openSession(page, shepherd);
    // The conversation is on the page once its first message is, and at rest once nothing is being written.
    await expect(page.locator('.msg-user').first()).toBeVisible();
    await expect(page.locator('.msg-streaming')).toHaveCount(0);
    const before = await replies(page).count();
    await composer(page).fill(text);
    await composer(page).press('Enter');
    await expect(replies(page)).toHaveCount(before + 1);
    await expect(page.locator('.msg-streaming')).toHaveCount(0);
    return replies(page).last();
  };

  test('the shipped skills are listed and can be read', async ({ page }) => {
    await page.goto('/');
    await navigation(page).getByRole('link', { name: 'Skills' }).click();
    await expect(page).toHaveURL(/#\/skills$/);
    await expect(page.getByText('Skills teach Shepherd how you work')).toBeVisible();
    const list = page.locator('.skills .tree');
    for (const name of ['delegate', 'dev-containers', 'overview', 'parallel', 'projects', 'review', 'routines', 'ship', 'workers']) await expect(list.getByRole('link', { name: new RegExp(`^${name}`) })).toBeVisible();
    await list.getByRole('link', { name: /^delegate/ }).click();
    await expect(page.getByLabel('Name', { exact: true })).toHaveValue('delegate');
    await expect(page.getByLabel('Name', { exact: true })).toHaveAttribute('readonly', '');
    await expect(page.getByLabel('Instructions')).toHaveValue(/It is the user's request, in their words: what they want and why it matters/);
    await expect(page.getByText('ships with Coding Shepherd')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Save' })).toBeDisabled();
    // The instructions can be previewed as they read.
    await page.getByRole('button', { name: 'Preview' }).click();
    await expect(page.locator('.skill-body .md li').first()).toContainText('Pick the worker');
  });

  // The guides in docs/guide/ ship as skills: Shepherd reads the same pages as the README links to.
  test('Shepherd reads the guide on adding a machine', async ({ page }) => {
    await page.goto('/#/skills/workers');
    await expect(page.getByLabel('Instructions')).toHaveValue(/^# Workers/);
    await expect(page.getByText('ships with Coding Shepherd')).toBeVisible();
    const answer = await askShepherd(page, 'use skill workers');
    await expect(answer).toContainText('Workers → Add worker');
    await expect(answer).toContainText('as the user the agents should');
  });

  test('a shipped skill is changed, and put back', async ({ page }) => {
    await page.goto('/#/skills/review');
    await page.getByLabel('Instructions').fill('Always look at the tests first.\nThen at the diff.');
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page.getByText('changed by you')).toBeVisible();
    await expect(page.locator('.skill-row.active')).toContainText('changed');
    // Shepherd reads what is written here, in the conversation it already has.
    await expect(await askShepherd(page, 'use skill review')).toContainText('Always look at the tests first.');

    await page.goto('/#/skills/review');
    page.once('dialog', (dialog) => dialog.accept());
    await page.getByRole('button', { name: 'Back to the shipped text' }).click();
    await expect(page.getByLabel('Instructions')).toHaveValue(/^Use this when the user asks what a session did/);
    await expect(page.getByText('ships with Coding Shepherd')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Back to the shipped text' })).toHaveCount(0);
  });

  test('a skill of your own is written, used, switched off and deleted', async ({ page }) => {
    await page.goto('/#/skills');
    await page.getByRole('button', { name: 'New skill' }).first().click();
    await expect(page.getByLabel('Name', { exact: true })).toBeFocused();
    await page.getByLabel('Name', { exact: true }).fill('Release Notes!');
    await expect(page.getByLabel('Name', { exact: true })).toHaveValue('release-notes-');
    await page.getByLabel('Description').fill('How to write release notes; use it when the user asks for them.');
    await page.getByLabel('Instructions').fill('Group the changes by kind.\nKeep it to ten lines.');
    await page.getByRole('button', { name: 'Create skill' }).click();
    await expect(page).toHaveURL(/#\/skills\/release-notes$/);
    await expect(page.locator('.skill-row.active')).toContainText('yours');

    // It is in Shepherd's list from the next message, by its name and one line only...
    const listed = await askShepherd(page, 'show instructions');
    await expect(listed).toContainText('release-notes: How to write release notes; use it when the user asks for them.');
    await expect(listed).not.toContainText('Group the changes by kind.');
    // ...and its text is read when it is used.
    await expect(await askShepherd(page, 'use skill release-notes')).toContainText('Group the changes by kind.');

    // Switched off, it is no longer offered.
    await page.goto('/#/skills/release-notes');
    await page.getByText('Shepherd may use this skill').click();
    await expect(page.locator('.skill-row.active')).toContainText('off');
    await expect(await askShepherd(page, 'use skill release-notes')).toContainText('there is no skill "release-notes"');

    await page.goto('/#/skills/release-notes');
    page.once('dialog', (dialog) => dialog.accept());
    await page.getByRole('button', { name: 'Delete' }).click();
    await expect(page).toHaveURL(/#\/skills$/);
    await expect(page.locator('.skills .tree').getByRole('link', { name: /^release-notes/ })).toHaveCount(0);
  });

  test('a skill needs a name and a description', async ({ page }) => {
    await page.goto('/#/skills/%2B');
    await expect(page.getByRole('button', { name: 'Create skill' })).toBeDisabled();
    await page.getByLabel('Name', { exact: true }).fill('delegate');
    await page.getByLabel('Instructions').fill('x');
    await expect(page.getByRole('button', { name: 'Create skill' })).toBeDisabled();
    await page.getByLabel('Description').fill('y');
    await expect(page.getByRole('button', { name: 'Create skill' })).toBeEnabled();
  });

  test('a description is one simple sentence', async ({ page }) => {
    await page.goto('/#/skills/%2B');
    await page.getByLabel('Name', { exact: true }).fill('two-sentences');
    await page.getByLabel('Description').fill('Writes release notes. Use it when asked.');
    await page.getByLabel('Instructions').fill('Group the changes by kind.');
    await page.getByRole('button', { name: 'Create skill' }).click();
    await expect(page.getByText(/one simple sentence/).first()).toBeVisible();
    await expect(page).not.toHaveURL(/#\/skills\/two-sentences$/);
  });
});
