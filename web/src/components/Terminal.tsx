// A terminal in the session's folder. This only draws it and passes keys on:
// what the bytes mean is in ../screen, the connection in ../terminal.
//
// What a program prints is not trusted. It becomes text nodes and nothing
// else: there is no HTML, no link and no style of its making here, only
// colours by number.
//
// The screen is drawn by hand, outside React: a build prints thousands of
// lines a second, and each frame only the lines that changed are touched.

import { useEffect, useRef } from 'react';
import { copyText } from '../lib';
import { BOLD, DIM, HIDDEN, INVERSE, isWide, ITALIC, keyInput, pasteInput, RGB, STRIKE, UNDERLINE, type Color, type Span } from '../screen';
import { attempt, notify } from '../store';
import { linkOf, MAX_WAITING, useLink, type Link } from '../terminal';
import type { Session } from '../types';
import { Banner, Button, Empty, IconButton, Spinner } from '../ui';

const LINE = 18;

/** Colour n of 256: the first 16 are the theme's, then a cube of 6 a side, then greys. */
function css(color: Color, or: string): string {
  if (color === 0) return or;
  if (color >= RGB) return `#${(color - RGB).toString(16).padStart(6, '0')}`;
  const n = color - 1;
  if (n < 16) return `var(--term-${n})`;
  if (n >= 232) return `rgb(${`${8 + (n - 232) * 10} `.repeat(3).trim()})`;
  const side = (value: number) => (value ? 55 + value * 40 : 0);
  return `rgb(${side(Math.floor((n - 16) / 36))} ${side(Math.floor((n - 16) / 6) % 6)} ${side((n - 16) % 6)})`;
}

function drawLine(el: HTMLElement, spans: Span[]) {
  const parts = spans.map(({ text, fg, bg, flags }) => {
    // Characters of two cells get exactly those, whatever font has them.
    const wide = /[\u1100-\uffff]/.test(text) && [...text].some(isWide);
    if (!fg && !bg && !flags && !wide) return document.createTextNode(text);
    const span = document.createElement('span');
    if (wide) {
      for (const char of text) {
        if (!isWide(char)) {
          span.append(char);
          continue;
        }
        const cell = document.createElement('span');
        cell.className = 'term-wide';
        cell.textContent = char;
        span.append(cell);
      }
    } else span.textContent = text;
    // Bold makes the first eight colours the bright ones, as terminals do.
    const bright = flags & BOLD && fg >= 1 && fg <= 8 ? fg + 8 : fg;
    const [front, back] = flags & INVERSE ? [css(bg, 'var(--term-bg)'), css(bright, 'var(--term-fg)')] : [css(bright, ''), css(bg, '')];
    span.style.color = flags & HIDDEN ? 'transparent' : front;
    span.style.backgroundColor = back;
    if (flags & BOLD) span.style.fontWeight = '700';
    if (flags & DIM) span.style.opacity = '0.65';
    if (flags & ITALIC) span.style.fontStyle = 'italic';
    if (flags & (UNDERLINE | STRIKE)) span.style.textDecoration = `${flags & UNDERLINE ? 'underline' : ''} ${flags & STRIKE ? 'line-through' : ''}`;
    return span;
  });
  el.replaceChildren(...parts);
}

const newLine = () => {
  const el = document.createElement('div');
  el.className = 'term-line';
  return el;
};

/** Draws the screen of a link into its elements, and returns how to stop. */
function attach(link: Link, box: HTMLElement, past: HTMLElement, grid: HTMLElement, cursor: HTMLElement, area: HTMLElement) {
  const { screen } = link;
  /** The element of a row goes along when the row moves up. */
  const drawn = new WeakMap<object, { el: HTMLElement; version: number }>();
  /** The history drawn: up to this line of all that scrolled off. */
  let upto = 0;
  let history = screen.history;
  let frame = 0;
  /** Whether the end is in view, and is to stay so. */
  let following = true;
  const draw = () => {
    frame = 0;
    const first = screen.scrolled - screen.history.length;
    // Started over, or cleared: what is there is of before.
    if (history !== screen.history || upto < first) {
      past.replaceChildren();
      upto = first;
      history = screen.history;
    }
    while (upto - past.childElementCount < first) past.firstChild!.remove();
    if (upto < screen.scrolled) {
      const lines = document.createDocumentFragment();
      for (; upto < screen.scrolled; upto++) {
        const el = newLine();
        drawLine(el, screen.history[upto - first]!);
        lines.append(el);
      }
      past.append(lines);
    }
    screen.rows.forEach((row, index) => {
      let known = drawn.get(row);
      if (!known) drawn.set(row, (known = { el: newLine(), version: -1 }));
      if (known.version !== row.version) {
        drawLine(known.el, row.spans());
        known.version = row.version;
      }
      if (grid.children[index] !== known.el) grid.insertBefore(known.el, grid.children[index] ?? null);
    });
    while (grid.childElementCount > screen.height) grid.lastElementChild!.remove();
    cursor.hidden = !screen.cursorShown;
    cursor.style.top = area.style.top = `${screen.y * LINE}px`;
    cursor.style.left = area.style.left = `${screen.x}ch`;
    if (following) box.scrollTop = box.scrollHeight;
  };
  const soon = () => {
    frame ||= requestAnimationFrame(draw);
  };
  const onScroll = () => {
    following = box.scrollTop + box.clientHeight > box.scrollHeight - LINE;
  };
  box.addEventListener('scroll', onScroll, { passive: true });
  link.onDraw = soon;
  soon();
  return {
    toEnd: () => {
      following = true;
      soon();
    },
    stop: () => {
      cancelAnimationFrame(frame);
      box.removeEventListener('scroll', onScroll);
      link.onDraw = () => {};
    },
  };
}

function View({ link }: { link: Link }) {
  const box = useRef<HTMLDivElement>(null);
  const past = useRef<HTMLDivElement>(null);
  const grid = useRef<HTMLDivElement>(null);
  const cursor = useRef<HTMLDivElement>(null);
  const probe = useRef<HTMLSpanElement>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  const view = useRef<ReturnType<typeof attach>>(null);

  useEffect(() => {
    const el = box.current!;
    const attached = attach(link, el, past.current!, grid.current!, cursor.current!, area.current!);
    view.current = attached;
    const measure = () => {
      const cell = probe.current!.getBoundingClientRect().width / 100;
      if (!cell || !el.clientHeight) return;
      link.resize(Math.max(20, Math.floor((el.clientWidth - 16) / cell)), Math.max(4, Math.floor((el.clientHeight - 8) / LINE)));
    };
    let timer: ReturnType<typeof setTimeout>;
    // While a panel slides open every step would be another size.
    const observer = new ResizeObserver(() => {
      clearTimeout(timer);
      timer = setTimeout(measure, 80);
    });
    measure();
    observer.observe(el);
    area.current!.focus({ preventScroll: true });
    return () => {
      clearTimeout(timer);
      observer.disconnect();
      attached.stop();
    };
  }, [link]);

  const type = (text: string) => {
    view.current?.toEnd();
    if (!link.type(text)) notify('warn', 'That is too much to type into a terminal at once. Put it in a file.');
  };
  const selected = () => {
    const selection = window.getSelection();
    return selection && !selection.isCollapsed && box.current?.contains(selection.anchorNode) ? selection.toString() : '';
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    // Whatever it is, it is for the terminal and not for the page.
    event.stopPropagation();
    if (event.nativeEvent.isComposing || event.key === 'Process' || event.key === 'Dead') return;
    // F6 is how the keyboard gets out of here, to the rest of the window.
    if (event.key === 'F6' && !event.ctrlKey && !event.altKey) return;
    const command = event.ctrlKey || event.metaKey;
    const key = event.key.toLowerCase();
    if (command && !event.altKey && key === 'c' && (event.shiftKey || selected())) {
      event.preventDefault();
      const text = selected();
      if (!text) return;
      void copyText(text).then((copied) => copied || notify('warn', 'The browser did not allow copying.'));
      window.getSelection()?.removeAllRanges();
      area.current?.focus({ preventScroll: true });
      return;
    }
    // Pasting is an event of its own.
    if ((command && !event.altKey && key === 'v') || (event.shiftKey && event.key === 'Insert')) {
      area.current?.focus({ preventScroll: true });
      return;
    }
    if (event.shiftKey && !command && (event.key === 'PageUp' || event.key === 'PageDown')) {
      event.preventDefault();
      box.current!.scrollBy({ top: (event.key === 'PageUp' ? -1 : 1) * (box.current!.clientHeight - LINE) });
      return;
    }
    const text = keyInput(event, link.screen.appKeys);
    if (text === null) return;
    event.preventDefault();
    area.current?.focus({ preventScroll: true });
    type(text);
  };

  const onPaste = (event: React.ClipboardEvent) => {
    event.preventDefault();
    const text = event.clipboardData.getData('text/plain');
    if (!text) return;
    if (text.length > MAX_WAITING) return void notify('warn', 'That is too much to paste into a terminal. Put it in a file.');
    const { marksPaste } = link.screen;
    const lines = text.trimEnd().split(/\r\n?|\n/).length;
    // What runs now does not know a paste from typing: every line would run at once.
    if (!marksPaste && /[\r\n]/.test(text) && !confirm(`Paste ${lines} line${lines === 1 ? '' : 's'}? Each one runs as soon as it is there.\n\n${text.slice(0, 400)}`)) return;
    type(pasteInput(text, marksPaste));
  };

  return (
    <div
      className="term"
      ref={box}
      tabIndex={-1}
      onKeyDown={onKeyDown}
      onPaste={onPaste}
      onMouseUp={() => {
        if (!selected()) area.current?.focus({ preventScroll: true });
      }}
    >
      <span ref={probe} className="term-probe" aria-hidden="true">
        {'0'.repeat(100)}
      </span>
      <div ref={past} className="term-past" />
      <div className="term-screen">
        <div ref={grid} className="term-grid" />
        <div ref={cursor} className="term-cursor" aria-hidden="true" />
        <textarea
          ref={area}
          aria-label="Terminal"
          rows={1}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          autoCorrect="off"
          // What no key says by itself: composed characters, a phone's keyboard.
          onInput={(event) => {
            if ((event.nativeEvent as InputEvent).isComposing) return;
            const { value } = event.currentTarget;
            event.currentTarget.value = '';
            if (value) type(pasteInput(value, false));
          }}
          onCompositionEnd={(event) => {
            const { value } = event.currentTarget;
            event.currentTarget.value = '';
            if (value) type(pasteInput(value, false));
          }}
        />
      </div>
    </div>
  );
}

export function Terminal({ session, online }: { session: Session; online: boolean }) {
  const link = linkOf(session.id);
  const { phase, connected, reason, problem } = useLink(link);
  useEffect(() => link.show(), [link]);

  if (phase === 'looking') {
    return (
      <Empty icon="terminal" title="Terminal">
        <Spinner />
      </Empty>
    );
  }
  if (phase === 'none' || phase === 'opening') {
    return (
      <Empty icon="terminal" title="A terminal in this session’s folder">
        <p>
          Your own shell on the machine of the worker, with everything your account can do there. It ends when you close it or sign out, or after half an hour that nobody looks at it. The agent is not told what happens in it.
        </p>
        {reason && <Banner kind="error">{reason}</Banner>}
        <Button variant="filled" icon="terminal" busy={phase === 'opening'} disabled={!online || !!session.archived_at} onClick={() => void link.open()}>
          Open a terminal
        </Button>
        {!online ? <p>The worker is offline.</p> : session.archived_at ? <p>This session is archived. Restore it to open a terminal.</p> : null}
      </Empty>
    );
  }
  return (
    <div className="term-frame">
      <View key={session.id} link={link} />
      <div className="term-tools">
        {phase === 'live' && !connected && <span role="status">Connecting…</span>}
        {phase === 'live' && (
          <IconButton
            icon="x"
            label="Close this terminal"
            size={18}
            onClick={() => {
              if (confirm('Close this terminal? What runs in it is ended.')) void attempt(() => link.close());
            }}
          />
        )}
      </div>
      {problem && <Banner kind="warn">{problem}</Banner>}
      {phase === 'ended' && (
        <div className="term-over" role="status">
          <span>This terminal is over: {reason}.</span>
          <Button variant="tonal" icon="terminal" disabled={!online || !!session.archived_at} onClick={() => void link.open()}>
            Open another
          </Button>
        </div>
      )}
    </div>
  );
}
