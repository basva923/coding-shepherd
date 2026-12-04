// The message box: multi-line text, slash commands and the prompts of routines,
// pictures, commands for the session's folder (`!`), dictation and live voice.

import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { attach, MAX_PICTURES, PICTURE_TYPES, pictureFiles, release, type Attachment } from '../attachments';
import { openQuestion } from '../attention';
import { appCommands, commandsFor, loadAgentCommands, matching, parseCommand, parseShell, runShell, type CommandContext, type MenuEntry } from '../commands';
import { isActive, modKey, usePrefs, wasGlanced } from '../lib';
import { fillPrompt, kept } from '../prompts';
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
        {group('prompt', 'Your routines')}
        {group('agent', 'The agent')}
        <section>
          <h3>In a coding session</h3>
          <dl className="help-list">
            <div>
              <dt>
                <b>!</b>
                <i>command</i>
              </dt>
              <dd>Run a command in the session's folder yourself. The agent is told what it printed with your next message.</dd>
            </div>
          </dl>
        </section>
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

/** The pictures waiting in each session's message box: like a draft, they stay when another session is looked at. */
const waiting = new Map<string, Attachment[]>();

interface Props {
  session: Session;
  worker?: Worker;
  onNewSession: (prompt: string) => void;
  onToggleTrace: () => void;
  onShortcuts: () => void;
}

export function Composer({ session, worker, onNewSession, onToggleTrace, onShortcuts }: Props) {
  const voice = useStore((s) => s.voice);
  const routines = useStore((s) => s.routines);
  // Every routine is a prompt that can be had here with a slash.
  const prompts = useMemo(() => kept(Object.values(routines)), [routines]);
  const prefs = usePrefs();
  const [text, setText] = useState('');
  const [pictures, setPictures] = useState<Attachment[]>([]);
  const picker = useRef<HTMLInputElement>(null);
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
  // The question the session waits on, as the conversation above shows it:
  // what is typed now answers that question, by name. Nothing else does — a
  // message sent while a question is open is a message.
  const question = useStore((s) => (session.state === 'waiting' ? openQuestion(s.traces[session.id]?.events ?? []) : undefined));
  const waitingOn = question ? 'question' : null;
  // On a touch keyboard Enter is the only way to break a line.
  const enterSends = prefs.enterSends && !window.matchMedia('(pointer: coarse)').matches;

  // Each session keeps its own draft.
  useEffect(() => {
    setText(sessionStorage.getItem(`draft.${session.id}`) ?? '');
    setPictures(waiting.get(session.id) ?? []);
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
  const entries = useMemo(() => commandsFor(session, agentCommands, prompts), [session, agentCommands, prompts]);
  const matches = useMemo(() => (typing ? matching(entries, text) : []), [typing, entries, text]);
  useEffect(() => {
    if (text.startsWith('/') && online) void loadAgentCommands(session.id).then(setAgentCommands);
  }, [text.startsWith('/'), session.id, online]);
  useEffect(() => setSelected(0), [text]);
  useEffect(() => {
    if (!text.startsWith('/')) setMenuDismissed(false);
  }, [text]);

  /** Keep the pictures of this session's box, here and for when it is looked at again. */
  const keep = (list: Attachment[]) => {
    if (list.length) waiting.set(session.id, list);
    else waiting.delete(session.id);
    setPictures(list);
  };

  /** Pictures that were pasted, dropped or chosen join the message. */
  const addPictures = async (files: Blob[]) => {
    const room = MAX_PICTURES - pictures.length;
    if (files.length > room) notify('info', `A message takes at most ${MAX_PICTURES} pictures.`);
    const added: Attachment[] = [];
    for (const file of files.slice(0, Math.max(0, room))) {
      const picture = await attempt(() => attach(file));
      if (picture) added.push(picture);
    }
    if (added.length) keep([...(waiting.get(session.id) ?? []), ...added]);
    input.current?.focus();
  };

  const removePicture = (picture: Attachment) => {
    release([picture]);
    keep(pictures.filter((p) => p.key !== picture.key));
  };

  /** Send a message, with the pictures that wait in the box: they go first, the message names them. */
  const post = async (message: string, mode: Delivery, source = 'user') => {
    const images: string[] = [];
    for (const picture of pictures) images.push((await api.upload<{ id: string }>(`/api/sessions/${session.id}/pictures`, picture.blob)).id);
    await api.post(`/api/sessions/${session.id}/messages`, { text: message, mode, source, images });
    release(pictures);
    keep([]);
  };

  const context: CommandContext = {
    session,
    worker,
    send: (message, mode) => (message.trim() || pictures.length ? post(message.trim(), mode) : Promise.resolve(notify('info', 'Add the message after the command.'))),
    openNewSession: onNewSession,
    toggleFullTrace: onToggleTrace,
    startVoice: () => (voiceReady ? startLive(session.id) : notify('info', 'Enable voice under Settings first.')),
    showHelp: () => setHelp(true),
    showShortcuts: onShortcuts,
  };

  /** Run a command if the text is one. Returns false for an ordinary message. */
  const runCommand = async (message: string, mode: Delivery): Promise<boolean> => {
    // A line for the session's folder, not for the agent.
    if (await runShell(session, message)) return true;
    const command = parseCommand(message);
    if (!command) return false;
    const app = appCommands.find((c) => c.name === command.name && !(c.codingOnly && session.kind !== 'coding'));
    if (app) {
      await app.run(context, command.input);
      return true;
    }
    // A routine's name typed out in full is sent as the prompt it stands for.
    const prompt = entries.find((e) => e.source === 'prompt' && e.name === command.name) && prompts.find((p) => p.name === command.name);
    if (prompt) {
      await post(fillPrompt(prompt, command.input), mode);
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

  /** Answer the question that is open. An answer is words: pictures stay in the box for a message. */
  const answer = async (message: string) => {
    if (!question) return;
    if (!message) return notify('info', 'An answer is text: type it, then send the pictures with your next message.');
    await api.post(`/api/sessions/${session.id}/answer`, { request_id: question.data.id, answer: message });
    if (pictures.length) notify('info', 'An answer is text: the pictures stay here for your next message.');
  };

  const send = async (mode: Delivery, message = text.trim()) => {
    if ((!message && pictures.length === 0) || sending) return;
    setSending(true);
    try {
      if (await runCommand(message, mode)) {
        /* a command of the app, of the agent, or for the session's folder */
      } else if (question) await answer(message);
      else await post(message, mode);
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
    // A routine's prompt that needs nothing more is put in the box as its text,
    // to be read, added to and sent; anything else is completed to its name.
    const prompt = entry.source === 'prompt' && !entry.hint ? prompts.find((p) => p.name === entry.name) : undefined;
    setText(prompt ? fillPrompt(prompt) : `/${entry.name} `);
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

  const steering = busy && !question;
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
        // (A routine's prompt is filled in too: it is sent when it was read.)
        if (event.key === 'Enter' && !entry.hint && entry.source !== 'prompt') void send('enqueue', `/${entry.name}`);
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

  const shell = parseShell(text) !== null || /^!\s*$/.test(text);
  const coding = session.kind === 'coding';
  const hint = dictation
    ? 'Recording… click the microphone again to finish'
    : shell && coding
      ? 'Runs in the session\u2019s folder, as you · the agent is told what it printed with your next message'
      : `${enterSends ? 'Enter to send · Shift+Enter for a new line' : `${modKey}+Enter to send`} · / for commands${coding ? ' · ! to run a command' : ''}`;
  const empty = !text.trim() && pictures.length === 0;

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
              {entry.source === 'prompt' && <span className="chip">yours</span>}
            </button>
          ))}
        </div>
      )}
      {live && <LiveBar snapshot={conversation.snapshot} />}
      <div
        className={`composer ${dictation ? 'composer-recording' : ''} ${shell && coding ? 'composer-shell' : ''}`}
        onDragOver={(event) => {
          if ([...event.dataTransfer.types].includes('Files')) event.preventDefault();
        }}
        onDrop={(event) => {
          const dropped = pictureFiles(event.dataTransfer);
          if (dropped.length === 0) return;
          event.preventDefault();
          void addPictures(dropped);
        }}
      >
        {pictures.length > 0 && (
          <ul className="composer-pictures" aria-label="Pictures to send">
            {pictures.map((picture, index) => (
              <li key={picture.key}>
                <img src={picture.url} alt={`Picture ${index + 1}: ${picture.name}`} />
                <IconButton icon="x" size={14} label={`Remove picture ${index + 1}`} onClick={() => removePicture(picture)} />
              </li>
            ))}
          </ul>
        )}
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
          onPaste={(event) => {
            // A screenshot on the clipboard joins the message; text is pasted as ever.
            const pasted = pictureFiles(event.clipboardData);
            if (pasted.length === 0) return;
            event.preventDefault();
            void addPictures(pasted);
          }}
        />
        <div className="composer-bar">
          <span className="composer-hint">{hint}</span>
          <input
            ref={picker}
            type="file"
            accept={PICTURE_TYPES.join(',')}
            multiple
            hidden
            aria-label="Pictures to add"
            onChange={(event) => {
              const chosen = [...(event.target.files ?? [])];
              event.target.value = '';
              void addPictures(chosen);
            }}
          />
          <IconButton icon="image" label="Add a picture (or paste one)" onClick={() => picker.current?.click()} disabled={!online || pictures.length >= MAX_PICTURES} />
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
              {!(shell && coding) && (
                <Button variant="text" disabled={empty || sending || !online} onClick={() => send('enqueue')} title="Handle this after the current turn (Alt+Enter)">
                  Queue
                </Button>
              )}
              <Button variant="filled" icon={shell && coding ? 'terminal' : 'bolt'} disabled={empty || sending || !online} onClick={() => send('steer')} title={shell && coding ? 'Run this in the session\u2019s folder' : 'Inject into the running turn'}>
                {shell && coding ? 'Run' : 'Steer'}
              </Button>
            </>
          ) : (
            <Button variant="filled" icon={shell && coding ? 'terminal' : 'send'} busy={sending && pictures.length > 0} disabled={empty || sending || !online} onClick={() => send('enqueue')}>
              {shell && coding ? 'Run' : waitingOn === 'question' ? 'Answer' : 'Send'}
            </Button>
          )}
        </div>
      </div>
      {help && <CommandHelp entries={entries} onClose={() => setHelp(false)} />}
    </div>
  );
}
