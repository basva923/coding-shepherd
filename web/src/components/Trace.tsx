// Renders a session's trace: messages, reasoning, tool calls, approvals,
// questions and errors. Consecutive tool calls are folded into one compact
// group so long agent runs stay readable; every row expands to full detail.
//
// What the rows are is worked out in ../trace. Each is drawn by a memoized
// `Row` that is handed only what it shows, so that streaming text into a long
// conversation costs what the last row costs.

import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { clock, duration, filePath, isActive, modKey, navigate, sessionPath, useNow, usePrefs } from '../lib';
import { FileLinks, Markdown } from '../markdown';
import { parseReference, parseWorktreeNote, REVIEW_HEADING } from '../review';
import { chooseWorktree } from '../worktrees';
import { attempt, forkSession, loadEvent, notify, sendMessage, useStore } from '../store';
import { buildItems, previewsOf, type Item, type ToolCall, type Trace as TraceData } from '../trace';
import type { Session, TraceEvent } from '../types';
import { Button, Icon, IconButton, Spinner, type IconName } from '../ui';
import { speak } from '../voice';
import { namedPictures, Picture, tracePicture, type NamedPicture } from './Picture';
import { EditRoutine } from './Routines';

/**
 * The keys of a card that waits for a decision: `onKey` sees what is pressed
 * while nothing is being typed and no dialog is open, and says whether the
 * key was its own. Such a key goes no further: the cards listen before the
 * app's shortcuts (so "2" picks the second answer instead of opening the
 * files), and of several waiting cards only the oldest acts.
 */
function useKeys(enabled: boolean, onKey: (event: KeyboardEvent) => boolean) {
  const handler = useRef(onKey);
  handler.current = onKey;
  useEffect(() => {
    if (!enabled) return;
    const listener = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement;
      if (event.defaultPrevented || event.repeat || event.ctrlKey || event.metaKey || event.altKey) return;
      if (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName) || document.querySelector('.scrim')) return;
      if (handler.current(event)) event.preventDefault();
    };
    window.addEventListener('keydown', listener, true);
    return () => window.removeEventListener('keydown', listener, true);
  }, [enabled]);
}

// ---- tool calls ---------------------------------------------------------------------

const FRIENDLY: Record<string, string> = {
  list_projects: 'Looked at the projects',
  create_project: 'Added a project',
  list_workers: 'Checked the workers',
  list_sessions: 'Listed sessions',
  list_directory: 'Browsed a directory',
  start_session: 'Started a session',
  send_to_session: 'Messaged a session',
  get_session: 'Read a session',
  wait_for_sessions: 'Waited for sessions',
  stop_session: 'Stopped a session',
  decide_permission: 'Decided a permission',
  get_diff: 'Read a diff',
  search_sessions: 'Searched sessions',
  follow_session: 'Followed a session',
  use_skill: 'Used a skill',
  list_forwards: 'Looked at the forwarded ports',
  forward_port: 'Forwarded a port',
  report_intent: 'Stated its intent',
};

function toolIcon(name: string): IconName {
  // Shepherd's own tools, whatever verb they start with.
  if (/_(sessions?|projects?|workers)$/.test(name)) return 'grid';
  if (/bash|shell|powershell|exec|command/i.test(name)) return 'terminal';
  if (/edit|create|write|view|read|file|str_replace|glob|grep/i.test(name)) return 'file';
  if (/session|worker|directory|diff/i.test(name)) return 'grid';
  if (/search|fetch|web/i.test(name)) return 'search';
  return 'bolt';
}

/** The one line that says what a call is about. */
function toolSummary(call: ToolCall): { label: string; detail: string } {
  const args = call.args && typeof call.args === 'object' ? call.args : {};
  const detail = String(args.command ?? args.path ?? args.file_path ?? args.pattern ?? args.query ?? args.url ?? args.message ?? args.prompt ?? args.cwd ?? args.name ?? args.worker ?? '')
    .split('\n')[0]!
    .slice(0, 200);
  const label = call.intent && call.intent !== detail ? call.intent : (FRIENDLY[call.name] ?? call.title ?? call.name);
  return { label, detail };
}

/** How long a running call has been at it: many print nothing for minutes. */
function Elapsed({ since }: { since: number }) {
  const ms = useNow(1000) - since;
  return ms >= 2000 ? <span className="tool-time">{duration(Math.floor(ms / 1000) * 1000).replace('.0', '')}</span> : null;
}

/** What a session that works is doing, for the line below its trace. */
export function workingOn(session: Session, trace?: TraceData): string {
  if (trace?.intent) return trace.intent;
  if (session.state !== 'starting') return 'Working…';
  // A session starts with few events: its worktree is among the first.
  const setup = trace?.events.some((e) => e.kind === 'tool_start' && e.data.name === 'worktree') && !trace.events.some((e) => e.kind === 'tool_end');
  return setup ? 'Setting up the worktree…' : 'Starting the agent…';
}

/** The pictures an event names: what the agent was shown, or what came with a message. */
function Pictures({ sessionId, pictures, what }: { sessionId: string; pictures: NamedPicture[]; what: string }) {
  if (!pictures.length) return null;
  return (
    <div className="trace-pictures">
      {pictures.map((picture, index) => (
        <Picture key={`${picture.id}${index}`} src={tracePicture(sessionId, picture.id)} type={picture.mime} alt={pictures.length > 1 ? `${what} (${index + 1})` : what} className="picture-thumb" />
      ))}
    </div>
  );
}

/**
 * All of a step's event, when the server left the end of a long text out
 * (`seq` 0: it did not). Asked for when the step is opened, and let go of
 * with the opened step.
 */
function useWhole(sessionId: string, seq: number): { data?: Record<string, any>; note: string } {
  const [whole, setWhole] = useState<{ data?: Record<string, any>; note: string }>({ note: 'Loading the rest…' });
  useEffect(() => {
    if (!seq) return;
    let gone = false;
    loadEvent(sessionId, seq).then(
      (event) => gone || setWhole({ data: event.data, note: '' }),
      (error) => gone || setWhole({ note: `The rest could not be loaded: ${errorMessage(error)}` }),
    );
    return () => {
      gone = true;
    };
  }, [sessionId, seq]);
  return seq ? whole : { note: '' };
}

/** What an opened step shows: what the tool was given and what came of it. */
function StepBody({ call, live, running, sessionId }: { call: ToolCall; live?: string; running: boolean; sessionId: string }) {
  const start = useWhole(sessionId, call.cut ? call.seq : 0);
  const end = useWhole(sessionId, call.end?.cut ? call.end.seq : 0);
  const args = start.data ? start.data.args : call.args;
  const result = (end.data as { output?: string; error?: string } | undefined) ?? call.end;
  const output = result ? result.error || result.output : live;
  // Orchestrator tool calls point at sessions; offer to jump there.
  const target = /^(start_session|send_to_session|get_session|stop_session|get_diff|follow_session)$/.test(call.name)
    ? (String(args?.session_id ?? '').match(/ses_[a-z0-9]{20}/)?.[0] ?? result?.output?.match(/ses_[a-z0-9]{20}/)?.[0])
    : undefined;
  return (
    <div className="tool-body">
      <div className="tool-meta">
        <span>{call.name}</span>
        {call.end?.exit_code != null && <span>exit {call.end.exit_code}</span>}
        <span>{clock(call.ts)}</span>
        {target && (
          <button type="button" className="link" onClick={() => navigate(sessionPath(target))}>
            Open session
          </button>
        )}
      </div>
      {args && Object.keys(args).length > 0 && (
        <pre className="tool-args">{typeof args.command === 'string' && Object.keys(args).length <= 2 ? args.command : JSON.stringify(args, null, 2)}</pre>
      )}
      {start.note && <div className="muted small">{start.note}</div>}
      {output ? <pre className="tool-output">{output}</pre> : !running && <div className="muted small">No output</div>}
      {end.note && <div className="muted small">{end.note}</div>}
    </div>
  );
}

const ToolRow = memo(function ToolRow({ call, live, active, sessionId }: { call: ToolCall; live?: string; active: boolean; sessionId: string }) {
  const [open, setOpen] = useState(false);
  const { label, detail } = toolSummary(call);
  // A call without a result is only still running while its turn is: a
  // stopped or failed turn leaves its last call unfinished for good.
  const running = !call.end && active;
  const interrupted = !call.end && !active;
  const failed = call.end && !call.end.ok;
  const took = call.end ? call.end.ts - call.ts : 0;
  return (
    <div className={`tool ${failed ? 'tool-failed' : ''} ${open ? 'tool-open' : ''}`}>
      <button type="button" className="tool-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        <span className="tool-icon">
          <Icon name={toolIcon(call.name)} size={16} />
        </span>
        <span className="tool-label">{label}</span>
        {detail && <code className="tool-detail">{detail}</code>}
        <span className="tool-status">
          {running ? <Spinner /> : interrupted ? <span className="tool-time">interrupted</span> : failed ? <Icon name="x" size={16} /> : <Icon name="check" size={16} />}
          {running && <Elapsed since={call.ts} />}
          {took >= 1000 && <span className="tool-time">{duration(took)}</span>}
        </span>
      </button>
      {open && <StepBody call={call} live={live} running={running} sessionId={sessionId} />}
      {!open && running && live && <pre className="tool-live">{live.slice(-400)}</pre>}
      {/* What the agent saw is what its reader wants to see: shown without opening the step. */}
      {call.end && <Pictures sessionId={sessionId} pictures={namedPictures(call.end.images)} what={detail ? detail.slice(detail.lastIndexOf('/') + 1) : `Picture from ${call.name}`} />}
    </div>
  );
});

/** Of a long run of steps, how many more are drawn at a time. */
const MORE_STEPS = 200;

function ToolGroup({ calls, streaming, active, sessionId }: { calls: ToolCall[]; streaming?: Record<string, string>; active: boolean; sessionId: string }) {
  // Long finished runs collapse to a summary; whatever is running stays visible.
  const COLLAPSE_AT = 6;
  /** The earliest step that is drawn, once the group was opened: later ones join below it. */
  const [from, setFrom] = useState<number | null>(null);
  const opened = from === null ? -1 : calls.findIndex((call) => call.seq >= from);
  const first = opened >= 0 ? opened : calls.length > COLLAPSE_AT ? calls.length - 3 : 0;
  const folded = calls.slice(0, first);
  const failures = folded.length ? calls.filter((c) => c.end && !c.end.ok).length : 0;
  // What is folded away may be what the reader is looking for.
  const hidden = folded.reduce((sum, call) => sum + namedPictures(call.end?.images).length, 0);
  return (
    <div className="tools">
      {folded.length > 0 && (
        <button type="button" className="tools-more" onClick={() => setFrom(calls[Math.max(0, first - MORE_STEPS)]!.seq)}>
          <Icon name="chevron" size={14} />
          {folded.length} earlier steps{failures > 0 ? ` · ${failures} failed` : ''}
          {hidden > 0 ? ` · ${hidden} picture${hidden === 1 ? '' : 's'}` : ''}
        </button>
      )}
      {calls.slice(first).map((call) => (
        <ToolRow key={call.id || call.ts} call={call} live={streaming?.[call.id]} active={active} sessionId={sessionId} />
      ))}
    </div>
  );
}

/** The lines of a command's output that are shown before it is opened: its end. */
const SHELL_LINES = 14;

/**
 * A command the user ran in the session's folder (`!command`): what it
 * printed, as it prints it, and how it ended. It is not part of a turn, so
 * it runs and is stopped on its own.
 */
function ShellCommand({ call, live, sessionId }: { call: ToolCall; live?: string; sessionId: string }) {
  const [all, setAll] = useState(false);
  const command = String(call.args?.command ?? '');
  const running = !call.end;
  const output = (call.end ? call.end.output : (live ?? '')).replace(/\n$/, '');
  const lines = output ? output.split('\n') : [];
  const long = lines.length > SHELL_LINES;
  const code = call.end?.exit_code;
  return (
    <div className={`shell ${call.end && !call.end.ok ? 'shell-failed' : ''}`} role="group" aria-label={`Command: ${command}`}>
      <div className="shell-head">
        <span className="shell-prompt" aria-hidden="true">
          $
        </span>
        <code className="shell-command">{command}</code>
        <span className="tool-status">
          {running ? (
            <>
              <Spinner />
              <Elapsed since={call.ts} />
              <Button variant="text" icon="stop" onClick={() => attempt(() => api.delete(`/api/sessions/${sessionId}/shell/${call.id}`))}>
                Stop
              </Button>
            </>
          ) : (
            <>
              {call.end!.ts - call.ts >= 1000 && <span className="tool-time">{duration(call.end!.ts - call.ts)}</span>}
              {code != null ? <span className={`chip ${code === 0 ? 'chip-ok' : 'chip-bad'}`}>exit {code}</span> : <span className="chip chip-bad">not finished</span>}
            </>
          )}
        </span>
      </div>
      {lines.length > 0 && <pre className="shell-output">{(all ? lines : lines.slice(-SHELL_LINES)).join('\n')}</pre>}
      <div className="msg-meta">
        <Icon name="terminal" size={12} />
        <span title="The agent is told what this printed with your next message">you ran this · {clock(call.ts)}</span>
        {long && (
          <button type="button" className="link" onClick={() => setAll(!all)} aria-expanded={all}>
            {all ? 'Show only the end' : `Show all ${lines.length} lines`}
          </button>
        )}
      </div>
    </div>
  );
}

// ---- other items ---------------------------------------------------------------------

function Reasoning({ text, streaming }: { text: string; streaming?: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <div className={`reasoning ${open ? 'reasoning-open' : ''}`}>
      <button type="button" onClick={() => setOpen(!open)} aria-expanded={open}>
        <Icon name="brain" size={16} />
        <span>{streaming ? 'Thinking…' : 'Reasoning'}</span>
        {!open && <span className="reasoning-peek">{text.replace(/\s+/g, ' ').slice(streaming ? -90 : 0, streaming ? undefined : 90)}</span>}
      </button>
      {open && <div className="reasoning-body">{text}</div>}
    </div>
  );
}

const SOURCE_LABEL: Record<string, string> = { voice: 'spoken', orchestrator: 'from Shepherd', system: 'automatic update', terminal: 'in the terminal', routine: 'from a routine' };

/**
 * The text of a code review, with each `file:line` it names linked to that
 * line. Everything else is shown as it was written.
 */
function ReviewText({ text, sessionId }: { text: string; sessionId: string }) {
  /** The worktree the comments that follow are about: the session's own at first. */
  let worktree = '';
  return (
    <>
      {text.split('\n').map((line, index) => {
        const ref = parseReference(line);
        const where = (worktree = parseWorktreeNote(line) ?? worktree);
        const body = ref ? (
          <a className="file-ref" href={`#${ref.old ? sessionPath(sessionId, 'changes') : filePath(sessionId, ref.path, ref.line)}`} onClick={() => chooseWorktree(sessionId, where)}>
            {line}
          </a>
        ) : line.startsWith('> ') ? (
          <span className="review-quote">{line.slice(2)}</span>
        ) : (
          line
        );
        return (
          <span key={index}>
            {index > 0 && '\n'}
            {body}
          </span>
        );
      })}
    </>
  );
}

/**
 * A message being changed. What was said stays said: the changed message is
 * sent in a fork of the conversation, made above the message, and this
 * session is left as it is.
 */
function EditMessage({ event, sessionId, onClose }: { event: TraceEvent; sessionId: string; onClose: () => void }) {
  const prefs = usePrefs();
  const [text, setText] = useState(String(event.data.text ?? ''));
  const [sending, setSending] = useState(false);
  const pictures = namedPictures(event.data.images);
  const input = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    const el = input.current;
    el?.focus();
    el?.setSelectionRange(el.value.length, el.value.length);
  }, []);
  useEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${el.scrollHeight}px`;
  }, [text]);
  const empty = !text.trim() && pictures.length === 0;
  const send = async () => {
    if (empty || sending) return;
    setSending(true);
    try {
      // The pictures it came with go with it again.
      const again = await Promise.all(pictures.map((picture) => api.blob(tracePicture(sessionId, picture.id), picture.mime)));
      const fork = await forkSession(sessionId, event.seq);
      try {
        await sendMessage(fork.id, text.trim(), 'enqueue', again);
      } catch (error) {
        // The fork is there: the message waits in its box.
        sessionStorage.setItem(`draft.${fork.id}`, text);
        notify('error', errorMessage(error));
      }
      onClose();
      navigate(sessionPath(fork.id));
    } catch (error) {
      notify('error', errorMessage(error));
      setSending(false);
    }
  };
  const enterSends = prefs.enterSends && !window.matchMedia('(pointer: coarse)').matches;
  return (
    <div className="msg msg-user">
      <div className="msg-edit" role="group" aria-label="Edit the message">
        <textarea
          ref={input}
          rows={1}
          value={text}
          aria-label="The message, changed"
          disabled={sending}
          onChange={(change) => setText(change.target.value)}
          onKeyDown={(key) => {
            if (key.nativeEvent.isComposing) return;
            if (key.key === 'Escape') {
              key.preventDefault();
              onClose();
            } else if (key.key === 'Enter' && (enterSends ? !key.shiftKey && !key.ctrlKey && !key.metaKey : key.ctrlKey || key.metaKey)) {
              key.preventDefault();
              void send();
            }
          }}
        />
        <Pictures sessionId={sessionId} pictures={pictures} what="Picture with this message" />
        <div className="msg-edit-bar">
          <span className="msg-edit-hint">
            Sent in a fork of this conversation, made above this message: this session stays as it is, and so do the files. {enterSends ? 'Enter' : `${modKey}+Enter`} sends, Esc
            cancels.
          </span>
          <Button variant="text" onClick={onClose} disabled={sending}>
            Cancel
          </Button>
          <Button variant="filled" icon="fork" onClick={send} busy={sending} disabled={empty}>
            Send in a fork
          </Button>
        </div>
      </div>
    </div>
  );
}

/** Where a fork begins: above it, the trace is a copy of the conversation it was forked from. */
function ForkNote({ from }: { from: string }) {
  const source = useStore((s) => s.sessions[from]);
  return (
    <div className="note note-fork">
      <Icon name="fork" size={14} />
      <span>
        Forked from {source ? <a href={`#${sessionPath(from)}`}>{source.title}</a> : 'a session that is gone'}: the conversation up to here is a copy of it. The files are as they are now, not as
        they were then.
      </span>
    </div>
  );
}

/** `actions`: offer to fork the conversation above the message, and to change it (the page of one session). */
function UserMessage({ event, sessionId, actions }: { event: TraceEvent; sessionId: string; actions: boolean }) {
  const { text, source, mode, command, interrupted } = event.data;
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [editing, setEditing] = useState(false);
  const [forking, setForking] = useState(false);
  if (source === 'system' && command) {
    // The server's own housekeeping, such as compacting a long conversation.
    return <div className="note">{text === '/compact' ? 'The conversation was compacted to keep its context small' : `Automatic: ${text}`}</div>;
  }
  if (source === 'system') {
    // Automatic session updates: one line, expandable.
    const lines = String(text).split('\n').filter((l: string) => l.startsWith('- '));
    return (
      <div className="note note-update">
        <button type="button" onClick={() => setOpen(!open)} aria-expanded={open}>
          <Icon name="bolt" size={14} /> Session update{lines.length > 1 ? `s (${lines.length})` : ''}
        </button>
        {open && <pre>{lines.join('\n') || text}</pre>}
      </div>
    );
  }
  // A message that began a turn has a name: the conversation can be forked above it.
  const forkable = actions && typeof event.data.id === 'string' && !command;
  const fork = async () => {
    setForking(true);
    const made = await attempt(() => forkSession(sessionId, event.seq));
    setForking(false);
    if (made) navigate(sessionPath(made.id));
  };
  if (editing) return <EditMessage event={event} sessionId={sessionId} onClose={() => setEditing(false)} />;
  const keepable = !command && String(text).trim() && source !== 'orchestrator';
  const review = String(text).startsWith(REVIEW_HEADING);
  return (
    <div className={`msg msg-user ${source === 'orchestrator' ? 'msg-orchestrator' : ''} ${command ? 'msg-command' : ''} ${review ? 'msg-review' : ''}`}>
      <div className="bubble">
        {review ? <ReviewText text={text} sessionId={sessionId} /> : text}
        <Pictures sessionId={sessionId} pictures={namedPictures(event.data.images)} what="Picture with this message" />
        <div className="msg-meta">
          {source === 'voice' && <Icon name="mic" size={12} />}
          {source === 'terminal' && <Icon name="terminal" size={12} />}
          {source === 'routine' && <Icon name="clock" size={12} />}
          {SOURCE_LABEL[source] && <span>{SOURCE_LABEL[source]}</span>}
          {interrupted && <span title="Said while the reply was still being read aloud: the agent was told how far it was heard">· interrupting</span>}
          {mode === 'steer' && <span>· steered</span>}
          <span>{clock(event.ts)}</span>
          {(forkable || keepable) && (
            <span className="msg-actions">
              {forkable && <IconButton icon="edit" label="Edit this message" size={14} onClick={() => setEditing(true)} />}
              {forkable && <IconButton icon="fork" label="Fork above this message" size={14} busy={forking} onClick={fork} />}
              {/* What was worth saying once may be worth saying again. */}
              {keepable && <IconButton icon="bookmark" label="Keep as a routine" size={14} onClick={() => setSaving(true)} />}
            </span>
          )}
        </div>
      </div>
      {saving && <EditRoutine prompt={String(text)} onClose={() => setSaving(false)} />}
    </div>
  );
}

function AssistantMessage({ text, ts, streaming, canSpeak }: { text: string; ts?: number; streaming?: boolean; canSpeak: boolean }) {
  return (
    <div className={`msg msg-assistant ${streaming ? 'msg-streaming' : ''}`}>
      <Markdown text={text} />
      {!streaming && (
        <div className="msg-meta msg-actions">
          {ts && <span>{clock(ts)}</span>}
          {canSpeak && (
            <IconButton icon="speaker" label="Read aloud" size={16} onClick={() => void attempt(() => speak(text))} />
          )}
        </div>
      )}
    </div>
  );
}

function Permission({ sessionId, waiting, event, allow, by, open, keys }: { sessionId: string; waiting: boolean; event: TraceEvent; allow?: boolean; by?: string; open: boolean; keys: boolean }) {
  // One of an earlier turn stays what it is when the session waits again.
  const pending = open && waiting;
  const decided = allow !== undefined;
  const decide = (yes: boolean) => attempt(() => api.post(`/api/sessions/${sessionId}/permission`, { request_id: event.data.id, allow: yes }));
  // Shift, so that a stray key press never approves anything.
  useKeys(keys && pending, (key) => {
    if (!key.shiftKey || (key.key !== 'A' && key.key !== 'D')) return false;
    void decide(key.key === 'A');
    return true;
  });
  return (
    <div className={`tcard ${pending ? 'tcard-pending' : ''}`}>
      <div className="tcard-title">
        <Icon name="shield" size={18} />
        <span>{event.data.title || 'Permission requested'}</span>
        {decided && (
          <span className={`chip ${allow ? 'chip-ok' : 'chip-bad'}`}>
            {allow ? 'approved' : 'denied'}
            {by === 'orchestrator' ? ' by Shepherd' : ''}
          </span>
        )}
        {!decided && !pending && <span className="chip">expired</span>}
      </div>
      {event.data.detail && <pre>{event.data.detail}</pre>}
      {pending && (
        <div className="tcard-actions">
          <Button variant="filled" onClick={() => decide(true)} title={keys ? 'Approve (Shift+A)' : undefined}>
            Approve
          </Button>
          <Button variant="outlined" onClick={() => decide(false)} title={keys ? 'Deny (Shift+D)' : undefined}>
            Deny
          </Button>
        </div>
      )}
    </div>
  );
}

/** `by`: who answered — said when it was not you. */
function Question({ sessionId, waiting, event, answer, by, keys }: { sessionId: string; waiting: boolean; event: TraceEvent; answer?: string; by?: string; keys: boolean }) {
  const pending = answer === undefined && waiting;
  const choices: string[] = Array.isArray(event.data.choices) ? event.data.choices.filter((c: unknown) => typeof c === 'string') : [];
  const reply = (text: string) => attempt(() => api.post(`/api/sessions/${sessionId}/answer`, { request_id: event.data.id, answer: text }));
  // The number keys pick an option.
  useKeys(keys && pending && choices.length > 0, (key) => {
    const choice = /^[1-9]$/.test(key.key) && !key.shiftKey ? choices[Number(key.key) - 1] : undefined;
    if (choice === undefined) return false;
    void reply(choice);
    return true;
  });
  return (
    <div className={`tcard ${pending ? 'tcard-pending' : ''}`}>
      <div className="tcard-title">
        <Icon name="sparkle" size={18} />
        <span>The agent asks</span>
      </div>
      <div className="tcard-text">{event.data.question}</div>
      {answer !== undefined ? (
        <div className="tcard-answer">
          {answer}
          {by === 'orchestrator' && <span className="chip">answered by Shepherd</span>}
        </div>
      ) : (
        pending && (
          <>
            {choices.length > 0 && (
              // Options can be whole sentences: one per row, wrapping.
              <div className="choices" role="group" aria-label="Answers">
                {choices.map((choice, index) => (
                  <button type="button" className="choice" key={index} onClick={() => reply(choice)}>
                    {keys && index < 9 && <kbd>{index + 1}</kbd>}
                    <span>{choice}</span>
                  </button>
                ))}
              </div>
            )}
            {event.data.freeform !== false && <span className="muted small">{choices.length ? 'or type an answer below' : 'Type your answer below'}</span>}
          </>
        )
      )}
    </div>
  );
}

/** A side question and its answer: shown in the trace, absent from the agent's context. */
function Aside({ question, answer, error, streaming }: { question: string; answer?: string; error?: string; streaming?: string }) {
  const waiting = answer === undefined && error === undefined;
  return (
    <div className="tcard tcard-aside">
      <div className="tcard-title">
        <Icon name="help" size={18} />
        <span>Side question</span>
        <span className="chip" title="The agent does not remember this question or its answer">
          not in the agent's context
        </span>
      </div>
      <div className="tcard-text aside-question">{question}</div>
      {error !== undefined ? (
        <div className="aside-error">{error}</div>
      ) : waiting && !streaming ? (
        <div className="working">
          <Spinner /> <span>Answering…</span>
        </div>
      ) : (
        <div className={waiting ? 'msg-streaming' : ''}>
          <Markdown text={answer ?? streaming ?? ''} />
        </div>
      )}
    </div>
  );
}

function RawRow({ event }: { event: TraceEvent }) {
  const [open, setOpen] = useState(false);
  const label = event.kind === 'raw' ? event.data.type : event.kind;
  const brief =
    event.kind === 'usage'
      ? `${event.data.model ?? ''} · ${event.data.input} in / ${event.data.output} out${event.data.cache_read ? ` · ${event.data.cache_read} cached` : ''}`
      : event.kind === 'state'
        ? `${event.data.state}${event.data.reason ? ` — ${event.data.reason}` : ''}`
        : event.kind === 'model'
          ? event.data.model
          : event.kind === 'image'
            ? event.data.refused
              ? 'refused'
              : `${event.data.mime} · ${event.data.offset + event.data.bytes} of ${event.data.size} bytes`
          : event.kind === 'title'
            ? event.data.title
            : '';
  return (
    <div className="rawrow">
      <button type="button" onClick={() => setOpen(!open)}>
        <span className="rawrow-seq">#{event.seq}</span>
        <span className="rawrow-kind">{label}</span>
        <span className="rawrow-brief">{brief}</span>
        <span className="rawrow-time">{clock(event.ts)}</span>
      </button>
      {open && <pre>{JSON.stringify(event.data, null, 2)}</pre>}
    </div>
  );
}

interface RowProps {
  item: Item;
  sessionId: string;
  /** What streams into this row, when something does: its text, or that of its calls by their id. */
  text?: string;
  outputs?: Record<string, string>;
  /** The session is at work, for a row that depends on it. */
  active: boolean;
  /** The session waits for its owner, for a row that can be what it waits on. */
  waiting: boolean;
  /** Messages can be forked above, and changed. */
  actions: boolean;
  canSpeak: boolean;
  keys: boolean;
}

/** One row of the trace. `data-seq` says where in the trace it is (see Chat.tsx). */
const Row = memo(function Row(props: RowProps) {
  return (
    <div className="trace-row" data-seq={props.item.seq}>
      <Content {...props} />
    </div>
  );
});

function Content({ item, sessionId, text = '', outputs, active, waiting, actions, canSpeak, keys }: RowProps) {
  switch (item.type) {
    case 'user':
      return <UserMessage event={item.event} sessionId={sessionId} actions={actions} />;
    case 'assistant':
      return <AssistantMessage text={item.text} ts={item.ts} canSpeak={canSpeak} />;
    case 'reasoning':
      return <Reasoning text={item.text} />;
    case 'preview':
      return item.bucket === 'assistant' ? <AssistantMessage text={text} streaming canSpeak={false} /> : <Reasoning text={text} streaming={item.live} />;
    case 'tools':
      return <ToolGroup calls={item.calls} streaming={outputs} active={active} sessionId={sessionId} />;
    case 'shell':
      return <ShellCommand call={item.call} live={text} sessionId={sessionId} />;
    case 'permission':
      return <Permission sessionId={sessionId} waiting={waiting} event={item.event} allow={item.allow} by={item.by} open={item.open} keys={keys} />;
    case 'question':
      return <Question sessionId={sessionId} waiting={waiting} event={item.event} answer={item.answer} by={item.by} keys={keys} />;
    case 'aside':
      return <Aside question={item.question} answer={item.answer} error={item.error} streaming={text} />;
    case 'error':
      return (
        <div className="tcard tcard-error" role="alert">
          <div className="tcard-title">
            <Icon name="alert" size={18} />
            <span>Error</span>
          </div>
          <div className="tcard-text">{item.event.data.message}</div>
        </div>
      );
    case 'note':
      return <div className="note">{item.text}</div>;
    case 'fork':
      return <ForkNote from={item.from} />;
    case 'output':
      return (
        <div className="command-output">
          <b>/{item.command}</b>
          <pre>{item.text}</pre>
        </div>
      );
    case 'raw':
      return <RawRow event={item.event} />;
  }
}

/** What streams into a row. */
function streamed(item: Item, streaming: TraceData['streaming']): string | undefined {
  if (item.type === 'preview') return streaming[item.bucket][item.id];
  if (item.type === 'shell') return item.call.end ? undefined : streaming.tool[item.call.id];
  if (item.type === 'aside') return streaming.aside[item.id];
  return undefined;
}

interface TraceViewProps {
  session: Session;
  trace: TraceData;
  full: boolean;
  canSpeak: boolean;
  /** Whether the keyboard decides requests and picks answers here: only where one session is on screen. */
  keys?: boolean;
}

export const TraceView = memo(function TraceView({ session, trace, full, canSpeak, keys = false }: TraceViewProps) {
  const { events, streaming } = trace;
  const previews = previewsOf(streaming);
  const items = useMemo(() => buildItems(events, previews, full), [events, previews, full]);
  const coding = session.kind === 'coding';
  const active = isActive(session.state);
  const waiting = session.state === 'waiting';
  return (
    // In a coding session, a `file:line` the agent mentions opens that line.
    <FileLinks.Provider value={coding ? session.id : null}>
      {items.map((item) => {
        const running = item.type === 'tools' && item.running;
        return (
          <Row
            key={item.key}
            item={item}
            sessionId={session.id}
            text={streamed(item, streaming)}
            outputs={running ? streaming.tool : undefined}
            active={running && active}
            waiting={waiting && (item.type === 'permission' || item.type === 'question')}
            actions={keys && coding}
            canSpeak={canSpeak}
            keys={keys}
          />
        );
      })}
    </FileLinks.Provider>
  );
});
