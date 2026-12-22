// The board: every live coding session side by side — of all projects, or of
// the one chosen in the navigation — each with its latest activity and a
// quick reply box: the "watch the whole flock" view.

import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { api } from '../api';
import { boardOrder, groups, needLabel, needs, openQuestion, unread } from '../attention';
import { quickLine } from '../commands';
import { costLabel, isActive, sessionPath, setPrefs, stateLabel, timeAgo, useNear, useNow, usePrefs } from '../lib';
import { archiveDone, archiveSessions, attempt, markRead, useStore, watch } from '../store';
import type { Session } from '../types';
import { Button, Empty, IconButton, Spinner, StateDot } from '../ui';
import { TraceView, workingOn } from './Trace';

/** Only the end of a trace: tiles are for glancing, not reading. */
const TAIL = 60;

/** Pixels from the screen at which a tile starts to follow its session, and at which it stops. */
const NEAR = 300;
const FAR = 900;

const Tile = memo(function Tile({ session }: { session: Session }) {
  const tile = useRef<HTMLElement>(null);
  // What nobody can see is not kept up to date, nor drawn: painting a dozen
  // traces that move is most of what a board costs.
  const near = useNear(tile, NEAR, FAR);
  const trace = useStore((s) => (near ? s.traces[session.id] : undefined));
  const worker = useStore((s) => s.workers[session.worker_id]);
  const project = useStore((s) => (session.project_id ? s.projects[session.project_id] : undefined));
  const [text, setText] = useState('');
  const scroller = useRef<HTMLDivElement>(null);
  const now = useNow();
  useEffect(() => (near ? watch(session.id, TAIL) : undefined), [session.id, near]);
  // A tile always shows the newest activity: it scrolls from its end, which is its 0 (see `.tile-trace`).
  useLayoutEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0;
  });
  const busy = isActive(session.state);
  // The question it waits on, which the tile shows: what is typed here answers it.
  const question = session.state === 'waiting' && trace ? openQuestion(trace.events) : undefined;
  const send = async () => {
    const message = text.trim();
    if (!message) return;
    setText('');
    await attempt(async () => {
      // `!command` runs in the session's folder and `/name` of a routine is its prompt, here as in the conversation.
      const line = await quickLine(session, message);
      if (line === null) return;
      if (question) await api.post(`/api/sessions/${session.id}/answer`, { request_id: question.data.id, answer: line });
      else await api.post(`/api/sessions/${session.id}/messages`, { text: line, mode: busy ? 'steer' : 'enqueue' });
    });
  };
  const cost = costLabel(session);
  const need = needs(session);
  const fresh = unread(session);
  return (
    <article className={`tile tile-${session.state} ${fresh ? 'tile-unread' : ''}`} aria-label={session.title} ref={tile}>
      <div className="tile-head">
        <StateDot state={session.state} offline={!worker?.online} unread={need === 'read'} />
        <a href={`#${sessionPath(session.id)}`} title="Open the session">
          {session.title}
        </a>
        <span className={`state state-${need === 'read' ? 'unread' : session.state}`}>{need ? needLabel[need] : stateLabel[session.state]}</span>
        {/* A glance at a tile is not reading it: that is said here, or by opening or answering it. */}
        {need === 'read' && <IconButton icon="check" size={18} label={`Mark “${session.title}” as read`} onClick={() => void attempt(() => markRead([session.id]))} />}
        {!busy && <IconButton icon="archive" size={18} label={`Archive “${session.title}”`} onClick={() => void attempt(() => archiveSessions({ ids: [session.id] }))} />}
      </div>
      <div className="tile-meta">
        {project?.name ?? worker?.name ?? 'removed project'} · {timeAgo(session.updated_at, now)}
        {cost ? ` · ${cost}` : ''}
      </div>
      <div className="tile-trace" ref={scroller}>
        <div className="tile-rows">
          {trace ? <TraceView session={session} trace={trace} full={false} canSpeak={false} /> : <Spinner />}
          {(session.state === 'running' || session.state === 'starting') && (
            <div className="working">
              <Spinner /> <span>{workingOn(session, trace)}</span>
            </div>
          )}
        </div>
      </div>
      <div className="tile-reply">
        <textarea
          rows={1}
          value={text}
          aria-label={`Message ${session.title}`}
          placeholder={question ? 'Answer…' : busy ? 'Steer…' : 'Reply…'}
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
        <IconButton icon={busy && !question ? 'bolt' : 'send'} label={question ? 'Answer' : busy ? 'Steer' : 'Send'} onClick={send} disabled={!text.trim()} />
      </div>
    </article>
  );
});

export function Board({ onNew }: { onNew: () => void }) {
  const sessions = useStore((s) => s.sessions);
  const projects = useStore((s) => s.projects);
  const prefs = usePrefs();
  const only = projects[prefs.project];
  const shown = useMemo(() => groups(Object.values(sessions), only?.id), [sessions, only]);
  // What "archive done" would archive: the finished sessions of what is shown, that were read.
  const done = shown.done;
  // Who waits for you first, then what is at work, then what there is to read, then what is done.
  const coding = useMemo(() => boardOrder(Object.values(sessions), only?.id).slice(0, 12), [sessions, only]);

  return (
    <div className="board">
      <div className="page-title">
        <h1>Board</h1>
        <span className="muted small">
          {coding.length} session{coding.length === 1 ? '' : 's'}
          {only ? ` in ${only.name}` : ''}
          {shown.attention.length > 0 && (
            <>
              {' · '}
              <strong className="board-needs">
                {shown.attention.length} need{shown.attention.length === 1 ? 's' : ''} you
              </strong>
            </>
          )}
        </span>
        {only && (
          <button type="button" className="link small" onClick={() => setPrefs({ project: '' })}>
            Show all projects
          </button>
        )}
        <span className="spacer" />
        {done.length > 0 && (
          <Button variant="text" icon="archive" onClick={() => void attempt(() => archiveDone(only?.id))}>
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
