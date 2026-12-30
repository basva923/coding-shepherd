// Routines: a prompt that starts a session in a project on a schedule.
// Making one (with a schedule that says when it runs), running it, switching
// it off, changing and removing it, and the time zone its schedule is in.
// (That a routine runs when its minute comes is checked in scripts/smoke.mjs,
// where the server allows a schedule of every minute.)
import fs from 'node:fs';
import { expect, test } from '@playwright/test';
import { BASE_URL } from '../playwright.config';
import { api, makeRepo, notice, projectChip, replies, sessionPanel, waitForState } from '../support';

interface Routine {
  id: string;
  name: string;
  prompt: string;
  schedule: string;
  project_ids: string[];
  agent: string;
  model: string;
  effort: string;
  context_tier: string;
  worktree: boolean;
  enabled: boolean;
  next_run_at: number | null;
  last_session_id: string | null;
}

test.describe('routines', () => {
  test.describe.configure({ mode: 'serial' });
  // Where the browser says it is, is where nine o'clock is.
  test.use({ timezoneId: 'Europe/Brussels' });
  const zones = fs.existsSync('/usr/share/zoneinfo/Europe/Brussels');
  const repo = makeRepo('chores');
  // A project of this run: a run that is tried again must not pick the one of the run before.
  const chores = `Chores ${Date.now().toString(36)}`;
  const routines = async (request: import('@playwright/test').APIRequestContext) => (await api<{ routines: Routine[]; timezone: string }>(request, 'get', '/api/routines')).routines;
  let project = '';

  test.beforeAll(async ({ request }) => {
    project = (await api(request, 'post', '/api/projects', { worker_id: 'local', dir: repo, name: chores })).id;
    // No time zone chosen yet, whoever looked at the Routines page before: the
    // first look with this browser is what chooses one.
    const { settings } = await api(request, 'get', '/api/settings');
    await api(request, 'put', '/api/settings', { ...settings, timezone: '' });
  });

  test.afterAll(async ({ request }) => {
    const { settings } = await api(request, 'get', '/api/settings');
    await request.put('/api/settings', { headers: { origin: BASE_URL }, data: { ...settings, timezone: '' } });
    // Its own: other tests keep routines of theirs.
    for (const routine of await routines(request)) if (routine.project_ids.includes(project)) await api(request, 'delete', `/api/routines/${routine.id}`);
  });

  test('a snapshot from before the time zone was chosen does not undo it', async ({ page, request }) => {
    // First, while there are no routines: a new zone moves those, which is news and hides this.
    test.skip(!zones, 'no time zone data on this machine');
    // The page takes a snapshot when it opens and another once its stream is
    // up. That second one is taken before the zone is stored, and arrives after.
    let snapshots = 0;
    let taken = () => {};
    let arrive = () => {};
    const isTaken = new Promise<void>((resolve) => (taken = resolve));
    const mayArrive = new Promise<void>((resolve) => (arrive = resolve));
    await page.route('**/api/bootstrap', async (route) => {
      const second = ++snapshots === 2;
      const response = await route.fetch();
      if (second) {
        taken();
        await mayArrive;
      }
      await route.fulfill({ response });
    });
    await page.route('**/api/settings', async (route) => {
      if (route.request().method() === 'PUT') await isTaken;
      await route.continue();
    });
    await page.goto('/#/routines');
    const says = page.locator('.page-inner > p.muted');
    await expect(says).toContainText('Times are in Europe/Brussels');
    arrive();
    // It is older than what the page knows, so another is taken.
    await expect.poll(() => snapshots).toBeGreaterThan(2);
    await expect(says).toContainText('Times are in Europe/Brussels');
    await page.unrouteAll({ behavior: 'wait' });
    const { settings } = await api(request, 'get', '/api/settings');
    await api(request, 'put', '/api/settings', { ...settings, timezone: '' });
  });

  test('a routine is made from a prompt, a project and a schedule', async ({ page, request }) => {
    await page.goto('/#/routines');
    await expect(page.getByRole('heading', { name: 'Routines', exact: true })).toBeVisible();
    // Schedules are in the owner's time zone: this browser's, until another is chosen.
    if (zones) await expect(page.locator('.page-inner > p.muted')).toContainText('Times are in Europe/Brussels');

    await page.getByRole('button', { name: 'New routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'New routine' });
    await dialog.getByLabel('What should the agent do?').fill('tidy the changelog');
    await projectChip(dialog, chores).click();
    const schedule = dialog.getByRole('textbox', { name: 'Schedule' });
    const runs = dialog.getByRole('status', { name: 'When it runs' });
    // The schedule says when it runs, as it is typed.
    await dialog.getByRole('button', { name: 'Every day at 9:00' }).click();
    await expect(schedule).toHaveValue('0 9 * * *');
    await expect(runs).toContainText(/Runs next: .*09:00.*09:00.*09:00/);
    // What is not a schedule says why, and one that would flood the lists is refused.
    await schedule.fill('every morning');
    await expect(runs).toContainText('five parts');
    await schedule.fill('* * * * *');
    await expect(runs).toContainText('more often than every 5 minutes');
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    await expect(dialog.getByRole('alert')).toContainText('more often than every 5 minutes');
    await dialog.getByRole('button', { name: 'Weekdays at 9:00' }).click();
    await expect(runs).toContainText('Runs next:');
    await expect(dialog.getByRole('alert')).toHaveCount(0);
    await dialog.getByText('Own git worktree').click();
    await dialog.getByLabel('Name').fill('Tidy');
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    await expect(dialog).toHaveCount(0);

    const card = page.getByRole('article', { name: 'Tidy', exact: true });
    await expect(card).toContainText('0 9 * * 1-5');
    await expect(card).toContainText(/next .*09:00/);
    await expect(card).toContainText(`in ${chores}`);
    await expect(card).toContainText('own worktree');
    await expect(card).toContainText('tidy the changelog');
    const made = (await routines(request)).find((r) => r.name === 'Tidy')!;
    expect(made).toMatchObject({ prompt: 'tidy the changelog', schedule: '0 9 * * 1-5', project_ids: [project], worktree: true, enabled: true });
    // Nine o'clock there: seven or eight in UTC, with the season.
    if (zones) expect([7, 8]).toContain(new Date(made.next_run_at!).getUTCHours());
  });

  test('it runs now, as a session of its project', async ({ page, request }) => {
    await page.goto('/#/routines');
    const card = page.getByRole('article', { name: 'Tidy', exact: true });
    await card.getByRole('button', { name: 'Run now' }).click();
    await expect(page.locator('.snackbar')).toContainText('“Tidy” started');
    await page.locator('.snackbar').getByRole('button', { name: 'Open' }).click();
    await expect(page).toHaveURL(/#\/s\/ses_/);
    const id = /ses_[a-z0-9]+/.exec(page.url())![0];
    // The prompt is its first message, and says where it came from.
    await expect(page.locator('.msg-user').first()).toContainText('tidy the changelog');
    await expect(page.locator('.msg-user').first()).toContainText('from a routine');
    await expect(replies(page)).toContainText('Done. You said: tidy the changelog');
    const panel = sessionPanel(page);
    await expect(panel.getByRole('heading', { level: 1 })).toHaveText('Tidy');
    await expect(panel.locator('dl.props')).toContainText('RoutineTidy');
    await expect(panel.locator('dl.props')).toContainText('worktree');
    await waitForState(request, id, 'idle');
    // The routine shows its runs, and leads to them.
    await panel.getByRole('link', { name: 'Tidy' }).click();
    await expect(page).toHaveURL(/#\/routines$/);
    await expect(card.locator('.routine-run')).toHaveCount(1);
    await card.locator('.routine-run').click();
    await expect(page).toHaveURL(new RegExp(`#/s/${id}`));
    expect((await routines(request)).find((r) => r.name === 'Tidy')!.last_session_id).toBe(id);
  });

  test('it is switched off, changed and removed; its runs stay', async ({ page, request }) => {
    await page.goto('/#/routines');
    const card = page.getByRole('article', { name: 'Tidy', exact: true });
    await card.locator('.switch-bare').click();
    await expect(card).toContainText('switched off');
    await expect(card.getByRole('switch', { name: 'On' })).not.toBeChecked();
    await expect.poll(async () => (await routines(request)).find((r) => r.name === 'Tidy')!.enabled).toBe(false);
    await card.locator('.switch-bare').click();
    await expect(card).toContainText(/next .*09:00/);

    await card.getByRole('button', { name: 'Change this routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'Change the routine' });
    await expect(dialog.getByRole('textbox', { name: 'Schedule' })).toHaveValue('0 9 * * 1-5');
    await dialog.getByLabel('What should the agent do?').fill('tidy the changelog and the readme');
    await dialog.getByRole('button', { name: 'Mondays at 9:00' }).click();
    await dialog.getByRole('button', { name: 'Save' }).click();
    await expect(dialog).toHaveCount(0);
    await expect(card).toContainText('tidy the changelog and the readme');
    await expect(card).toContainText('0 9 * * 1');

    // A routine made elsewhere (another tab, Shepherd) appears by itself.
    const other = await api<Routine>(request, 'post', '/api/routines', { name: 'Weekly review', prompt: 'review what is open', schedule: '0 8 * * 1', project_ids: [project] });
    await expect(page.getByRole('article', { name: 'Weekly review', exact: true })).toContainText('0 8 * * 1');
    await api(request, 'delete', `/api/routines/${other.id}`);
    await expect(page.getByRole('article', { name: 'Weekly review', exact: true })).toHaveCount(0);

    const run = (await routines(request)).find((r) => r.name === 'Tidy')!.last_session_id!;
    page.once('dialog', (confirm) => confirm.accept());
    await card.getByRole('button', { name: 'Remove this routine' }).click();
    await expect(card).toHaveCount(0);
    // The session it started is still there; it only no longer names a routine that exists.
    await page.goto(`/#/s/${run}`);
    await expect(sessionPanel(page).locator('dl.props')).toContainText('Routineremoved');
    await api(request, 'delete', `/api/sessions/${run}`);
  });

  test('its runs work with the model, reasoning and context window chosen for it', async ({ page, request }) => {
    await page.goto('/#/routines');
    await page.getByRole('button', { name: 'New routine' }).click();
    const dialog = page.getByRole('dialog', { name: /routine/ });
    await dialog.getByLabel('What should the agent do?').fill('look closely');
    await dialog.getByLabel('Name').fill('Look closely');
    await dialog.getByRole('button', { name: 'No schedule' }).click();
    const pick = (what: string) => dialog.getByRole('combobox', { name: `Runs with: ${what}` });
    // Without a project there is no machine to run on, and nothing to choose.
    await expect(dialog.getByRole('group', { name: 'Projects' }).getByRole('button', { pressed: true })).toHaveCount(0);
    await expect(pick('model')).toHaveCount(0);
    await projectChip(dialog, chores).click();
    // Left alone, it says what your defaults come to.
    await expect(pick('agent').locator('option:checked')).toHaveText('Your default agent (Test agent)');
    await expect(pick('model').locator('option:checked')).toHaveText('Your default model (mock-1)');
    // The first model has one window: nothing to choose.
    await expect(pick('context window')).toHaveCount(0);
    await pick('model').selectOption('mock-2');
    await pick('reasoning').selectOption('high');
    await pick('context window').selectOption('long_context');
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    await expect(dialog).toHaveCount(0);

    const card = page.getByRole('article', { name: 'Look closely', exact: true });
    await expect(card).toContainText('mock-2 · high reasoning · 1M tokens context window');
    const made = (await routines(request)).find((r) => r.name === 'Look closely')!;
    expect(made).toMatchObject({ agent: '', model: 'mock-2', effort: 'high', context_tier: 'long_context' });
    await card.getByRole('button', { name: 'Run now' }).click();
    await page.locator('.snackbar').getByRole('button', { name: 'Open' }).click();
    const panel = sessionPanel(page);
    await expect(panel.getByRole('combobox', { name: 'Reasoning effort' })).toHaveValue('high');
    await expect(panel.getByRole('combobox', { name: 'Context window' })).toHaveValue('long_context');
    const run = /ses_[a-z0-9]+/.exec(page.url())![0];
    await waitForState(request, run, 'idle');
    await api(request, 'delete', `/api/sessions/${run}`);

    // Changing it shows what was chosen, and all of it can go back to the default.
    await page.goto('/#/routines');
    await card.getByRole('button', { name: 'Change this routine' }).click();
    await expect(pick('model')).toHaveValue('mock-2');
    await expect(pick('reasoning')).toHaveValue('high');
    await expect(pick('context window')).toHaveValue('long_context');
    await pick('model').selectOption('');
    await expect(pick('reasoning')).toHaveValue('');
    await dialog.getByRole('button', { name: 'Save' }).click();
    await expect(dialog).toHaveCount(0);
    await expect(card).not.toContainText('mock-2');
    expect((await routines(request)).find((r) => r.id === made.id)).toMatchObject({ agent: '', model: '', effort: '', context_tier: '' });
  });

  test('one routine runs in several projects', async ({ page, request }) => {
    const errands = `Errands ${Date.now().toString(36)}`;
    const second = (await api(request, 'post', '/api/projects', { worker_id: 'local', dir: makeRepo('errands'), name: errands })).id;
    await page.goto('/#/routines');
    await page.getByRole('button', { name: 'New routine' }).click();
    const dialog = page.getByRole('dialog', { name: /routine/ });
    await dialog.getByLabel('What should the agent do?').fill('look around');
    await dialog.getByLabel('Name').fill('Rounds');
    // A schedule needs a project; one or more.
    await expect(dialog.getByRole('button', { name: 'Add routine' })).toBeDisabled();
    await projectChip(dialog, chores).click();
    await projectChip(dialog, errands).click();
    await expect(projectChip(dialog, errands)).toHaveAttribute('aria-pressed', 'true');
    await expect(dialog.getByRole('group', { name: 'Projects' })).toContainText('Each run is 2 sessions, one in each project.');
    await dialog.getByRole('button', { name: 'Add routine' }).click();
    await expect(dialog).toHaveCount(0);
    const card = page.getByRole('article', { name: 'Rounds', exact: true });
    await expect(card).toContainText(`in ${chores}, ${errands}`);
    const made = (await routines(request)).find((r) => r.name === 'Rounds')!;
    expect(made.project_ids).toEqual([project, second]);

    // A run is a session in each, and the card shows how it went in each.
    await card.getByRole('button', { name: 'Run now' }).click();
    await expect(notice(page, '“Rounds” started in 2 projects')).toBeVisible();
    await expect(card.locator('.routine-run')).toHaveCount(2);
    await expect(card.locator('.routine-run', { hasText: chores })).toHaveCount(1);
    const link = card.locator('.routine-run', { hasText: errands });
    await link.click();
    await expect(page.locator('.msg-user').first()).toContainText('look around');
    await expect(sessionPanel(page).locator('dl.props')).toContainText(errands);
    const { sessions } = await api<{ sessions: { id: string; routine_id: string | null }[] }>(request, 'get', '/api/bootstrap');
    const runs = sessions.filter((s) => s.routine_id === made.id);
    expect(runs).toHaveLength(2);
    for (const run of runs) await waitForState(request, run.id, 'idle');

    // It is taken out of a project again.
    await page.goto('/#/routines');
    await card.getByRole('button', { name: 'Change this routine' }).click();
    await expect(projectChip(dialog, chores)).toHaveAttribute('aria-pressed', 'true');
    await projectChip(dialog, chores).click();
    await dialog.getByRole('button', { name: 'Save' }).click();
    await expect(dialog).toHaveCount(0);
    await expect(card).not.toContainText(`in ${chores}`);
    await expect.poll(async () => (await routines(request)).find((r) => r.id === made.id)!.project_ids).toEqual([second]);

    // Its last project takes it along, and says so first.
    await page.goto('/#/projects');
    let asked = '';
    page.once('dialog', (confirm) => {
      asked = confirm.message();
      void confirm.accept();
    });
    await page.getByRole('article', { name: errands, exact: true }).getByRole('button', { name: /Remove/ }).click();
    await expect(page.getByRole('article', { name: errands, exact: true })).toHaveCount(0);
    expect(asked).toContain('The routine that only runs there on a schedule is removed with it.');
    expect((await routines(request)).some((r) => r.id === made.id)).toBe(false);
    for (const run of runs) await api(request, 'delete', `/api/sessions/${run.id}`);
  });

  test('the time zone of schedules is a setting', async ({ page, request }) => {
    await page.goto('/#/settings');
    const card = page.getByRole('region', { name: 'Routines' });
    const zone = card.getByLabel('Time zone');
    if (zones) await expect(zone).toHaveValue('Europe/Brussels');
    // A zone the server has no data for is refused, in words.
    await zone.fill('Mars/Olympus_Mons');
    await card.getByRole('button', { name: 'Save' }).click();
    await expect(card.getByRole('alert')).toContainText('time zone');
    await zone.fill('UTC');
    await card.getByRole('button', { name: 'Save' }).click();
    await expect(card.getByRole('alert')).toHaveCount(0);
    await expect.poll(async () => (await api(request, 'get', '/api/routines')).timezone).toBe('UTC');
    // The routines page says which zone counts, and that this browser is elsewhere.
    await page.goto('/#/routines');
    await expect(page.locator('.page-inner > p.muted')).toContainText('Times are in UTC (this browser is in Europe/Brussels)');
    await page.getByRole('button', { name: 'New routine' }).click();
    const dialog = page.getByRole('dialog', { name: 'New routine' });
    await dialog.getByRole('button', { name: 'Every day at 9:00' }).click();
    await expect(dialog.getByRole('group', { name: 'Schedule' })).toContainText('Times are in UTC');
    // The times shown are those of the schedule's zone, not of this browser.
    await expect(dialog.getByRole('status', { name: 'When it runs' })).toContainText('09:00');
  });
});
