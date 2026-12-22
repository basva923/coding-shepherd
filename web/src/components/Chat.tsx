// A session's conversation: the trace and the message box. There is no
// header here on purpose — title, state and settings live in the session
// panel on the right, so the conversation gets the full height.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { forget, leftSession, loadOlder, reportRead, useStore, watch } from '../store';
import type { Session, Worker } from '../types';
import { Empty, Icon, Spinner } from '../ui';
import { Composer } from './Composer';
import { TraceView, workingOn } from './Trace';

/** Beyond this many events, what is far above the end is let go of (and not for a handful). */
const MANY = 1200;
const WORTH_IT = 400;
/** Older pages loaded by themselves, until there is something to scroll. */
const FILL = 4;

const bounds = (el: Element) => el.getBoundingClientRect();

/** The last row that begins above `y` (in the window), of those that say where in the trace they are. */
function rowAbove(rows: HTMLCollection, y: number): HTMLElement | null {
  let low = 0;
  let high = rows.length - 1;
  let found: HTMLElement | null = null;
  while (low <= high) {
    const middle = (low + high) >> 1;
    const row = rows[middle] as HTMLElement;
    if (bounds(row).top <= y) {
      if (row.dataset.seq) found = row;
      low = middle + 1;
    } else high = middle - 1;
  }
  return found;
}

/** What the reader has at the top edge, and how far its two ends are from there. */
interface Held {
  seq: number;
  top: number;
  bottom: number;
}

function TracePane({ session, full }: { session: Session; full: boolean }) {
  const trace = useStore((s) => s.traces[session.id]);
  const voiceReady = useStore((s) => s.voice.state === 'ready');
  const scroller = useRef<HTMLDivElement>(null);
  const inner = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const [away, setAway] = useState(false);
  const held = useRef<Held | null>(null);
  const filled = useRef(0);

  useEffect(() => watch(session.id), [session.id]);
  useEffect(() => {
    stick.current = true;
    held.current = null;
    filled.current = 0;
    setAway(false);
    return () => leftSession(session.id);
  }, [session.id]);
  // A conversation that is in front of someone is read: now, and when the
  // window comes back to the front with news in it.
  useEffect(() => {
    const report = () => reportRead(session);
    report();
    document.addEventListener('visibilitychange', report);
    return () => document.removeEventListener('visibilitychange', report);
  }, [session.id, session.news_seq, session.read_seq]);

  const older = useCallback(async () => {
    // When it does not work it is for the reader to try again.
    if (!(await loadOlder(session.id))) filled.current = FILL;
  }, [session.id]);

  // Stay pinned to the newest content unless the reader scrolled away. Then
  // what they look at stays where it is, whatever is added or drawn
  // differently above it: older messages, a picture, the full trace.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !inner.current) return;
    if (stick.current) {
      el.scrollTop = el.scrollHeight;
      return;
    }
    const was = held.current;
    if (!was) return;
    const rows = inner.current.children;
    let row: HTMLElement | null = null;
    for (let low = 0, high = rows.length - 1; low <= high; ) {
      const middle = (low + high) >> 1;
      const at = rows[middle] as HTMLElement;
      // The notes before and after the rows have no place in the trace.
      if (at.dataset.seq ? Number(at.dataset.seq) <= was.seq : middle === 0) {
        if (at.dataset.seq) row = at;
        low = middle + 1;
      } else high = middle - 1;
    }
    if (!row) return;
    // A run of steps that older steps joined begins earlier: its end is what stayed.
    const { top, bottom } = bounds(row);
    const moved = (Number(row.dataset.seq) === was.seq ? top - was.top : bottom - was.bottom) - bounds(el).top;
    if (Math.abs(moved) >= 1) el.scrollTop += moved;
  });

  useEffect(() => {
    const el = scroller.current;
    if (!el || !inner.current || !trace || trace.loading) return;
    // Hundreds of events can be a few lines: without anything to scroll,
    // nobody could get at what came before.
    if (!trace.complete && trace.events.length > 0 && el.scrollHeight <= el.clientHeight && filled.current < FILL) {
      filled.current++;
      void older();
    } else if (stick.current && trace.events.length > MANY) {
      // At the end of a long conversation: what is screens away need not stay.
      const row = rowAbove(inner.current.children, bounds(el).top - 3 * el.clientHeight);
      const seq = Number(row?.dataset.seq ?? 0);
      if (seq && trace.events.findIndex((event) => event.seq >= seq) >= WORTH_IT) forget(session.id, seq);
    }
  }, [trace, older, session.id]);

  const onScroll = useCallback(() => {
    const el = scroller.current;
    if (!el || !inner.current) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    stick.current = distance < 80;
    setAway(distance > 400);
    const edge = bounds(el).top;
    // At the very top it is the first row, which begins below the edge.
    const row = stick.current ? null : (rowAbove(inner.current.children, edge) ?? inner.current.querySelector<HTMLElement>(':scope > [data-seq]'));
    held.current = row && { seq: Number(row.dataset.seq), top: bounds(row).top - edge, bottom: bounds(row).bottom - edge };
    if (el.scrollTop < 200) void older();
  }, [older]);

  const empty = useMemo(() => !trace?.events.some((e) => e.kind === 'user' || e.kind === 'assistant' || e.kind === 'error' || e.kind === 'aside'), [trace?.events]);
  const working = session.state === 'running' || session.state === 'starting';
  const shepherd = session.kind === 'orchestrator';
  return (
    <div className="trace-wrap">
      <div className="trace" ref={scroller} onScroll={onScroll}>
        <div className="trace-inner" ref={inner}>
          {trace && !trace.complete && (
            <div className="note">
              {trace.loading ? (
                'Loading earlier messages…'
              ) : (
                <button type="button" onClick={() => void older()}>
                  Show earlier messages
                </button>
              )}
            </div>
          )}
          {trace && trace.complete && !trace.loading && session.state !== 'starting' && empty && (
            <Empty icon={shepherd ? 'crook' : 'terminal'} title={shepherd ? 'Talk to Shepherd' : 'No messages yet'}>
              {shepherd
                ? 'Tell it what you want done. It starts coding sessions on your workers, follows them, steers them and tells you when one finishes or needs you.'
                : 'Send the first message to start the agent.'}
            </Empty>
          )}
          {trace && <TraceView session={session} trace={trace} full={full} canSpeak={voiceReady} keys />}
          {working && (
            <div className="working">
              <Spinner /> <span>{workingOn(session, trace)}</span>
            </div>
          )}
        </div>
      </div>
      {away && (
        <button
          type="button"
          className="jump"
          onClick={() => {
            stick.current = true;
            scroller.current?.scrollTo({ top: scroller.current.scrollHeight, behavior: 'smooth' });
          }}
        >
          <Icon name="chevron" size={16} /> Latest
        </button>
      )}
    </div>
  );
}

interface Props {
  session: Session;
  worker?: Worker;
  full: boolean;
  onNewSession: (prompt: string) => void;
  onToggleTrace: () => void;
  onShortcuts: () => void;
}

export function Chat({ session, worker, full, onNewSession, onToggleTrace, onShortcuts }: Props) {
  return (
    <div className="chat">
      <TracePane session={session} full={full} />
      <Composer session={session} worker={worker} onNewSession={onNewSession} onToggleTrace={onToggleTrace} onShortcuts={onShortcuts} />
    </div>
  );
}
