// Setting up a session's own worktree: what the repository's hook does is
// seen while it happens, can be stopped, and its failure is explained.
// Archiving the session clears the worktree away, and restoring it or
// writing to it brings it back.
// And looking at the other worktrees of a session's repository: their
// changes and their files.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { expect, test, type APIRequestContext } from '@playwright/test';
import { api, fork, idleSession, lastReply, makeRepo, openSession, replies, said, startSession, tell, trace, waitForState } from '../support';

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

const commit = (dir: string, message: string) => {
  execFileSync('git', ['add', '-A'], { cwd: dir });
  execFileSync('git', ['-c', 'user.email=test@example.com', '-c', 'user.name=test', 'commit', '-qm', message], { cwd: dir });
};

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
    await expect(said(page)).toContainText('hello there');
    await expect(page.locator('.trace .working')).toContainText('Fetching');
    await expect(page.getByText('No messages yet')).toHaveCount(0);

    // Files are not there yet, and that is said at once.
    const files = await request.get(`/api/sessions/${session.id}/diff?mode=session`);
    expect(await files.text()).toContain('not ready');

    go();
    await expect(replies(page)).toContainText('Done. You said: hello there');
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
    await expect(said(page)).toContainText('hello');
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

test.describe('the worktree of an archived session', () => {
  const archive = (request: APIRequestContext, id: string, archived = true) => api(request, 'patch', `/api/sessions/${id}`, { archived });
  /** The folder of the session's own worktree. */
  const ownTree = async (request: APIRequestContext, id: string): Promise<string> =>
    (await api(request, 'get', `/api/sessions/${id}/worktrees`)).worktrees.find((tree: { current?: boolean }) => tree.current).path;
  /** A session that worked in a worktree of its own: one commit, and a build that git ignores. */
  async function worked(request: APIRequestContext, name: string) {
    const { repo } = repoWithHook(name, 'echo "installed for $(git rev-parse --abbrev-ref HEAD)"');
    fs.writeFileSync(path.join(repo, '.gitignore'), 'build/\n');
    commit(repo, 'ignore the build');
    const session = await startSession(request, { cwd: repo, prompt: 'hello', title: `Worked ${name}`, worktree: true });
    await waitForState(request, session.id, 'idle');
    const tree = await ownTree(request, session.id);
    fs.writeFileSync(path.join(tree, 'done.txt'), 'the work\n');
    commit(tree, 'the work');
    fs.mkdirSync(path.join(tree, 'build'));
    fs.writeFileSync(path.join(tree, 'build/out.bin'), 'megabytes\n');
    // It was the session that did this: what changes after its last turn is another's work.
    await tell(request, session.id, 'that was it');
    return { repo, session, tree };
  }

  test('is cleared away when nothing is lost by it, and is back when the session is restored or written to', async ({ page, request }) => {
    const { repo, session, tree } = await worked(request, 'cleared');
    // (Git marks a branch that a worktree is on.)
    const branch = branches(repo).replace(/^\+\s*/, '');
    await archive(request, session.id);
    await expect.poll(() => worktrees(repo)).toBe(1);
    expect(fs.existsSync(tree)).toBe(false);
    // The branch keeps what was committed.
    expect(branches(repo)).toBe(branch);
    expect(execFileSync('git', ['show', `${branch}:done.txt`], { cwd: repo, encoding: 'utf8' })).toBe('the work\n');

    await openSession(page, session.id);
    await expect(page.getByText(/Its worktree was removed to free the room it took\. Branch shepherd\/\w+ keeps what was committed/)).toBeVisible();
    // Its files are not there to look at, and that is said.
    const files = await request.get(`/api/sessions/${session.id}/files?path=`);
    expect(files.ok()).toBe(false);
    expect(await files.text()).toContain('removed when the session was archived');
    expect(await (await request.get(`/api/sessions/${session.id}/diff?mode=session`)).text()).toContain('removed when the session was archived');

    // Restored: made again from its branch, hook and all.
    await archive(request, session.id, false);
    const step = page.locator('.tool', { hasText: /Set up the worktree on branch shepherd\/\w+ again/ });
    await expect(step).toBeVisible();
    await expect(page.getByText(/Its worktree is there again, on branch shepherd\//)).toBeVisible();
    await waitForState(request, session.id, 'idle');
    await step.locator('.tool-head').click();
    await expect(step.locator('.tool-output')).toContainText('installed for shepherd/');
    expect(fs.readFileSync(path.join(tree, 'done.txt'), 'utf8')).toBe('the work\n');
    expect(fs.existsSync(path.join(tree, 'build'))).toBe(false);
    expect((await api(request, 'get', `/api/sessions/${session.id}/files?path=`)).entries.map((entry: { name: string }) => entry.name)).toContain('done.txt');

    // Archived again, and then simply written to: the message waits for the worktree.
    await archive(request, session.id);
    await expect.poll(() => fs.existsSync(tree)).toBe(false);
    await tell(request, session.id, 'and again');
    await expect.poll(() => lastReply(request, session.id)).toContain('You said: and again');
    expect(fs.existsSync(path.join(tree, 'done.txt'))).toBe(true);
    await expect(page.locator('.tool', { hasText: /Set up the worktree on branch shepherd\/\w+ again/ })).toHaveCount(2);
    await expect(page.getByRole('alert')).toHaveCount(0);

    // Deleted: nothing is left but the branch.
    await api(request, 'delete', `/api/sessions/${session.id}`);
    await expect.poll(() => worktrees(repo)).toBe(1);
    expect(branches(repo)).toBe(branch);
  });

  test('stays when it holds work that is not committed, and goes once that is', async ({ page, request }) => {
    const { repo, session, tree } = await worked(request, 'kept');
    fs.writeFileSync(path.join(tree, 'half.txt'), 'not committed\n');
    await archive(request, session.id);
    await openSession(page, session.id);
    await expect(page.getByText('Its worktree stays where it is: it holds changes that are not committed. Deleting the session removes it.')).toBeVisible();
    expect(worktrees(repo)).toBe(2);
    expect(fs.readFileSync(path.join(tree, 'half.txt'), 'utf8')).toBe('not committed\n');
    // Still there to look at, and to go on in: nothing has to be made.
    expect((await api(request, 'get', `/api/sessions/${session.id}/files?path=`)).entries.map((entry: { name: string }) => entry.name)).toContain('half.txt');
    await tell(request, session.id, 'go on');
    await expect.poll(() => lastReply(request, session.id)).toContain('You said: go on');
    await expect(page.locator('.tool', { hasText: 'again' })).toHaveCount(0);

    // Committed, and archived once more: now it goes.
    commit(tree, 'the other half');
    await tell(request, session.id, 'and the other half');
    await archive(request, session.id);
    await expect.poll(() => worktrees(repo)).toBe(1);
    await expect(page.getByText(/Its worktree was removed to free the room it took/)).toBeVisible();
  });

  test('stays while another session changes files in it', async ({ page, request }) => {
    const { repo, session, tree } = await worked(request, 'borrowed');
    // A session in the main checkout goes on in this older worktree, and commits there:
    // nothing would be lost by removing it, except the folder it works in.
    const other = await startSession(request, { cwd: repo, prompt: 'hello', title: 'Borrows a worktree' });
    await waitForState(request, other.id, 'idle');
    const run = async (command: string, output: string) => {
      await api(request, 'post', `/api/sessions/${other.id}/shell`, { command });
      await expect.poll(async () => JSON.stringify((await trace(request, other.id)).filter((event) => event.kind === 'tool_end'))).toContain(output);
    };
    await run(`sleep 3; cd '${tree}' && echo more > more.txt && git add -A && git -c user.email=t@example.com -c user.name=t commit -qm more && echo it is committed`, 'it is committed');

    await archive(request, session.id);
    await openSession(page, session.id);
    await expect(page.getByText(/Its worktree stays for now: something else than this session changed it lately/)).toBeVisible();
    expect(worktrees(repo)).toBe(2);
    await run(`cat '${tree}/more.txt' && echo it is still here`, 'it is still here');

    // Used by the session itself again, and archived with nobody else in it: it goes.
    await archive(request, session.id, false);
    await tell(request, session.id, 'mine again');
    await archive(request, session.id);
    await expect.poll(() => worktrees(repo)).toBe(1);
  });

  test('stays while a fork of the session works in it', async ({ request }) => {
    const { repo, session, tree } = await worked(request, 'shared');
    const copy = await fork(request, session.id, 'hello');
    await waitForState(request, copy.id, 'idle');
    await archive(request, session.id);
    await tell(request, copy.id, 'still here');
    await expect.poll(() => lastReply(request, copy.id)).toContain('You said: still here');
    expect(fs.existsSync(path.join(tree, 'build/out.bin'))).toBe(true);
    // The last of them is put away: the worktree goes, and comes back for whichever is taken up.
    await waitForState(request, copy.id, 'idle');
    await archive(request, copy.id);
    await expect.poll(() => worktrees(repo)).toBe(1);
    await tell(request, session.id, 'back');
    await expect.poll(() => lastReply(request, session.id)).toContain('You said: back');
    expect(fs.existsSync(path.join(tree, 'done.txt'))).toBe(true);
  });
});

/** A worktree of `repo` on a branch of its own, next to it. */
function addWorktree(repo: string, branch: string): string {
  const dir = `${repo}-${branch}`;
  execFileSync('git', ['worktree', 'add', '-q', '-b', branch, dir], { cwd: repo, stdio: 'ignore' });
  return dir;
}

test.describe('another worktree of the repository', () => {
  test('shows its changes and its files, and is reviewed and edited there', async ({ page, request }) => {
    const session = await idleSession(request, 'trees', { 'src/app.ts': 'export const one = 1;\n' });
    const feature = addWorktree(session.cwd, 'feature');
    fs.writeFileSync(path.join(feature, 'feature.txt'), 'committed on the branch\n');
    commit(feature, 'feature');
    fs.writeFileSync(path.join(feature, 'src/app.ts'), 'export const one = 1;\nexport const two = 2;\n');
    fs.writeFileSync(path.join(session.cwd, 'main-only.txt'), 'in the main checkout\n');

    // The session's own folder at first.
    await openSession(page, session.id, 'changes');
    const picker = page.getByRole('combobox', { name: 'Worktree' });
    await expect(picker.locator('option')).toHaveText(['main · this session', 'feature']);
    await expect(picker).toHaveValue('');
    const heads = page.locator('.diff-file-head');
    await expect(heads).toHaveText([/main-only\.txt/]);
    await expect(page.getByRole('tab', { name: 'This session' })).toHaveAttribute('aria-selected', 'true');

    // The other worktree: what its branch changed, as the session did not start there.
    await picker.selectOption({ label: 'feature' });
    await expect(page.getByRole('tab', { name: 'This session' })).toHaveCount(0);
    await expect(page.getByRole('tab', { name: 'Branch' })).toHaveAttribute('aria-selected', 'true');
    await expect(heads).toHaveText([/src\/app\.ts/, /feature\.txt/]);
    await expect(page.locator('.toolbar')).toContainText('feature @');
    await expect(page.locator('.diff-line.diff-add').filter({ hasText: 'export const two = 2;' })).toBeVisible();
    await page.getByRole('tab', { name: 'Uncommitted' }).click();
    await expect(heads).toHaveText([/src\/app\.ts/]);

    // A comment there says where it is.
    const added = page.locator('.diff-line.diff-add').filter({ hasText: 'export const two = 2;' });
    await added.hover();
    await added.getByRole('button', { name: 'Comment on src/app.ts:2', exact: true }).click();
    await page.locator('.comment-box textarea').fill('Three would be better.');
    await page.locator('.comment-box textarea').press('Control+Enter');
    await expect(page.locator('.comment-note')).toHaveText('Three would be better.');
    // It is not a comment on that line of the session's own file.
    await picker.selectOption({ label: 'main · this session' });
    await expect(heads).toHaveText([/main-only\.txt/]);
    await expect(page.locator('.comment-note')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Review · 1' })).toBeVisible();
    await picker.selectOption({ label: 'feature' });
    await expect(page.locator('.comment-note')).toHaveCount(1);

    // The files are those of the same worktree, and are changed there.
    await page.getByRole('tab', { name: 'Files' }).click();
    const tree = page.locator('.tree');
    await expect(tree.getByRole('combobox', { name: 'Worktree' })).toHaveValue(feature);
    await expect(tree.getByRole('button', { name: 'feature.txt' })).toBeVisible();
    await expect(tree.getByRole('button', { name: 'main-only.txt' })).toHaveCount(0);
    await tree.getByRole('button', { name: 'feature.txt' }).click();
    const editor = page.getByRole('textbox', { name: 'File contents' });
    await expect(editor).toHaveValue('committed on the branch\n');
    await editor.fill('changed from the page\n');
    await page.getByRole('button', { name: 'Save' }).click();
    await expect.poll(() => fs.readFileSync(path.join(feature, 'feature.txt'), 'utf8')).toBe('changed from the page\n');
    expect(fs.existsSync(path.join(session.cwd, 'feature.txt'))).toBe(false);

    await tree.getByRole('combobox', { name: 'Worktree' }).selectOption({ label: 'main · this session' });
    await expect(tree.getByRole('button', { name: 'main-only.txt' })).toBeVisible();
    await expect(tree.getByRole('button', { name: 'feature.txt' })).toHaveCount(0);
    await expect(editor).toHaveCount(0);

    // The review names the worktree, and its link leads back there.
    await tree.getByRole('button', { name: /^Review/ }).click();
    const dialog = page.getByRole('dialog', { name: /^Review/ });
    await expect(dialog.locator('.review-list li')).toContainText('feature');
    await dialog.getByRole('button', { name: 'Send review' }).click();
    const bubble = page.locator('.msg-review .bubble');
    await expect(bubble).toContainText(`In the worktree ${feature}:`);
    await bubble.getByRole('link', { name: 'src/app.ts:2' }).click();
    await expect(page.locator('.tree').getByRole('combobox', { name: 'Worktree' })).toHaveValue(feature);
    await expect(page.getByRole('textbox', { name: 'File contents' })).toHaveValue('export const one = 1;\nexport const two = 2;\n');
  });

  test('is offered to a session that works in a worktree of its own, and goes when it is removed', async ({ page, request }) => {
    const repo = makeRepo('trees-own', { 'base.txt': 'base\n' });
    const session = await startSession(request, { cwd: repo, title: 'Own tree', worktree: true });
    await waitForState(request, session.id, 'idle');
    const listed = (await api(request, 'get', `/api/sessions/${session.id}/worktrees`)).worktrees;
    expect(listed.map((tree: { branch: string; current?: boolean }) => [tree.branch.replace(/\/.*/, '/…'), !!tree.current])).toEqual([['shepherd/…', true], ['main', false]]);
    const extra = addWorktree(repo, 'extra');
    fs.writeFileSync(path.join(extra, 'extra.txt'), 'extra\n');

    await openSession(page, session.id, 'files');
    const picker = page.getByRole('combobox', { name: 'Worktree' });
    await expect(picker.locator('option')).toHaveText([/^shepherd\/\w+ · this session$/, 'main', 'extra']);
    await picker.selectOption({ label: 'extra' });
    await expect(page.locator('.tree').getByRole('button', { name: 'extra.txt' })).toBeVisible();

    // Gone: the session's own files again.
    execFileSync('git', ['worktree', 'remove', '--force', extra], { cwd: repo });
    await page.getByRole('tab', { name: 'Changes' }).click();
    await expect(page.getByRole('combobox', { name: 'Worktree' }).locator('option')).toHaveCount(2);
    await expect(page.getByRole('combobox', { name: 'Worktree' })).toHaveValue('');
  });

  test('is the only other folder that can be asked for', async ({ request }) => {
    const session = await idleSession(request, 'trees-only', { 'a.txt': 'a\n' });
    const feature = addWorktree(session.cwd, 'feature');
    const other = makeRepo('trees-other', { 'secret.txt': 'not yours\n' });
    const at = (dir: string) => `worktree=${encodeURIComponent(dir)}`;
    const files = async (dir: string) => request.get(`/api/sessions/${session.id}/files?path=&${at(dir)}`);

    expect((await (await files(feature)).json()).entries.map((entry: { name: string }) => entry.name)).toEqual(['a.txt', 'README.md']);
    // Another repository, a folder of the machine, a folder inside the worktree, another spelling of it.
    for (const dir of [other, '/', '/etc', path.join(feature, '..'), `${feature}/`, `${session.cwd}/../${path.basename(feature)}`, '..']) {
      const response = await files(dir);
      expect(response.status(), dir).toBe(400);
      expect(await response.text()).toContain('not a worktree of this session');
      for (const url of [`diff?mode=worktree&${at(dir)}`, `files/raw?path=secret.txt&${at(dir)}`, `diff/blob?side=new&path=secret.txt&${at(dir)}`]) {
        expect((await request.get(`/api/sessions/${session.id}/${url}`)).status(), `${url}`).toBe(400);
      }
    }
    const headers = { origin: new URL((await files(feature)).url()).origin };
    const write = await request.put(`/api/sessions/${session.id}/files/text?path=planted.txt&${at(other)}`, { headers, data: { text: 'x' } });
    expect(write.status()).toBe(400);
    expect(fs.existsSync(path.join(other, 'planted.txt'))).toBe(false);
    const patches = await request.post(`/api/sessions/${session.id}/diff/patches?${at(other)}`, { headers, data: { base: '', files: [{ path: 'secret.txt', untracked: true }] } });
    expect(patches.status()).toBe(400);
    // And a worktree is still not a way into its repository's own data.
    expect((await request.get(`/api/sessions/${session.id}/files?path=.git&${at(feature)}`)).status()).toBe(400);
  });
});
