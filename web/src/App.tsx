// The shell: navigation drawer on the left, the main area, and — for a
// session — its panel on the right. No app bar anywhere: on narrow screens
// the two side panels become overlays opened by small floating buttons.

import { useEffect, useMemo, useRef, useState } from 'react';
import { api } from './api';
import { nextInQueue, ordered, queue, tabTitle, unread } from './attention';
import { applyTheme, glance, isActive, navigate, sessionPath, setPrefs, useNarrow, usePrefs, useRoute, type Route, type SessionView } from './lib';
import { listen, type Shortcut } from './shortcuts';
import { archiveDone, archiveSessions, attempt, dismiss, getState, keepUnread, markRead, notify, start, useStore } from './store';
import type { Session } from './types';
import { Button, Empty, Icon, IconButton, Spinner } from './ui';
import { currentLive, endLive, interruptLive, muteLive, startLive, useLive } from './voice';
import { Auth, SignInAgain } from './components/Auth';
import { SecretsWanted } from './components/Secrets';
import { Board } from './components/Board';
import { Chat } from './components/Chat';
import { DiffView } from './components/Diff';
import { Files } from './components/Files';
import { Nav, openShepherd, VoiceDock } from './components/Nav';
import { NewSession } from './components/NewSession';
import { Palette, ShortcutHelp, type PaletteAction } from './components/Palette';
import { Projects } from './components/Projects';
import { Routines } from './components/Routines';
import { SessionPanel } from './components/SessionPanel';
import { Settings } from './components/Settings';
import { Skills } from './components/Skills';
import { Terminal } from './components/Terminal';
import { Workers } from './components/Workers';

function Snackbars() {
  const notices = useStore((s) => s.notices);
  return (
    <div className="snackbars" role="status" aria-live="polite">
      {notices.map((notice) => (
        <div key={notice.id} className={`snackbar snackbar-${notice.level}`}>
          <span>{notice.message}</span>
          {notice.action && (
            <button
              type="button"
              className="snackbar-action"
              onClick={() => {
                dismiss(notice.id);
                notice.action?.run();
              }}
            >
              {notice.action.label}
            </button>
          )}
          <IconButton icon="x" label="Dismiss" size={18} onClick={() => dismiss(notice.id)} />
        </div>
      ))}
    </div>
  );
}

/**
 * Says so when the server cannot store anything (its disk is full), for as
 * long as that lasts: what is asked of it meanwhile is refused. And when
 * live updates have been down for a moment (the app keeps working by polling).
 */
function ConnectionStatus() {
  const connection = useStore((s) => s.connection);
  const storageError = useStore((s) => s.storageError);
  const [show, setShow] = useState(false);
  useEffect(() => {
    if (connection !== 'polling') {
      setShow(false);
      return;
    }
    // A blip is not worth mentioning.
    const timer = setTimeout(() => setShow(true), 3000);
    return () => clearTimeout(timer);
  }, [connection]);
  if (storageError) {
    return (
      <div className="status-pill status-pill-error" role="alert">
        <Icon name="alert" size={16} /> {storageError}
      </div>
    );
  }
  if (!show) return null;
  return (
    <div className="status-pill" role="status">
      <Spinner /> Live updates paused — reconnecting
    </div>
  );
}

function Home({ onNew }: { onNew: () => void }) {
  const sessions = useStore((s) => s.sessions);
  // Land on the Shepherd conversation when there is one.
  useEffect(() => {
    const shepherd = Object.values(sessions)
      .filter((s) => s.kind === 'orchestrator' && !s.archived_at)
      .sort((a, b) => b.updated_at - a.updated_at)[0];
    if (shepherd) navigate(sessionPath(shepherd.id));
  }, [sessions]);
  return (
    <div className="page">
      <Empty icon="crook" title="Welcome to Coding Shepherd">
        <p>Tell Shepherd what you want done: it starts coding sessions in your projects, follows them and reports back. Or start a coding session yourself.</p>
        <div className="row">
          <Button variant="filled" icon="crook" onClick={() => void openShepherd()}>
            Talk to Shepherd
          </Button>
          <Button variant="tonal" icon="plus" onClick={onNew}>
            New session
          </Button>
        </div>
      </Empty>
    </div>
  );
}

interface SessionScreenProps {
  route: Extract<Route, { page: 'session' }>;
  panelOpen: boolean;
  closePanel: () => void;
  onNew: (prompt: string) => void;
  onShortcuts: () => void;
  full: boolean;
  setFull: (full: boolean) => void;
}

function SessionScreen({ route, panelOpen, closePanel, onNew, onShortcuts, full, setFull }: SessionScreenProps) {
  const session = useStore((s) => s.sessions[route.id]);
  const worker = useStore((s) => (session ? s.workers[session.worker_id] : undefined));
  const prefs = usePrefs();
  const narrow = useNarrow();

  if (!session) {
    return (
      <main className="main">
        <Empty icon="search" title="This session does not exist">
          It may have been deleted. <a href="#/">Go back</a>
        </Empty>
      </main>
    );
  }
  // Orchestrator conversations have no files of their own.
  const view = session.kind === 'coding' ? route.view : 'chat';
  return (
    <>
      <main className="main">
        <ConnectionStatus />
        {view === 'chat' && <Chat session={session} worker={worker} full={full} onNewSession={onNew} onToggleTrace={() => setFull(!full)} onShortcuts={onShortcuts} />}
        {view === 'files' && <Files session={session} online={!!worker?.online} target={route.file} />}
        {view === 'changes' && <DiffView session={session} />}
        {view === 'terminal' && <Terminal key={session.id} session={session} online={!!worker?.online} />}
      </main>
      <SessionPanel
        session={session}
        worker={worker}
        view={view}
        full={full}
        setFull={setFull}
        collapsed={narrow || prefs.panelCollapsed}
        open={narrow && panelOpen}
        onToggle={() => (narrow ? closePanel() : setPrefs({ panelCollapsed: !prefs.panelCollapsed }))}
      />
    </>
  );
}

/** How much needs you, in the title of the tab: seen from another tab, another window, the taskbar.
 *  A component of its own, so that only this follows every change of every session. */
function TabTitle() {
  const sessions = useStore((s) => s.sessions);
  const needing = useMemo(() => queue(Object.values(sessions)).length, [sessions]);
  useEffect(() => {
    document.title = tabTitle(needing);
    return () => {
      document.title = tabTitle(0);
    };
  }, [needing]);
  return null;
}

/** The sessions in the order the navigation shows them: what needs you first. */
const navOrder = (sessions: Record<string, Session>): Session[] => ordered(Object.values(sessions));

export function App() {
  const auth = useStore((s) => s.auth);
  const route = useRoute();
  const prefs = usePrefs();
  const narrow = useNarrow();
  // The new-session dialog: what it starts with, or closed.
  const [creating, setCreating] = useState<{ prompt: string; project?: string } | null>(null);
  const [navOpen, setNavOpen] = useState(false);
  const [panelOpen, setPanelOpen] = useState(false);
  const [palette, setPalette] = useState(false);
  const [shortcutHelp, setShortcutHelp] = useState(false);
  const [full, setFull] = useState(false);
  const sessionId = route.page === 'session' ? route.id : '';
  // Known a moment after the page: the sessions arrive with the first answer of the server.
  const coding = useStore((s) => s.sessions[sessionId]?.kind === 'coding');

  useEffect(() => {
    applyTheme();
    void start();
  }, []);
  // Overlays close when the page behind them changes.
  useEffect(() => {
    setNavOpen(false);
    setPanelOpen(false);
  }, [route.page, sessionId]);
  useEffect(() => setFull(false), [sessionId]);

  // A voice conversation outlives the page it was started on (`voice/live.ts`),
  // but not its session: it ends when that is archived or deleted, and
  // when the user signs out.
  const live = useLive();
  const liveOver = useStore((s) => !!live && (s.auth !== 'signed-in' || !s.sessions[live.sessionId] || !!s.sessions[live.sessionId]!.archived_at));
  useEffect(() => {
    if (liveOver) endLive();
  }, [liveOver]);

  // Everything the keyboard can do. Kept in a ref so the listener always
  // sees the current page without being attached again on every change.
  const shortcuts = useMemo((): Shortcut[] => {
    // `typing`: from inside the message box, where the next session's box takes over.
    const step = (by: number, typing: boolean) => () => {
      const order = navOrder(getState().sessions);
      if (order.length === 0) return;
      const at = order.findIndex((s) => s.id === sessionId);
      const next = order[(at < 0 ? (by > 0 ? 0 : order.length - 1) : at + by + order.length) % order.length]!;
      if (next.id === sessionId) return;
      if (typing) navigate(sessionPath(next.id));
      else glance(next.id);
    };
    // Archive the open session and go on to the next one, like a mail client.
    const archiveOpen = async () => {
      const session = getState().sessions[sessionId];
      if (!session || session.archived_at) return;
      if (isActive(session.state)) {
        notify('info', 'This session is still busy; stop it or let it finish before archiving it.');
        return;
      }
      const order = navOrder(getState().sessions);
      const at = order.findIndex((s) => s.id === sessionId);
      const next = order.filter((s) => s.id !== sessionId)[Math.max(0, at)] ?? null;
      const done = await attempt(() => archiveSessions({ ids: [sessionId] }));
      if (done?.length) navigate(next ? sessionPath(next.id) : '/');
    };
    // On to whatever needs you next: who waits for you, what failed, what there is to read.
    const nextNeed = () => {
      const next = nextInQueue(Object.values(getState().sessions), sessionId);
      if (next) glance(next.id);
      else notify('info', queue(Object.values(getState().sessions)).length ? 'This is the only session that needs you.' : 'Nothing needs you right now.');
    };
    // Keep the open session on the list, to come back to; pressed again, it is read after all.
    const toggleRead = () => {
      const session = getState().sessions[sessionId];
      if (session) void attempt(() => (unread(session) ? markRead([session.id]) : keepUnread(session)));
    };
    const focusBox = () => document.querySelector<HTMLTextAreaElement>('.composer textarea')?.focus();
    const view = (target: SessionView) => () => coding && navigate(sessionPath(sessionId, target));
    return [
      { keys: 'mod+k', label: 'Go to a session, or do something', group: 'Anywhere', run: () => setPalette(true) },
      { keys: '?', label: 'Show these shortcuts', group: 'Anywhere', run: () => setShortcutHelp(true) },
      { keys: 'n', label: 'New session', group: 'Anywhere', run: () => setCreating({ prompt: '' }) },
      { keys: 'j', label: 'Next session', group: 'Anywhere', run: step(1, false) },
      { keys: 'k', label: 'Previous session', group: 'Anywhere', run: step(-1, false) },
      { keys: 'u', label: 'Next session that needs you', group: 'Anywhere', run: nextNeed },
      { keys: 'alt+ArrowDown', label: 'Next session (also while typing)', group: 'Anywhere', run: step(1, true) },
      { keys: 'alt+ArrowUp', label: 'Previous session (also while typing)', group: 'Anywhere', run: step(-1, true) },
      { keys: '[', label: 'Show or hide the navigation', group: 'Anywhere', run: () => setPrefs({ navCollapsed: !prefs.navCollapsed }) },
      { keys: ']', label: 'Show or hide the session panel', group: 'Anywhere', run: () => setPrefs({ panelCollapsed: !prefs.panelCollapsed }) },
      { keys: 'g s', label: 'Shepherd', group: 'Go to', run: () => void openShepherd() },
      { keys: 'g b', label: 'Board', group: 'Go to', run: () => navigate('/board') },
      { keys: 'g p', label: 'Projects', group: 'Go to', run: () => navigate('/projects') },
      { keys: 'g r', label: 'Routines', group: 'Go to', run: () => navigate('/routines') },
      { keys: 'g w', label: 'Workers', group: 'Go to', run: () => navigate('/workers') },
      { keys: 'g k', label: 'Skills', group: 'Go to', run: () => navigate('/skills') },
      { keys: 'g $', label: 'Spending', group: 'Go to', run: () => navigate('/settings/spending') },
      { keys: 'g ,', label: 'Settings', group: 'Go to', run: () => navigate('/settings') },
      { keys: '/', label: 'Type a message', group: 'In a session', run: focusBox },
      { keys: '1', label: 'Conversation', group: 'In a session', run: view('chat') },
      { keys: '2', label: 'Files', group: 'In a session', run: view('files') },
      { keys: '3', label: 'Changes', group: 'In a session', run: view('changes') },
      { keys: '4', label: 'Terminal', group: 'In a session', run: view('terminal') },
      { keys: 'mod+.', label: 'Stop the current turn', group: 'In a session', run: () => sessionId && void attempt(() => api.post(`/api/sessions/${sessionId}/abort`)) },
      { keys: 't', label: 'Show or hide the full trace', group: 'In a session', run: () => sessionId && setFull((current) => !current) },
      { keys: 'e', label: 'Archive this session and go to the next', group: 'In a session', run: () => sessionId && void archiveOpen() },
      { keys: 'shift+u', label: 'Mark this session unread, or read', group: 'In a session', run: () => sessionId && toggleRead() },
      {
        keys: 'alt+v',
        label: 'Start a voice conversation with this session, or end it (also while typing)',
        group: 'Voice',
        run: () => {
          if (currentLive()?.sessionId === sessionId) endLive();
          else if (sessionId && getState().voice.state === 'ready') startLive(sessionId);
        },
      },
      { keys: 'alt+s', label: 'Stop reading the reply (also while typing)', group: 'Voice', run: () => interruptLive() },
      { keys: 'alt+m', label: 'Turn the microphone off or on (also while typing)', group: 'Voice', run: () => muteLive(!currentLive()?.snapshot.muted) },
      { keys: '1 … 9', label: 'Pick an answer to the agent’s question', group: 'In a session', passive: true },
      { keys: 'shift+a', label: 'Approve the pending request', group: 'In a session', passive: true },
      { keys: 'shift+d', label: 'Deny the pending request', group: 'In a session', passive: true },
      { keys: 'mod+shift+m', label: 'Comment on the selected lines (in a file)', group: 'In a session', passive: true },
      { keys: 'mod+s', label: 'Save the file', group: 'In a session', passive: true },
      { keys: 'mod+f', label: 'Find in the file', group: 'In a session', passive: true },
      { keys: 'mod+h', label: 'Replace in the file', group: 'In a session', passive: true },
      { keys: 'ctrl+g', label: 'Go to a line of the file', group: 'In a session', passive: true },
      { keys: 'mod+/', label: 'Make the selected lines a comment, or not', group: 'In a session', passive: true },
      { keys: 'F2', label: 'Rename or move the file or folder (in the list of files)', group: 'In a session', passive: true },
      { keys: 'Delete', label: 'Delete the file or folder (in the list of files)', group: 'In a session', passive: true },
      { keys: 'F6', label: 'Leave the terminal', group: 'In a session', passive: true },
      { keys: 'Enter', label: 'Send — or steer while the agent works', group: 'Message box', passive: true },
      { keys: 'alt+Enter', label: 'Queue for after the current turn', group: 'Message box', passive: true },
      { keys: 'ArrowUp', label: 'Earlier messages (in an empty box)', group: 'Message box', passive: true },
      { keys: 'Tab', label: 'Complete a slash command or the name of a routine', group: 'Message box', passive: true },
      { keys: '!', label: 'Run a command in the session’s folder (at the start of a line)', group: 'Message box', passive: true },
      { keys: 'mod+v', label: 'Paste a screenshot into the message', group: 'Message box', passive: true },
      { keys: 'Escape', label: 'Leave the message box', group: 'Message box', passive: true },
    ];
  }, [sessionId, coding, prefs.navCollapsed, prefs.panelCollapsed]);
  const table = useRef(shortcuts);
  table.current = shortcuts;
  useEffect(() => (auth === 'signed-in' ? listen(() => table.current) : undefined), [auth]);

  const actions = useMemo((): PaletteAction[] => {
    // What is on screen now, also when the theme follows the system.
    const dark = prefs.theme === 'dark' || (prefs.theme === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches);
    const list: PaletteAction[] = [
      { id: 'a-new', label: 'New session', icon: 'plus', keys: 'n', run: () => setCreating({ prompt: '' }) },
      { id: 'a-shepherd', label: 'Shepherd', detail: 'the orchestrator', icon: 'crook', keys: 'g s', run: () => void openShepherd() },
      { id: 'a-new-shepherd', label: 'New Shepherd conversation', icon: 'crook', run: () => void openShepherd(true) },
      { id: 'a-board', label: 'Board', detail: 'all sessions side by side', icon: 'grid', keys: 'g b', run: () => navigate('/board') },
      { id: 'a-projects', label: 'Projects', detail: 'the folders sessions run in', icon: 'folder', keys: 'g p', run: () => navigate('/projects') },
      { id: 'a-routines', label: 'Routines', detail: 'prompts you keep: a slash away, or on a schedule', icon: 'clock', keys: 'g r', run: () => navigate('/routines') },
      { id: 'a-workers', label: 'Workers', detail: 'the machines they are on', icon: 'server', keys: 'g w', run: () => navigate('/workers') },
      { id: 'a-skills', label: 'Skills', detail: 'how Shepherd works', icon: 'book', keys: 'g k', run: () => navigate('/skills') },
      { id: 'a-spending', label: 'Spending', detail: 'per project, by day and by week', icon: 'chart', keys: 'g $', run: () => navigate('/settings/spending') },
      { id: 'a-secrets', label: 'Secrets', detail: 'keys and passwords your projects need', icon: 'lock', run: () => navigate('/settings/secrets') },
      { id: 'a-settings', label: 'Settings', icon: 'settings', keys: 'g ,', run: () => navigate('/settings') },
      { id: 'a-shortcuts', label: 'Keyboard shortcuts', icon: 'keyboard', keys: '?', run: () => setShortcutHelp(true) },
      {
        id: 'a-next-need',
        label: 'Next session that needs you',
        icon: 'bolt',
        keys: 'u',
        run: () => {
          const next = nextInQueue(Object.values(getState().sessions), sessionId);
          if (next) navigate(sessionPath(next.id));
          else notify('info', 'Nothing else needs you right now.');
        },
      },
      {
        id: 'a-read-all',
        label: 'Mark every finished session as read',
        icon: 'check',
        run: () =>
          void attempt(() =>
            markRead(
              Object.values(getState().sessions)
                .filter((s) => !s.archived_at && s.state !== 'waiting' && s.state !== 'error' && unread(s))
                .slice(0, 1000)
                .map((s) => s.id),
            ),
          ),
      },
      { id: 'a-archive-done', label: 'Archive every finished session that you read', icon: 'archive', run: () => void attempt(() => archiveDone()) },
      { id: 'a-theme', label: `Theme: switch to ${dark ? 'light' : 'dark'}`, icon: 'eye', run: () => setPrefs({ theme: dark ? 'light' : 'dark' }) },
    ];
    if (coding) {
      list.unshift(
        { id: 'a-chat', label: 'This session: conversation', icon: 'chat', keys: '1', run: () => navigate(sessionPath(sessionId)) },
        { id: 'a-files', label: 'This session: files', icon: 'folder', keys: '2', run: () => navigate(sessionPath(sessionId, 'files')) },
        { id: 'a-changes', label: 'This session: changes', icon: 'git', keys: '3', run: () => navigate(sessionPath(sessionId, 'changes')) },
        { id: 'a-terminal', label: 'This session: terminal', icon: 'terminal', keys: '4', run: () => navigate(sessionPath(sessionId, 'terminal')) },
      );
    }
    if (sessionId) {
      list.push({
        id: 'a-unread',
        label: 'This session: mark unread',
        detail: 'to come back to',
        icon: 'bookmark',
        keys: 'shift+u',
        run: () => {
          const session = getState().sessions[sessionId];
          if (session) void attempt(() => keepUnread(session));
        },
      });
    }
    return list;
  }, [sessionId, coding, prefs.theme]);

  if (auth === 'loading') {
    return (
      <div className="auth">
        <Spinner />
        <Snackbars />
      </div>
    );
  }
  if (auth !== 'signed-in') {
    return (
      <>
        <Auth />
        <Snackbars />
      </>
    );
  }

  const openNew = (prompt = '', project?: string) => setCreating({ prompt, project });
  const session = route.page === 'session';
  return (
    <div className="app">
      <TabTitle />
      <Nav route={route} collapsed={narrow || prefs.navCollapsed} open={narrow && navOpen} onNew={() => openNew()} onNavigate={() => setNavOpen(false)} />
      <div
        className={`backdrop ${narrow && (navOpen || panelOpen) ? 'open' : ''}`}
        onClick={() => {
          setNavOpen(false);
          setPanelOpen(false);
        }}
      />
      {session ? (
        <SessionScreen route={route} panelOpen={panelOpen} closePanel={() => setPanelOpen(false)} onNew={openNew} onShortcuts={() => setShortcutHelp(true)} full={full} setFull={setFull} />
      ) : (
        <main className="main">
          <ConnectionStatus />
          {route.page === 'board' && <Board onNew={() => openNew()} />}
          {route.page === 'projects' && <Projects onNew={(project) => openNew('', project)} />}
          {route.page === 'routines' && <Routines />}
          {route.page === 'workers' && <Workers />}
          {route.page === 'skills' && <Skills selected={route.name} />}
          {route.page === 'settings' && <Settings section={route.section} />}
          {route.page === 'home' && <Home onNew={() => openNew()} />}
        </main>
      )}
      {narrow && <IconButton icon="menu" label="Navigation" className="main-float main-float-left" style={{ position: 'fixed' }} onClick={() => setNavOpen(true)} />}
      {/* The navigation is off screen here, and with it its view of the voice conversation. */}
      {narrow && !navOpen && (
        <div className="voice-float">
          <VoiceDock activeId={route.page === 'session' ? route.id : ''} compact />
        </div>
      )}
      {narrow && session && <IconButton icon="panel-right" label="Session" className="main-float main-float-right" style={{ position: 'fixed' }} onClick={() => setPanelOpen(true)} />}
      {creating !== null && <NewSession prompt={creating.prompt} project={creating.project} onClose={() => setCreating(null)} />}
      {palette && <Palette actions={actions} onOpenSession={(id) => navigate(sessionPath(id))} onClose={() => setPalette(false)} />}
      {shortcutHelp && <ShortcutHelp shortcuts={shortcuts} onClose={() => setShortcutHelp(false)} />}
      <SignInAgain />
      <SecretsWanted />
      <Snackbars />
    </div>
  );
}
