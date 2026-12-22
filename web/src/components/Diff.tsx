// What a session changed: file list plus a unified diff, against one of
// three bases (uncommitted work, since the session started, or the branch
// point from the default branch), or of one commit (see ../comparison). Another worktree of the session's
// repository can be looked at instead (see ../worktrees). Lines can be commented on; the comments
// become a review (see Review.tsx).
//
// The list of files comes first; the changes in a file are fetched when it
// comes near the screen, and only the lines near the screen are drawn (see
// ../diff for where everything is).

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { api, errorMessage } from '../api';
import { chooseMode, useComparison } from '../comparison';
import { blockAt, blockInView, carryOver, folderPaths, folderTree, foldedAtFirst, inTreeOrder, layOut, place, PatchLoader, rowAt, rowHeight, rowTop, type Block, type Layout, type Line, type Side } from '../diff';
import { filePath, pictureType, setPrefs, timeAgo, usePrefs } from '../lib';
import { commentsIn, removeComment, saveComment, useReview, type ReviewComment } from '../review';
import type { DiffFile, DiffMode, DiffResult, Session } from '../types';
import { Banner, Button, Empty, Icon, IconButton, Segmented } from '../ui';
import { useWorktrees, worktreeQuery } from '../worktrees';
import { breaks } from '../wrap';
import { CommitPicker } from './Commits';
import { DiffIndex } from './DiffIndex';
import { Picture } from './Picture';
import { CommentBox, CommentNote, ReviewButton } from './Review';
import { WorktreePicker } from './Worktrees';

const MODES: { id: DiffMode; label: string; hint: string }[] = [
  { id: 'worktree', label: 'Uncommitted', hint: 'Changes in the working copy that are not committed yet' },
  { id: 'session', label: 'This session', hint: 'Everything this session changed, committed or not, without what it pulled in' },
  { id: 'branch', label: 'Branch', hint: "The branch compared with where it left the repository's default branch" },
];

/** Up to this many lines everything is drawn: then the browser's own search finds it too. */
const DRAW_ALL = 1500;
/** Pixels drawn above and below the screen, and those fetched ahead. */
const OVERSCAN = 1000;
const AHEAD = 3000;
/** The drawn part only moves in steps of this, not with every pixel scrolled. */
const STEP = 250;
/** A note before it was measured. */
const NOTE = 48;

/** The line numbers, which lines have room for besides their text: of one column, and of each of two. */
const GUTTER = 104;
const GUTTER_SPLIT = 62;
/** Narrower than this there is no room for two columns. */
const SPLIT_MIN = 480;
/** Lines are not wrapped narrower than this: then they are scrolled sideways after all. */
const MIN_COLUMNS = 8;

/** The least width of a column of lines: its longest line fits. */
const lineRoom = (split: boolean) => (split ? GUTTER_SPLIT : GUTTER) + 12;

interface DiffRowProps {
  path: string;
  /** Absent where this side has no line. */
  line?: Line;
  side?: Side;
  top: number;
  height: number;
  /** Wrapped at this many character cells; 0 when it is not. */
  columns: number;
  commented: boolean;
  onComment: (path: string, spot: string) => void;
}

/** A line in the rows it is wrapped in. The breaks are the stylesheet's, so they are not in what is copied. */
function wrapped(text: string, columns: number): ReactNode {
  const starts = columns ? breaks(text, columns) : [];
  if (!starts.length) return text;
  return [0, ...starts].map((start, n) => (
    <span key={start} className={n < starts.length ? 'diff-row' : undefined}>
      {text.slice(start, starts[n])}
    </span>
  ));
}

const DiffRow = memo(function DiffRow({ path, line, side, top, height, columns, commented, onComment }: DiffRowProps) {
  if (!line) return <div className="diff-line diff-none" style={{ top, height }} />;
  const at = place(line);
  // Unchanged lines are on both sides; they are commented on where they are now.
  const here = at && (!side || at.side === side) ? at : null;
  const spanning = line.kind === 'hunk' || (line.kind === 'meta' && !line.text.startsWith('\\'));
  return (
    <div className={`diff-line diff-${line.kind} ${commented ? 'diff-commented' : ''}`} style={{ top, height }}>
      <span className="diff-gutter">
        {here && (
          <button type="button" className="diff-comment" aria-label={`Comment on ${placeLabel(path, here)}`} title="Comment on this line" onClick={() => onComment(path, `${here.side}:${here.line}`)}>
            <Icon name="plus" size={12} />
          </button>
        )}
        {side !== 'new' && <span className="diff-no">{line.oldNo ?? ''}</span>}
        {side !== 'old' && <span className="diff-no">{line.newNo ?? ''}</span>}
      </span>
      <span className="diff-text">
        {line.kind === 'hunk' || line.kind === 'meta' ? '' : line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '}
        {spanning && side === 'new' ? '' : wrapped(line.text, columns)}
      </span>
    </div>
  );
});

function placeLabel(path: string, at: { side: Side; line: number }): string {
  return `${path}:${at.line}${at.side === 'old' ? ' (removed line)' : ''}`;
}

interface NotesProps {
  sessionId: string;
  worktree: string;
  commit: string;
  path: string;
  line: Line;
  top: number;
  comments: ReviewComment[];
  editing: string;
  /** What was typed so far, in a box that is drawn anew. */
  draft?: string;
  onDraft: (text: string) => void;
  onEdit: (id: string) => void;
  onHeight: (height: number) => void;
}

/** The comments on a line, or the box one is written in. Reports how high it is. */
function Notes({ sessionId, worktree, commit, path, line, top, comments, editing, draft, onDraft, onEdit, onHeight }: NotesProps) {
  const box = useRef<HTMLDivElement>(null);
  const report = useRef(onHeight);
  report.current = onHeight;
  useLayoutEffect(() => {
    const el = box.current!;
    const measure = () => report.current(el.offsetHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const at = place(line)!;
  const label = placeLabel(path, at);
  const done = () => onEdit('');
  return (
    <div className="diff-notes-row" style={{ top }}>
      <div className="diff-notes" ref={box}>
        {comments.map((comment) =>
          editing === comment.id ? (
            <CommentBox
              key={comment.id}
              label={label}
              initial={comment.text}
              draft={draft}
              onDraft={onDraft}
              onSave={(text) => {
                saveComment(sessionId, { ...comment, text });
                done();
              }}
              onCancel={done}
              onRemove={() => {
                removeComment(sessionId, comment.id);
                done();
              }}
            />
          ) : (
            <CommentNote key={comment.id} comment={comment} onEdit={() => onEdit(comment.id)} />
          ),
        )}
        {editing === `${at.side}:${at.line}` && (
          <CommentBox
            label={label}
            draft={draft}
            onDraft={onDraft}
            onSave={(text) => {
              saveComment(sessionId, { worktree: worktree || undefined, commit: commit || undefined, path, line: at.line, side: at.side, quote: line.text, text });
              done();
            }}
            onCancel={done}
          />
        )}
      </div>
    </div>
  );
}

interface FileBlockProps {
  block: Block;
  sessionId: string;
  /** The worktree the files are in, when it is not the session's own. */
  worktree: string;
  /** The commit whose changes these are; empty for those in the working copy. */
  commit: string;
  /** The commit the diff compares with; empty when there is none. */
  base: string;
  /** The part of the column that is drawn. */
  from: number;
  to: number;
  /** Side by side. */
  split: boolean;
  /** Lines are wrapped at this many character cells; 0 when they are not. */
  columns: number;
  comments: ReviewComment[];
  editing: string;
  /** What was typed in comments that are not saved yet. */
  drafts: Map<string, string>;
  onFold: (path: string) => void;
  onEdit: (path: string, what: string) => void;
  onHeight: (path: string, spot: string, height: number) => void;
  onRetry: (path: string) => void;
}

/** The lines of a file that are on screen: all of them in one column, or those of one side. */
function Lines({ block, sessionId, worktree, commit, side, first, last, columns, comments, editing, drafts, onEdit, onHeight, onRetry }: Omit<FileBlockProps, 'from' | 'to' | 'split' | 'onFold' | 'base'> & { side?: Side; first: number; last: number }) {
  const { file, notes } = block;
  const { error } = block.state;
  const patch = block.state.patch!;
  const rows = patch.rows(side !== undefined);
  const noted = new Set(notes.map((note) => note.line));
  const drawn = [];
  for (let row = first; row < last; row++) {
    const index = patch.lineAt(row, side);
    const line = patch.lines[index];
    const mine = line && (!side || place(line)?.side === side);
    drawn.push(<DiffRow key={row} path={file.path} line={line} side={side} top={rowTop(block, row)} height={rowHeight(block, row)} columns={columns} commented={!!mine && noted.has(index)} onComment={onEdit} />);
  }
  return (
    <div className="diff-sizer" style={{ height: rowTop(block, block.rows), minWidth: `calc(${lineRoom(side !== undefined)}px + ${(columns || patch.widest) + 1}ch)` }}>
      {drawn}
      {last === rows && rows < block.rows && side !== 'new' && (
        <div className="diff-more" style={{ top: rowTop(block, rows) }}>
          {error ? (
            <>
              {error}{' '}
              <Button variant="text" onClick={() => onRetry(file.path)}>
                Try again
              </Button>
            </>
          ) : (
            'Loading…'
          )}
        </div>
      )}
      {notes.map((note) => {
        const line = patch.lines[note.line]!;
        const at = place(line)!;
        if (side && at.side !== side) return null;
        const here = comments.filter((c) => c.side === at.side && c.line === at.line);
        const written = editing === note.spot || here.some((c) => c.id === editing);
        // A comment being written stays, also when it is scrolled away from.
        if (!written && (note.row < first || note.row >= last)) return null;
        return (
          <Notes
            key={note.spot}
            sessionId={sessionId}
            worktree={worktree}
            commit={commit}
            path={file.path}
            line={line}
            top={rowTop(block, note.row) + rowHeight(block, note.row)}
            comments={here}
            editing={editing}
            draft={written ? drafts.get(`${file.path}\n${editing}`) : undefined}
            onDraft={(text) => drafts.set(`${file.path}\n${editing}`, text)}
            onEdit={(what) => onEdit(file.path, what)}
            onHeight={(height) => onHeight(file.path, note.spot, height)}
          />
        );
      })}
    </div>
  );
}

/** Two columns that are scrolled sideways together. */
function Sides({ height, old, now }: { height: number; old: ReactNode; now: ReactNode }) {
  const left = useRef<HTMLDivElement>(null);
  const right = useRef<HTMLDivElement>(null);
  const follow = (from: HTMLDivElement | null, to: HTMLDivElement | null) => {
    if (from && to && to.scrollLeft !== from.scrollLeft) to.scrollLeft = from.scrollLeft;
  };
  return (
    <div className="diff-sides" style={{ height }}>
      <div className="diff-lines diff-old" ref={left} onScroll={() => follow(left.current, right.current)}>
        {old}
      </div>
      <div className="diff-lines diff-new" ref={right} onScroll={() => follow(right.current, left.current)}>
        {now}
      </div>
    </div>
  );
}

/**
 * A picture that changed: as it was in the commit compared with, and as it
 * is in the working copy (or the commit looked at). Both are fetched as the files they are, when they
 * come on screen.
 */
function PictureChange({ sessionId, worktree, commit, base, file, height }: { sessionId: string; worktree: string; commit: string; base: string; file: DiffFile; height: number }) {
  const side = (old: boolean) => {
    const path = old ? (file.old_path ?? file.path) : file.path;
    const type = pictureType(path) ?? pictureType(file.path)!;
    // The old side never changes; the new one is another picture whenever the file is.
    const which = old ? `side=old&base=${base}` : `side=new&v=${encodeURIComponent(file.version)}${commit && `&commit=${commit}`}`;
    return <Picture src={`/api/sessions/${sessionId}/diff/blob?${which}&path=${encodeURIComponent(path)}${worktreeQuery(worktree, '&')}`} type={type} alt={old ? `${path} before` : path} className="picture-fit" info />;
  };
  // Without a commit to compare with, everything is new.
  const added = file.status === 'A' || !base;
  const removed = file.status === 'D';
  return (
    <div className="diff-pictures" style={{ height }}>
      {!added && (
        <figure className="diff-picture diff-picture-old">
          <figcaption>{removed ? 'Deleted' : 'Before'}</figcaption>
          {side(true)}
        </figure>
      )}
      {!removed && (
        <figure className="diff-picture diff-picture-new">
          <figcaption>{added ? 'Added' : 'After'}</figcaption>
          {side(false)}
        </figure>
      )}
    </div>
  );
}

function FileBlock({ from, to, split, onFold, base, ...shared }: FileBlockProps) {
  const { block, sessionId, worktree, commit, comments, onRetry } = shared;
  const { file, state, open } = block;
  const rows = state.patch?.rows(split) ?? 0;
  const bodyTop = block.top + (block.height - block.body);
  const first = rowAt(block, from - bodyTop);
  const last = Math.min(rows, rowAt(block, to - bodyTop) + 1);
  const failed = !block.picture && !!state.error && (state.stale || !rows);
  const message = block.full ? (
    'So many lines are open that there is no room for these. Fold files above to see them.'
  ) : failed ? (
    <>
      {state.error}{' '}
      <Button variant="text" onClick={() => onRetry(file.path)}>
        Try again
      </Button>
    </>
  ) : rows || block.picture ? null : state.stale ? (
    'Loading…'
  ) : (
    'There is nothing to show for this file.'
  );
  return (
    <section className="diff-file" id={`diff-${file.path}`} style={{ top: block.top, height: block.height }}>
      <div className="diff-file-head">
        <button type="button" onClick={() => onFold(file.path)} aria-expanded={open}>
          <span className={`diff-caret ${open ? 'open' : ''}`}>
            <Icon name="chevron" size={16} />
          </span>
          <code>{file.path}</code>
          {comments.length > 0 && (
            <span className="chip chip-tonal">
              <Icon name="comment" size={12} /> {comments.length}
            </span>
          )}
          {!file.uncounted && (
            <>
              <span className="diff-add">+{file.added}</span>
              <span className="diff-del">−{file.removed}</span>
            </>
          )}
        </button>
        <a className="icon-btn" href={`#${filePath(sessionId, file.path)}`} title="Open this file" aria-label={`Open ${file.path}`}>
          <Icon name="external" size={16} />
        </a>
      </div>
      {!open ? null : message ? (
        <div className="diff-lines" style={{ height: block.body }}>
          <div className="diff-note">{message}</div>
        </div>
      ) : block.picture ? (
        <PictureChange sessionId={sessionId} worktree={worktree} commit={commit} base={base} file={file} height={block.body} />
      ) : split ? (
        <Sides height={block.body} old={<Lines {...shared} side="old" first={first} last={last} />} now={<Lines {...shared} side="new" first={first} last={last} />} />
      ) : (
        <div className="diff-lines" style={{ height: block.body }}>
          <Lines {...shared} first={first} last={last} />
        </div>
      )}
    </section>
  );
}

const NOBODY: ReviewComment[] = [];

interface BodyProps {
  session: Session;
  worktree: string;
  /** The commit whose changes these are; empty for those in the working copy. */
  commit: string;
  /** The commit the diff compares with. */
  base: string;
  files: DiffFile[];
  loader: PatchLoader;
  /** Counts up whenever the loader has something new. */
  loaded: number;
  tree: ReturnType<typeof folderTree> | null;
  collapsed: ReadonlySet<string>;
  onToggle: (folder: string) => void;
  /** Side by side is asked for; it is done when there is room. */
  sideBySide: boolean;
  wrap: boolean;
  onRoom: (enough: boolean) => void;
}

function DiffBody({ session, worktree, commit, base, files, loader, loaded, tree, collapsed, onToggle, sideBySide, wrap, onRoom }: BodyProps) {
  const content = useRef<HTMLDivElement>(null);
  const probe = useRef<HTMLDivElement>(null);
  const review = useReview(session.id);
  const comments = useMemo(() => commentsIn(review, worktree, commit), [review, worktree, commit]);
  /** Files folded or opened by hand; the others are as they started. */
  const [folds, setFolds] = useState<ReadonlyMap<string, boolean>>(new Map());
  /** Per file, the line a comment is being written on (`side:line`), or the id of the comment being edited. */
  const [editing, setEditing] = useState<ReadonlyMap<string, string>>(new Map());
  const heights = useRef(new Map<string, number>());
  const drafts = useRef(new Map<string, string>());
  const [measured, remeasure] = useReducer((n: number) => n + 1, 0);
  /** The part on screen, in steps; and the file being read. */
  const [view, setView] = useState({ top: 0, height: 800, width: 0, current: 0 });
  /** Measures of the page that rows depend on. */
  const [metrics, setMetrics] = useState({ cell: 8, bar: 0 });

  const roomy = view.width === 0 || view.width >= SPLIT_MIN;
  const split = sideBySide && roomy;
  useEffect(() => onRoom(roomy), [roomy, onRoom]);
  /** The width a column of lines has on screen. */
  const column = split ? Math.floor((view.width - 35) / 2) : view.width - 34;
  /** The character cells a line has there, after its sign. */
  const columns = wrap && view.width ? Math.max(MIN_COLUMNS, Math.floor((column - lineRoom(split)) / metrics.cell) - 1) : 0;

  const initial = useMemo(() => foldedAtFirst(files), [files]);
  const byFile = useMemo(() => {
    const map = new Map<string, ReviewComment[]>();
    for (const comment of comments) map.set(comment.path, [...(map.get(comment.path) ?? []), comment]);
    return map;
  }, [comments]);

  const layout = useMemo(() => {
    const notes = (path: string) => {
      const open = editing.get(path);
      const spots = new Set((byFile.get(path) ?? []).map((c) => `${c.side}:${c.line}`));
      if (open?.includes(':')) spots.add(open);
      return spots.size ? [...spots].map((spot) => ({ spot, height: heights.current.get(`${path}\n${spot}`) ?? NOTE })) : undefined;
    };
    const bar = (widest: number) => (lineRoom(split) + ((columns || widest) + 1) * metrics.cell > column ? metrics.bar : 0);
    return layOut({ files, loader, split, columns, folded: (path) => folds.get(path) ?? initial.has(path), notes, bar });
  }, [files, loader, loaded, folds, initial, byFile, editing, measured, metrics, split, column, columns]);

  // What is at the top edge stays there when what is above it changes size.
  const anchor = useRef<{ path: string; offset: number } | null>(null);
  /** The scroll position this code knows of: any other one is the reader's doing. */
  const settled = useRef(0);
  /** The file picked from the list: it stays the current one until scrolled away from. */
  const picked = useRef('');
  const shown = useRef<Layout>(layout);

  /** Take note of where the reader scrolled to, if they did. */
  const follow = useCallback(() => {
    const el = content.current;
    if (!el || el.scrollTop === settled.current) return;
    settled.current = el.scrollTop;
    picked.current = '';
    const block = shown.current.blocks[blockAt(shown.current, el.scrollTop)];
    anchor.current = block && el.scrollTop > 0 ? { path: block.file.path, offset: el.scrollTop - block.top } : null;
  }, []);

  const look = useCallback(() => {
    const el = content.current;
    if (!el) return;
    follow();
    const { blocks } = shown.current;
    const pick = picked.current ? blocks.findIndex((block) => block.file.path === picked.current) : -1;
    const current = pick >= 0 ? pick : blockInView(shown.current, el.scrollTop, el.clientHeight);
    const top = Math.floor(el.scrollTop / STEP) * STEP;
    setView((now) =>
      now.top === top && now.height === el.clientHeight && now.width === el.clientWidth && now.current === current ? now : { top, height: el.clientHeight, width: el.clientWidth, current },
    );
  }, [follow]);

  const settle = useCallback(() => {
    const el = content.current;
    if (!el) return;
    const at = anchor.current;
    const block = at && shown.current.blocks.find((b) => b.file.path === at.path);
    if (at && block) {
      // Within a block that became shorter, no further than its end.
      const target = block.top + Math.min(at.offset, block.height);
      if (Math.abs(el.scrollTop - target) >= 1) el.scrollTop = target;
    }
    settled.current = el.scrollTop;
  }, []);

  useLayoutEffect(() => {
    if (shown.current !== layout) {
      // A column that became shorter moves the view by itself: that is not the reader's doing.
      const end = content.current ? content.current.scrollHeight - content.current.clientHeight : 0;
      if (settled.current <= end) follow();
      const at = anchor.current;
      if (at && (shown.current.split !== layout.split || shown.current.columns !== layout.columns)) {
        // Other rows: stay at the same line.
        const [before, now] = [shown.current, layout].map((l) => l.blocks.find((block) => block.file.path === at.path));
        if (before && now) anchor.current = { path: at.path, offset: carryOver(at.offset, before, now, shown.current, layout) };
      }
      shown.current = layout;
      settle();
    }
    look();
  }, [layout, follow, settle, look]);

  useLayoutEffect(() => {
    const el = content.current;
    const gauge = probe.current;
    if (!el || !gauge) return;
    const measure = () => {
      const cell = gauge.firstElementChild!.getBoundingClientRect().width / 100;
      const bar = gauge.offsetHeight - gauge.clientHeight;
      setMetrics((now) => (now.cell === cell && now.bar === bar ? now : { cell, bar }));
      look();
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [look]);

  const pick = useCallback(
    (index: number) => {
      const block = shown.current.blocks[index];
      if (!block) return;
      picked.current = block.file.path;
      anchor.current = { path: block.file.path, offset: 0 };
      settle();
      look();
    },
    [settle, look],
  );
  const fold = useCallback((path: string) => setFolds((now) => new Map(now).set(path, !(now.get(path) ?? initial.has(path)))), [initial]);
  const edit = useCallback((path: string, what: string) => {
    for (const key of drafts.current.keys()) if (key.startsWith(`${path}\n`)) drafts.current.delete(key);
    setEditing((now) => new Map(now).set(path, what));
  }, []);
  const setHeight = useCallback((path: string, spot: string, height: number) => {
    const key = `${path}\n${spot}`;
    if (!height || heights.current.get(key) === height) return;
    heights.current.set(key, height);
    remeasure();
  }, []);
  const retry = useCallback((path: string) => loader.retry(path), [loader]);

  const all = layout.rows <= DRAW_ALL && layout.blocks.length <= DRAW_ALL / 5;
  const from = all ? 0 : view.top - OVERSCAN;
  const to = all ? layout.height : view.top + view.height + STEP + OVERSCAN;
  const drawn: Block[] = [];
  for (let i = blockAt(layout, from); i < layout.blocks.length && layout.blocks[i]!.top < to; i++) drawn.push(layout.blocks[i]!);
  // A comment being written stays, also when it is scrolled away from.
  for (const [path, what] of editing) {
    const block = what && !drawn.some((b) => b.file.path === path) ? layout.blocks.find((b) => b.file.path === path) : undefined;
    if (block) drawn.push(block);
  }

  // What is on screen first, then what comes next, then what was just passed.
  useEffect(() => {
    const wanted: { path: string; more: boolean }[] = [];
    const above: typeof wanted = [];
    const start = all ? 0 : Math.max(0, view.top - AHEAD / 2);
    const end = all ? layout.height : view.top + view.height + AHEAD;
    for (let i = blockAt(layout, start); i < layout.blocks.length && layout.blocks[i]!.top < end; i++) {
      const block = layout.blocks[i]!;
      // A picture has no patch to fetch.
      if (!block.open || block.full || block.picture) continue;
      const rows = Math.min(block.rows, rowAt(block, end - block.top) + 1);
      (block.top + block.height < view.top ? above : wanted).push({ path: block.file.path, more: rows > (block.state.patch?.rows(split) ?? 0) });
    }
    loader.want([...wanted, ...above.reverse()]);
  }, [layout, loader, loaded, all, split, view.top, view.height]);

  return (
    <>
      <DiffIndex files={files} tree={tree} collapsed={collapsed} onToggle={onToggle} current={view.current} onPick={pick} />
      <div className={`diff-content ${columns ? 'diff-wrap' : ''}`} ref={content} onScroll={look} style={{ '--diff-column': `${column}px` } as CSSProperties}>
        <div className="diff-probe diff-lines" ref={probe} aria-hidden="true">
          <span>{'0'.repeat(100)}</span>
        </div>
        <div className="diff-column" style={{ height: layout.height }}>
          {drawn.map((block) => (
            <FileBlock
              key={block.file.path}
              block={block}
              sessionId={session.id}
              worktree={worktree}
              commit={commit}
              base={base}
              from={from}
              to={to}
              split={split}
              columns={columns}
              comments={byFile.get(block.file.path) ?? NOBODY}
              editing={editing.get(block.file.path) ?? ''}
              drafts={drafts.current}
              onFold={fold}
              onEdit={edit}
              onHeight={setHeight}
              onRetry={retry}
            />
          ))}
        </div>
      </div>
    </>
  );
}

export function DiffView({ session }: { session: Session }) {
  const prefs = usePrefs();
  const comparison = useComparison(session.id);
  const { mode } = comparison;
  const [shown, setShown] = useState<{ diff: DiffResult; files: DiffFile[]; loader: PatchLoader; of: string } | null>(null);
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set());
  const [roomy, setRoomy] = useState(true);
  const [loaded, notice] = useReducer((n: number) => n + 1, 0);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  /** The latest request: an answer to an earlier one is of no use any more. */
  const request = useRef(0);
  const kept = useRef<{ of: string; loader: PatchLoader } | null>(null);
  const idle = session.state === 'idle';
  // Listed anew when the agent finished a turn: it may have made a worktree.
  const { list, chosen: worktree } = useWorktrees(session.id, idle);
  // The session did not start in another worktree: there is no "since it started" there.
  const modes = worktree ? MODES.filter((m) => m.id !== 'session') : MODES;
  const compared = worktree && mode === 'session' ? 'branch' : mode;
  const commit = comparison.worktree === worktree ? comparison.commit : '';

  const load = useCallback(async () => {
    const mine = ++request.current;
    setLoading(true);
    setError('');
    try {
      const diff = await api.get<DiffResult>(`/api/sessions/${session.id}/diff?mode=${compared}${commit && `&commit=${commit}`}${worktreeQuery(worktree, '&')}`);
      if (mine !== request.current) return;
      const files = inTreeOrder(diff.files);
      const of = `${session.id} ${compared} ${commit} ${worktree}`;
      setError(diff.error ?? '');
      // The same comparison again keeps the patches it has.
      const loader = kept.current?.of === of ? kept.current.loader : new PatchLoader(session.id, notice, worktree, commit);
      loader.update(diff.base_id ?? '', files);
      kept.current = { of, loader };
      setShown({ diff, files, loader, of });
    } catch (e) {
      if (mine === request.current) setError(errorMessage(e));
    } finally {
      if (mine === request.current) setLoading(false);
    }
  }, [session.id, compared, commit, worktree]);

  // Reload when the mode, the commit or the worktree changes and whenever the agent finishes a turn.
  useEffect(() => {
    void load();
  }, [load, idle]);
  const loader = shown?.loader;
  useEffect(() => {
    loader?.open();
    return () => loader?.close();
  }, [loader]);

  const diff = shown?.diff;
  /** The commit that is shown, which may not be the one just picked. */
  const one = diff?.commit ? diff.commits?.find((c) => c.id === diff.commit) : undefined;
  const pulled = diff?.pulled_commits ?? 0;
  const pulledText = `${pulled} commit${pulled === 1 ? '' : 's'} pulled in`;
  const about = !diff?.is_git
    ? ''
    : one
      ? `${one.author}, ${timeAgo(one.time)}${one.merge ? ' · what the merge itself changed' : ''}`
      : `${diff.branch} @ ${diff.head} · compared with ${diff.base}${pulled && !diff.commit ? ` · without ${pulledText}` : ''}`;
  const files = shown?.files;
  const tree = useMemo(() => (files && prefs.diffTree ? folderTree(files) : null), [files, prefs.diffTree]);
  const toggle = useCallback((folder: string) => {
    setCollapsed((now) => {
      const next = new Set(now);
      if (!next.delete(folder)) next.add(folder);
      return next;
    });
  }, []);

  return (
    <div className="diff">
      <div className="toolbar">
        {files && files.length > 0 && (
          <span className="diff-index-tools">
            <IconButton icon="tree" label="Show the files as a tree" size={18} active={prefs.diffTree} onClick={() => setPrefs({ diffTree: !prefs.diffTree })} />
            {tree && tree.folders.length > 0 && (
              <IconButton
                icon={collapsed.size ? 'unfold' : 'fold'}
                label={collapsed.size ? 'Expand all folders' : 'Collapse all folders'}
                size={18}
                onClick={() => setCollapsed(new Set(collapsed.size ? [] : folderPaths(tree)))}
              />
            )}
          </span>
        )}
        <WorktreePicker sessionId={session.id} list={list} chosen={worktree} />
        <Segmented label="Compare with" options={modes} value={compared} onChange={(next) => chooseMode(session.id, next)} />
        {about && (
          <span className="muted small toolbar-info" title={about}>
            {about}
          </span>
        )}
        <span className="spacer" />
        {diff && diff.total_files > 0 && (
          <span className="small">
            {diff.total_files} file{diff.total_files === 1 ? '' : 's'} <span className="diff-add">+{diff.added}</span> <span className="diff-del">−{diff.removed}</span>
          </span>
        )}
        {files && files.length > 0 && (
          <IconButton
            icon="columns"
            label={roomy ? 'Show old and new side by side' : 'There is no room to show old and new side by side'}
            size={18}
            active={prefs.diffSplit && roomy}
            disabled={!roomy}
            onClick={() => setPrefs({ diffSplit: !prefs.diffSplit })}
          />
        )}
        {files && files.length > 0 && <IconButton icon="wrap" label="Wrap long lines" size={18} active={prefs.wrapLines} onClick={() => setPrefs({ wrapLines: !prefs.wrapLines })} />}
        <ReviewButton session={session} />
        <IconButton icon="refresh" label="Refresh" onClick={load} busy={loading} />
      </div>
      {error && <Banner kind="error">{error}</Banner>}
      {diff && diff.total_files > diff.files.length && (
        <Banner kind="warn">
          {diff.total_files} files changed; the first {diff.files.length} are shown.
        </Banner>
      )}
      {diff && !diff.is_git && (
        <Empty icon="git" title="Not a git repository">
          Changes are shown when the session's folder is inside a git repository.
        </Empty>
      )}
      {shown && diff?.is_git && (
        <div className="diff-body">
          {/* Not a part of what is drawn anew for each commit: the keyboard steps through them. */}
          {compared !== 'worktree' && <CommitPicker sessionId={session.id} worktree={worktree} diff={diff} branch={compared === 'branch'} chosen={commit} />}
          {shown.files.length > 0 ? (
            <DiffBody key={shown.of} session={session} worktree={worktree} commit={diff.commit ?? ''} base={diff.base_id ?? ''} files={shown.files} loader={shown.loader} loaded={loaded} tree={tree} collapsed={collapsed} onToggle={toggle} sideBySide={prefs.diffSplit} wrap={prefs.wrapLines} onRoom={setRoomy} />
          ) : (
            !error && (
              <Empty icon="check" title="No changes">
                {!diff.commit
                  ? `Nothing differs from ${diff.base}.${pulled ? ` ${pulledText}: pick one from the list to see what it changed.` : ''}`
                  : one?.merge
                    ? 'This merge changed nothing itself. What it brought in is in the commits it merged.'
                    : 'This commit changed no files.'}
              </Empty>
            )
          )}
        </div>
      )}
    </div>
  );
}
