// The session panel: everything about the open session that is not the
// conversation itself — its name and state, which view the main area shows,
// its worker, folder, model and permissions, what it has used, the sessions
// it manages, and the housekeeping actions. It replaces a header, so the
// conversation keeps the full height of the window.

import { useEffect, useState } from 'react';
import { api } from '../api';
import { unread } from '../attention';
import { agentLabel, compact, costLabel, navigate, sessionPath, shortPath, stateLabel, tierLabel, type SessionView } from '../lib';
import { attempt, deleteSession, keepUnread, markRead, patchSession, useStore } from '../store';
import type { Session, Worker } from '../types';
import { Button, IconButton, Segmented, StateDot, Switch, type IconName } from '../ui';

const VIEWS: { id: SessionView; label: string; icon: IconName; hint: string }[] = [
  { id: 'chat', label: 'Chat', icon: 'chat', hint: 'The conversation' },
  { id: 'files', label: 'Files', icon: 'folder', hint: 'Browse and edit the files' },
  { id: 'changes', label: 'Changes', icon: 'git', hint: 'What this session changed' },
  { id: 'terminal', label: 'Terminal', icon: 'terminal', hint: 'Your own shell in this folder' },
];

/** By name alone: four with an icon each do not fit the panel. */
const TABS = VIEWS.map(({ id, label, hint }) => ({ id, label, hint }));

function Title({ session }: { session: Session }) {
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(session.title);
  useEffect(() => setEditing(false), [session.id]);
  const rename = async () => {
    setEditing(false);
    if (title.trim() && title.trim() !== session.title) await attempt(() => patchSession(session.id, { title: title.trim() }));
  };
  if (!editing) {
    return (
      <h1
        title="Click to rename"
        onClick={() => {
          setTitle(session.title);
          setEditing(true);
        }}
      >
        {session.title}
      </h1>
    );
  }
  return (
    <textarea
      aria-label="Session name"
      rows={2}
      value={title}
      autoFocus
      onFocus={(event) => event.target.select()}
      onChange={(event) => setTitle(event.target.value)}
      onBlur={rename}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          void rename();
        }
        if (event.key === 'Escape') setEditing(false);
      }}
    />
  );
}

function ModelControls({ session, worker }: { session: Session; worker?: Worker }) {
  const backend = worker?.info.backends.find((b) => b.name === session.spec.backend);
  const models = backend?.models ?? [];
  const selected = session.spec.model ?? models[0]?.id ?? '';
  const efforts = models.find((m) => m.id === selected)?.efforts ?? [];
  const tiers = models.find((m) => m.id === selected)?.tiers ?? [];
  // Always an explicit choice: "the default" would be ambiguous once switched.
  const tier = tiers.some((t) => t.id === session.spec.context_tier) ? session.spec.context_tier! : (tiers[0]?.id ?? '');
  const serving = session.model && session.model !== selected ? session.model : '';
  const configure = (patch: object) => attempt(() => api.post(`/api/sessions/${session.id}/config`, patch));
  return (
    <>
      <dt>Model</dt>
      <dd className="wrap">
        {models.length === 0 ? (
          (session.model ?? session.spec.model ?? 'default')
        ) : (
          <select className="dense" aria-label="Model" value={selected} onChange={(event) => configure({ model: event.target.value })} disabled={!worker?.online}>
            {models.map((model) => (
              <option key={model.id} value={model.id}>
                {model.name}
                {model.cost ? ` · ${model.cost}` : ''}
              </option>
            ))}
          </select>
        )}
        {serving && <div className="muted small">served by {serving}</div>}
      </dd>
      {efforts.length > 0 && (
        <>
          <dt>Effort</dt>
          <dd>
            <select className="dense" aria-label="Reasoning effort" value={session.spec.effort ?? ''} onChange={(event) => configure({ model: selected, effort: event.target.value })} disabled={!worker?.online}>
              <option value="">default</option>
              {efforts.map((effort) => (
                <option key={effort} value={effort}>
                  {effort}
                </option>
              ))}
            </select>
          </dd>
        </>
      )}
      {tiers.length > 0 && (
        <>
          <dt>Context</dt>
          <dd>
            <select className="dense" aria-label="Context window" value={tier} onChange={(event) => configure({ model: selected, context_tier: event.target.value })} disabled={!worker?.online}>
              {tiers.map((t) => (
                <option key={t.id} value={t.id}>
                  {tierLabel(t)}
                </option>
              ))}
            </select>
          </dd>
        </>
      )}
    </>
  );
}

function Usage({ session }: { session: Session }) {
  const cost = costLabel(session);
  const ratio = session.context_limit ? Math.min(1, session.context_tokens / session.context_limit) : 0;
  return (
    <section className="panel-section">
      <h2>Usage</h2>
      {session.context_limit > 0 && (
        <div title={`Context window: ${session.context_tokens.toLocaleString()} of ${session.context_limit.toLocaleString()} tokens`}>
          <div className="meter">
            <span style={{ width: `${Math.max(2, ratio * 100)}%` }} className={ratio > 0.8 ? 'meter-high' : ''} />
          </div>
          <div className="muted small" style={{ marginTop: 4 }}>
            Context {compact(session.context_tokens)} of {compact(session.context_limit)} tokens
          </div>
        </div>
      )}
      <div className="muted small" title={`${session.cache_read_tokens.toLocaleString()} cached · ${session.reasoning_tokens.toLocaleString()} reasoning`}>
        {compact(session.input_tokens)} in · {compact(session.output_tokens)} out · {session.model_calls} model call{session.model_calls === 1 ? '' : 's'}
        {cost ? ` · ${cost}` : ''}
      </div>
    </section>
  );
}

/** The sessions an orchestrator manages, or the orchestrator a session answers to. */
function Flock({ session }: { session: Session }) {
  const sessions = useStore((s) => s.sessions);
  const children = Object.values(sessions)
    .filter((s) => s.parent_id === session.id && !s.archived_at)
    .sort((a, b) => b.updated_at - a.updated_at);
  const parent = session.parent_id ? sessions[session.parent_id] : undefined;
  if (session.kind === 'orchestrator') {
    return (
      <section className="panel-section">
        <h2>Flock{children.length > 0 ? ` · ${children.length}` : ''}</h2>
        {children.length === 0 ? (
          <div className="muted small">The sessions Shepherd starts or follows appear here.</div>
        ) : (
          <div className="flock">
            {children.map((child) => (
              <a key={child.id} className={`nav-item ${unread(child) ? 'unread' : ''}`} href={`#${sessionPath(child.id)}`} title={unread(child) ? 'Not read yet' : undefined}>
                <StateDot state={child.state} />
                <span className="nav-item-main">
                  <span className="nav-item-title">{child.title}</span>
                  <span className="nav-item-sub">{child.preview || stateLabel[child.state]}</span>
                </span>
              </a>
            ))}
          </div>
        )}
      </section>
    );
  }
  if (!parent) return null;
  return (
    <section className="panel-section">
      <h2>Managed by</h2>
      <div className="flock">
        <a className="nav-item" href={`#${sessionPath(parent.id)}`}>
          <StateDot state={parent.state} />
          <span className="nav-item-main">
            <span className="nav-item-title">{parent.title}</span>
          </span>
        </a>
      </div>
    </section>
  );
}

interface Props {
  session: Session;
  worker?: Worker;
  view: SessionView;
  full: boolean;
  setFull: (full: boolean) => void;
  collapsed: boolean;
  /** Collapse or expand (wide screens), or close the overlay (narrow ones). */
  onToggle: () => void;
  /** Shown as an overlay on narrow screens. */
  open: boolean;
}

export function SessionPanel({ session, worker, view, full, setFull, collapsed, onToggle, open }: Props) {
  const coding = session.kind === 'coding';
  const go = (target: SessionView) => navigate(sessionPath(session.id, target));
  const offline = worker ? !worker.online : true;
  const project = useStore((state) => (session.project_id ? state.projects[session.project_id] : undefined));
  const routine = useStore((state) => (session.routine_id ? state.routines[session.routine_id] : undefined));

  if (collapsed && !open) {
    return (
      <aside className="panel collapsed" aria-label="Session">
        <IconButton icon="panel-right" label="Show the session panel" onClick={onToggle} />
        <StateDot state={session.state} offline={offline} />
        {coding && VIEWS.map((v) => <IconButton key={v.id} icon={v.icon} label={v.label} active={view === v.id} onClick={() => go(v.id)} />)}
      </aside>
    );
  }

  const archive = async () => {
    await attempt(() => patchSession(session.id, { archived: !session.archived_at }));
    if (!session.archived_at) navigate('/');
  };
  const remove = async () => {
    if (!confirm(`Delete "${session.title}" and its whole history? This cannot be undone.`)) return;
    await attempt(() => deleteSession(session.id));
    navigate('/');
  };

  return (
    <aside className={`panel ${open ? 'open' : ''}`} aria-label="Session">
      <div className="panel-head">
        <div className="panel-title">
          <Title session={session} />
          <div className="panel-state">
            <StateDot state={session.state} offline={offline} />
            <span className={`state state-${session.state}`}>
              {stateLabel[session.state]}
              {session.state === 'waiting' && session.state_reason ? `: ${session.state_reason}` : ''}
            </span>
            {session.state === 'error' && session.state_reason && (
              <span className="muted small" title={session.state_reason} style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {session.state_reason}
              </span>
            )}
          </div>
        </div>
        <IconButton icon="panel-right" label="Hide the session panel" onClick={onToggle} />
      </div>
      <div className="panel-scroll">
        {coding && <Segmented label="View" options={TABS} value={view} onChange={go} />}

        <section className="panel-section">
          <h2>Session</h2>
          <dl className="props">
            {coding && (
              <>
                <dt>Project</dt>
                <dd title={project ? project.dir : 'This project was removed'}>{project?.name ?? 'removed'}</dd>
              </>
            )}
            <dt>Worker</dt>
            <dd title={worker ? `${worker.info.hostname} (${worker.online ? 'online' : 'offline'})` : 'This worker was removed'}>
              {worker?.name ?? 'removed'}
              {worker && !worker.online ? ' · offline' : ''}
            </dd>
            {coding && (
              <>
                <dt>Folder</dt>
                <dd title={session.spec.cwd}>
                  {shortPath(session.spec.cwd, worker?.info.home)}
                  {session.spec.worktree ? ' · worktree' : ''}
                </dd>
              </>
            )}
            {session.routine_id && (
              <>
                <dt>Routine</dt>
                <dd title="This session is a run of a routine">{routine ? <a href="#/routines">{routine.name}</a> : 'removed'}</dd>
              </>
            )}
            <dt>Agent</dt>
            <dd>{agentLabel(session.spec.backend)}</dd>
            <ModelControls session={session} worker={worker} />
          </dl>
        </section>

        <section className="panel-section stack">
          {coding && (
            <Switch
              checked={session.spec.permission_mode === 'ask'}
              onChange={(ask) => attempt(() => api.post(`/api/sessions/${session.id}/config`, { permission_mode: ask ? 'ask' : 'auto' }))}
              label="Ask before running tools"
              hint={session.spec.permission_mode === 'ask' ? 'Commands and edits wait for your approval' : 'The agent works autonomously'}
            />
          )}
          <Switch checked={full} onChange={setFull} label="Full trace" hint="Every stored event, including usage and state changes" />
        </section>

        <Usage session={session} />
        <Flock session={session} />

        <section className="panel-section">
          <div className="panel-actions">
            {!session.archived_at && (
              <Button
                variant="text"
                icon="bookmark"
                title={unread(session) ? 'You have read it after all (Shift+U)' : 'Keep it on the list of what needs you, to come back to (Shift+U)'}
                onClick={() => void attempt(() => (unread(session) ? markRead([session.id]) : keepUnread(session)))}
              >
                {unread(session) ? 'Mark read' : 'Mark unread'}
              </Button>
            )}
            <Button variant="text" icon="archive" onClick={archive}>
              {session.archived_at ? 'Unarchive' : 'Archive'}
            </Button>
            <Button variant="text" icon="trash" onClick={remove}>
              Delete
            </Button>
          </div>
          <div className="muted small" style={{ marginTop: 8 }}>
            Started {new Date(session.created_at).toLocaleString()} · {session.last_seq.toLocaleString()} events
            <br />
            <span className="mono">{session.id}</span>
          </div>
        </section>
      </div>
    </aside>
  );
}
