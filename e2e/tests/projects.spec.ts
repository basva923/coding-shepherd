// Projects: the folders, on workers, that coding sessions run in. Adding
// one, starting a session in it, showing one project's sessions, renaming
// and removing.
import os from 'node:os';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { answer, api, chooseFolder, makeRepo, markRead, navigation, notice, replies, sessionPanel, startSession, waitForState } from '../support';

interface Project {
  id: string;
  name: string;
  worker_id: string;
  dir: string;
}

test.describe('projects', () => {
  test.describe.configure({ mode: 'serial' });
  const shop = makeRepo('shop');
  const blog = makeRepo('blog');
  const projects = async (request: import('@playwright/test').APIRequestContext) => (await api<{ projects: Project[] }>(request, 'get', '/api/projects')).projects;

  test('a folder on a worker becomes a project', async ({ page, request }) => {
    await page.goto('/#/projects');
    await expect(page.getByRole('heading', { name: 'Projects', exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Add project' }).click();
    const add = page.getByRole('dialog', { name: 'Add a project' });
    // The picker walks the folders of the worker.
    await chooseFolder(add, path.dirname(shop));
    await add.getByRole('button', { name: path.basename(shop), exact: true }).click();
    await expect(add.getByRole('textbox', { name: 'Folder' })).toHaveValue(shop);
    // Named after its folder unless you say otherwise.
    await expect(add.getByLabel('Name')).toHaveAttribute('placeholder', path.basename(shop));
    await add.getByLabel('Name').fill('Shop');
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(add).toHaveCount(0);

    const card = page.getByRole('article', { name: 'Shop', exact: true });
    await expect(card).toContainText('This server');
    await expect(card).toContainText(`…/repos/${path.basename(shop)}`);
    await expect(card).toContainText('no sessions yet');
    expect((await projects(request)).find((p) => p.name === 'Shop')).toMatchObject({ dir: shop, worker_id: 'local' });

    // A folder is one project: adding it again changes nothing.
    await page.getByRole('button', { name: 'Add project' }).click();
    await chooseFolder(add, `${shop}/`);
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(add).toHaveCount(0);
    expect((await projects(request)).filter((p) => p.dir === shop)).toHaveLength(1);

    // A home directory is not a project: the worker refuses it.
    await page.getByRole('button', { name: 'Add project' }).click();
    await chooseFolder(add, os.homedir());
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(add.getByRole('alert')).toContainText('is not a project folder');
    await add.getByRole('button', { name: 'Cancel' }).click();
  });

  test('a session is started in a project from its card', async ({ page, request }) => {
    await page.goto('/#/projects');
    await page.getByRole('article', { name: 'Shop', exact: true }).getByRole('button', { name: 'New session' }).click();
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await expect(dialog.getByLabel('Project', { exact: true }).locator('option:checked')).toHaveText('Shop');
    await dialog.getByLabel('What should the agent do?').fill('stock the shelves');
    await dialog.getByRole('button', { name: 'Start' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    await expect(replies(page)).toContainText('Done. You said: stock the shelves');
    // The session says which project it is in, and runs in its folder.
    const panel = sessionPanel(page);
    await expect(panel.locator('dl.props')).toContainText('ProjectShop');
    const id = /ses_[a-z0-9]+/.exec(page.url())![0];
    const { session } = await api(request, 'get', `/api/sessions/${id}/events?limit=1`);
    expect(session.spec.cwd).toBe(shop);
    expect(session.project_id).toBe((await projects(request)).find((p) => p.name === 'Shop')!.id);

    await page.goto('/#/projects');
    await expect(page.getByRole('article', { name: 'Shop', exact: true })).toContainText('1 done');
  });

  test('the navigation and the board show every project, or one', async ({ page, request }) => {
    const post = await startSession(request, { cwd: blog, prompt: 'write a post', title: 'Blog post' });
    await waitForState(request, post.id, 'idle');
    // (Read: this is about where sessions are shown, not about what needs you.)
    await markRead(request, [post.id]);
    await page.goto('/#/board');
    const nav = navigation(page);
    // Where the list mixes projects, each row says which one it is in.
    await expect(nav.getByRole('link', { name: /Blog post/ })).toContainText(path.basename(blog));
    await expect(page.getByRole('article', { name: 'Blog post' })).toContainText(path.basename(blog));

    await nav.getByLabel('Project', { exact: true }).selectOption({ label: 'Shop' });
    await expect(nav.getByRole('link', { name: /stock the shelves/ })).toBeVisible();
    await expect(nav.getByRole('link', { name: /Blog post/ })).toHaveCount(0);
    await expect(page.getByRole('article', { name: 'stock the shelves' })).toBeVisible();
    await expect(page.getByRole('article', { name: 'Blog post' })).toHaveCount(0);
    await expect(page.getByText('1 session in Shop')).toBeVisible();
    // Showing one project does not hide that another one waits for you. (Other tests may have left some waiting too.)
    const elsewhere = nav.getByRole('button', { name: /^Needs you in other projects/ });
    const others = async () => ((await elsewhere.count()) ? Number(/\d+$/.exec(((await elsewhere.textContent()) ?? '').trim())?.[0]) : 0);
    const before = await others();
    const waiting = await startSession(request, { cwd: blog, prompt: 'ask me a question', title: 'Blog question' });
    await waitForState(request, waiting.id, 'waiting');
    await expect.poll(others).toBe(before + 1);
    await expect(nav.getByRole('link', { name: /Blog question/ })).toHaveCount(0);
    await answer(request, waiting.id, 'Quick fix');
    await waitForState(request, waiting.id, 'idle');
    // How it ended is something to read, there: it still needs you, until it was.
    await expect.poll(others).toBe(before + 1);
    await markRead(request, [waiting.id]);
    await expect.poll(others).toBe(before);
    // "Archive done" is about what is shown, not about every project.
    await expect(page.getByRole('button', { name: 'Archive done (1)' })).toBeVisible();
    // A new session starts in the project that is shown.
    await page.keyboard.press('n');
    const dialog = page.getByRole('dialog', { name: 'New session' });
    await expect(dialog.getByLabel('Project', { exact: true }).locator('option:checked')).toHaveText('Shop');
    await page.keyboard.press('Escape');
    // The choice is kept.
    await page.reload();
    await expect(page.getByText('1 session in Shop')).toBeVisible();
    await page.getByRole('button', { name: 'Show all projects' }).click();
    await expect(nav.getByRole('link', { name: /Blog post/ })).toBeVisible();
    await expect(nav.getByLabel('Project', { exact: true })).toHaveValue('');

    // A project's card leads to its sessions.
    await page.goto('/#/projects');
    await page.getByRole('article', { name: 'Shop', exact: true }).getByRole('button', { name: '1 done' }).click();
    await expect(page).toHaveURL(/#\/board/);
    await expect(page.getByText('1 session in Shop')).toBeVisible();
  });

  test('it is renamed, and removed with its sessions archived', async ({ page, request }) => {
    await page.goto('/#/projects');
    await page.getByRole('article', { name: 'Shop', exact: true }).getByRole('heading', { name: 'Shop' }).click();
    await page.getByLabel('Project name').fill('Webshop');
    await page.getByLabel('Project name').press('Enter');
    const card = page.getByRole('article', { name: 'Webshop', exact: true });
    await expect(card).toBeVisible();
    const project = (await projects(request)).find((p) => p.name === 'Webshop')!;
    expect(project.dir).toBe(shop);

    // While a session of it is at work the project stays.
    const busy = await startSession(request, { project_id: project.id, prompt: 'ask me a question', title: 'Busy one' });
    await waitForState(request, busy.id, 'waiting');
    await expect(card).toContainText('1 needs you');
    page.once('dialog', (dialog) => dialog.accept());
    await card.getByRole('button', { name: 'Remove this project' }).click();
    await expect(notice(page, '1 session of "Webshop" is still working')).toBeVisible();
    await answer(request, busy.id, 'Quick fix');
    await waitForState(request, busy.id, 'idle');

    page.once('dialog', (dialog) => {
      expect(dialog.message()).toContain('Its sessions are archived and stay readable. Nothing on This server is deleted.');
      void dialog.accept();
    });
    await card.getByRole('button', { name: 'Remove this project' }).click();
    await expect(card).toHaveCount(0);
    expect((await projects(request)).some((p) => p.id === project.id)).toBe(false);

    // Its sessions are out of the way, and can still be read.
    const nav = navigation(page);
    await expect(nav.getByRole('link', { name: /stock the shelves/ })).toHaveCount(0);
    await nav.getByRole('button', { name: /^Archived/ }).click();
    await nav.getByRole('link', { name: /stock the shelves/ }).click();
    await expect(replies(page)).toContainText('Done. You said: stock the shelves');
    await expect(sessionPanel(page).locator('dl.props')).toContainText('Projectremoved');
    // No session starts in a project that is gone.
    const refused = await request.post('/api/sessions', { headers: { origin: new URL(page.url()).origin }, data: { backend: 'mock', project_id: project.id, prompt: 'x' } });
    expect(refused.status()).toBe(404);
  });
});
