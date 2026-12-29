// The rows of the file tree. They are a list of their own, one element per
// file in the order they are seen, drawn again only when they change: typing
// in the editor next to it must not cost anything here, however many files
// are shown. What rows out of sight look like is left to the browser to skip
// (`content-visibility` in styles.css).
//
// Clicks, keys and what is dragged are handled once, for all rows: a row
// only says what it is (`data-path`, `data-dir`).

import { memo, useRef, useState, type RefObject } from 'react';
import { formatBytes, pictureType } from '../lib';
import { join, parentOf } from '../paths';
import type { FsEntry, FsListing } from '../types';
import { Icon, Spinner } from '../ui';

export type Listings = Record<string, FsListing | { error: string } | undefined>;

/** Something in the tree; the top folder has an empty path. */
export interface Target {
  path: string;
  dir: boolean;
  entry?: FsEntry;
}

export interface TreeActions {
  open(target: Target): void;
  toggle(path: string): void;
  menu(target: Target, x: number, y: number): void;
  rename(target: Target): void;
  remove(target: Target): void;
  /** Put a file or folder in another folder. */
  move(path: string, folder: string): void;
  upload(files: FileList, folder: string): void;
}

type Line = { path: string; depth: number; entry: FsEntry; open: boolean } | { path: string; depth: number; note: string };

function flatten(listings: Listings, expanded: Set<string>): Line[] {
  const lines: Line[] = [];
  const add = (path: string, depth: number) => {
    const listing = listings[path];
    if (!listing) return void lines.push({ path, depth, note: '' });
    if ('error' in listing) return void lines.push({ path, depth, note: listing.error });
    for (const entry of listing.entries) {
      const full = join(path, entry.name);
      const open = entry.dir && expanded.has(full);
      lines.push({ path: full, depth, entry, open });
      if (open) add(full, depth + 1);
    }
    if (!listing.entries.length) lines.push({ path, depth, note: 'Empty' });
    if (listing.truncated) lines.push({ path, depth, note: 'More files are not shown' });
  };
  add('', 0);
  return lines;
}

const Row = memo(function Row({ path, name, dir, size, depth, open, look, draggable }: { path: string; name: string; dir: boolean; size: number; depth: number; open: boolean; look: string; draggable: boolean }) {
  return (
    <button type="button" className={`tree-row ${look}`} style={{ paddingLeft: 8 + depth * 14 }} title={dir ? path : `${path} · ${formatBytes(size)}`} aria-expanded={dir ? open : undefined} data-path={path} data-dir={dir || undefined} draggable={draggable}>
      <span className={`tree-caret ${open ? 'open' : ''}`}>{dir && <Icon name="chevron" size={14} />}</span>
      <Icon name={dir ? 'folder' : pictureType(name) ? 'image' : 'file'} size={16} />
      <span className="tree-name">{name}</span>
    </button>
  );
});

/** With a finger a long press is the menu, not the start of dragging. */
const FINE = window.matchMedia('(pointer: fine)').matches;
const LONG_PRESS = 550;

const rowOf = (target: EventTarget | null) => (target instanceof Element ? target.closest<HTMLElement>('.tree-row') : null);
const targetOf = (row: HTMLElement | null): Target => ({ path: row?.dataset.path ?? '', dir: !row || !!row.dataset.dir });

export const FileTree = memo(function FileTree({ listings, expanded, active, pointed, actions }: { listings: Listings; expanded: Set<string>; active: string; /** What the menu that is open is about. */ pointed: string | null; actions: RefObject<TreeActions> }) {
  /** The folder what is dragged would land in. */
  const [over, setOver] = useState<string | null>(null);
  const dragged = useRef('');
  const press = useRef<{ timer: ReturnType<typeof setTimeout>; x: number; y: number } | null>(null);
  const pressed = useRef(false);
  const lines = flatten(listings, expanded);

  const release = () => {
    if (press.current) clearTimeout(press.current.timer);
    press.current = null;
  };
  const landing = (target: EventTarget | null) => {
    const { path, dir } = targetOf(rowOf(target));
    return dir ? path : parentOf(path);
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    const row = rowOf(event.target);
    if (!row || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const target = targetOf(row);
    const beside = (way: 'nextElementSibling' | 'previousElementSibling') => {
      let next = row[way];
      while (next && !next.classList.contains('tree-row')) next = next[way];
      return next as HTMLElement | null;
    };
    const open = row.getAttribute('aria-expanded') === 'true';
    if (event.key === 'ArrowDown') beside('nextElementSibling')?.focus();
    else if (event.key === 'ArrowUp') beside('previousElementSibling')?.focus();
    else if (event.key === 'ArrowRight' && target.dir) open ? beside('nextElementSibling')?.focus() : actions.current.toggle(target.path);
    else if (event.key === 'ArrowLeft' && target.dir && open) actions.current.toggle(target.path);
    else if (event.key === 'ArrowLeft') event.currentTarget.querySelector<HTMLElement>(`[data-path="${CSS.escape(parentOf(target.path))}"]`)?.focus();
    else if (event.key === 'F2') actions.current.rename(target);
    else if (event.key === 'Delete') actions.current.remove(target);
    else return;
    event.preventDefault();
    event.stopPropagation();
  };

  return (
    <div
      className={`tree-scroll ${over === '' ? 'dropping' : ''}`}
      onClick={(event) => {
        const row = rowOf(event.target);
        // The finger that opened the menu is lifted: that is not a click.
        const lifted = pressed.current;
        pressed.current = false;
        if (!row || lifted) return;
        const target = targetOf(row);
        if (target.dir) actions.current.toggle(target.path);
        else actions.current.open(target);
      }}
      onKeyDown={onKeyDown}
      onContextMenu={(event) => {
        event.preventDefault();
        release();
        const row = rowOf(event.target);
        const box = row?.getBoundingClientRect();
        // From the keyboard there is no place that was pointed at.
        const byKey = event.button !== 2 && event.clientX === 0 && event.clientY === 0;
        actions.current.menu(targetOf(row), byKey && box ? box.left + 24 : event.clientX, byKey && box ? box.bottom : event.clientY);
      }}
      // iOS tells nobody of a long press.
      onPointerDown={(event) => {
        pressed.current = false;
        if (event.pointerType !== 'touch') return;
        release();
        const { clientX: x, clientY: y } = event;
        const target = targetOf(rowOf(event.target));
        press.current = {
          x,
          y,
          timer: setTimeout(() => {
            press.current = null;
            pressed.current = true;
            actions.current.menu(target, x, y);
          }, LONG_PRESS),
        };
      }}
      onPointerMove={(event) => {
        if (press.current && Math.hypot(event.clientX - press.current.x, event.clientY - press.current.y) > 8) release();
      }}
      onPointerUp={release}
      onPointerCancel={release}
      onDragStart={(event) => {
        dragged.current = targetOf(rowOf(event.target)).path;
        event.dataTransfer.effectAllowed = 'copyMove';
        // Dropped in a text (a message, say) it is the path.
        event.dataTransfer.setData('text/plain', dragged.current);
      }}
      onDragEnd={() => {
        dragged.current = '';
        setOver(null);
      }}
      onDragOver={(event) => {
        if (!dragged.current && !event.dataTransfer.types.includes('Files')) return;
        event.preventDefault();
        setOver(landing(event.target));
      }}
      onDragLeave={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setOver(null);
      }}
      onDrop={(event) => {
        event.preventDefault();
        setOver(null);
        const folder = landing(event.target);
        if (event.dataTransfer.files.length) actions.current.upload(event.dataTransfer.files, folder);
        else if (dragged.current) actions.current.move(dragged.current, folder);
        dragged.current = '';
      }}
    >
      {lines.map((line) =>
        'entry' in line ? (
          <Row
            key={line.path}
            path={line.path}
            name={line.entry.name}
            dir={line.entry.dir}
            size={line.entry.size}
            depth={line.depth}
            open={line.open}
            look={`${line.path === active ? 'active' : ''} ${line.path === pointed ? 'pointed' : ''} ${over && line.path === over ? 'dropping' : ''}`.trim()}
            draggable={FINE}
          />
        ) : (
          <div key={`${line.path}\n${line.note}`} className="tree-note" style={{ paddingLeft: 30 + line.depth * 14 }}>
            {line.note || <Spinner />}
          </div>
        ),
      )}
    </div>
  );
});
