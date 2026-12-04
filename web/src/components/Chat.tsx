// A session's conversation: the trace and the message box. There is no
// header here on purpose — title, state and settings live in the session
// panel on the right, so the conversation gets the full height.

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { leftSession, loadOlder, reportRead, useStore, watch } from '../store';
import type { Session, Worker } from '../types';
import { Empty, Icon, Spinner } from '../ui';
import { Composer } from './Composer';
import { TraceView, workingOn } from './Trace';

function TracePane({ session, full }: { session: Session; full: boolean }) {
  const trace = useStore((s) => s.traces[session.id]);
  const voiceReady = useStore((s) => s.voice.state === 'ready');
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const [away, setAway] = useState(false);
  const anchor = useRef<{ height: number; top: number } | null>(null);

  useEffect(() => watch(session.id), [session.id]);
  useEffect(() => {
    stick.current = true;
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

  // Stay pinned to the newest content unless the reader scrolled away.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    if (anchor.current) {
      // Older events were prepended: keep what the reader was looking at in place.
      el.scrollTop = anchor.current.top + (el.scrollHeight - anchor.current.height);
      anchor.current = null;
    } else if (stick.current) {
      el.scrollTop = el.scrollHeight;
    }
  });

  const onScroll = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    stick.current = distance < 80;
    setAway(distance > 400);
    if (el.scrollTop < 200 && trace && !trace.complete && !trace.loading) {
      anchor.current = { height: el.scrollHeight, top: el.scrollTop };
      void loadOlder(session.id);
    }
  }, [session.id, trace]);

  const working = session.state === 'running' || session.state === 'starting';
  const shepherd = session.kind === 'orchestrator';
  return (
    <div className="trace-wrap">
      <div className="trace" ref={scroller} onScroll={onScroll}>
        <div className="trace-inner">
          {trace && !trace.complete && <div className="note">{trace.loading ? 'Loading earlier messages…' : 'Scroll up for earlier messages'}</div>}
          {trace && trace.complete && !trace.loading && session.state !== 'starting' && !trace.events.some((e) => e.kind === 'user' || e.kind === 'assistant' || e.kind === 'error' || e.kind === 'aside') && (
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
