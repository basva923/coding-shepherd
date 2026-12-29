// What the editor's keys do to whole lines: indent them, take indentation
// away, comment them out. Each works out one replacement of one stretch of
// the text, which the editor then makes as if it were typed, so that undo
// takes it back in one go.

import type { Lang } from './highlight';

export interface Edit {
  /** What is replaced, */
  from: number;
  to: number;
  /** by this, */
  text: string;
  /** and what is selected afterwards. */
  start: number;
  end: number;
}

const COMMENT: Partial<Record<Lang, string>> = { js: '//', rust: '//', py: '#', yaml: '#' };

/** Change every line the selection touches. `change` answers how a line begins from now on: how much of it goes, and what comes instead, at a column. */
function eachLine(value: string, start: number, end: number, change: (line: string) => { at: number; remove: number; insert: string }): Edit | null {
  const from = value.lastIndexOf('\n', start - 1) + 1;
  // A selection that ends at the start of a line does not touch that line.
  const last = end > start && value[end - 1] === '\n' ? end - 1 : end;
  const to = value.indexOf('\n', last) < 0 ? value.length : value.indexOf('\n', last);
  let offset = from;
  let [newStart, newEnd] = [start, end];
  const lines = value.slice(from, to).split('\n').map((line) => {
    const { at, remove, insert } = change(line);
    const place = offset + at;
    // A caret stays with the character it was at; one inside what goes, at its place.
    const moved = (caret: number) => (caret < place || (caret === place && caret !== end) ? 0 : insert.length - Math.min(remove, caret - place));
    newStart += moved(start);
    newEnd += moved(end);
    offset += line.length + 1;
    return line.slice(0, at) + insert + line.slice(at + remove);
  });
  const text = lines.join('\n');
  return text === value.slice(from, to) ? null : { from, to, text, start: newStart, end: newEnd };
}

/** How the file is indented: the unit of one level. */
export const indentOf = (value: string) => {
  if (/^\t/m.test(value)) return '\t';
  const first = /^( {2,8})\S/m.exec(value)?.[1];
  return first && first.length === 4 ? first : '  ';
};

export function indent(value: string, start: number, end: number): Edit | null {
  const unit = indentOf(value);
  return eachLine(value, start, end, (line) => ({ at: 0, remove: 0, insert: line ? unit : '' }));
}

export function outdent(value: string, start: number, end: number): Edit | null {
  const width = indentOf(value).length === 4 ? 4 : 2;
  return eachLine(value, start, end, (line) => ({ at: 0, remove: line.startsWith('\t') ? 1 : Math.min(width, /^ */.exec(line)![0].length), insert: '' }));
}

/** Comment the lines out, or back in when all of them are. Null in a language without line comments. */
export function toggleComment(value: string, start: number, end: number, language: Lang): Edit | null {
  const mark = COMMENT[language];
  if (!mark) return null;
  const from = value.lastIndexOf('\n', start - 1) + 1;
  const last = end > start && value[end - 1] === '\n' ? end - 1 : end;
  const to = value.indexOf('\n', last) < 0 ? value.length : value.indexOf('\n', last);
  const lines = value.slice(from, to).split('\n');
  const filled = lines.filter((line) => line.trim());
  const depth = (line: string) => line.length - line.trimStart().length;
  const commented = filled.length > 0 && filled.every((line) => line.trimStart().startsWith(mark));
  // All marks in one column, that of the line that is indented least.
  const column = filled.length ? Math.min(...filled.map(depth)) : 0;
  return eachLine(value, start, end, (line) => {
    if (!line.trim() && filled.length) return { at: 0, remove: 0, insert: '' };
    if (!commented) return { at: Math.min(column, line.length), remove: 0, insert: `${mark} ` };
    const at = depth(line);
    return { at, remove: mark.length + (line[at + mark.length] === ' ' ? 1 : 0), insert: '' };
  });
}
