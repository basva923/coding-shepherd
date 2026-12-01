// A small code editor: a plain textarea for the text (so typing, selection,
// undo, IME and accessibility are the browser's own) with a syntax-coloured
// copy of the visible lines drawn underneath it.
//
// Only the lines on screen are rendered, and highlighting works line by
// line with cached results, so the cost of a keystroke does not grow with
// the size of the file. A line is one row high, unless lines are wrapped:
// then the browser wraps them, in the textarea and in the copy alike, and the
// height of those that may not fit is measured (see ../wrap).

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { highlightLine, type Lang, type Token } from '../highlight';
import { cells } from '../lib';
import { renderTokens } from '../markdown';
import { Ruler } from '../wrap';

const LINE = 20;
const GUTTER = 56;
/** Room kept free to the right of wrapped lines, and the least room they get. */
const MARGIN = 8;
const MIN_WRAP = 120;
/** Lines rendered above and below the visible ones, so scrolling shows no gaps. */
const OVERSCAN = 30;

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
}

export function Editor({ value, language, onChange, onSave, readOnly, wrap, marks, onComment, widget, reveal }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const probe = useRef<HTMLSpanElement>(null);
  const ruler = useRef<Ruler | null>(null);
  const rulerBox = useRef<HTMLDivElement>(null);
  const [range, setRange] = useState({ first: 0, last: 80 });
  /** The part of the editor that is on screen, for placing the widget. */
  const [view, setView] = useState({ left: 0, width: 0, cell: 8 });
  const [flash, setFlash] = useState(0);

  const lines = useMemo(() => value.split('\n'), [value]);
  // The state each line starts in. One pass over the file, but every line
  // that did not change is a cache hit.
  const starts = useMemo(() => {
    const states: string[] = new Array(lines.length);
    let state = '';
    for (let i = 0; i < lines.length; i++) {
      states[i] = state;
      state = highlightLine(language, lines[i]!, state).state;
    }
    return states;
  }, [lines, language]);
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
  // Jump to a line: a third of the way down, so its surroundings show too.
  useEffect(() => {
    const el = scroller.current;
    if (!el || !reveal || !measured) return;
    el.scrollTop = Math.max(0, topOf(reveal.line - 1) - el.clientHeight / 3);
    el.scrollLeft = 0;
    setFlash(reveal.line);
    const timer = setTimeout(() => setFlash(0), 2500);
    return () => clearTimeout(timer);
  }, [reveal?.line, reveal?.nonce, lines.length > 1, measured]);

  /** The lines (1-based) the selection touches. */
  const selectedLines = (): [number, number] => {
    const area = input.current;
    if (!area) return [1, 1];
    const lineOf = (offset: number) => area.value.slice(0, offset).split('\n').length;
    const end = area.selectionEnd > area.selectionStart && area.value[area.selectionEnd - 1] === '\n' ? area.selectionEnd - 1 : area.selectionEnd;
    return [lineOf(area.selectionStart), lineOf(end)];
  };

  // Keep the caret in view: the textarea itself never scrolls, its container does.
  const revealCaret = useCallback(() => {
    const el = scroller.current;
    const area = input.current;
    if (!el || !area || document.activeElement !== area) return;
    const before = area.value.slice(0, area.selectionDirection === 'backward' ? area.selectionStart : area.selectionEnd);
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

  /** Insert text at the caret through the browser, so undo keeps working. */
  const insert = (text: string) => {
    const area = input.current;
    if (!area) return;
    if (!document.execCommand('insertText', false, text)) {
      area.setRangeText(text, area.selectionStart, area.selectionEnd, 'end');
      onChange(area.value);
    }
  };

  const onKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
      event.preventDefault();
      onSave();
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
    if (event.key === 'Tab' && !event.shiftKey && !event.ctrlKey && !event.altKey) {
      // Indent the way the file does.
      event.preventDefault();
      insert(/^\t/m.test(area.value) ? '\t' : '  ');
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
  const visible: { number: number; tokens: Token[] }[] = [];
  for (let i = first; i < last; i++) visible.push({ number: i + 1, tokens: highlightLine(language, lines[i]!, starts[i]!).tokens });

  return (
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
  );
}
