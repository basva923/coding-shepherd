// The message box: multi-line text, slash commands, dictation and live voice.

import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { appCommands, commandsFor, loadAgentCommands, matching, parseCommand, type CommandContext, type MenuEntry } from '../commands';
import { isActive, modKey, usePrefs, wasGlanced } from '../lib';
import { attempt, notify, useStore } from '../store';
import type { AgentCommand, Delivery, Session, Worker } from '../types';
import { Button, Dialog, Icon, IconButton } from '../ui';
import { Dictation, endLive, interruptLive, LIVE_LABEL, muteLive, startLive, stopSpeaking, useLive, type LiveSnapshot } from '../voice';

/** The live voice conversation with this session. It keeps running when
 *  the page is left (see `voice/live.ts`); the navigation shows it then. */
function LiveBar({ snapshot }: { snapshot: LiveSnapshot }) {
  const speaking = snapshot.phase === 'speaking';
  const label = snapshot.phase === 'error' ? snapshot.error || LIVE_LABEL.error : snapshot.blocked ? 'Tap here to hear the reply' : LIVE_LABEL[snapshot.phase];
  return (
    <div className={`live live-${snapshot.phase}`} role="status" aria-label="Voice conversation">
      {/* The orb is also the way to make it stop talking, for when talking over it does not. */}
      <button type="button" className="live-orb" style={{ transform: `scale(${1 + snapshot.level * 0.55})` }} onClick={interruptLive} title={speaking ? 'Stop reading (S)' : undefined} aria-label={speaking ? 'Stop reading' : 'Voice'}>
        <Icon name={speaking ? 'speaker' : snapshot.muted ? 'mic-off' : 'mic'} size={20} />
      </button>
      <div className="live-text">
        <strong>{label}</strong>
        <span>{snapshot.phase !== 'error' && snapshot.error ? snapshot.error : snapshot.caption}</span>
      </div>
      {snapshot.phase !== 'error' && (
        <IconButton icon={snapshot.muted ? 'mic-off' : 'mic'} label={snapshot.muted ? 'Turn the microphone on (M)' : 'Turn the microphone off (M)'} active={snapshot.muted} onClick={() => muteLive(!snapshot.muted)} />
      )}
      <Button variant="text" onClick={endLive}>
        End voice
      </Button>
    </div>
  );
}

function CommandHelp({ entries, onClose }: { entries: MenuEntry[]; onClose: () => void }) {
  const group = (source: MenuEntry['source'], title: string) => {
    const list = entries.filter((e) => e.source === source);
    return (
      list.length > 0 && (
        <section>
          <h3>{title}</h3>
          <dl className="help-list">
            {list.map((entry) => (
              <div key={entry.name}>
                <dt>
                  <b>/{entry.name}</b>
                  {entry.hint && <i>{entry.hint}</i>}
                </dt>
                <dd>{entry.description}</dd>
              </div>
            ))}
          </dl>
        </section>
      )
    );
  };
  return (
    <Dialog title="Commands" onClose={onClose} wide>
      <div className="help">
        <p className="muted">Type a slash at the start of a message; Tab completes, Enter runs. The keyboard shortcuts are under /shortcuts (or press ?).</p>
        {group('app', 'Coding Shepherd')}
        {group('agent', 'The agent')}
      </div>
    </Dialog>
  );
}

/** What was sent in a session, newest last, for recalling with the up arrow. */
const HISTORY = 30;
const historyKey = (sessionId: string) => `history.${sessionId}`;
function readHistory(sessionId: string): string[] {
  try {
    return JSON.parse(sessionStorage.getItem(historyKey(sessionId)) ?? '[]') as string[];
  } catch {
    return [];
  }
}
function remember(sessionId: string, text: string) {
  const list = readHistory(sessionId).filter((entry) => entry !== text);
  try {
    sessionStorage.setItem(historyKey(sessionId), JSON.stringify([...list, text].slice(-HISTORY)));
  } catch {
    /* not essential */
  }
}

interface Props {
  session: Session;
  worker?: Worker;
  onNewSession: (prompt: string) => void;
  onToggleTrace: () => void;
  onShortcuts: () => void;
}

export function Composer({ session, worker, onNewSession, onToggleTrace, onShortcuts }: Props) {
  const voice = useStore((s) => s.voice);
  const prefs = usePrefs();
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const [dictation, setDictation] = useState<Dictation | null>(null);
  const [transcribing, setTranscribing] = useState(false);
  const conversation = useLive();
  // The conversation may be with another session: it is shown where it belongs.
  const live = conversation?.sessionId === session.id;
  const [help, setHelp] = useState(false);
  const [agentCommands, setAgentCommands] = useState<AgentCommand[]>([]);
  const [selected, setSelected] = useState(0);
  const [menuDismissed, setMenuDismissed] = useState(false);
  /** Position in the history while walking it with the arrow keys; -1 = not walking. */
  const [recalled, setRecalled] = useState(-1);
  const input = useRef<HTMLTextAreaElement>(null);
  const online = !!worker?.online;
  const busy = isActive(session.state);
  const voiceReady = voice.state === 'ready';
  const waitingOn = session.state === 'waiting' ? session.state_reason : null;
  // On a touch keyboard Enter is the only way to break a line.
  const enterSends = prefs.enterSends && !window.matchMedia('(pointer: coarse)').matches;

  // Each session keeps its own draft.
  useEffect(() => {
    setText(sessionStorage.getItem(`draft.${session.id}`) ?? '');
    setAgentCommands([]);
    setRecalled(-1);
    if (!wasGlanced(session.id)) input.current?.focus();
  }, [session.id]);
  useEffect(() => {
    sessionStorage.setItem(`draft.${session.id}`, text);
    const el = input.current;
    if (el) {
      el.style.height = 'auto';
      el.style.height = `${el.scrollHeight}px`;
    }
  }, [text, session.id]);

  // The command menu is open while the first word, starting with a slash, is being typed.
  const typing = /^\/[\w-]*$/.test(text) && !menuDismissed;
  const entries = useMemo(() => commandsFor(session, agentCommands), [session, agentCommands]);
  const matches = useMemo(() => (typing ? matching(entries, text) : []), [typing, entries, text]);
  useEffect(() => {
    if (text.startsWith('/') && online) void loadAgentCommands(session.id).then(setAgentCommands);
  }, [text.startsWith('/'), session.id, online]);
  useEffect(() => setSelected(0), [text]);
  useEffect(() => {
    if (!text.startsWith('/')) setMenuDismissed(false);
  }, [text]);

  const post = async (message: string, mode: Delivery, source = 'user') => {
    await api.post(`/api/sessions/${session.id}/messages`, { text: message, mode, source });
  };

  const context: CommandContext = {
    session,
    worker,
    send: (message, mode) => (message.trim() ? post(message.trim(), mode) : Promise.resolve(notify('info', 'Add the message after the command.'))),
    openNewSession: onNewSession,
    toggleFullTrace: onToggleTrace,
    startVoice: () => (voiceReady ? startLive(session.id) : notify('info', 'Enable voice under Settings first.')),
    showHelp: () => setHelp(true),
    showShortcuts: onShortcuts,
  };

  /** Run a command if the text is one. Returns false for an ordinary message. */
  const runCommand = async (message: string): Promise<boolean> => {
    const command = parseCommand(message);
    if (!command) return false;
    const app = appCommands.find((c) => c.name === command.name && !(c.codingOnly && session.kind !== 'coding'));
    if (app) {
      await app.run(context, command.input);
      return true;
    }
    // The list may not be loaded yet when a command is typed out quickly.
    const known = agentCommands.length ? agentCommands : await loadAgentCommands(session.id);
    const agent = known.find((c) => c.name === command.name);
    if (!agent) return false;
    if (busy && !agent.while_busy) {
      notify('info', `/${agent.name} has to wait until the agent has finished its turn.`);
      return true;
    }
    await api.post(`/api/sessions/${session.id}/command`, { name: command.name, input: command.input });
    return true;
  };

  const send = async (mode: Delivery, message = text.trim()) => {
    if (!message || sending) return;
    setSending(true);
    try {
      if (!(await runCommand(message))) await post(message, mode);
      remember(session.id, message);
      setRecalled(-1);
      setText('');
    } catch (error) {
      notify('error', errorMessage(error));
    } finally {
      setSending(false);
    }
  };

  const complete = (entry: MenuEntry) => {
    setText(`/${entry.name} `);
    setMenuDismissed(true);
    input.current?.focus();
  };

  const toggleDictation = async () => {
    if (dictation) {
      setDictation(null);
      setTranscribing(true);
      const heard = await attempt(() => dictation.stop());
      setTranscribing(false);
      if (heard) setText((current) => (current.trim() ? `${current.trim()} ${heard}` : heard));
      else if (heard === '') notify('info', 'Nothing was heard.');
      input.current?.focus();
      return;
    }
    stopSpeaking();
    const recorder = new Dictation();
    try {
      await recorder.start();
      setDictation(recorder);
    } catch (error) {
      notify('error', errorMessage(error));
    }
  };

  const steering = busy && waitingOn !== 'question';
  const defaultMode: Delivery = steering ? 'steer' : 'enqueue';
  const placeholder = !online
    ? 'The worker is offline'
    : waitingOn === 'question'
      ? 'Type your answer…'
      : busy
        ? 'Steer the agent while it works, or queue a follow-up…'
        : session.kind === 'orchestrator'
          ? 'Tell Shepherd what you want done…'
          : 'Message the agent…';

  /** Walk the history of sent messages; `step` -1 is older, 1 is newer. */
  const recall = (step: number) => {
    const history = readHistory(session.id);
    if (history.length === 0) return false;
    const position = recalled < 0 ? history.length : recalled;
    const next = position + step;
    if (next < 0) return true;
    if (next >= history.length) {
      setRecalled(-1);
      setText('');
      return true;
    }
    setRecalled(next);
    setText(history[next]!);
    return true;
  };

  const onKeyDown = (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (matches.length > 0) {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        setSelected((selected + (event.key === 'ArrowDown' ? 1 : matches.length - 1)) % matches.length);
        return;
      }
      if (event.key === 'Tab' || (event.key === 'Enter' && !event.shiftKey)) {
        event.preventDefault();
        const entry = matches[selected]!;
        // Enter on a command that takes nothing runs it; otherwise fill it in.
        if (event.key === 'Enter' && !entry.hint) void send('enqueue', `/${entry.name}`);
        else complete(entry);
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        setMenuDismissed(true);
        return;
      }
    }
    // The arrows walk earlier messages while the box is empty or still shows one of them.
    if ((event.key === 'ArrowUp' || event.key === 'ArrowDown') && !event.shiftKey && !event.altKey && (text === '' || recalled >= 0)) {
      if (event.key === 'ArrowDown' && recalled < 0) return;
      if (recall(event.key === 'ArrowUp' ? -1 : 1)) event.preventDefault();
      return;
    }
    if (event.key === 'Escape') {
      event.currentTarget.blur();
      return;
    }
    if (event.key !== 'Enter') return;
    const modifier = event.ctrlKey || event.metaKey;
    // Alt+Enter queues a message for after the turn instead of steering it.
    if (event.altKey) {
      event.preventDefault();
      void send('enqueue');
    } else if (enterSends ? !event.shiftKey && !modifier : modifier) {
      event.preventDefault();
      void send(defaultMode);
    }
  };

  const hint = dictation ? 'Recording… click the microphone again to finish' : enterSends ? 'Enter to send · Shift+Enter for a new line · / for commands' : `${modKey}+Enter to send · / for commands`;

  return (
    <div className="composer-wrap">
      {matches.length > 0 && (
        <div className="menu slash-menu" role="listbox" aria-label="Commands">
          {matches.map((entry, index) => (
            <button
              type="button"
              role="option"
              aria-selected={index === selected}
              key={entry.name}
              className={`menu-item ${index === selected ? 'selected' : ''}`}
              ref={index === selected ? (el) => el?.scrollIntoView({ block: 'nearest' }) : undefined}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => complete(entry)}
            >
              <b>/{entry.name}</b>
              {entry.hint && <i>{entry.hint}</i>}
              <span>{entry.description}</span>
              {entry.source === 'agent' && <span className="chip">agent</span>}
            </button>
          ))}
        </div>
      )}
      {live && <LiveBar snapshot={conversation.snapshot} />}
      <div className={`composer ${dictation ? 'composer-recording' : ''}`}>
        <textarea
          ref={input}
          rows={2}
          value={text}
          placeholder={placeholder}
          disabled={!online}
          aria-label="Message"
          onChange={(event) => {
            setRecalled(-1);
            setText(event.target.value);
          }}
          onKeyDown={onKeyDown}
        />
        <div className="composer-bar">
          <span className="composer-hint">{hint}</span>
          {voiceReady && (
            <>
              <IconButton icon="mic" label={dictation ? 'Stop and transcribe' : 'Dictate a message'} className={dictation ? 'recording' : ''} busy={transcribing} onClick={toggleDictation} disabled={!online || !!conversation} />
              <IconButton
                icon="wave"
                label={conversation && !live ? 'Move the voice conversation here' : 'Live voice conversation'}
                active={live}
                onClick={() => (live ? endLive() : startLive(session.id))}
                disabled={!online || !!dictation}
              />
            </>
          )}
          {busy && (
            <Button variant="danger" icon="stop" title={`Stop the current turn (${modKey}+.)`} onClick={() => attempt(() => api.post(`/api/sessions/${session.id}/abort`))}>
              Stop
            </Button>
          )}
          {steering ? (
            <>
              <Button variant="text" disabled={!text.trim() || sending || !online} onClick={() => send('enqueue')} title="Handle this after the current turn (Alt+Enter)">
                Queue
              </Button>
              <Button variant="filled" icon="bolt" disabled={!text.trim() || sending || !online} onClick={() => send('steer')} title="Inject into the running turn">
                Steer
              </Button>
            </>
          ) : (
            <Button variant="filled" icon="send" disabled={!text.trim() || sending || !online} onClick={() => send('enqueue')}>
              {waitingOn === 'question' ? 'Answer' : 'Send'}
            </Button>
          )}
        </div>
      </div>
      {help && <CommandHelp entries={entries} onClose={() => setHelp(false)} />}
    </div>
  );
}
