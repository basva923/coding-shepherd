// Wrapped lines. Both the diff and the editor only draw what is on screen, so
// they must know how high a line is without drawing it.
//
// The diff decides itself where a line is broken (`breaks`), which makes its
// heights a calculation, however long the diff. In the editor the browser
// breaks the lines, as they are in a textarea: there the few lines that may
// not fit are measured (`Ruler`).

import { cells } from './lib';

/** Where the rows of a line start, after the first one: at a word where possible. `width` is in character cells. */
export function breaks(text: string, width: number): number[] {
  const found: number[] = [];
  let start = 0;
  let used = 0;
  /** The last place to break since `start`, and the cells up to there. */
  let word = 0;
  let before = 0;
  /** Past the indentation, which is no word to break after. */
  let inked = false;
  for (let i = 0; i < text.length; ) {
    const code = text.codePointAt(i)!;
    const next = i + (code > 0xffff ? 2 : 1);
    const size = cells(text.slice(i, next));
    if (used + size > width && i > start) {
      const at = word > start ? word : i;
      used -= word > start ? before : used;
      found.push(at);
      start = at;
      word = 0;
      // What moved to the new row may still not fit it with this character.
      continue;
    }
    used += size;
    i = next;
    if (code !== 32 && code !== 9) inked = true;
    else if (inked) {
      word = i;
      before = used;
    }
  }
  return found;
}

/** The rows a line takes. */
export function rowCount(text: string, width: number): number {
  // A line is at most four cells per character wide, so most need no closer look.
  return text.length * 4 <= width || cells(text) <= width ? 1 : breaks(text, width).length + 1;
}

const PLAIN = /^[\t\x20-\x7e]*$/;

/** Measures wrapped lines in an element that wraps them as they are shown. */
export class Ruler {
  private known = new Map<string, number>();
  private width = 0;

  constructor(
    private readonly box: HTMLElement,
    private readonly rowHeight: number,
  ) {}

  /** The rows before every line, and after the last one. `width` is in pixels, `cell` is that of a character. */
  tops(lines: string[], width: number, cell: number): number[] {
    if (width !== this.width) this.known.clear();
    this.width = width;
    const columns = Math.floor(width / cell - 0.01);
    const fits = (line: string) => line.length * 4 <= columns || (PLAIN.test(line) && cells(line) <= columns);
    // All that is new at once: the page is laid out once for it.
    const unsure = lines.filter((line) => !fits(line));
    const fresh = [...new Set(unsure.filter((line) => !this.known.has(line)))];
    this.box.style.width = `${width}px`;
    this.box.replaceChildren(
      ...fresh.map((line) => {
        const row = document.createElement('div');
        row.textContent = line;
        return row;
      }),
    );
    const measured = fresh.map((line, n) => [line, Math.max(1, Math.round((this.box.children[n] as HTMLElement).offsetHeight / this.rowHeight))] as const);
    this.box.replaceChildren();
    // Only the lines there are now are remembered.
    const known = new Map(measured);
    for (const line of unsure) if (!known.has(line)) known.set(line, this.known.get(line)!);
    this.known = known;
    const tops = [0];
    let top = 0;
    for (const line of lines) tops.push((top += known.get(line) ?? 1));
    return tops;
  }

  /** The row within a line that a place in it is on. */
  rowAt(line: string, offset: number): number {
    if (!this.known.has(line)) return 0;
    const row = document.createElement('div');
    // Something to point at, also at the end of the line.
    const text = document.createTextNode(`${line}​`);
    row.append(text);
    this.box.replaceChildren(row);
    const range = document.createRange();
    range.setStart(text, offset);
    range.setEnd(text, offset + 1);
    const at = Math.floor((range.getBoundingClientRect().top - row.getBoundingClientRect().top) / this.rowHeight + 0.2);
    this.box.replaceChildren();
    return Math.min(Math.max(0, at), this.known.get(line)! - 1);
  }
}
