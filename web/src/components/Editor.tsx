// A small code editor: a plain textarea for the text (so typing, selection,
// undo, IME and accessibility are the browser's own) with a syntax-coloured
// copy of the visible lines drawn underneath it.
//
// Only the lines on screen are rendered, and highlighting works line by
// line from where the text changed, so the cost of a keystroke does not grow
// with the size of the file. A line is one row high, unless lines are wrapped:
// then the browser wraps them, in the textarea and in the copy alike, and the
// height of those that may not fit is measured (see ../wrap).

import { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type Ref } from 'react';
import { indent, indentOf, outdent, toggleComment, type Edit } from '../edits';
import { findAll, firstFrom, markTokens, replaceAll } from '../find';
import { highlightLine, lineStarts, type Lang, type Starts, type Token } from '../highlight';
import { cells } from '../lib';
import { renderTokens } from '../markdown';
import { Ruler } from '../wrap';
import { FindBar, type Finding } from './FindBar';

const LINE = 20;
const GUTTER = 56;
/** Room kept free to the right of wrapped lines, and the least room they get. */
const MARGIN = 8;
const MIN_WRAP = 120;
/** Lines rendered above and below the visible ones, so scrolling shows no gaps. */
const OVERSCAN = 30;
const NOWHERE: number[] = [];
/** Lines the browser can still insert at once: the time it takes grows with their square. */
const MAX_TYPED = 400;

/** What can be asked of the editor from outside it. */
export interface EditorTools {
  find(): void;
}

interface Props {
  value: string;
  language: Lang;
  onChange: (value: string) => void;
  onSave: () => void;
  readOnly?: boolean;
  /** Wrap lines that are too long for the window. */
  wrap?: boolean;
  /** Lines (1-based) that carry a mark in the gutter, such as review comments. */
  marks?: Set<number>;
  /** A line number was clicked, or a comment on the selected lines was asked for. */
  onComment?: (line: number, endLine: number) => void;
  /** Something to show over the code, just below a line. */
  widget?: { line: number; node: ReactNode };
  /** Bring a line into view and point it out. A new `nonce` does it again. */
  reveal?: { line: number; nonce: number };
  tools?: Ref<EditorTools>;
}

export function Editor({ value, language, onChange, onSave, readOnly, wrap, marks, onComment, widget, reveal, tools }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const probe = useRef<HTMLSpanElement>(null);
  const ruler = useRef<Ruler | null>(null);
  const rulerBox = useRef<HTMLDivElement>(null);
  const [range, setRange] = useState({ first: 0, last: 80 });
  /** The part of the editor that is on screen, for placing the widget. */
  const [view, setView] = useState({ left: 0, width: 0, cell: 8 });
  const [flash, setFlash] = useState(0);
  const [finding, setFinding] = useState<Finding | null>(null);
  /** Where the place is that is pointed out, of those found. */
  const [foundAt, setFoundAt] = useState(-1);

  const lines = useMemo(() => value.split('\n'), [value]);
  // The state each line starts in, worked out from what it was before the last change.
  const known = useRef<Starts | null>(null);
  const starts = useMemo(() => (known.current = lineStarts(language, lines, known.current)).states, [lines, language]);
  // A line is at most four cells per character wide, so most need no closer look.
  const widest = useMemo(() => lines.reduce((max, line) => (line.length * 4 > max ? Math.max(max, cells(line)) : max), 0), [lines]);

  /** The width lines are wrapped at; 0 when they are not (or before the window was measured). */
  const room = wrap && view.width ? Math.max(MIN_WRAP, view.width - GUTTER - MARGIN) : 0;
  const tops = useMemo(() => {
    if (!room || !rulerBox.current) return null;
    ruler.current ??= new Ruler(rulerBox.current, LINE);
    return ruler.current.tops(lines, room, view.cell);
  }, [lines, room, view.cell]);
  /** Where a line (counted from 0) starts; the one after the last is the end. */
  const topOf = useCallback((line: number) => (tops ? tops[Math.min(line, tops.length - 1)]! : line) * LINE, [tops]);
  /** The line at a height. */
  const lineAt = useCallback(
    (y: number) => {
      const row = Math.max(0, Math.floor(y / LINE));
      if (!tops) return row;
      let low = 0;
      let high = tops.length - 2;
      while (low < high) {
        const middle = (low + high + 1) >> 1;
        if (tops[middle]! <= row) low = middle;
        else high = middle - 1;
      }
      return low;
    },
    [tops],
  );

  /** The line at the top edge. */
  const reading = useRef(0);
  const measure = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    reading.current = lineAt(el.scrollTop);
    const first = Math.max(0, reading.current - OVERSCAN);
    const last = lineAt(el.scrollTop + el.clientHeight) + 1 + OVERSCAN;
    const cell = (probe.current?.getBoundingClientRect().width ?? 800) / 100;
    setRange((current) => (current.first === first && current.last === last ? current : { first, last }));
    setView((current) => (current.left === el.scrollLeft && current.width === el.clientWidth && current.cell === cell ? current : { left: el.scrollLeft, width: el.clientWidth, cell }));
  }, [lineAt]);
  // Lines wrapped otherwise: stay at the line that was at the top edge.
  const shownAt = useRef(room);
  useLayoutEffect(() => {
    if (shownAt.current !== room && scroller.current && reading.current > 0) scroller.current.scrollTop = topOf(reading.current);
    shownAt.current = room;
  }, [room, topOf]);
  useLayoutEffect(measure, [measure, lines.length]);
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);

  const measured = view.width > 0;
  const flashing = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(flashing.current), []);
  /** Point a line out, a third of the way down, so its surroundings show too. */
  const goToLine = (line: number) => {
    const el = scroller.current;
    if (!el) return;
    el.scrollTop = Math.max(0, topOf(line - 1) - el.clientHeight / 3);
    el.scrollLeft = 0;
    setFlash(line);
    clearTimeout(flashing.current);
    flashing.current = setTimeout(() => setFlash(0), 2500);
  };
  // Jump to a line.
  useEffect(() => {
    if (reveal && measured) goToLine(reveal.line);
  }, [reveal?.line, reveal?.nonce, lines.length > 1, measured]);

  /** The lines (1-based) the selection touches. */
  const selectedLines = (): [number, number] => {
    const area = input.current;
    if (!area) return [1, 1];
    const lineOf = (offset: number) => area.value.slice(0, offset).split('\n').length;
    const end = area.selectionEnd > area.selectionStart && area.value[area.selectionEnd - 1] === '\n' ? area.selectionEnd - 1 : area.selectionEnd;
    return [lineOf(area.selectionStart), lineOf(end)];
  };

  /** Scroll as little as it takes to show the character at `offset` of `text`. */
  const show = useCallback((text: string, offset: number) => {
    const el = scroller.current;
    if (!el) return;
    const before = text.slice(0, offset);
    const line = before.split('\n').length - 1;
    const start = before.slice(before.lastIndexOf('\n') + 1);
    const top = topOf(line) + (tops ? (ruler.current?.rowAt(lines[line] ?? '', start.length) ?? 0) * LINE : 0);
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + LINE > el.scrollTop + el.clientHeight) el.scrollTop = top + LINE - el.clientHeight;
    if (tops) return;
    const left = GUTTER + cells(start) * view.cell;
    if (left < el.scrollLeft + GUTTER) el.scrollLeft = Math.max(0, left - GUTTER - 40);
    else if (left > el.scrollLeft + el.clientWidth - 24) el.scrollLeft = left - el.clientWidth + 80;
  }, [lines, tops, topOf, view.cell]);
  // Keep the caret in view: the textarea itself never scrolls, its container does.
  const revealCaret = useCallback(() => {
    const area = input.current;
    if (area && document.activeElement === area) show(area.value, area.selectionDirection === 'backward' ? area.selectionStart : area.selectionEnd);
  }, [show]);

  /** Insert text at the caret through the browser, so undo keeps working. */
  const insert = (text: string) => {
    const area = input.current;
    if (!area) return;
    if (!document.execCommand('insertText', false, text)) {
      area.setRangeText(text, area.selectionStart, area.selectionEnd, 'end');
      onChange(area.value);
    }
  };

  /** The last change that was too large to go through the browser: undoing it is up to us. */
  const bulk = useRef<{ before: { text: string; start: number; end: number }; after: string } | null>(null);
  /** Replace a stretch of the text as if it were typed, so that undo takes it back. */
  const replace = ({ from, to, text, start, end }: Edit) => {
    const area = input.current;
    if (!area) return;
    area.focus({ preventScroll: true });
    let breaks = 0;
    for (let at = text.indexOf('\n'); at >= 0 && breaks <= MAX_TYPED; at = text.indexOf('\n', at + 1)) breaks++;
    if (breaks > MAX_TYPED) {
      const before = { text: area.value, start: area.selectionStart, end: area.selectionEnd };
      area.setRangeText(text, from, to, 'end');
      bulk.current = { before, after: area.value };
      onChange(area.value);
    } else {
      area.setSelectionRange(from, to);
      insert(text);
    }
    area.setSelectionRange(start, end);
  };

  // ---- finding ----------------------------------------------------------------------

  const query = finding && finding.mode !== 'line' ? finding.query : '';
  const matchCase = !!finding?.matchCase;
  const found = useMemo(() => (query ? findAll(value, query, matchCase) : NOWHERE), [value, query, matchCase]);
  /** Point out the place at or after `from` in `text`, going round at the end. */
  const seek = (text: string, places: number[], from: number) => {
    const at = places[firstFrom(places, from) % places.length];
    setFoundAt(at ?? -1);
    if (at !== undefined) show(text, at);
  };
  const find = (mode: Finding['mode']) => {
    const area = input.current;
    if (!area) return;
    // What is selected is what is looked for, when it is part of a line.
    const selected = area.value.slice(area.selectionStart, area.selectionEnd);
    const wanted = selected && selected.length < 200 && !selected.includes('\n') ? selected : (finding?.query ?? '');
    setFinding((current) => ({ by: '', matchCase: false, ...current, query: wanted, mode, nonce: (current?.nonce ?? 0) + 1 }));
    if (mode !== 'line') setFoundAt(wanted ? area.selectionStart : -1);
  };
  const step = (by: 1 | -1) => {
    if (!found.length) return;
    const at = firstFrom(found, foundAt);
    const next = by > 0 ? (found[at] === foundAt ? at + 1 : at) : at - 1;
    const place = found[(next + found.length) % found.length]!;
    setFoundAt(place);
    show(value, place);
  };
  const replaceOne = (by: string) => {
    const area = input.current;
    const at = found[firstFrom(found, foundAt)];
    if (!area || at === undefined) return;
    // The first time only shows what would be replaced.
    if (at !== foundAt) return step(1);
    const back = document.activeElement as HTMLElement | null;
    replace({ from: at, to: at + query.length, text: by, start: at + by.length, end: at + by.length });
    back?.focus({ preventScroll: true });
    seek(area.value, findAll(area.value, query, matchCase), at + by.length);
  };
  const replaceEvery = (by: string) => {
    if (!found.length) return;
    const from = found[0]!;
    const to = found.at(-1)! + query.length;
    const back = document.activeElement as HTMLElement | null;
    const text = replaceAll(value.slice(from, to), found.map((place) => place - from), query.length, by);
    replace({ from, to, text, start: from, end: from });
    back?.focus({ preventScroll: true });
    setFoundAt(-1);
  };
  const stopFinding = () => {
    const area = input.current;
    setFinding(null);
    if (!area) return;
    area.focus({ preventScroll: true });
    if (query && found[firstFrom(found, foundAt)] === foundAt) area.setSelectionRange(foundAt, foundAt + query.length);
  };
  useImperativeHandle(tools, () => ({ find: () => find('find') }));

  /** Escape lets the next Tab leave the editor, for whoever has no mouse. */
  const leaving = useRef(false);

  const onKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
      event.preventDefault();
      onSave();
      return;
    }
    const letter = event.key.toLowerCase();
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && (letter === 'f' || letter === 'h' || (letter === 'g' && event.ctrlKey))) {
      event.preventDefault();
      find(letter === 'f' ? 'find' : letter === 'h' ? 'replace' : 'line');
      return;
    }
    // Comment on the line the caret is on, or on the selected lines.
    if (onComment && (event.ctrlKey || event.metaKey) && event.shiftKey && event.key.toLowerCase() === 'm') {
      event.preventDefault();
      onComment(...selectedLines());
      return;
    }
    if (readOnly || event.nativeEvent.isComposing) return;
    const area = event.currentTarget;
    const { value: text, selectionStart: start, selectionEnd: end } = area;
    const left = leaving.current;
    leaving.current = event.key === 'Escape' || (left && event.key === 'Shift');
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey && letter === 'z' && bulk.current?.after === text) {
      event.preventDefault();
      const { before } = bulk.current;
      bulk.current = null;
      area.value = before.text;
      area.setSelectionRange(before.start, before.end);
      onChange(before.text);
      return;
    }
    if (event.key === 'Tab' && !event.ctrlKey && !event.altKey && !event.metaKey && !left) {
      // Indent the way the file does: at the caret, or the selected lines.
      event.preventDefault();
      const edit = event.shiftKey ? outdent(text, start, end) : text.slice(start, end).includes('\n') ? indent(text, start, end) : undefined;
      if (edit) replace(edit);
      else if (edit === undefined) insert(indentOf(text));
    } else if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key === '/') {
      event.preventDefault();
      const edit = toggleComment(text, start, end, language);
      if (edit) replace(edit);
    } else if (event.key === 'Enter' && !event.ctrlKey && !event.metaKey) {
      // A new line starts at the indentation of the current one.
      const lineStart = area.value.lastIndexOf('\n', area.selectionStart - 1) + 1;
      const indent = /^[ \t]*/.exec(area.value.slice(lineStart, area.selectionStart))![0];
      if (indent) {
        event.preventDefault();
        insert(`\n${indent}`);
      }
    }
  };

  const last = Math.min(lines.length, range.last);
  const first = Math.min(range.first, Math.max(0, last - 1));
  const heightOf = (line: number) => (tops ? topOf(line + 1) - topOf(line) : LINE);
  const visible = useMemo(() => {
    const drawn: { number: number; tokens: Token[] }[] = [];
    // Where the first line drawn begins in the text, for what was found.
    let offset = 0;
    if (found.length) for (let i = 0; i < first; i++) offset += lines[i]!.length + 1;
    let next = firstFrom(found, offset);
    for (let i = first; i < last; i++) {
      const line = lines[i]!;
      let { tokens } = highlightLine(language, line, starts[i]!);
      const ranges = [];
      for (; next < found.length && found[next]! < offset + line.length + 1; next++) ranges.push({ from: found[next]! - offset, to: found[next]! - offset + query.length, current: found[next] === foundAt });
      if (ranges.length) tokens = markTokens(tokens, ranges);
      offset += line.length + 1;
      drawn.push({ number: i + 1, tokens });
    }
    return drawn;
  }, [first, last, language, lines, starts, found, foundAt, query.length]);

  return (
    <div className="editor-frame">
      {finding && (
        <FindBar
          finding={finding}
          count={found.length}
          index={found[firstFrom(found, foundAt)] === foundAt ? firstFrom(found, foundAt) : -1}
          lines={lines.length}
          readOnly={readOnly}
          onChange={(change) => {
            const next = { ...finding, ...change };
            setFinding(next);
            if (next.query !== finding.query || next.matchCase !== finding.matchCase) seek(value, next.query ? findAll(value, next.query, next.matchCase) : NOWHERE, Math.max(0, foundAt));
          }}
          onStep={step}
          onReplace={replaceOne}
          onReplaceAll={replaceEvery}
          onLine={(line) => {
            const start = lines.slice(0, line - 1).reduce((sum, one) => sum + one.length + 1, 0);
            setFinding(null);
            input.current?.focus({ preventScroll: true });
            input.current?.setSelectionRange(start, start);
            goToLine(line);
          }}
          onClose={stopFinding}
        />
      )}
      <div className={`editor ${tops ? 'editor-wrap' : ''}`} ref={scroller} onScroll={measure}>
        <div className="editor-sizer" style={{ height: topOf(lines.length) + 120, width: tops ? undefined : `calc(${GUTTER}px + ${widest + 8}ch)` }}>
          <div className="editor-gauges" aria-hidden="true">
            <span ref={probe} className="editor-probe">
              {'0'.repeat(100)}
            </span>
            <div ref={rulerBox} className="editor-ruler" />
          </div>
          {flash > 0 && <div className="editor-flash" style={{ top: topOf(flash - 1), height: heightOf(flash - 1) }} aria-hidden="true" />}
          <div className={`editor-gutter ${onComment ? 'editor-gutter-active' : ''}`} style={{ top: topOf(first) }} aria-hidden={onComment ? undefined : true}>
            {visible.map((line) =>
              onComment ? (
                <button
                  type="button"
                  key={line.number}
                  tabIndex={-1}
                  className={`editor-line ${marks?.has(line.number) ? 'marked' : ''}`}
                  style={{ height: heightOf(line.number - 1) }}
                  aria-label={`Comment on line ${line.number}`}
                  title="Comment on this line"
                  onClick={() => onComment(line.number, line.number)}
                >
                  {line.number}
                </button>
              ) : (
                <div key={line.number} className="editor-line" style={{ height: heightOf(line.number - 1) }}>
                  {line.number}
                </div>
              ),
            )}
          </div>
          <div className="editor-code" style={{ top: topOf(first), width: tops ? room : undefined }} aria-hidden="true">
            {visible.map((line) => (
              <div key={line.number} className="editor-line" style={{ height: heightOf(line.number - 1) }}>
                {renderTokens(line.tokens)}
              </div>
            ))}
          </div>
          <textarea
            ref={input}
            value={value}
            readOnly={readOnly}
            wrap={tops ? 'soft' : 'off'}
            style={tops ? { width: room } : undefined}
            spellCheck={false}
            autoCapitalize="off"
            autoCorrect="off"
            aria-label="File contents"
            onChange={(event) => onChange(event.target.value)}
            onKeyDown={onKeyDown}
            onKeyUp={revealCaret}
            onInput={revealCaret}
            onClick={revealCaret}
          />
          {widget && (
            <div className="editor-widget" style={{ top: topOf(widget.line) + 2, left: view.left + GUTTER, width: Math.max(240, Math.min(600, view.width - GUTTER - 24)) }}>
              {widget.node}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
