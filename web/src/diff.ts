// The model behind the Changes view: the files of a diff in reading order,
// their patches (parsed, and fetched as they are needed), the directory tree
// over them, and where everything sits in one long column.
//
// None of it touches the page. The view draws the part of the column that is
// on screen, so what a diff costs depends on the size of the window and not
// on the size of the diff.

import { api, errorMessage } from './api';
import { cells, pictureType } from './lib';
import type { DiffFile, FilePatch } from './types';
import { rowCount } from './wrap';

// ---- patches ---------------------------------------------------------------------------

export type LineKind = 'add' | 'del' | 'ctx' | 'hunk' | 'meta';

export interface Line {
  kind: LineKind;
  text: string;
  oldNo?: number;
  newNo?: number;
}

export type Side = 'old' | 'new';

/** Lines side by side, as indices; -1 where one side has none. */
interface Pair {
  left: number;
  right: number;
}

/** Where a diff line lives: its number in the new file, or in the old one when it was removed. */
export function place(line: Line): { side: 'new' | 'old'; line: number } | null {
  if (line.kind === 'del' && line.oldNo !== undefined) return { side: 'old', line: line.oldNo };
  if ((line.kind === 'add' || line.kind === 'ctx') && line.newNo !== undefined) return { side: 'new', line: line.newNo };
  return null;
}

/** Header lines worth showing; the others repeat what the list says. */
const SHOWN_HEADER = /^(new file|deleted file|old mode|new mode|rename|similarity|Binary)/;

/** The unified diff of one file, which may arrive in parts (of whole lines). */
export class Patch {
  readonly lines: Line[] = [];
  /** The longest line, in character cells. */
  widest = 0;
  private oldNo = 0;
  private newNo = 0;
  private inHunk = false;

  add(text: string) {
    for (const line of text.split('\n')) if (line) this.read(line);
  }

  private read(line: string) {
    // A changed type is a removal and an addition: two diffs of one file.
    if (line.startsWith('diff --git ')) this.inHunk = false;
    else if (line.startsWith('@@')) {
      const match = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(line);
      this.oldNo = match ? Number(match[1]) : 0;
      this.newNo = match ? Number(match[2]) : 0;
      this.inHunk = true;
      this.push({ kind: 'hunk', text: line });
    } else if (!this.inHunk) {
      if (SHOWN_HEADER.test(line)) this.push({ kind: 'meta', text: line });
    } else if (line.startsWith('+')) this.push({ kind: 'add', text: line.slice(1), newNo: this.newNo++ });
    else if (line.startsWith('-')) this.push({ kind: 'del', text: line.slice(1), oldNo: this.oldNo++ });
    else if (line.startsWith('\\')) this.push({ kind: 'meta', text: line });
    else this.push({ kind: 'ctx', text: line.slice(1), oldNo: this.oldNo++, newNo: this.newNo++ });
  }

  private push(line: Line) {
    this.lines.push(line);
    // A line is at most four cells per character wide, so most need no closer look.
    if (line.text.length * 4 > this.widest) this.widest = Math.max(this.widest, cells(line.text));
  }

  /** The rows side by side, and the row of every line: for as many lines as there were when they were paired. */
  private paired: { pairs: Pair[]; rowOf: number[]; lines: number } = { pairs: [], rowOf: [], lines: 0 };

  private pairing() {
    if (this.paired.lines === this.lines.length) return this.paired;
    const pairs: Pair[] = [];
    const rowOf: number[] = [];
    // The removed and the added lines of the change being read.
    let left: number[] = [];
    let right: number[] = [];
    const flush = () => {
      for (let i = 0; i < Math.max(left.length, right.length); i++) {
        if (left[i] !== undefined) rowOf[left[i]!] = pairs.length;
        if (right[i] !== undefined) rowOf[right[i]!] = pairs.length;
        pairs.push({ left: left[i] ?? -1, right: right[i] ?? -1 });
      }
      left = [];
      right = [];
    };
    this.lines.forEach((line, index) => {
      if (line.kind === 'del') {
        if (right.length) flush();
        left.push(index);
      } else if (line.kind === 'add') right.push(index);
      // "No newline at end of file" goes with the line it is about.
      else if (line.kind === 'meta' && line.text.startsWith('\\') && (left.length || right.length)) (right.length ? right : left).push(index);
      else {
        flush();
        rowOf[index] = pairs.length;
        pairs.push({ left: index, right: index });
      }
    });
    flush();
    this.paired = { pairs, rowOf, lines: this.lines.length };
    return this.paired;
  }

  /** The rows there are: one per line, or per pair of lines side by side. */
  rows(split: boolean): number {
    return split ? this.pairing().pairs.length : this.lines.length;
  }

  /** How many rows high the lines are when they are wrapped at `columns`; the rest is added as it arrives. */
  private wrapped: { columns: number; counts: number[] } = { columns: 0, counts: [] };
  private stacked: { split: boolean; columns: number; tops: number[]; lines: number } | null = null;

  /** The screen rows before every row, and after the last one, with lines wrapped at `columns`. */
  tops(split: boolean, columns: number): number[] {
    const last = this.stacked;
    if (last && last.split === split && last.columns === columns && last.lines === this.lines.length) return last.tops;
    if (this.wrapped.columns !== columns) this.wrapped = { columns, counts: [] };
    const { counts } = this.wrapped;
    for (let i = counts.length; i < this.lines.length; i++) counts.push(rowCount(this.lines[i]!.text, columns));
    const tops = [0];
    let top = 0;
    // The two sides of a row are as high as the higher one.
    if (split) for (const { left, right } of this.pairing().pairs) tops.push((top += Math.max(counts[left] ?? 1, counts[right] ?? 1)));
    else for (const count of counts) tops.push((top += count));
    this.stacked = { split, columns, tops, lines: this.lines.length };
    return tops;
  }

  /** The line in a row (of one side), or -1. */
  lineAt(row: number, side?: Side): number {
    if (!side) return row < this.lines.length ? row : -1;
    const pair = this.pairing().pairs[row];
    return !pair ? -1 : side === 'old' ? pair.left : pair.right;
  }

  rowOf(line: number, split: boolean): number {
    return split ? (this.pairing().rowOf[line] ?? -1) : line;
  }

  /** The line at a place in the file (`side:line`), or -1. */
  find(spot: string): number {
    return this.lines.findIndex((line) => {
      const at = place(line);
      return at !== null && `${at.side}:${at.line}` === spot;
    });
  }
}

// ---- loading ---------------------------------------------------------------------------

export interface FileState {
  file: DiffFile;
  /** What the patch is of; another key means another patch. */
  key: string;
  patch: Patch | null;
  /** The patch is of an earlier state of the file; a new one is needed. */
  stale: boolean;
  /** Where the rest of the patch starts, when there is more. */
  next?: number;
  version: string;
  loading: boolean;
  error: string;
}

/** Changed lines asked for together, and files: many small ones at once, a large one alone. */
const BATCH_LINES = 6000;
const BATCH_FILES = 50;
const PARALLEL = 2;

/**
 * Fetches the patches of one diff as they are wanted. What was fetched stays
 * until the file changes; then the old patch is shown until the new one is in.
 */
export class PatchLoader {
  private states = new Map<string, FileState>();
  private queue: FileState[] = [];
  private running = 0;
  private base = '';
  private closed = false;

  constructor(
    private readonly sessionId: string,
    private readonly changed: () => void,
    /** The worktree the files are in, when it is not the session's own. */
    private readonly worktree = '',
    /** The commit the patches are of, when they are not of the working copy. */
    private readonly commit = '',
  ) {}

  /** The files as they are listed now. */
  update(base: string, files: DiffFile[]) {
    const states = new Map<string, FileState>();
    this.base = base;
    for (const file of files) {
      const key = [base, file.old_path ?? '', file.status, file.untracked ? 'u' : '', file.version].join('\n');
      const known = this.states.get(file.path);
      if (known?.key === key) {
        known.file = file;
        known.error = '';
        states.set(file.path, known);
      } else {
        states.set(file.path, { file, key, patch: known?.patch ?? null, stale: true, version: '', loading: false, error: '' });
      }
    }
    this.states = states;
    this.queue = [];
  }

  state(path: string): FileState | undefined {
    return this.states.get(path);
  }

  /** What is needed, the most urgent first; replaces what was wanted before. */
  want(wanted: { path: string; more: boolean }[]) {
    this.queue = [];
    for (const { path, more } of wanted) {
      const state = this.states.get(path);
      if (!state || state.loading || state.error) continue;
      if (state.stale || (state.next !== undefined && more)) this.queue.push(state);
    }
    this.pump();
  }

  retry(path: string) {
    const state = this.states.get(path);
    if (state) state.error = '';
    this.changed();
  }

  open() {
    this.closed = false;
  }

  /** Nobody looks any more: fetch nothing further. */
  close() {
    this.closed = true;
  }

  private pump() {
    while (this.running < PARALLEL && this.queue.length && !this.closed) {
      const size = (state: FileState) => (state.stale ? state.file.added + state.file.removed : Infinity);
      const batch: FileState[] = [];
      let lines = 0;
      for (const state of this.queue) {
        if (batch.length && (batch.length >= BATCH_FILES || lines + size(state) > BATCH_LINES)) break;
        batch.push(state);
        lines += size(state);
      }
      this.queue.splice(0, batch.length);
      void this.load(batch);
    }
  }

  private async load(batch: FileState[]) {
    this.running++;
    for (const state of batch) state.loading = true;
    let failure = '';
    try {
      const files = batch.map((state) => ({ path: state.file.path, old_path: state.file.old_path, untracked: state.file.untracked, offset: state.stale ? 0 : (state.next ?? 0) }));
      const answer = await api.post<{ files: FilePatch[] }>(`/api/sessions/${this.sessionId}/diff/patches${this.worktree ? `?worktree=${encodeURIComponent(this.worktree)}` : ''}`, { base: this.base, commit: this.commit || undefined, files });
      const found = new Map(answer.files.map((file) => [file.path, file]));
      // An answer may leave out what does not fit, but never everything.
      if (!batch.some((state) => found.has(state.file.path))) failure = 'The worker did not send the changes in this file.';
      for (const state of batch) {
        const patch = found.get(state.file.path);
        if (patch) this.take(state, patch);
      }
    } catch (e) {
      failure = errorMessage(e);
    }
    for (const state of batch) {
      state.loading = false;
      if (failure) state.error = failure;
    }
    this.running--;
    if (this.closed) return;
    this.pump();
    this.changed();
  }

  private take(state: FileState, part: FilePatch) {
    if (part.error) {
      state.error = part.error;
      return;
    }
    if (state.stale) state.patch = new Patch();
    else if (part.version !== state.version) {
      // The file changed between two parts: start over.
      state.stale = true;
      state.next = undefined;
      return;
    }
    state.patch!.add(part.patch);
    state.stale = false;
    state.version = part.version;
    state.next = part.next;
  }
}

// ---- the files in order, and as a tree -------------------------------------------------

/**
 * The files in the order of the tree: folders before files, then by name. The
 * diff is shown in this order too, so reading it walks down the list.
 */
export function inTreeOrder(files: DiffFile[]): DiffFile[] {
  const split = files.map((file) => ({ file, parts: file.path.split('/') }));
  split.sort((a, b) => {
    const depth = Math.min(a.parts.length, b.parts.length);
    for (let i = 0; i < depth; i++) {
      const [leafA, leafB] = [i === a.parts.length - 1, i === b.parts.length - 1];
      if (leafA !== leafB) return leafA ? 1 : -1;
      const [nameA, nameB] = [a.parts[i]!, b.parts[i]!];
      if (nameA !== nameB) return nameA < nameB ? -1 : 1;
    }
    return 0;
  });
  return split.map((entry) => entry.file);
}

interface Folder {
  path: string;
  name: string;
  folders: Folder[];
  files: { index: number; name: string }[];
  added: number;
  removed: number;
  count: number;
}

/** The folders of files that are in tree order. A folder that only holds another is one with it (`src/components`). */
export function folderTree(files: DiffFile[]): Folder {
  const folder = (path: string, name: string): Folder => ({ path, name, folders: [], files: [], added: 0, removed: 0, count: 0 });
  const root = folder('', '');
  const known = new Map<string, Folder>([['', root]]);
  const at = (path: string): Folder => {
    let found = known.get(path);
    if (!found) {
      const cut = path.lastIndexOf('/');
      found = folder(path, path.slice(cut + 1));
      known.set(path, found);
      at(path.slice(0, Math.max(0, cut))).folders.push(found);
    }
    return found;
  };
  files.forEach((file, index) => {
    const cut = file.path.lastIndexOf('/');
    at(file.path.slice(0, Math.max(0, cut))).files.push({ index, name: file.path.slice(cut + 1) });
  });
  const finish = (folder: Folder) => {
    for (let i = 0; i < folder.folders.length; i++) {
      let child = folder.folders[i]!;
      while (child.files.length === 0 && child.folders.length === 1) {
        const only = child.folders[0]!;
        child = { ...only, name: `${child.name}/${only.name}` };
      }
      finish(child);
      folder.folders[i] = child;
      folder.added += child.added;
      folder.removed += child.removed;
      folder.count += child.count;
    }
    for (const { index } of folder.files) {
      folder.added += files[index]!.added;
      folder.removed += files[index]!.removed;
      folder.count++;
    }
  };
  finish(root);
  return root;
}

export type IndexRow = { index: number; name: string; depth: number } | { folder: Folder; depth: number; open: boolean };

/** The rows of the tree, and for every file the row it is on: its own, or the collapsed folder it is in. */
export function treeRows(root: Folder, collapsed: ReadonlySet<string>): { rows: IndexRow[]; rowOf: number[] } {
  const rows: IndexRow[] = [];
  const rowOf: number[] = [];
  const walk = (folder: Folder, depth: number) => {
    for (const child of folder.folders) {
      const open = !collapsed.has(child.path);
      rows.push({ folder: child, depth, open });
      if (open) walk(child, depth + 1);
      else for (let i = 0; i < child.count; i++) rowOf.push(rows.length - 1);
    }
    for (const { index, name } of folder.files) {
      rowOf.push(rows.length);
      rows.push({ index, name, depth });
    }
  };
  walk(root, 0);
  return { rows, rowOf };
}

/** Every folder in the tree. */
export function folderPaths(folder: Folder): string[] {
  return folder.folders.flatMap((child) => [child.path, ...folderPaths(child)]);
}

// ---- layout ----------------------------------------------------------------------------

/** Pixels; the stylesheet uses the same. */
export const ROW = 19;
export const HEAD = 34;
const BORDER = 2;
const GAP = 12;
const TOP = 12;
const BOTTOM = 32;

/** The rows a picture that changed gets: it has no lines, and is drawn as large as fits in these. */
export const PICTURE_ROWS = 12;

/** A file whose change is shown as pictures: git has no lines for it, and its name says what it is. */
export function isPicture(file: DiffFile): boolean {
  return !!file.uncounted && pictureType(file.path) !== undefined;
}

/** A file with more changed lines starts folded, and so do the files after this many lines together. */
const OPEN_FILE = 10_000;
const OPEN_ALL = 200_000;
/** Browsers cannot show a page much taller than this many rows. */
const MAX_ROWS = 700_000;

/** The files that start folded. */
export function foldedAtFirst(files: DiffFile[]): Set<string> {
  const folded = new Set<string>();
  let lines = 0;
  for (const file of files) {
    const size = file.added + file.removed;
    if (size > OPEN_FILE || lines + size > OPEN_ALL) folded.add(file.path);
    else lines += size;
  }
  return folded;
}

/** Comments below a line, or the box one is written in. */
export interface Note {
  line: number;
  row: number;
  spot: string;
  height: number;
}

export interface Block {
  file: DiffFile;
  state: FileState;
  top: number;
  height: number;
  /** Height of the part below the head; 0 when folded. */
  body: number;
  rows: number;
  /** The screen rows before every row of the patch, and after the last one; null when every row is one. */
  tops: number[] | null;
  open: boolean;
  /** Opened, but there is no room to show it. */
  full: boolean;
  /** Shown as pictures, before and after, instead of as lines. */
  picture: boolean;
  notes: Note[];
  /** The room the notes take, per row: those on the two sides share it. */
  gaps: { row: number; height: number }[];
}

export interface Layout {
  blocks: Block[];
  height: number;
  /** Screen rows of all open files. */
  rows: number;
  /** Side by side. */
  split: boolean;
  /** Lines are wrapped at this many character cells; 0 when they are not. */
  columns: number;
}

interface LayoutInput {
  files: DiffFile[];
  loader: PatchLoader;
  split: boolean;
  columns: number;
  folded: (path: string) => boolean;
  /** The spots with notes in a file that has any, with their heights. */
  notes: (path: string) => { spot: string; height: number }[] | undefined;
  /** Room the scrollbar of lines that wide takes. */
  bar: (widest: number) => number;
}

function rowsOf(state: FileState, split: boolean): number {
  const { file, patch, next, stale } = state;
  if (isPicture(file)) return PICTURE_ROWS;
  // Until it is there: the changed lines, with a hunk's header and context.
  const expected = file.uncounted ? 1 : (split ? Math.max(file.added, file.removed) : file.added + file.removed) + (file.status === 'M' ? 7 : 2);
  if (state.error && (!patch || stale)) return 2;
  if (!patch || (stale && patch.lines.length === 0)) return expected;
  const rows = patch.rows(split);
  return Math.max(1, next === undefined ? rows : Math.max(rows + 1, expected));
}

/** Where every file is. Linear in the files, whatever is in them. */
export function layOut({ files, loader, split, columns, folded, notes, bar }: LayoutInput): Layout {
  const blocks: Block[] = [];
  let top = TOP;
  let total = 0;
  for (const file of files) {
    const state = loader.state(file.path);
    if (!state) continue;
    const open = !folded(file.path);
    let rows = open ? rowsOf(state, split) : 0;
    const picture = isPicture(file);
    // A picture has no patch: nothing to wrap, no line to comment on.
    const patch = picture ? null : state.patch;
    // Where a message takes the place of the lines there is nothing to wrap.
    let tops = open && columns && patch?.lines.length && !(state.error && state.stale) ? patch.tops(split, columns) : null;
    let high = screenRows(tops, rows);
    const full = open && total + high > MAX_ROWS;
    if (full) {
      rows = high = 2;
      tops = null;
    }
    total += high;
    const placed: Note[] = [];
    const gaps: Block['gaps'] = [];
    let body = high * ROW;
    if (open && !full && patch) {
      for (const { spot, height } of notes(file.path) ?? []) {
        const line = patch.find(spot);
        if (line >= 0) placed.push({ line, row: patch.rowOf(line, split), spot, height });
      }
      placed.sort((a, b) => a.row - b.row);
      for (const { row, height } of placed) {
        const last = gaps.at(-1);
        if (last?.row === row) last.height = Math.max(last.height, height);
        else gaps.push({ row, height });
      }
      body += gaps.reduce((sum, gap) => sum + gap.height, 0);
      body += bar(patch.widest);
    }
    const height = HEAD + BORDER + body;
    blocks.push({ file, state, top, height, body, rows, tops, open, full, picture, notes: placed, gaps });
    top += height + GAP;
  }
  return { blocks, height: top - GAP + BOTTOM, rows: total, split, columns };
}

/** The screen rows before a row: those after the end of the patch are still to come, and count as one. */
function screenRows(tops: number[] | null, row: number): number {
  if (!tops) return row;
  const known = Math.min(row, tops.length - 1);
  return tops[known]! + row - known;
}

/** Where a row of a block starts, from the top of its lines. */
export function rowTop(block: Block, row: number): number {
  let top = screenRows(block.tops, row) * ROW;
  for (const gap of block.gaps) {
    if (gap.row >= row) break;
    top += gap.height;
  }
  return top;
}

/** How high a row is, without the comments below it. */
export function rowHeight(block: Block, row: number): number {
  return (screenRows(block.tops, row + 1) - screenRows(block.tops, row)) * ROW;
}

/** The row at a height: the last one that starts at or above it. */
export function rowAt(block: Block, y: number): number {
  let low = 0;
  let high = Math.max(0, block.rows - 1);
  while (low < high) {
    const middle = (low + high + 1) >> 1;
    if (rowTop(block, middle) <= y) low = middle;
    else high = middle - 1;
  }
  return low;
}

/** The same place in a block of a layout with other rows: of the other kind, or wrapped otherwise. */
export function carryOver(offset: number, before: Block, now: Block, was: Layout, is: Layout): number {
  const patch = before.state.patch;
  const within = offset - (before.height - before.body);
  if (!patch || within <= 0 || !before.open || patch !== now.state.patch) return offset;
  const row = Math.min(patch.rows(was.split) - 1, rowAt(before, within));
  const line = was.split ? Math.max(patch.lineAt(row, 'old'), patch.lineAt(row, 'new')) : row;
  return line < 0 ? offset : now.height - now.body + rowTop(now, patch.rowOf(line, is.split));
}

/** The first block that ends below `y`. */
export function blockAt(layout: Layout, y: number): number {
  let low = 0;
  let high = layout.blocks.length - 1;
  while (low < high) {
    const middle = (low + high) >> 1;
    const block = layout.blocks[middle]!;
    if (block.top + block.height > y) high = middle;
    else low = middle + 1;
  }
  return low;
}

/**
 * The block being read: the one at the top edge of the view. The last blocks
 * can never reach that edge, so over the last screenful the place looked at
 * moves down, to the bottom edge when the view is at the end.
 */
export function blockInView(layout: Layout, scrollTop: number, viewHeight: number): number {
  const scrollable = Math.max(0, layout.height - viewHeight);
  const zone = Math.min(viewHeight, scrollable);
  const left = Math.max(0, scrollable - scrollTop);
  const down = zone > 0 && left < zone ? 1 - left / zone : 0;
  return blockAt(layout, scrollTop + down * viewHeight + 1);
}
