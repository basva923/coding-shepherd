// Setting up a session's own worktree: what the repository's hook does is
// seen while it happens, can be stopped, and its failure is explained.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { api, makeRepo, openSession, startSession, waitForState } from '../support';

/** A repository whose `post-checkout` hook is `script`; `$0.go` is a file next to it. */
function repoWithHook(name: string, script: string): { repo: string; go: () => void } {
  const repo = makeRepo(name);
  const hook = path.join(repo, '.git/hooks/post-checkout');
  fs.mkdirSync(path.dirname(hook), { recursive: true });
  fs.writeFileSync(hook, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  return { repo, go: () => fs.writeFileSync(`${hook}.go`, '') };
}

const WAIT = 'while [ ! -e "$0.go" ]; do sleep 0.1; done';
const worktrees = (repo: string) => execFileSync('git', ['worktree', 'list'], { cwd: repo, encoding: 'utf8' }).trim().split('\n').length;
const branches = (repo: string) => execFileSync('git', ['branch', '--list', 'shepherd/*'], { cwd: repo, encoding: 'utf8' }).trim();

test.describe('setting up a worktree', () => {
  test('shows what the hook prints, how far it is and for how long, and then starts', async ({ page, request }) => {
    const { repo, go } = repoWithHook('hook', `echo "npm install: 12 packages"; printf 'Fetching 10%%\\rFetching 20%%\\r'; ${WAIT}; echo "added 12 packages"`);
    const session = await startSession(request, { cwd: repo, prompt: 'hello there', worktree: true });
    await openSession(page, session.id);
    const step = page.locator('.tool', { hasText: 'Set up the worktree on branch shepherd/' });
    await expect(step.locator('.spinner')).toBeVisible();
    await expect(step.locator('.tool-time')).toHaveText(/^\d+s$/);
    // Printed before the page was opened, and what was asked is there too.
    await page.reload();
    await expect(step.locator('.tool-live')).toContainText('npm install: 12 packages');
    await expect(page.locator('.bubble')).toContainText('hello there');
    await expect(page.locator('.trace .working')).toContainText('Fetching');
    await expect(page.getByText('No messages yet')).toHaveCount(0);

    // Files are not there yet, and that is said at once.
    const files = await request.get(`/api/sessions/${session.id}/diff?mode=session`);
    expect(await files.text()).toContain('not ready');

    go();
    await expect(page.locator('.msg-assistant')).toContainText('Done. You said: hello there');
    await expect(page.getByText(/Working in its own worktree on branch shepherd\//)).toBeVisible();
    await step.locator('.tool-head').click();
    const output = step.locator('.tool-output');
    await expect(output).toContainText('npm install: 12 packages');
    await expect(output).toContainText('added 12 packages');
    await expect(output).not.toContainText('Fetching 10%');
  });

  test('streams the output to whoever watches, on the board too', async ({ page, request }) => {
    // Prints all the while, so a page that opens later sees what comes next.
    const { repo, go } = repoWithHook('stream', `i=0; while [ ! -e "$0.go" ]; do i=$((i+1)); echo "package $i"; sleep 0.2; done`);
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Streaming set-up', worktree: true });
    await openSession(page, session.id);
    await expect(page.locator('.tool-live')).toContainText(/package \d+/);
    await page.goto('/#/board');
    await expect(page.getByRole('article', { name: 'Streaming set-up' }).locator('.tool-live')).toContainText(/package \d+/);
    go();
    await waitForState(request, session.id, 'idle');
  });

  test('can be stopped, and leaves nothing behind', async ({ page, request }) => {
    const { repo } = repoWithHook('stuck', 'echo installing; sleep 300');
    const session = await startSession(request, { cwd: repo, prompt: 'hello', worktree: true });
    await openSession(page, session.id);
    await expect(page.locator('.tool .spinner')).toBeVisible();
    await page.getByRole('button', { name: 'Stop', exact: true }).click();
    await expect(page.getByRole('alert').filter({ hasText: 'stopped while its worktree was being set up' })).toBeVisible();
    // One error, and what was asked is still there to copy.
    await expect(page.getByRole('alert')).toHaveCount(1);
    await expect(page.locator('.bubble')).toContainText('hello');
    await waitForState(request, session.id, 'error');
    expect(worktrees(repo)).toBe(1);
    expect(branches(repo)).toBe('');
  });

  test('ends when the session is deleted', async ({ request }) => {
    const { repo } = repoWithHook('deleted', 'echo $$ > "$0.pid"; sleep 300');
    const session = await startSession(request, { cwd: repo, prompt: 'hello', worktree: true });
    const pidFile = path.join(repo, '.git/hooks/post-checkout.pid');
    await expect.poll(() => fs.existsSync(pidFile) && fs.readFileSync(pidFile, 'utf8').trim()).toBeTruthy();
    const pid = Number(fs.readFileSync(pidFile, 'utf8'));
    await api(request, 'delete', `/api/sessions/${session.id}`);
    const alive = () => {
      try {
        return process.kill(pid, 0);
      } catch {
        return false;
      }
    };
    await expect.poll(alive).toBe(false);
    await expect.poll(() => worktrees(repo)).toBe(1);
  });

  test('that fails says why', async ({ page, request }) => {
    const { repo } = repoWithHook('failing', 'echo "npm ERR! no such package"; exit 1');
    const session = await startSession(request, { cwd: repo, prompt: 'hello', worktree: true });
    await waitForState(request, session.id, 'error');
    await openSession(page, session.id);
    await expect(page.locator('.tool-failed')).toContainText('Set up the worktree');
    await expect(page.getByRole('alert').filter({ hasText: 'npm ERR! no such package' })).toBeVisible();
    expect(worktrees(repo)).toBe(1);
  });
});
