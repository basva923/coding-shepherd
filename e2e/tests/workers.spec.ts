// Workers: one per machine. Adding a machine by hand and with join keys (dev
// containers), giving it projects, signing agents in, renaming, and
// uninstalling it from here — which removes it from its machine.
import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { api, chooseFolder, enrollWorker, joinWorker, makeRepo, navigation, notice, runWorker, startSession, stopWorkers, waitForState, workerDir } from '../support';

interface Project {
  id: string;
  name: string;
  worker_id: string;
  dir: string;
}

test.describe('workers', () => {
  test.describe.configure({ mode: 'serial' });
  test.afterAll(() => stopWorkers());
  const projectsOf = async (request: import('@playwright/test').APIRequestContext, worker: string) =>
    (await api<{ projects: Project[] }>(request, 'get', '/api/projects')).projects.filter((p) => p.worker_id === worker);

  test('the built-in worker shows its agents', async ({ page }) => {
    await page.goto('/#/workers');
    const card = page.getByRole('article', { name: 'This server' });
    await expect(card.getByText('built in')).toBeVisible();
    await expect(card.locator('.agent').filter({ hasText: 'mock' }).getByText('ready', { exact: true })).toBeVisible();
    await expect(card.locator('.agent').filter({ hasText: 'copilot' }).getByText('not ready')).toBeVisible();
    await expect(card.getByRole('button', { name: 'Uninstall this worker' })).toHaveCount(0);
    await card.getByRole('button', { name: 'Check agents and models again' }).click();
    await expect(card.locator('.agent').filter({ hasText: 'mock' })).toContainText('Models: mock-1, mock-2');
  });

  test('a machine is added with a one-time command, given a project, and uninstalled from here', async ({ page, request }) => {
    await page.goto('/#/workers');
    await page.getByRole('button', { name: 'Add worker' }).click();
    const dialog = page.getByRole('dialog', { name: 'Add a worker' });
    await expect(dialog.getByText('A machine needs one worker, however many projects it holds.')).toBeVisible();
    await dialog.getByLabel('Name').fill('build box');
    await dialog.getByRole('button', { name: 'Create command' }).click();
    const command = await dialog.locator('.command pre').innerText();
    // The code is an argument of the script: the address that is fetched holds no secret.
    expect(command).toMatch(/^curl -fsSL http:\/\/localhost:\d+\/join\.sh \| sh -s -- --code [a-z0-9]{32}$/);
    await expect(dialog.getByText("you add the machine's projects here afterwards")).toBeVisible();
    await expect(dialog.getByText('Waiting for the worker to connect')).toBeVisible();

    // What the command does on the machine: join with the code, then run.
    const dir = workerDir('buildbox');
    const worker = joinWorker(dir, ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!]);
    await expect(dialog.getByText('build box is connected')).toBeVisible();

    // Next: where it works. A project is a folder on that machine.
    const repo = makeRepo('buildbox');
    await dialog.getByRole('button', { name: 'Add a project' }).click();
    const add = page.getByRole('dialog', { name: 'Add a project' });
    await expect(add.getByRole('group', { name: 'Folder on build box' })).toBeVisible();
    await chooseFolder(add, repo);
    await add.getByLabel('Name').fill('Build scripts');
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(add).toHaveCount(0);

    const card = page.getByRole('article', { name: 'build box' });
    await expect(card).toContainText('online');
    await expect(card.locator('.entity-projects .chip').filter({ hasText: 'Build scripts' })).toBeVisible();
    // A second project on the same machine needs no second worker.
    const second = makeRepo('buildbox-docs');
    await card.getByRole('button', { name: 'Add project' }).click();
    await chooseFolder(add, second);
    await add.getByRole('button', { name: 'Add project' }).click();
    await expect(card.locator('.entity-projects .chip')).toHaveText(['Build scripts', path.basename(second)]);

    // A session in the project runs on that machine, in that folder.
    const project = (await projectsOf(request, worker.id)).find((p) => p.name === 'Build scripts')!;
    const session = await startSession(request, { project_id: project.id, prompt: 'hello from the build box' });
    await waitForState(request, session.id, 'idle');
    const started = (await api(request, 'get', `/api/sessions/${session.id}/events?limit=1`)).session;
    expect([started.worker_id, started.spec.cwd]).toEqual([worker.id, repo]);

    // Rename it.
    await card.getByRole('heading', { name: 'build box' }).click();
    await page.getByLabel('Worker name').fill('Build machine');
    await page.getByLabel('Worker name').press('Enter');
    const renamed = page.getByRole('article', { name: 'Build machine' });
    await expect(renamed).toBeVisible();

    // When it goes away the navigation says a worker is offline.
    worker.process.kill('SIGKILL');
    await expect(renamed).toContainText('last seen');
    await expect(navigation(page).getByTitle('1 offline')).toBeVisible();
    const back = runWorker(dir);
    await expect(renamed).toContainText('online');

    // Uninstalling it here removes it from its machine.
    await renamed.getByRole('button', { name: 'Uninstall this worker' }).click();
    const remove = page.getByRole('dialog', { name: 'Uninstall Build machine' });
    await expect(remove).toContainText('The worker stops and removes itself from');
    await expect(remove).toContainText('Worktrees of its sessions are kept');
    await expect(remove).toContainText('the worker and its 2 projects are removed');
    await expect(remove.getByText('It is offline now')).toHaveCount(0);
    await expect(remove.getByText('joined with a join key')).toHaveCount(0);
    await remove.getByRole('button', { name: 'Uninstall' }).click();
    await expect(remove).toHaveCount(0);
    await expect(notice(page, 'Build machine is uninstalling itself on')).toBeVisible();
    await expect(renamed).toHaveCount(0);
    // On the machine: the worker stopped by itself and left nothing behind.
    await expect.poll(() => back.exitCode, { timeout: 20_000 }).toBe(0);
    expect(fs.existsSync(dir)).toBe(false);
    // Here: its projects are gone, and its session is archived and still readable.
    expect(await projectsOf(request, worker.id)).toHaveLength(0);
    await page.goto('/#/projects');
    await expect(page.getByRole('article', { name: 'Build scripts' })).toHaveCount(0);
    const kept = (await api(request, 'get', `/api/sessions/${session.id}/events?limit=50`)) as { session: { archived_at: number | null }; events: unknown[] };
    expect(kept.session.archived_at).toBeTruthy();
    expect(kept.events.length).toBeGreaterThan(0);
  });

  test('a list that was on its way when a worker went away does not bring it back', async ({ page, request }) => {
    // Online before the page opens: every answer the page gets says so, also
    // the first — the one that is held back below is the only other one that
    // could, and a worker that connected between the two would stay unseen.
    const worker = await enrollWorker(request, 'slow line');
    // The page asks for the whole list again once its stream is up. That
    // answer is held back here: it says the worker is online.
    let asked = 0;
    let answered = 0;
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    await page.route('**/api/bootstrap', async (route) => {
      const response = await route.fetch();
      if (++asked === 2) await held;
      await route.fulfill({ response });
      answered++;
    });
    await page.goto('/#/workers');
    const card = page.getByRole('article', { name: 'slow line' });
    await expect(card).toContainText('online');
    await expect.poll(() => asked).toBe(2);
    worker.process.kill('SIGKILL');
    await expect(card).toContainText('last seen');
    // The old answer arrives after the news. The page asks once more instead of believing it.
    release();
    // Until the page has that third answer, and with it what it shows.
    await expect.poll(() => answered).toBe(3);
    await expect(card).toContainText('last seen');
    await expect(card).not.toContainText('online');
    await page.unroute('**/api/bootstrap');
    await api(request, 'delete', `/api/workers/${worker.id}`);
    await expect(card).toHaveCount(0);
  });

  test('a worker that is away is removed at once, and uninstalls itself when it is back', async ({ page, request }) => {
    await page.goto('/#/workers');
    const { command } = await api<{ command: string }>(request, 'post', '/api/workers/enroll', { name: 'old laptop' });
    const dir = workerDir('away');
    const away = joinWorker(dir, ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!]);
    const card = page.getByRole('article', { name: 'old laptop' });
    await expect(card).toContainText('online');
    await expect(card).toContainText('No projects yet');
    away.process.kill('SIGKILL');
    await expect(card).toContainText('last seen');

    await card.getByRole('button', { name: 'Uninstall this worker' }).click();
    const remove = page.getByRole('dialog', { name: 'Uninstall old laptop' });
    await expect(remove.getByText('It is offline now. It is removed here at once, and uninstalls itself the next time it connects.')).toBeVisible();
    await expect(remove).toContainText('Here, the worker is removed;');
    await remove.getByRole('button', { name: 'Uninstall' }).click();
    await expect(notice(page, 'old laptop is removed. It uninstalls itself when it next connects.')).toBeVisible();
    await expect(card).toHaveCount(0);
    expect(fs.existsSync(path.join(dir, 'config', 'identity.key'))).toBe(true);

    // The machine comes back: it is told, and removes itself.
    const back = runWorker(dir);
    await expect.poll(() => back.exitCode, { timeout: 20_000 }).toBe(0);
    expect(fs.existsSync(dir)).toBe(false);
    await expect(card).toHaveCount(0);
  });

  test('dev containers add themselves with a join key, their workspace as a project', async ({ page, request }) => {
    await page.goto('/#/workers');
    await page.getByRole('button', { name: 'Add worker' }).click();
    const dialog = page.getByRole('dialog', { name: 'Add a worker' });
    await dialog.getByRole('tab', { name: 'Dev containers' }).click();
    await dialog.getByLabel('What is this key for?').fill('dev containers');
    await dialog.getByRole('button', { name: 'Create join key' }).click();
    await expect(dialog.getByText('This key is shown only now')).toBeVisible();
    // By default the key lives in the project's own .env file, which the container reads at start.
    await expect(dialog.getByRole('tab', { name: 'In the project’s .env file' })).toHaveAttribute('aria-selected', 'true');
    const envLine = await dialog.locator('.command pre').first().innerText();
    expect(envLine).toMatch(/^SHEPHERD_JOIN_KEY=shk_[0-9a-z]{32}$/);
    const key = /shk_[0-9a-z]{32}/.exec(envLine)![0];
    const fromFile = await dialog.locator('.command pre').nth(1).innerText();
    expect(fromFile).toMatch(
      /^"postStartCommand": "curl -fsSL http:\/\/localhost:\d+\/join\.sh \| sh -s -- --name \$\{localWorkspaceFolderBasename\} --project \$\{containerWorkspaceFolder\} --env-file \$\{containerWorkspaceFolder\}\/\.env"$/,
    );
    await expect(dialog.getByText('Make sure .env is listed in .gitignore')).toBeVisible();
    // Or in the developer's own environment, handed to the container.
    await dialog.getByRole('tab', { name: 'In your shell environment' }).click();
    expect(await dialog.locator('.command pre').first().innerText()).toBe(`export SHEPHERD_JOIN_KEY=${key}`);
    const config = await dialog.locator('.command pre').nth(1).innerText();
    expect(config).toContain('"SHEPHERD_JOIN_KEY": "${localEnv:SHEPHERD_JOIN_KEY}"');
    expect(config).toMatch(/"postStartCommand": "curl -fsSL http:\/\/localhost:\d+\/join\.sh \| sh -s -- --name \$\{localWorkspaceFolderBasename\} --project \$\{containerWorkspaceFolder\}"/);
    // Either way, the key is not in the configuration that goes into the repository.
    expect(config).not.toContain(key);
    expect(fromFile).not.toContain(key);
    await dialog.getByRole('button', { name: 'Done' }).click();

    const keys = page.locator('section').filter({ hasText: 'Join keys' });
    await expect(keys.getByText('dev containers')).toBeVisible();
    await expect(keys.getByText('used 0 times')).toBeVisible();

    // A container starts: it joins by itself under its project's name, with the key from the project's .env.
    const repo = makeRepo('webshop', { '.env': `SHEPHERD_JOIN_KEY=${key}\n`, '.gitignore': '.env\n' });
    const dir = workerDir('webshop');
    const container = joinWorker(dir, ['--name', 'webshop', '--project', repo, '--env-file', `${repo}/.env`], { SHEPHERD_JOIN_KEY: '' });
    const card = page.getByRole('article', { name: 'webshop' });
    await expect(card).toContainText('online');
    // Its workspace is a project from the start: nothing to set up by hand.
    await expect(card.locator('.entity-projects .chip')).toHaveText([path.basename(repo)]);
    expect((await projectsOf(request, container.id)).map((p) => p.dir)).toEqual([repo]);
    await page.reload();
    await expect(page.locator('section').filter({ hasText: 'Join keys' }).getByText('used 1 time,')).toBeVisible();

    // The container is rebuilt: it comes back as the same worker, not a second one.
    container.process.kill('SIGKILL');
    await expect(card).toContainText('last seen');
    const rebuilt = joinWorker(workerDir('webshop'), ['--name', 'webshop', '--project', repo], { SHEPHERD_JOIN_KEY: key });
    expect(rebuilt.id).toBe(container.id);
    await expect(card).toContainText('online');
    await expect(page.getByRole('article', { name: /^webshop/ })).toHaveCount(1);
    await expect(card.locator('.entity-projects .chip')).toHaveText([path.basename(repo)]);

    // A worker that joined with a key can come back: the dialog says so.
    await card.getByRole('button', { name: 'Uninstall this worker' }).click();
    const remove = page.getByRole('dialog', { name: 'Uninstall webshop' });
    await expect(remove.getByText('It joined with a join key: a machine that holds that key can add itself again.')).toBeVisible();
    await remove.getByRole('button', { name: 'Cancel' }).click();

    // Revoking the key keeps the workers but admits no new ones.
    page.once('dialog', (dialog) => dialog.accept());
    await page.locator('section').filter({ hasText: 'Join keys' }).getByRole('button', { name: 'Revoke' }).click();
    await expect(page.locator('section').filter({ hasText: 'Join keys' })).toHaveCount(0);
    expect(() => joinWorker(workerDir('late'), ['--name', 'late'], { SHEPHERD_JOIN_KEY: key })).toThrow(/invalid, expired or already used/);
    await expect(card).toContainText('online');
  });

  test('an agent is signed in from the page', async ({ page }) => {
    await page.goto('/#/workers');
    const { command } = await api<{ command: string }>(page.request, 'post', '/api/workers/enroll', { name: 'laptop' });
    joinWorker(workerDir('laptop'), ['--code', /--code ([a-z0-9]+)/.exec(command)![1]!], { SHEPHERD_MOCK_SIGNED_OUT: '1' });

    const card = page.getByRole('article', { name: 'laptop' });
    const agent = card.locator('.agent').filter({ hasText: 'Test agent' });
    await expect(agent.getByText('not ready')).toBeVisible();
    await expect(agent).toContainText('not signed in');
    await agent.getByRole('button', { name: 'Sign in' }).click();

    const dialog = page.getByRole('dialog', { name: 'Sign in Test agent on laptop' });
    await expect(dialog.getByLabel('Sign-in code')).toHaveText('MOCK-CODE');
    await expect(dialog.getByRole('link', { name: 'Open sign-in page' })).toHaveAttribute('href', 'https://example.com/device');
    await expect(dialog.getByText('this server never sees it')).toBeVisible();
    // Where the link leads is said in words, so a look-alike address stands out.
    await expect(dialog.getByText('The page is at example.com.')).toBeVisible();
    // The worker reports back by itself once the sign-in is done.
    await expect(dialog.getByText('Test agent on laptop is signed in.')).toBeVisible();
    await expect(notice(page, 'laptop: Signed in as mock-user.')).toBeVisible();
    await dialog.getByRole('button', { name: 'Done' }).click();
    await expect(agent.getByText('ready', { exact: true })).toBeVisible();
    await expect(agent.getByRole('button', { name: 'Sign in' })).toHaveCount(0);
  });
});
