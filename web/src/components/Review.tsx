// Reviewing a session's work: comments are written on lines in the Changes
// and Files views, collected (see ../review), and sent to the agent as one
// message that names the file and line of each.

import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { chooseCommit, shortId } from '../comparison';
import { filePath, modKey, navigate, sessionPath } from '../lib';
import { clearReview, reference, removeComment, reviewMessage, saveComment, useReview, type ReviewComment } from '../review';
import { notify } from '../store';
import type { Session } from '../types';
import { Banner, Button, Dialog, Field, Icon, IconButton } from '../ui';
import { chooseWorktree, worktreeFolder } from '../worktrees';

interface CommentBoxProps {
  label: string;
  initial?: string;
  /** What was typed before the box was drawn anew, and where to keep what is typed. */
  draft?: string;
  onDraft?: (text: string) => void;
  onSave: (text: string) => void;
  onCancel: () => void;
  onRemove?: () => void;
}

/** The small editor for one comment, used inline in the diff and over the code in the file view. */
export function CommentBox({ label, initial = '', draft, onDraft, onSave, onCancel, onRemove }: CommentBoxProps) {
  const [text, setText] = useState(draft ?? initial);
  const input = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    const el = input.current;
    if (!el) return;
    // Drawn anew it may be out of sight: the view stays where it is.
    el.focus({ preventScroll: draft !== undefined });
    el.setSelectionRange(el.value.length, el.value.length);
  }, []);
  return (
    <form
      className="comment-box"
      onSubmit={(event) => {
        event.preventDefault();
        onSave(text);
      }}
    >
      <textarea
        ref={input}
        rows={3}
        value={text}
        aria-label={label}
        placeholder="What should change here, and why?"
        onChange={(event) => {
          setText(event.target.value);
          onDraft?.(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
            event.preventDefault();
            onSave(text);
          }
          if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          }
        }}
      />
      <div className="comment-box-bar">
        <span className="muted small">{label}</span>
        <span className="spacer" />
        {onRemove && (
          <Button variant="text" onClick={onRemove}>
            Remove
          </Button>
        )}
        <Button variant="text" onClick={onCancel}>
          Cancel
        </Button>
        <Button variant="tonal" type="submit" disabled={!text.trim()} title={`${modKey}+Enter`}>
          {initial ? 'Save' : 'Comment'}
        </Button>
      </div>
    </form>
  );
}

/** A comment as it sits under its line. */
export function CommentNote({ comment, onEdit }: { comment: ReviewComment; onEdit: () => void }) {
  return (
    <button type="button" className="comment-note" onClick={onEdit} title="Edit this comment">
      <Icon name="comment" size={14} />
      <span>{comment.text}</span>
    </button>
  );
}

function ReviewDialog({ session, onClose }: { session: Session; onClose: () => void }) {
  const comments = useReview(session.id);
  const [summary, setSummary] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [confirming, setConfirming] = useState(false);

  const send = async () => {
    setBusy(true);
    setError('');
    try {
      // One message. While the agent is working it waits for the turn to end.
      await api.post(`/api/sessions/${session.id}/messages`, { text: reviewMessage(comments, summary), mode: 'enqueue' });
      clearReview(session.id);
      onClose();
      navigate(sessionPath(session.id));
      notify('info', 'The review was sent to the agent.');
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  return (
    <Dialog title={comments.length ? `Review · ${comments.length} comment${comments.length === 1 ? '' : 's'}` : 'Review'} onClose={onClose} wide>
      <div className="form">
        {comments.length === 0 ? (
          <p className="muted">
            Comment on a line to start a review: in <strong>Changes</strong>, point at a line and press the <Icon name="plus" size={14} /> next to its number; in <strong>Files</strong>, click a line number. The comments are
            collected here and sent to the agent as one message.
          </p>
        ) : (
          <>
            <ul className="review-list">
              {comments.map((comment) => (
                <li key={comment.id}>
                  <div className="review-item-head">
                    <a
                      className="file-ref"
                      href={`#${comment.side === 'old' || comment.commit ? sessionPath(session.id, 'changes') : filePath(session.id, comment.path, comment.line)}`}
                      onClick={() => {
                        chooseWorktree(session.id, comment.worktree ?? '');
                        if (comment.commit) chooseCommit(session.id, comment.commit, comment.worktree ?? '');
                        onClose();
                      }}
                      title="Go to this line"
                    >
                      {reference(comment)}
                    </a>
                    {comment.worktree && (
                      <span className="chip" title={`In the worktree ${comment.worktree}`}>
                        {worktreeFolder(comment.worktree)}
                      </span>
                    )}
                    {comment.commit && <span className="chip">commit {shortId(comment.commit)}</span>}
                    {comment.side === 'old' && <span className="chip">removed line</span>}
                    <span className="spacer" />
                    <IconButton icon="trash" label={`Remove the comment on ${reference(comment)}`} size={16} onClick={() => removeComment(session.id, comment.id)} />
                  </div>
                  {comment.quote.trim() && <pre className="review-quote-block">{comment.quote}</pre>}
                  <textarea
                    rows={2}
                    value={comment.text}
                    aria-label={`Comment on ${reference(comment)}`}
                    onChange={(event) => saveComment(session.id, { ...comment, text: event.target.value || ' ' })}
                    onBlur={(event) => !event.target.value.trim() && removeComment(session.id, comment.id)}
                  />
                </li>
              ))}
            </ul>
            <Field label="Overall (optional)">
              <textarea rows={2} value={summary} onChange={(event) => setSummary(event.target.value)} placeholder="Anything that applies to the whole change" />
            </Field>
          </>
        )}
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          {comments.length > 0 &&
            (confirming ? (
              <>
                <span className="muted small" style={{ alignSelf: 'center' }}>
                  Throw all comments away?
                </span>
                <Button
                  variant="danger"
                  onClick={() => {
                    clearReview(session.id);
                    onClose();
                  }}
                >
                  Discard
                </Button>
              </>
            ) : (
              <Button variant="text" onClick={() => setConfirming(true)}>
                Discard
              </Button>
            ))}
          <span className="spacer" />
          <Button variant="text" onClick={onClose}>
            {comments.length ? 'Keep reviewing' : 'Close'}
          </Button>
          {comments.length > 0 && (
            <Button variant="filled" icon="send" busy={busy} onClick={send} data-autofocus>
              Send review
            </Button>
          )}
        </div>
      </div>
    </Dialog>
  );
}

/** Opens the review; shows how many comments are waiting to be sent. */
export function ReviewButton({ session, compact }: { session: Session; compact?: boolean }) {
  const count = useReview(session.id).length;
  const [open, setOpen] = useState(false);
  const label = count ? `Review · ${count}` : 'Review';
  return (
    <>
      {compact ? (
        <span className="badged">
          <IconButton icon="comment" label={count ? `Review: ${count} comment${count === 1 ? '' : 's'} to send` : 'Review'} active={count > 0} onClick={() => setOpen(true)} />
          {count > 0 && <span className="badge">{count}</span>}
        </span>
      ) : (
        <Button variant={count ? 'tonal' : 'text'} icon="comment" onClick={() => setOpen(true)} title={count ? 'Look over the comments and send them' : 'How to review'}>
          {label}
        </Button>
      )}
      {open && <ReviewDialog session={session} onClose={() => setOpen(false)} />}
    </>
  );
}
