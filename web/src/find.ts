// Finding text in the open file, and pointing out where it was found.

import type { Token } from './highlight';

/** More places than this are not counted: nobody steps through them, and they cost memory. */
export const MAX_FOUND = 20_000;

const literally = (query: string) => query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** Where `query` is in `text`: the offset of each place, in order, none overlapping. */
export function findAll(text: string, query: string, matchCase: boolean): number[] {
  const found: number[] = [];
  if (!query) return found;
  const regex = new RegExp(literally(query), matchCase ? 'g' : 'gi');
  for (let match = regex.exec(text); match && found.length < MAX_FOUND; match = regex.exec(text)) found.push(match.index);
  return found;
}

/** The first of the ascending `offsets` that is not before `offset`; their number when all are. */
export function firstFrom(offsets: ArrayLike<number>, offset: number): number {
  let low = 0;
  let high = offsets.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (offsets[middle]! < offset) low = middle + 1;
    else high = middle;
  }
  return low;
}

/** `text` with every place replaced. The new text is taken as it is. */
export function replaceAll(text: string, found: number[], length: number, by: string): string {
  const parts: string[] = [];
  let at = 0;
  for (const from of found) {
    parts.push(text.slice(at, from), by);
    at = from + length;
  }
  parts.push(text.slice(at));
  return parts.join('');
}

/** The tokens of a line, with its characters from `from` to `to` marked for each range (ascending, none overlapping). */
export function markTokens(tokens: Token[], ranges: { from: number; to: number; current: boolean }[]): Token[] {
  const out: Token[] = [];
  let at = 0;
  let next = 0;
  for (const [cls, text] of tokens) {
    let done = 0;
    while (done < text.length) {
      while (next < ranges.length && ranges[next]!.to <= at + done) next++;
      const range = ranges[next];
      const inside = !!range && range.from <= at + done;
      const end = !range ? text.length : Math.min(text.length, (inside ? range.to : range.from) - at);
      out.push([inside ? `${cls} found${range.current ? ' found-now' : ''}` : cls, text.slice(done, end)]);
      done = end;
    }
    at += text.length;
  }
  return out;
}
