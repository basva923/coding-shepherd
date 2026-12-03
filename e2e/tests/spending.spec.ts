// Spending, the second tab of Settings: what sessions used and what their
// agents say it cost, per project and in all, by day and by week. (The arithmetic — days, weeks,
// series, scales — is tested without a browser in logic.spec.ts, and how
// the server counts in its unit tests.)
import { expect, test, type Page } from '@playwright/test';
import path from 'node:path';
import { api, makeRepo, startSession, tell, waitForState } from '../support';

test.describe('spending', () => {
  test.describe.configure({ mode: 'serial' });
  // The scripted agent reports a cost when asked for an invoice: a quarter of
  // a dollar, one premium request and one and a half credits per such turn.
  let shop = { id: '', name: '' };
  let blog = { id: '', name: '' };

  test.beforeAll(async ({ request }) => {
    for (const [project, turns] of [
      [shop, 2],
      [blog, 1],
    ] as const) {
      const repo = makeRepo(project === shop ? 'spend-shop' : 'spend-blog');
      const session = await startSession(request, { cwd: repo, prompt: 'the first invoice' });
      await waitForState(request, session.id, 'idle');
      for (let turn = 1; turn < turns; turn++) await tell(request, session.id, 'another invoice');
      project.id = session.id;
      // A project is called after its folder.
      project.name = path.basename(repo);
    }
  });

  const open = async (page: Page) => {
    await page.goto('/#/settings/spending');
    await expect(page.getByRole('heading', { name: 'Spending' })).toBeVisible();
    return page.getByRole('region', { name: 'Per project' });
  };
  const row = (page: Page, name: string) => page.getByRole('row', { name: new RegExp(`^${name}`) });

  test('what each project spent: today, this week, the last thirty days and ever', async ({ page }) => {
    const table = await open(page);
    await expect(table.getByRole('columnheader')).toHaveText(['Project', 'Today', 'This week', 'Last 30 days', 'All time']);
    await expect(row(page, shop.name).getByRole('cell')).toHaveText(['$0.50', '$0.50', '$0.50', '$0.50']);
    await expect(row(page, blog.name).getByRole('cell')).toHaveText(['$0.25', '$0.25', '$0.25', '$0.25']);
    // The one that spent most comes first, and everything is added up.
    const names = await table.getByRole('rowheader').allTextContents();
    expect(names.indexOf(shop.name)).toBeLessThan(names.indexOf(blog.name));
    const totals = page.getByRole('region', { name: 'Totals' });
    await expect(totals.getByRole('term')).toHaveText(['Today', 'This week', 'Last 30 days', 'All time']);
    const today = Number((await totals.getByRole('definition').first().textContent())!.replace(/[^0-9.]/g, ''));
    expect(today).toBeGreaterThanOrEqual(0.75);
    await expect(page.getByText('Days are days in', { exact: false })).toBeVisible();
  });

  test('a bar per day and per week, with what each project spent in it', async ({ page }) => {
    await open(page);
    const daily = page.getByRole('group', { name: 'Spending per day' });
    await expect(daily.getByRole('button')).toHaveCount(30);
    // Today is the last bar; it says what it stands for, also without a mouse.
    // (Which projects it names depends on what else was spent on this server:
    // only the largest have a colour of their own. How a bar is split is
    // tested in logic.spec.ts.)
    const today = daily.getByRole('button').last();
    await expect(today).toHaveAccessibleName(/^[A-Z][a-z]{2} \d{1,2}: \$\d+\.\d\d/);
    const total = Number(/\$(\d+\.\d\d)/.exec((await today.getAttribute('aria-label'))!)![1]);
    expect(total).toBeGreaterThanOrEqual(0.75);
    await today.hover();
    await expect(daily.getByRole('status')).toContainText(`$${total.toFixed(2)}`);
    // The bar is as high as its share of the scale, and stands on the baseline.
    const [plot, bar] = [(await daily.locator('.chart-plot').boundingBox())!, (await today.locator('.chart-bar').boundingBox())!];
    expect(bar.height).toBeGreaterThan(plot.height * 0.5);
    expect(Math.abs(bar.y + bar.height - (plot.y + plot.height))).toBeLessThan(3);

    await page.getByRole('tab', { name: 'Weekly' }).click();
    const weekly = page.getByRole('group', { name: 'Spending per week' });
    const weeks = await weekly.getByRole('button').count();
    expect(weeks === 13 || weeks === 14, String(weeks)).toBe(true);
    await expect(weekly.getByRole('button').last()).toHaveAccessibleName(/: \$\d+\.\d\d/);

    // The same numbers as a table, for whoever reads rather than looks.
    await page.getByRole('button', { name: 'Show as a table' }).click();
    const table = page.getByRole('region', { name: 'Over time' }).getByRole('table');
    await expect(table.getByRole('columnheader').first()).toHaveText('Week');
    // The week so far is the first row, and its last cell is its total.
    await expect(table.getByRole('row').nth(1).getByRole('cell').last()).toHaveText(/^\$\d+\.\d\d$/);
    await page.getByRole('button', { name: 'Show as bars' }).click();
    await expect(weekly).toBeVisible();
  });

  test('units are shown one at a time, and the split can be by model', async ({ page }) => {
    await open(page);
    await page.getByRole('tab', { name: 'Premium requests' }).click();
    await expect(row(page, shop.name).getByRole('cell').first()).toHaveText('2');
    await page.getByRole('tab', { name: 'AI credits' }).click();
    await expect(row(page, shop.name).getByRole('cell').first()).toHaveText('3.00');
    await page.getByRole('tab', { name: 'Tokens' }).click();
    await expect(row(page, shop.name).getByRole('cell').first()).toHaveText(/^\d+(\.\d)?k$/);
    await page.getByRole('tab', { name: 'Model', exact: true }).click();
    await expect(page.getByRole('region', { name: 'Per model' }).getByRole('rowheader', { name: 'mock-1 · Test agent' })).toBeVisible();
  });

  test('the page follows what sessions spend, and what was spent stays when a session is deleted', async ({ page, request }) => {
    await open(page);
    await expect(row(page, blog.name).getByRole('cell').first()).toHaveText('$0.25');
    await tell(request, blog.id, 'one more invoice');
    await expect(row(page, blog.name).getByRole('cell').first()).toHaveText('$0.50');
    await api(request, 'delete', `/api/sessions/${blog.id}`);
    await page.reload();
    await expect(row(page, blog.name).getByRole('cell')).toHaveText(['$0.50', '$0.50', '$0.50', '$0.50']);
  });

  test('it is a part of Settings, not a place of its own in the navigation', async ({ page }) => {
    await page.goto('/#/board');
    // Six pages at the foot of the navigation, in one row; spending is not one of them.
    const pages = page.getByRole('navigation', { name: 'Pages' });
    await expect(pages.getByRole('link')).toHaveText(['Board', 'Projects', 'Routines', 'Workers', 'Skills', 'Settings']);
    const tops = await pages.getByRole('link').evaluateAll((links) => links.map((link) => Math.round(link.getBoundingClientRect().top)));
    expect(new Set(tops).size).toBe(1);
    await pages.getByRole('link', { name: 'Settings' }).click();
    await expect(page.getByRole('region', { name: 'Models' })).toBeVisible();
    await page.getByRole('tab', { name: 'Spending' }).click();
    await expect(page).toHaveURL(/#\/settings\/spending$/);
    await expect(page.getByRole('heading', { name: 'Spending' })).toBeVisible();
    await expect(page.getByRole('region', { name: 'Models' })).toHaveCount(0);
    // Settings stays the place in the navigation, and the way back is a tab away.
    await expect(pages.getByRole('link', { name: 'Settings' })).toHaveClass(/active/);
    await page.getByRole('tab', { name: 'General' }).click();
    await expect(page).toHaveURL(/#\/settings$/);
    await expect(page.getByRole('region', { name: 'Models' })).toBeVisible();
    // From anywhere, with the keyboard.
    await page.goto('/#/board');
    await expect(page.getByRole('heading', { name: 'Board' })).toBeVisible();
    await page.keyboard.press('g');
    await page.keyboard.press('$');
    await expect(page.getByRole('heading', { name: 'Spending' })).toBeVisible();
  });
});
