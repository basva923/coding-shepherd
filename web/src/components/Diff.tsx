// What a session changed: file list plus a unified diff, against one of
// three bases (uncommitted work, since the session started, or the branch
// point from the default branch). Lines can be commented on; the comments
// become a review (see Review.tsx).

import { useCallback, useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../api';
import { filePath } from '../lib';
import { removeComment, saveComment, useReview, type ReviewComment } from '../review';
import type { DiffMode, DiffResult, Session } from '../types';
import { Banner, Empty, Icon, IconButton, Segmented } from '../ui';
import { CommentBox, CommentNote, ReviewButton } from './Review';

interface FileDiff {
  path: string;
  header: string[];
  lines: { kind: 'add' | 'del' | 'ctx' | 'hunk' | 'meta'; text: string; oldNo?: number; newNo?: number }[];
}

/** Split unified diff text into per-file line lists with line numbers. */
export function parsePatch(patch: string): FileDiff[] {
  const files: FileDiff[] = [];
  let current: FileDiff | null = null;
  let oldNo = 0;
  let newNo = 0;
  let inHunk = false;
  for (const line of patch.split('\n')) {
    if (line.startsWith('diff --git ')) {
      const path = line.slice(11).split(' b/').pop() ?? line;
      current = { path, header: [], lines: [] };
      files.push(current);
      inHunk = false;
      continue;
    }
    if (!current) continue;
    if (line.startsWith('@@')) {
      const match = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)/);
      oldNo = match ? Number(match[1]) : 0;
      newNo = match ? Number(match[2]) : 0;
      inHunk = true;
      current.lines.push({ kind: 'hunk', text: line });
    } else if (!inHunk) {
      if (line.startsWith('+++ b/')) current.path = line.slice(6);
      else if (line.startsWith('rename to ')) current.path = line.slice(10);
      if (line && !line.startsWith('---') && !line.startsWith('+++') && !line.startsWith('index ')) current.header.push(line);
    } else if (line.startsWith('+')) {
      current.lines.push({ kind: 'add', text: line.slice(1), newNo: newNo++ });
    } else if (line.startsWith('-')) {
      current.lines.push({ kind: 'del', text: line.slice(1), oldNo: oldNo++ });
    } else if (line.startsWith('\\')) {
      current.lines.push({ kind: 'meta', text: line });
    } else if (line.length > 0 || current.lines.length > 0) {
      current.lines.push({ kind: 'ctx', text: line.slice(1), oldNo: oldNo++, newNo: newNo++ });
    }
  }
  // A trailing empty context line is an artefact of splitting on newlines.
  for (const file of files) {
    const last = file.lines[file.lines.length - 1];
    if (last?.kind === 'ctx' && last.text === '') file.lines.pop();
  }
  return files;
}

const MODES: { id: DiffMode; label: string; hint: string }[] = [
  { id: 'worktree', label: 'Uncommitted', hint: 'Changes in the working copy that are not committed yet' },
  { id: 'session', label: 'This session', hint: 'Everything this session changed, committed or not' },
  { id: 'branch', label: 'Branch', hint: "The branch compared with where it left the repository's default branch" },
];

type DiffLine = FileDiff['lines'][number];

/** Where a diff line lives: its number in the new file, or in the old one when it was removed. */
function place(line: DiffLine): { side: 'new' | 'old'; line: number } | null {
  if (line.kind === 'del' && line.oldNo !== undefined) return { side: 'old', line: line.oldNo };
  if ((line.kind === 'add' || line.kind === 'ctx') && line.newNo !== undefined) return { side: 'new', line: line.newNo };
  return null;
}

function FileBlock({ file, defaultOpen, sessionId, comments }: { file: FileDiff; defaultOpen: boolean; sessionId: string; comments: ReviewComment[] }) {
  const [open, setOpen] = useState(defaultOpen);
  /** The line a comment is being written on (`side:line`), or the id of the comment being edited. */
  const [editing, setEditing] = useState('');
  const added = file.lines.filter((l) => l.kind === 'add').length;
  const removed = file.lines.filter((l) => l.kind === 'del').length;
  return (
    <section className="diff-file" id={`diff-${file.path}`}>
      <div className="diff-file-head">
        <button type="button" onClick={() => setOpen(!open)} aria-expanded={open}>
          <span className={`diff-caret ${open ? 'open' : ''}`}>
            <Icon name="chevron" size={16} />
          </span>
          <code>{file.path}</code>
          {comments.length > 0 && (
            <span className="chip chip-tonal">
              <Icon name="comment" size={12} /> {comments.length}
            </span>
          )}
          <span className="diff-add">+{added}</span>
          <span className="diff-del">−{removed}</span>
        </button>
        <a className="icon-btn" href={`#${filePath(sessionId, file.path)}`} title="Open this file" aria-label={`Open ${file.path}`}>
          <Icon name="external" size={16} />
        </a>
      </div>
      {open && (
        <div className="diff-lines">
          {file.header.filter((h) => /^(new file|deleted file|rename|similarity|Binary)/.test(h)).map((h) => (
            <div key={h} className="diff-line diff-meta">
              <span className="diff-gutter" />
              <span className="diff-text">{h}</span>
            </div>
          ))}
          {file.lines.map((line, index) => {
            const at = place(line);
            const spot = at ? `${at.side}:${at.line}` : '';
            const here = at ? comments.filter((c) => c.side === at.side && c.line === at.line) : [];
            const label = at ? `${file.path}:${at.line}${at.side === 'old' ? ' (removed line)' : ''}` : '';
            return (
              <div key={index} className="diff-row">
                <div className={`diff-line diff-${line.kind} ${here.length ? 'diff-commented' : ''}`}>
                  <span className="diff-gutter">
                    {at && (
                      <button type="button" className="diff-comment" aria-label={`Comment on ${label}`} title="Comment on this line" onClick={() => setEditing(spot)}>
                        <Icon name="plus" size={12} />
                      </button>
                    )}
                    <span className="diff-no">{line.oldNo ?? ''}</span>
                    <span className="diff-no">{line.newNo ?? ''}</span>
                  </span>
                  <span className="diff-text">
                    {line.kind === 'hunk' || line.kind === 'meta' ? '' : line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '}
                    {line.text}
                  </span>
                </div>
                {at && (here.length > 0 || editing === spot) && (
                  <div className="diff-notes">
                    {here.map((comment) =>
                      editing === comment.id ? (
                        <CommentBox
                          key={comment.id}
                          label={label}
                          initial={comment.text}
                          onSave={(text) => {
                            saveComment(sessionId, { ...comment, text });
                            setEditing('');
                          }}
                          onCancel={() => setEditing('')}
                          onRemove={() => {
                            removeComment(sessionId, comment.id);
                            setEditing('');
                          }}
                        />
                      ) : (
                        <CommentNote key={comment.id} comment={comment} onEdit={() => setEditing(comment.id)} />
                      ),
                    )}
                    {editing === spot && (
                      <CommentBox
                        label={label}
                        onSave={(text) => {
                          saveComment(sessionId, { path: file.path, line: at.line, side: at.side, quote: line.text, text });
                          setEditing('');
                        }}
                        onCancel={() => setEditing('')}
                      />
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function DiffView({ session }: { session: Session }) {
  const [mode, setMode] = useState<DiffMode>('session');
  const [diff, setDiff] = useState<DiffResult | null>(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError('');
    try {
      setDiff(await api.get<DiffResult>(`/api/sessions/${session.id}/diff?mode=${mode}`));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setLoading(false);
    }
  }, [session.id, mode]);

  // Reload when the mode changes and whenever the agent finishes a turn.
  useEffect(() => {
    void load();
  }, [load, session.state === 'idle']);

  const files = useMemo(() => (diff ? parsePatch(diff.patch) : []), [diff]);
  const comments = useReview(session.id);
  const totals = diff?.files.reduce((sum, f) => ({ added: sum.added + f.added, removed: sum.removed + f.removed }), { added: 0, removed: 0 });

  return (
    <div className="diff">
      <div className="toolbar">
        <Segmented label="Compare with" options={MODES} value={mode} onChange={setMode} />
        {diff?.is_git && (
          <span className="muted small toolbar-info" title={`${diff.branch} @ ${diff.head}, compared with ${diff.base}`}>
            {diff.branch} @ {diff.head} · compared with {diff.base}
          </span>
        )}
        <span className="spacer" />
        {totals && diff && diff.files.length > 0 && (
          <span className="small">
            {diff.files.length} file{diff.files.length === 1 ? '' : 's'} <span className="diff-add">+{totals.added}</span> <span className="diff-del">−{totals.removed}</span>
          </span>
        )}
        <ReviewButton session={session} />
        <IconButton icon="refresh" label="Refresh" onClick={load} busy={loading} />
      </div>
      {error && <Banner kind="error">{error}</Banner>}
      {diff && !diff.is_git && (
        <Empty icon="git" title="Not a git repository">
          Changes are shown when the session's folder is inside a git repository.
        </Empty>
      )}
      {diff?.is_git && diff.files.length === 0 && !error && (
        <Empty icon="check" title="No changes">
          Nothing differs from {diff.base}.
        </Empty>
      )}
      {diff && diff.files.length > 0 && (
        <div className="diff-body">
          <aside className="diff-files">
            {diff.files.map((file) => (
              <a key={file.path} href={`#diff-${file.path}`} onClick={(event) => { event.preventDefault(); document.getElementById(`diff-${file.path}`)?.scrollIntoView({ block: 'start' }); }}>
                <span className={`diff-status diff-status-${file.status}`}>{file.status}</span>
                <span className="diff-path">{file.path}</span>
                <span className="diff-add">+{file.added}</span>
                <span className="diff-del">−{file.removed}</span>
              </a>
            ))}
          </aside>
          <div className="diff-content">
            {diff.truncated && <Banner kind="warn">The diff is large and was cut off; the file list is complete.</Banner>}
            {files.map((file) => (
              <FileBlock key={file.path} file={file} defaultOpen={file.lines.length < 400} sessionId={session.id} comments={comments.filter((c) => c.path === file.path)} />
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
