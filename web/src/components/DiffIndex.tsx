// The list of changed files beside the diff, flat or as a tree of folders,
// with the file being read marked. Only the rows on screen are drawn.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { treeRows, type folderTree, type IndexRow } from '../diff';
import type { DiffFile } from '../types';
import { Icon } from '../ui';

/** Height of a row; the stylesheet uses the same. */
const ROW = 26;
const PADDING = 8;
/** Up to this many rows are all drawn: then the browser's own search finds them too. */
const DRAW_ALL = 300;
const OVERSCAN = 20;

function Counts({ added, removed, uncounted }: { added: number; removed: number; uncounted?: boolean }) {
  if (uncounted) return <span className="muted small">–</span>;
  return (
    <>
      <span className="diff-add">+{added}</span>
      <span className="diff-del">−{removed}</span>
    </>
  );
}

interface Props {
  files: DiffFile[];
  /** Show folders; null for a flat list. */
  tree: ReturnType<typeof folderTree> | null;
  collapsed: ReadonlySet<string>;
  onToggle: (folder: string) => void;
  /** The file being read. */
  current: number;
  onPick: (index: number) => void;
}

export function DiffIndex({ files, tree, collapsed, onToggle, current, onPick }: Props) {
  const list = useRef<HTMLElement>(null);
  const [range, setRange] = useState({ first: 0, last: 60 });
  const { rows, rowOf } = useMemo<{ rows: IndexRow[]; rowOf: number[] | null }>(
    () => (tree ? treeRows(tree, collapsed) : { rows: files.map((file, index) => ({ index, name: file.path, depth: 0 })), rowOf: null }),
    [files, tree, collapsed],
  );
  /** The row of the file being read, or of the collapsed folder it is in. */
  const marked = rowOf ? (rowOf[current] ?? -1) : current;

  const measure = useCallback(() => {
    const el = list.current;
    if (!el) return;
    const first = Math.max(0, Math.floor(el.scrollTop / ROW) - OVERSCAN);
    const last = Math.ceil((el.scrollTop + el.clientHeight) / ROW) + OVERSCAN;
    setRange((now) => (now.first === first && now.last === last ? now : { first, last }));
  }, []);
  useLayoutEffect(measure, [measure, rows]);
  useEffect(() => {
    const el = list.current;
    if (!el) return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);

  // The marked row stays in view; only the list itself is scrolled.
  useLayoutEffect(() => {
    const el = list.current;
    if (!el || marked < 0) return;
    const top = PADDING + marked * ROW;
    if (top < el.scrollTop) el.scrollTop = top - PADDING;
    else if (top + ROW > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW + PADDING - el.clientHeight;
  }, [marked]);

  const all = rows.length <= DRAW_ALL;
  const first = all ? 0 : Math.min(range.first, rows.length);
  const last = all ? rows.length : Math.min(range.last, rows.length);
  return (
    <aside className="diff-files" aria-label="Changed files" ref={list} onScroll={measure}>
      <div className="diff-files-sizer" style={{ height: rows.length * ROW }}>
        <div className="diff-files-rows" style={{ top: first * ROW }}>
          {rows.slice(first, last).map((row, n) => {
            const here = first + n === marked;
            const indent = tree ? { paddingLeft: 4 + row.depth * 12 } : undefined;
            if ('folder' in row) {
              const { folder, open } = row;
              return (
                <button
                  type="button"
                  key={`${folder.path}/`}
                  className={`diff-entry diff-folder ${here ? 'active' : ''}`}
                  style={indent}
                  aria-expanded={open}
                  aria-current={here ? 'location' : undefined}
                  title={`${folder.path} · ${folder.count} file${folder.count === 1 ? '' : 's'}`}
                  onClick={() => onToggle(folder.path)}
                >
                  <span className={`diff-caret ${open ? 'open' : ''}`}>
                    <Icon name="chevron" size={14} />
                  </span>
                  <span className="diff-name">{folder.name}</span>
                  <Counts added={folder.added} removed={folder.removed} />
                </button>
              );
            }
            const file = files[row.index]!;
            return (
              <a
                key={file.path}
                href={`#diff-${file.path}`}
                className={`diff-entry ${here ? 'active' : ''}`}
                style={indent}
                aria-current={here ? 'location' : undefined}
                title={file.old_path ? `${file.old_path} → ${file.path}` : file.path}
                onClick={(event) => {
                  event.preventDefault();
                  onPick(row.index);
                }}
              >
                <span className={`diff-status diff-status-${file.status}`}>{file.status}</span>
                <span className={tree ? 'diff-name' : 'diff-path'}>{row.name}</span>
                <Counts added={file.added} removed={file.removed} uncounted={file.uncounted} />
              </a>
            );
          })}
        </div>
      </div>
    </aside>
  );
}
