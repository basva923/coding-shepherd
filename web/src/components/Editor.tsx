// A small code editor: a plain textarea for the text (so typing, selection,
// undo, IME and accessibility are the browser's own) with a syntax-coloured
// copy of the visible lines drawn underneath it.
//
// Only the lines on screen are rendered, and highlighting works line by
// line with cached results, so the cost of a keystroke does not grow with
// the size of the file. Lines do not wrap, which keeps every line exactly
// one row high — the property the windowing relies on.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { highlightLine, type Lang, type Token } from '../highlight';
import { renderTokens } from '../markdown';

const LINE = 20;
const GUTTER = 56;
/** Lines rendered above and below the visible ones, so scrolling shows no gaps. */
const OVERSCAN = 30;

/** Width of a line in character cells (tabs and wide characters count for more). */
function cells(line: string): number {
  let width = 0;
  for (let i = 0; i < line.length; i++) {
    const code = line.charCodeAt(i);
    width += code === 9 ? 4 : code >= 0x1100 ? 2 : 1;
  }
  return width;
}

interface Props {
  value: string;
  language: Lang;
  onChange: (value: string) => void;
  onSave: () => void;
  readOnly?: boolean;
  /** Lines (1-based) that carry a mark in the gutter, such as review comments. */
  marks?: Set<number>;
  /** A line number was clicked, or a comment on the selected lines was asked for. */
  onComment?: (line: number, endLine: number) => void;
  /** Something to show over the code, just below a line. */
  widget?: { line: number; node: ReactNode };
  /** Bring a line into view and point it out. A new `nonce` does it again. */
  reveal?: { line: number; nonce: number };
}

export function Editor({ value, language, onChange, onSave, readOnly, marks, onComment, widget, reveal }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const probe = useRef<HTMLSpanElement>(null);
  const [range, setRange] = useState({ first: 0, last: 80 });
  /** The part of the editor that is on screen, for placing the widget. */
  const [view, setView] = useState({ left: 0, width: 600 });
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

  const measure = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    const first = Math.max(0, Math.floor(el.scrollTop / LINE) - OVERSCAN);
    const last = Math.ceil((el.scrollTop + el.clientHeight) / LINE) + OVERSCAN;
    setRange((current) => (current.first === first && current.last === last ? current : { first, last }));
    setView((current) => (current.left === el.scrollLeft && current.width === el.clientWidth ? current : { left: el.scrollLeft, width: el.clientWidth }));
  }, []);
  useLayoutEffect(measure, [measure, lines.length]);
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [measure]);

  // Jump to a line: a third of the way down, so its surroundings show too.
  useEffect(() => {
    const el = scroller.current;
    if (!el || !reveal) return;
    el.scrollTop = Math.max(0, (reveal.line - 1) * LINE - el.clientHeight / 3);
    el.scrollLeft = 0;
    setFlash(reveal.line);
    const timer = setTimeout(() => setFlash(0), 2500);
    return () => clearTimeout(timer);
  }, [reveal?.line, reveal?.nonce, lines.length > 1]);

  /** The lines (1-based) the selection touches. */
  const selectedLines = (): [number, number] => {
    const area = input.current;
    if (!area) return [1, 1];
    const lineAt = (offset: number) => area.value.slice(0, offset).split('\n').length;
    const end = area.selectionEnd > area.selectionStart && area.value[area.selectionEnd - 1] === '\n' ? area.selectionEnd - 1 : area.selectionEnd;
    return [lineAt(area.selectionStart), lineAt(end)];
  };

  // Keep the caret in view: the textarea itself never scrolls, its container does.
  const revealCaret = useCallback(() => {
    const el = scroller.current;
    const area = input.current;
    if (!el || !area || document.activeElement !== area) return;
    const before = area.value.slice(0, area.selectionDirection === 'backward' ? area.selectionStart : area.selectionEnd);
    const line = before.split('\n').length - 1;
    const column = cells(before.slice(before.lastIndexOf('\n') + 1));
    const top = line * LINE;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + LINE > el.scrollTop + el.clientHeight) el.scrollTop = top + LINE - el.clientHeight;
    const charWidth = (probe.current?.getBoundingClientRect().width ?? 800) / 100;
    const left = GUTTER + column * charWidth;
    if (left < el.scrollLeft + GUTTER) el.scrollLeft = Math.max(0, left - GUTTER - 40);
    else if (left > el.scrollLeft + el.clientWidth - 24) el.scrollLeft = left - el.clientWidth + 80;
  }, []);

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
  const visible: { number: number; tokens: Token[] }[] = [];
  for (let i = first; i < last; i++) visible.push({ number: i + 1, tokens: highlightLine(language, lines[i]!, starts[i]!).tokens });

  return (
    <div className="editor" ref={scroller} onScroll={measure}>
      <div className="editor-sizer" style={{ height: lines.length * LINE + 120, width: `calc(${GUTTER}px + ${widest + 8}ch)` }}>
        <span ref={probe} className="editor-probe" aria-hidden="true">
          {'0'.repeat(100)}
        </span>
        {flash > 0 && <div className="editor-flash" style={{ top: (flash - 1) * LINE }} aria-hidden="true" />}
        <div className={`editor-gutter ${onComment ? 'editor-gutter-active' : ''}`} style={{ top: first * LINE }} aria-hidden={onComment ? undefined : true}>
          {visible.map((line) =>
            onComment ? (
              <button
                type="button"
                key={line.number}
                tabIndex={-1}
                className={`editor-line ${marks?.has(line.number) ? 'marked' : ''}`}
                aria-label={`Comment on line ${line.number}`}
                title="Comment on this line"
                onClick={() => onComment(line.number, line.number)}
              >
                {line.number}
              </button>
            ) : (
              <div key={line.number} className="editor-line">
                {line.number}
              </div>
            ),
          )}
        </div>
        <div className="editor-code" style={{ top: first * LINE }} aria-hidden="true">
          {visible.map((line) => (
            <div key={line.number} className="editor-line">
              {renderTokens(line.tokens)}
            </div>
          ))}
        </div>
        <textarea
          ref={input}
          value={value}
          readOnly={readOnly}
          wrap="off"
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
          <div className="editor-widget" style={{ top: widget.line * LINE + 2, left: view.left + GUTTER, width: Math.max(240, Math.min(600, view.width - GUTTER - 24)) }}>
            {widget.node}
          </div>
        )}
      </div>
    </div>
  );
}
