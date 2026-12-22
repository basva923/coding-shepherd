// The navigation drawer: Shepherd (the orchestrator), the coding sessions
// grouped by what needs attention — of every project, or of the one chosen
// here — full-text search across every transcript, and the app's few
// destinations. It collapses to a narrow rail.

import { memo, useEffect, useMemo, useState } from 'react';
import { api } from '../api';
import { groups, isNew, needLabel, needs, unread } from '../attention';
import { costLabel, isActive, navigate, sessionPath, setPrefs, stateLabel, timeAgo, useNow, usePrefs, type Route } from '../lib';
import { archiveDone, archiveSessions, attempt, createSession, getState, markRead, useStore } from '../store';
import { display } from '../shortcuts';
import type { SearchHit, Session } from '../types';
import { Icon, IconButton, Spinner, StateDot, type IconName } from '../ui';
import { endLive, LIVE_LABEL, muteLive, useLive } from '../voice';

/** `place`: where the session runs (its project), said when the list mixes projects. */
const SessionItem = memo(function SessionItem({ session, active, now, place, mixed, offline }: { session: Session; active: boolean; now: number; place?: string; mixed?: boolean; offline: boolean }) {
  const cost = costLabel(session);
  // Archiving releases the agent, so a session with work in flight keeps its place.
  const archivable = !session.archived_at && !isActive(session.state);
  const need = needs(session);
  // What was not read is bold, as in a mailbox; what was put away is neither.
  const fresh = !session.archived_at && unread(session);
  return (
    <div className="nav-row">
      <a
        className={`nav-item ${active ? 'active' : ''} ${session.archived_at ? 'nav-item-archived' : ''} ${fresh ? 'unread' : ''}`}
        href={`#${sessionPath(session.id)}`}
        title={[need && needLabel[need], place, cost].filter(Boolean).join(' · ')}
      >
        <StateDot state={session.state} offline={offline} unread={need === 'read'} />
        <span className="nav-item-main">
          <span className="nav-item-title">{session.title}</span>
          {/* Said, not only shown: bold and a dot are for the eye. */}
          {(need || fresh) && <span className="said-only">{need ? needLabel[need] : 'Not read yet'}</span>}
          <span className="nav-item-sub">
            {isNew(session) && !session.archived_at && <span className="nav-item-new">New</span>}
            {mixed && place && <span className="nav-item-place">{place}</span>}
            {session.preview || stateLabel[session.state]}
          </span>
        </span>
        <span className="nav-item-time">{timeAgo(session.updated_at, now)}</span>
      </a>
      {archivable && (
        <IconButton className="nav-row-action" icon="archive" size={18} label={`Archive “${session.title}”`} onClick={() => void attempt(() => archiveSessions({ ids: [session.id] }))} />
      )}
    </div>
  );
});

/** Archived sessions are listed so many at a time: there can be thousands. */
const ARCHIVED = 100;

function SearchResults({ query, onPick }: { query: string; onPick: () => void }) {
  const sessions = useStore((s) => s.sessions);
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  useEffect(() => {
    setHits(null);
    // Debounce typing; ignore answers to outdated queries.
    let cancelled = false;
    const timer = setTimeout(async () => {
      const result = await attempt(() => api.get<{ hits: SearchHit[] }>(`/api/search?q=${encodeURIComponent(query)}`));
      if (!cancelled) setHits(result?.hits ?? []);
    }, 180);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [query]);
  if (!hits)
    return (
      <div className="nav-empty">
        <Spinner />
      </div>
    );
  if (hits.length === 0) return <div className="nav-empty">No transcript mentions “{query}”.</div>;
  return (
    <>
      {hits.map((hit) => (
        <a key={`${hit.session_id}-${hit.seq}`} className="nav-item" href={`#${sessionPath(hit.session_id)}`} onClick={onPick}>
          <span className="nav-item-main">
            <span className="nav-item-title">{sessions[hit.session_id]?.title ?? 'Session'}</span>
            <span className="nav-item-sub">{hit.snippet.split(/(\[[^\]]*\])/).map((part, i) => (part.startsWith('[') && part.endsWith(']') ? <mark key={i}>{part.slice(1, -1)}</mark> : part))}</span>
          </span>
          <span className="nav-item-time">{timeAgo(hit.ts)}</span>
        </a>
      ))}
    </>
  );
}

/** Open the Shepherd conversation, starting one if there is none. There is
 *  one: `fresh` starts a new conversation and archives the one that was open
 *  (the server sees to that, and to two tabs asking at once). */
export async function openShepherd(fresh = false) {
  const sessions = Object.values(getState().sessions);
  const existing = sessions.filter((s) => s.kind === 'orchestrator' && !s.archived_at).sort((a, b) => b.updated_at - a.updated_at)[0];
  if (existing && !fresh) {
    navigate(sessionPath(existing.id));
    return;
  }
  const session = await attempt(() => createSession({ kind: 'orchestrator', fresh }));
  if (session) navigate(sessionPath(session.id));
}

/** The live voice conversation, shown while another page is open: it goes
 *  on wherever you look. A click leads back to the session it is with; the
 *  microphone can be turned off and on from here. */
export function VoiceDock({ activeId, compact, onNavigate }: { activeId: string; compact?: boolean; onNavigate?: () => void }) {
  const live = useLive();
  const session = useStore((s) => (live ? s.sessions[live.sessionId] : undefined));
  if (!live || live.sessionId === activeId) return null;
  const { phase, level, error, caption, muted, blocked } = live.snapshot;
  const who = !session ? 'a session' : session.kind === 'orchestrator' ? 'Shepherd' : session.title;
  const label = phase === 'error' ? error || LIVE_LABEL.error : blocked ? 'Open it to hear the reply' : LIVE_LABEL[phase];
  const orb = (
    <span className="live-orb" style={{ transform: `scale(${1 + level * 0.55})` }}>
      <Icon name={phase === 'speaking' ? 'speaker' : muted ? 'mic-off' : 'mic'} size={compact ? 16 : 18} />
    </span>
  );
  const open = () => {
    navigate(sessionPath(live.sessionId));
    onNavigate?.();
  };
  if (compact) {
    return (
      <button type="button" className={`voice-dock compact live-${phase}`} onClick={open} title={`Voice conversation with ${who} — ${label}`} aria-label={`Voice conversation with ${who}`}>
        {orb}
      </button>
    );
  }
  return (
    <div className={`voice-dock live live-${phase}`} role="status" aria-label="Voice conversation">
      <button type="button" className="voice-dock-open" onClick={open} title="Open the conversation">
        {orb}
        <span className="live-text">
          <strong>Talking with {who}</strong>
          <span>{caption && phase !== 'error' ? caption : label}</span>
        </span>
      </button>
      <IconButton icon={muted ? 'mic-off' : 'mic'} label={`Turn the microphone ${muted ? 'on' : 'off'} (${display('alt+m')})`} active={muted} onClick={() => muteLive(!muted)} />
      <IconButton icon="x" label="End voice" onClick={endLive} />
    </div>
  );
}


interface Props {
  route: Route;
  collapsed: boolean;
  /** Shown as an overlay on narrow screens. */
  open: boolean;
  onNew: () => void;
  onNavigate: () => void;
}

export function Nav({ route, collapsed, open, onNew, onNavigate }: Props) {
  const sessions = useStore((s) => s.sessions);
  const workers = useStore((s) => s.workers);
  const projects = useStore((s) => s.projects);
  const connection = useStore((s) => s.connection);
  const prefs = usePrefs();
  const [query, setQuery] = useState('');
  const [archivedOpen, setArchivedOpen] = useState<boolean | null>(null);
  const [archivedShown, setArchivedShown] = useState(ARCHIVED);
  const now = useNow();
  const activeId = route.page === 'session' ? route.id : '';

  const projectList = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name)), [projects]);
  // One project's sessions, or everyone's; a project that is gone shows all.
  const only = projects[prefs.project] ? prefs.project : '';
  const { shepherd, attention, working, done: rest, archived } = useMemo(() => groups(Object.values(sessions), only), [sessions, only]);
  // Showing one project must not hide that another one is waiting for you.
  const elsewhere = useMemo(() => (only ? Object.values(sessions).filter((s) => s.kind === 'coding' && s.project_id !== only && needs(s)).length : 0), [sessions, only]);
  // What "Mark read" would mark: finished turns nobody read. A session that waits or failed stays until it is dealt with.
  const toRead = attention.filter((s) => needs(s) === 'read');
  const shepherdUnread = !!shepherd && unread(shepherd);

  // A project with nothing but history shows it, unless it was closed.
  const showArchived = archivedOpen ?? (!!only && attention.length + working.length + rest.length === 0);
  const offlineWorkers = Object.values(workers).filter((w) => !w.online).length;
  const destinations: { path: string; page: Route['page']; label: string; icon: IconName; badge?: number }[] = [
    { path: '/board', page: 'board', label: 'Board', icon: 'grid' },
    { path: '/projects', page: 'projects', label: 'Projects', icon: 'folder' },
    { path: '/routines', page: 'routines', label: 'Routines', icon: 'clock' },
    { path: '/workers', page: 'workers', label: 'Workers', icon: 'server', badge: offlineWorkers },
    { path: '/skills', page: 'skills', label: 'Skills', icon: 'book' },
    { path: '/settings', page: 'settings', label: 'Settings', icon: 'settings' },
  ];
  const foot = (
    <nav className="nav-foot" aria-label="Pages">
      {destinations.map((d) => (
        <a key={d.path} href={`#${d.path}`} className={`nav-dest ${route.page === d.page ? 'active' : ''}`} title={d.label} aria-label={d.label}>
          <Icon name={d.icon} size={20} />
          {!collapsed || open ? d.label : null}
          {!!d.badge && (
            <span className="badge" title={`${d.badge} offline`}>
              {d.badge}
            </span>
          )}
        </a>
      ))}
    </nav>
  );
  const close = (event: React.MouseEvent) => (event.target as HTMLElement).closest('a') && onNavigate();

  if (collapsed && !open) {
    return (
      <aside className="nav collapsed" aria-label="Navigation" onClick={close}>
        <div className="nav-head">
          <IconButton icon="panel-left" label="Show the navigation" onClick={() => setPrefs({ navCollapsed: false })} />
        </div>
        <div className="nav-actions">
          <button type="button" className="fab" onClick={onNew} title="New session (N)" aria-label="New session">
            <Icon name="plus" size={20} />
          </button>
        </div>
        <div className="nav-scroll">
          <span className="badged">
            <IconButton icon="crook" label={shepherdUnread ? 'Shepherd — not read yet' : 'Shepherd'} active={!!shepherd && shepherd.id === activeId} onClick={() => void openShepherd()} />
            {shepherdUnread && <span className="badge badge-unread" />}
          </span>
          <VoiceDock activeId={activeId} compact />
          {[...attention, ...working].slice(0, 10).map((session) => {
            const need = needs(session);
            return (
              <a key={session.id} className={`rail-session ${session.id === activeId ? 'active' : ''}`} href={`#${sessionPath(session.id)}`} title={`${session.title} — ${need ? needLabel[need] : stateLabel[session.state]}`}>
                <StateDot state={session.state} unread={need === 'read'} />
              </a>
            );
          })}
        </div>
        {foot}
      </aside>
    );
  }

  const mixed = !only && projectList.length > 1;
  const item = (session: Session, offline = !workers[session.worker_id]?.online) => (
    <SessionItem
      key={session.id}
      session={session}
      active={session.id === activeId}
      now={now}
      place={session.project_id ? projects[session.project_id]?.name : undefined}
      mixed={mixed}
      offline={offline}
    />
  );
  const group = (label: string, list: Session[], action?: { label: string; title: string; run: () => Promise<unknown> }) =>
    list.length > 0 && (
      <>
        <div className="nav-label">
          {label} <span>{list.length}</span>
          {action && (
            <button type="button" className="nav-label-action" onClick={() => void attempt(action.run)} title={action.title}>
              {action.label}
            </button>
          )}
        </div>
        {list.map((session) => item(session))}
      </>
    );

  return (
    <aside className={`nav ${open ? 'open' : ''}`} aria-label="Navigation" onClick={close}>
      <div className="nav-head">
        <a className="nav-brand" href="#/">
          <img src="/favicon.svg" alt="" width="24" height="24" />
          <span>Coding Shepherd</span>
          <span className={`conn conn-${connection}`} title={connection === 'live' ? 'Live' : 'Live updates are paused; reconnecting'} />
        </a>
        <IconButton icon="panel-left" label="Collapse the navigation" onClick={() => (open ? onNavigate() : setPrefs({ navCollapsed: true }))} />
      </div>
      <div className="nav-actions">
        <button type="button" className="fab" onClick={onNew} title="New session (N)">
          <Icon name="plus" size={20} /> New session
        </button>
        <label className="search">
          <Icon name="search" size={18} />
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                setQuery('');
                event.currentTarget.blur();
              }
            }}
            placeholder="Search all transcripts"
            type="search"
            aria-label="Search all transcripts"
          />
        </label>
        {projectList.length > 1 && (
          <select className="dense" aria-label="Project" title="Show the sessions of one project" value={only} onChange={(event) => setPrefs({ project: event.target.value })}>
            <option value="">All projects</option>
            {projectList.map((project) => (
              <option key={project.id} value={project.id}>
                {project.name}
              </option>
            ))}
          </select>
        )}
      </div>

      <div className="nav-scroll">
        {query.trim() ? (
          <SearchResults query={query.trim()} onPick={() => setQuery('')} />
        ) : (
          <>
            <div className="nav-shepherd">
              <button
                type="button"
                className={`nav-item ${shepherd && shepherd.id === activeId ? 'active' : ''} ${shepherdUnread ? 'unread' : ''}`}
                onClick={() => void openShepherd().then(onNavigate)}
              >
                <span className="nav-item-icon">
                  <Icon name="crook" size={18} />
                </span>
                <span className="nav-item-main">
                  <span className="nav-item-title">Shepherd</span>
                  {shepherdUnread && <span className="said-only">Not read yet</span>}
                  <span className="nav-item-sub">{shepherd ? shepherd.preview || stateLabel[shepherd.state] : 'Tell it what you want done'}</span>
                </span>
                {shepherd && <StateDot state={shepherd.state} offline={!workers[shepherd.worker_id]?.online} unread={needs(shepherd) === 'read'} />}
              </button>
              <IconButton icon="plus" label="New Shepherd conversation (this one is archived)" onClick={() => void openShepherd(true).then(onNavigate)} />
            </div>
            {elsewhere > 0 && (
              <button type="button" className="nav-label nav-elsewhere" onClick={() => setPrefs({ project: '' })} title="Show all projects">
                Needs you in other projects <span>{elsewhere}</span>
              </button>
            )}
            {group(
              'Needs you',
              attention,
              toRead.length > 0
                ? {
                    label: 'Mark read',
                    title: `Mark the ${toRead.length === 1 ? 'finished session' : `${toRead.length} finished sessions`} as read; what waits for you stays`,
                    run: () => markRead(toRead.slice(0, 1000).map((s) => s.id)),
                  }
                : undefined,
            )}
            {group('Working', working)}
            {group('Done', rest, {
              label: 'Archive all',
              title: only ? 'Archive the finished sessions of this project that you read (you can undo)' : 'Archive every finished session that you read (you can undo)',
              run: () => archiveDone(only),
            })}
            {attention.length + working.length + rest.length === 0 && (
              <div className="nav-empty">{only ? `No sessions in ${projects[only]?.name} right now.` : 'No coding sessions yet. Start one, or ask Shepherd.'}</div>
            )}
            {archived.length > 0 && (
              <>
                <button type="button" className="nav-label" onClick={() => setArchivedOpen(!showArchived)} aria-expanded={showArchived}>
                  Archived <span>{archived.length}</span>
                </button>
                {showArchived && archived.slice(0, archivedShown).map((session) => item(session, false))}
                {showArchived && archived.length > archivedShown && (
                  <button type="button" className="nav-label" onClick={() => setArchivedShown(archivedShown + ARCHIVED)}>
                    Show more <span>{archived.length - archivedShown}</span>
                  </button>
                )}
              </>
            )}
          </>
        )}
      </div>
      <VoiceDock activeId={activeId} onNavigate={onNavigate} />
      {foot}
    </aside>
  );
}
