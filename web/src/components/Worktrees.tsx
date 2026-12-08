// Choosing the worktree whose files and changes are shown (see ../worktrees).

import type { Worktree } from '../types';
import { chooseWorktree, worktreeName } from '../worktrees';

/**
 * The worktrees of the session's repository, to pick one from. Not there
 * when the repository has only one: then there is nothing to choose.
 */
export function WorktreePicker({ sessionId, list, chosen }: { sessionId: string; list: Worktree[]; chosen: string }) {
  if (list.length < 2) return null;
  const shown = list.find((tree) => (chosen ? tree.path === chosen : tree.current));
  return (
    <select
      className="dense worktree-picker"
      aria-label="Worktree"
      title={shown ? `Worktree: ${shown.path}` : 'Worktree'}
      value={chosen}
      onChange={(event) => chooseWorktree(sessionId, event.target.value)}
    >
      {list.map((tree) => (
        <option key={tree.path} value={tree.current ? '' : tree.path} title={tree.path}>
          {worktreeName(tree)}
          {tree.current ? ' · this session' : ''}
        </option>
      ))}
    </select>
  );
}
