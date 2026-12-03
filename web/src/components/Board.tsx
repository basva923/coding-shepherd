// The board: every live coding session side by side — of all projects, or of
// the one chosen in the navigation — each with its latest activity and a
// quick reply box: the "watch the whole flock" view.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { api } from '../api';
import { quickLine } from '../commands';
import { costLabel, isActive, sessionPath, setPrefs, stateLabel, timeAgo, useNow, usePrefs } from '../lib';
import { archiveSessions, attempt, useStore, watch } from '../store';
import type { Session } from '../types';
import { Button, Empty, IconButton, Spinner, StateDot } from '../ui';
import { TraceView, workingOn } from './Trace';

function Tile({ session }: { session: Session }) {
  const trace = useStore((s) => s.traces[session.id]);
  const worker = useStore((s) => s.workers[session.worker_id]);
  const project = useStore((s) => (session.project_id ? s.projects[session.project_id] : undefined));
  const [text, setText] = useState('');
  const scroller = useRef<HTMLDivElement>(null);
  const now = useNow();
  useEffect(() => watch(session.id), [session.id]);
  // A tile always shows the newest activity.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  });
  // Only the tail of the trace: tiles are for glancing, not reading.
  const tail = useMemo(() => (trace ? { ...trace, events: trace.events.slice(-60) } : undefined), [trace]);
  const busy = isActive(session.state);
  const send = async () => {
    const message = text.trim();
    if (!message) return;
    setText('');
    await attempt(async () => {
      // `!command` runs in the session's folder and `/name` of a routine is its prompt, here as in the conversation.
      const line = await quickLine(session, message);
      if (line !== null) await api.post(`/api/sessions/${session.id}/messages`, { text: line, mode: busy && session.state_reason !== 'question' ? 'steer' : 'enqueue' });
    });
  };
  const cost = costLabel(session);
  return (
    <article className={`tile tile-${session.state}`} aria-label={session.title}>
      <div className="tile-head">
        <StateDot state={session.state} offline={!worker?.online} />
        <a href={`#${sessionPath(session.id)}`} title="Open the session">
          {session.title}
        </a>
        <span className={`state state-${session.state}`}>{stateLabel[session.state]}</span>
        {!busy && <IconButton icon="archive" size={18} label={`Archive “${session.title}”`} onClick={() => void attempt(() => archiveSessions({ ids: [session.id] }))} />}
      </div>
      <div className="tile-meta">
        {project?.name ?? worker?.name ?? 'removed project'} · {timeAgo(session.updated_at, now)}
        {cost ? ` · ${cost}` : ''}
      </div>
      <div className="tile-trace" ref={scroller}>
        {tail ? <TraceView session={session} trace={tail} full={false} canSpeak={false} /> : <Spinner />}
        {(session.state === 'running' || session.state === 'starting') && (
          <div className="working">
            <Spinner /> <span>{workingOn(session, trace)}</span>
          </div>
        )}
      </div>
      <div className="tile-reply">
        <textarea
          rows={1}
          value={text}
          aria-label={`Message ${session.title}`}
          placeholder={busy ? 'Steer…' : 'Reply…'}
          disabled={!worker?.online}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              void send();
            }
          }}
        />
        {busy && <IconButton icon="stop" label="Stop" danger onClick={() => attempt(() => api.post(`/api/sessions/${session.id}/abort`))} />}
        <IconButton icon={busy ? 'bolt' : 'send'} label={busy ? 'Steer' : 'Send'} onClick={send} disabled={!text.trim()} />
      </div>
    </article>
  );
}

export function Board({ onNew }: { onNew: () => void }) {
  const sessions = useStore((s) => s.sessions);
  const projects = useStore((s) => s.projects);
  const prefs = usePrefs();
  const only = projects[prefs.project];
  // What "archive done" would archive: the finished sessions of what is shown.
  const done = useMemo(
    () => Object.values(sessions).filter((s) => !s.archived_at && s.kind === 'coding' && (s.state === 'idle' || s.state === 'closed') && (!only || s.project_id === only.id)),
    [sessions, only],
  );
  const coding = useMemo(() => {
    // Sessions that need attention first, then running, then the rest by recency.
    const rank = (s: Session) => (s.state === 'waiting' || s.state === 'error' ? 0 : isActive(s.state) ? 1 : 2);
    return Object.values(sessions)
      .filter((s) => !s.archived_at && s.kind === 'coding' && (!only || s.project_id === only.id))
      .sort((a, b) => rank(a) - rank(b) || b.updated_at - a.updated_at)
      .slice(0, 12);
  }, [sessions, only]);

  return (
    <div className="board">
      <div className="page-title">
        <h1>Board</h1>
        <span className="muted small">
          {coding.length} session{coding.length === 1 ? '' : 's'}
          {only ? ` in ${only.name}` : ''}
        </span>
        {only && (
          <button type="button" className="link small" onClick={() => setPrefs({ project: '' })}>
            Show all projects
          </button>
        )}
        <span className="spacer" />
        {done.length > 0 && (
          <Button variant="text" icon="archive" onClick={() => void attempt(() => archiveSessions(only ? { ids: done.slice(0, 1000).map((s) => s.id) } : { done: true }))}>
            Archive done ({done.length})
          </Button>
        )}
        <Button variant="tonal" icon="plus" onClick={onNew}>
          New session
        </Button>
      </div>
      {coding.length === 0 ? (
        <Empty icon="grid" title="Nothing running">
          Coding sessions appear here side by side. Start one, or ask Shepherd to.
        </Empty>
      ) : (
        <div className="board-grid">
          {coding.map((session) => (
            <Tile key={session.id} session={session} />
          ))}
        </div>
      )}
    </div>
  );
}
