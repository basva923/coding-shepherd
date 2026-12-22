// Choosing the commit whose changes are shown (see ../comparison).

import { chooseCommit, shortId } from '../comparison';
import { timeAgo } from '../lib';
import type { DiffCommit, DiffResult } from '../types';

function Group({ label, commits, total }: { label: string; commits: DiffCommit[]; total: number }) {
  if (!commits.length) return null;
  return (
    <optgroup label={`${label} (${commits.length < total ? `${commits.length} of ${total}` : total})`}>
      {commits.map((commit) => (
        <option key={commit.id} value={commit.id}>
          {commit.subject || '(no message)'} · {commit.pulled ? commit.author : timeAgo(commit.time)} · {shortId(commit.id)}
        </option>
      ))}
    </optgroup>
  );
}

/**
 * The commits the changes are in, to look at one of them: those made here
 * first, then those that came in from elsewhere. Not there without commits.
 */
export function CommitPicker({ sessionId, worktree, diff, branch, chosen }: { sessionId: string; worktree: string; diff: DiffResult; branch: boolean; chosen: string }) {
  const commits = diff.commits ?? [];
  if (!commits.length && !chosen) return null;
  const pulled = diff.pulled_commits ?? 0;
  const known = commits.find((commit) => commit.id === chosen);
  return (
    <div className="diff-commits">
      <select
        className="dense"
        aria-label="Commit"
        title={known ? `${shortId(known.id)} ${known.subject}` : 'Look at the changes of one commit'}
        value={chosen}
        onChange={(event) => chooseCommit(sessionId, event.target.value, worktree)}
      >
        <option value="">All changes</option>
        {chosen && !known && <option value={chosen}>{shortId(chosen)} · not in these changes any more</option>}
        <Group label={branch ? 'Commits of the branch' : 'Commits of this session'} commits={commits.filter((commit) => !commit.pulled)} total={(diff.total_commits ?? 0) - pulled} />
        <Group label="Pulled in, not part of all changes" commits={commits.filter((commit) => commit.pulled)} total={pulled} />
      </select>
    </div>
  );
}
