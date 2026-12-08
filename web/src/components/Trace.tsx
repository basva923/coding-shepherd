// Renders a session's trace: messages, reasoning, tool calls, approvals,
// questions and errors. Consecutive tool calls are folded into one compact
// group so long agent runs stay readable; every row expands to full detail.

import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { openPermissions } from '../attention';
import { clock, duration, filePath, isActive, modKey, navigate, sessionPath, useNow, usePrefs } from '../lib';
import { FileLinks, Markdown } from '../markdown';
import { parseReference, parseWorktreeNote, REVIEW_HEADING } from '../review';
import { chooseWorktree } from '../worktrees';
import { attempt, forkSession, notify, previewKey, sendMessage, useStore, type Trace as TraceData } from '../store';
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

interface ToolCall {
  id: string;
  name: string;
  title?: string;
  intent?: string;
  args: any;
  ts: number;
  end?: { ok: boolean; output: string; error?: string; exit_code?: number | null; ts: number; pictures: NamedPicture[] };
}

type Item =
  | { type: 'user'; key: string; event: TraceEvent }
  | { type: 'assistant'; key: string; text: string; ts?: number; streaming?: boolean }
  | { type: 'reasoning'; key: string; text: string; streaming?: boolean }
  | { type: 'tools'; key: string; calls: ToolCall[] }
  | { type: 'shell'; key: string; call: ToolCall }
  | { type: 'permission'; key: string; event: TraceEvent; decision?: { allow: boolean; by: string }; open: boolean }
  | { type: 'question'; key: string; event: TraceEvent; answer?: string; by?: string }
  | { type: 'aside'; key: string; question: string; answer?: string; error?: string; streaming?: string }
  | { type: 'error'; key: string; event: TraceEvent }
  | { type: 'note'; key: string; text: string }
  | { type: 'fork'; key: string; from: string }
  | { type: 'output'; key: string; command: string; text: string }
  | { type: 'raw'; key: string; event: TraceEvent };

/** Kinds that only matter when inspecting the full trace. */
const BOOKKEEPING = new Set(['usage', 'cost', 'state', 'title', 'model', 'raw', 'permission_done', 'question_done', 'aside_done', 'image']);

function buildItems(trace: TraceData, full: boolean): Item[] {
  const items: Item[] = [];
  const calls = new Map<string, ToolCall>();
  const decisions = new Map<string, { allow: boolean; by: string }>();
  const answers = new Map<string, { answer: string; by?: string }>();
  const asides = new Map<string, { text?: string; error?: string }>();
  const undecided = openPermissions(trace.events);
  for (const event of trace.events) {
    // A request the agent withdrew was not decided: it expired.
    if (event.kind === 'permission_done' && !event.data.expired) decisions.set(event.data.id, { allow: event.data.allow, by: event.data.by });
    if (event.kind === 'question_done') answers.set(event.data.id, { answer: event.data.answer, by: event.data.by });
    if (event.kind === 'aside_done') asides.set(event.data.id, { text: event.data.text ?? undefined, error: event.data.error ?? undefined });
  }
  // Text that is still streaming in stands where it began: after the events
  // there were then, before what was stored since (a thought between two tool
  // calls stays between them).
  const previews: { after: number; item: Item }[] = [];
  for (const [id, text] of Object.entries(trace.streaming.reasoning)) {
    const key = previewKey('reasoning', id);
    previews.push({ after: trace.streaming.after[key] ?? Infinity, item: { type: 'reasoning', key, text, streaming: true } });
  }
  for (const [id, text] of Object.entries(trace.streaming.assistant)) {
    const key = previewKey('assistant', id);
    if (text) previews.push({ after: trace.streaming.after[key] ?? Infinity, item: { type: 'assistant', key, text, streaming: true } });
  }
  previews.sort((a, b) => a.after - b.after);
  let placed = 0;
  for (const event of trace.events) {
    for (; placed < previews.length && previews[placed]!.after < event.seq; placed++) items.push(previews[placed]!.item);
    const key = `e${event.seq}`;
    const d = event.data;
    switch (event.kind) {
      case 'tool_start': {
        const call: ToolCall = { id: d.id, name: d.name, title: d.title ?? undefined, intent: d.intent ?? undefined, args: d.args, ts: event.ts };
        calls.set(call.id, call);
        // A command the user ran themselves is theirs, not one of the agent's steps.
        if (d.by === 'user') {
          items.push({ type: 'shell', key, call });
          break;
        }
        const last = items[items.length - 1];
        if (last?.type === 'tools') last.calls.push(call);
        else items.push({ type: 'tools', key, calls: [call] });
        break;
      }
      case 'tool_end': {
        const call = calls.get(d.id);
        if (call) call.end = { ok: d.ok, output: d.output ?? '', error: d.error ?? undefined, exit_code: d.exit_code, ts: event.ts, pictures: namedPictures(d.images) };
        break;
      }
      case 'user':
        items.push({ type: 'user', key, event });
        break;
      case 'assistant':
        items.push({ type: 'assistant', key, text: d.text, ts: event.ts });
        break;
      case 'reasoning':
        items.push({ type: 'reasoning', key, text: d.text });
        break;
      case 'permission':
        items.push({ type: 'permission', key, event, decision: decisions.get(d.id), open: undecided.has(d.id) });
        break;
      case 'question':
        items.push({ type: 'question', key, event, answer: answers.get(d.id)?.answer, by: answers.get(d.id)?.by });
        break;
      case 'aside': {
        const done = asides.get(d.id);
        items.push({ type: 'aside', key, question: d.question, answer: done?.text, error: done?.error, streaming: done ? undefined : (trace.streaming.aside[d.id] ?? '') });
        break;
      }
      case 'error':
        items.push({ type: 'error', key, event });
        break;
      case 'info':
        // What a slash command printed.
        if (d.sub === 'command') items.push({ type: 'output', key, command: d.command, text: d.text });
        // Where a fork's copy of another conversation ends and its own begins.
        else if (d.sub === 'fork') items.push({ type: 'fork', key, from: String(d.session ?? '') });
        // Backend chatter ("Disabled tools: …") is only for the full trace.
        else if (full || d.sub !== 'info') items.push({ type: 'note', key, text: d.text });
        break;
      default:
        break;
    }
    if (full && BOOKKEEPING.has(event.kind)) items.push({ type: 'raw', key: `${key}r`, event });
  }
  for (; placed < previews.length; placed++) items.push(previews[placed]!.item);
  // A thought that something stored has followed is no longer being thought.
  let followed = false;
  for (let index = items.length - 1; index >= 0; index--) {
    const item = items[index]!;
    const preview = (item.type === 'reasoning' || item.type === 'assistant') && item.streaming;
    if (item.type === 'reasoning' && preview && followed) items[index] = { ...item, streaming: false };
    if (!preview && item.type !== 'raw' && item.type !== 'note' && item.type !== 'fork') followed = true;
  }
  return items;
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

function ToolRow({ call, live, active, sessionId }: { call: ToolCall; live?: string; active: boolean; sessionId: string }) {
  const [open, setOpen] = useState(false);
  const { label, detail } = toolSummary(call);
  // A call without a result is only still running while its turn is: a
  // stopped or failed turn leaves its last call unfinished for good.
  const running = !call.end && active;
  const interrupted = !call.end && !active;
  const failed = call.end && !call.end.ok;
  const output = call.end ? call.end.error || call.end.output : live;
  const took = call.end ? call.end.ts - call.ts : 0;
  // Orchestrator tool calls point at sessions; offer to jump there.
  const target = /^(start_session|send_to_session|get_session|stop_session|get_diff|follow_session)$/.test(call.name)
    ? (String(call.args?.session_id ?? '').match(/ses_[a-z0-9]{20}/)?.[0] ?? call.end?.output.match(/ses_[a-z0-9]{20}/)?.[0])
    : undefined;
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
      {open && (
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
          {call.args && Object.keys(call.args).length > 0 && (
            <pre className="tool-args">{typeof call.args.command === 'string' && Object.keys(call.args).length <= 2 ? call.args.command : JSON.stringify(call.args, null, 2)}</pre>
          )}
          {output ? <pre className="tool-output">{output}</pre> : !running && <div className="muted small">No output</div>}
        </div>
      )}
      {!open && running && live && <pre className="tool-live">{live.slice(-400)}</pre>}
      {/* What the agent saw is what its reader wants to see: shown without opening the step. */}
      {call.end && <Pictures sessionId={sessionId} pictures={call.end.pictures} what={detail ? detail.slice(detail.lastIndexOf('/') + 1) : `Picture from ${call.name}`} />}
    </div>
  );
}

function ToolGroup({ calls, streaming, active, sessionId }: { calls: ToolCall[]; streaming: Record<string, string>; active: boolean; sessionId: string }) {
  // Long finished runs collapse to a summary; whatever is running stays visible.
  const COLLAPSE_AT = 6;
  const [expanded, setExpanded] = useState(false);
  const failures = calls.filter((c) => c.end && !c.end.ok).length;
  const collapsed = !expanded && calls.length > COLLAPSE_AT;
  const visible = collapsed ? calls.slice(-3) : calls;
  // What is folded away may be what the reader is looking for.
  const hidden = collapsed ? calls.slice(0, -3).reduce((sum, call) => sum + (call.end?.pictures.length ?? 0), 0) : 0;
  return (
    <div className="tools">
      {collapsed && (
        <button type="button" className="tools-more" onClick={() => setExpanded(true)}>
          <Icon name="chevron" size={14} />
          {calls.length - visible.length} earlier steps{failures > 0 ? ` · ${failures} failed` : ''}
          {hidden > 0 ? ` · ${hidden} picture${hidden === 1 ? '' : 's'}` : ''}
        </button>
      )}
      {visible.map((call) => (
        <ToolRow key={call.id || call.ts} call={call} live={streaming[call.id]} active={active} sessionId={sessionId} />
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

function Permission({ session, event, decision, open, keys }: { session: Session; event: TraceEvent; decision?: { allow: boolean; by: string }; open: boolean; keys: boolean }) {
  // One of an earlier turn stays what it is when the session waits again.
  const pending = open && session.state === 'waiting';
  const decide = (allow: boolean) => attempt(() => api.post(`/api/sessions/${session.id}/permission`, { request_id: event.data.id, allow }));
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
        {decision && (
          <span className={`chip ${decision.allow ? 'chip-ok' : 'chip-bad'}`}>
            {decision.allow ? 'approved' : 'denied'}
            {decision.by === 'orchestrator' ? ' by Shepherd' : ''}
          </span>
        )}
        {!decision && !pending && <span className="chip">expired</span>}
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
function Question({ session, event, answer, by, keys }: { session: Session; event: TraceEvent; answer?: string; by?: string; keys: boolean }) {
  const pending = answer === undefined && session.state === 'waiting';
  const choices: string[] = Array.isArray(event.data.choices) ? event.data.choices.filter((c: unknown) => typeof c === 'string') : [];
  const reply = (text: string) => attempt(() => api.post(`/api/sessions/${session.id}/answer`, { request_id: event.data.id, answer: text }));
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

interface TraceViewProps {
  session: Session;
  trace: TraceData;
  full: boolean;
  canSpeak: boolean;
  /** Whether the keyboard decides requests and picks answers here: only where one session is on screen. */
  keys?: boolean;
}

export const TraceView = memo(function TraceView({ session, trace, full, canSpeak, keys = false }: TraceViewProps) {
  const items = useMemo(() => buildItems(trace, full), [trace, full]);
  return (
    // In a coding session, a `file:line` the agent mentions opens that line.
    <FileLinks.Provider value={session.kind === 'coding' ? session.id : null}>
      {items.map((item) => {
        switch (item.type) {
          case 'user':
            return <UserMessage key={item.key} event={item.event} sessionId={session.id} actions={keys && session.kind === 'coding'} />;
          case 'assistant':
            return <AssistantMessage key={item.key} text={item.text} ts={item.ts} streaming={item.streaming} canSpeak={canSpeak} />;
          case 'reasoning':
            return <Reasoning key={item.key} text={item.text} streaming={item.streaming} />;
          case 'tools':
            return <ToolGroup key={item.key} calls={item.calls} streaming={trace.streaming.tool} active={isActive(session.state)} sessionId={session.id} />;
          case 'shell':
            return <ShellCommand key={item.key} call={item.call} live={trace.streaming.tool[item.call.id]} sessionId={session.id} />;
          case 'permission':
            return <Permission key={item.key} session={session} event={item.event} decision={item.decision} open={item.open} keys={keys} />;
          case 'question':
            return <Question key={item.key} session={session} event={item.event} answer={item.answer} by={item.by} keys={keys} />;
          case 'aside':
            return <Aside key={item.key} question={item.question} answer={item.answer} error={item.error} streaming={item.streaming} />;
          case 'error':
            return (
              <div key={item.key} className="tcard tcard-error" role="alert">
                <div className="tcard-title">
                  <Icon name="alert" size={18} />
                  <span>Error</span>
                </div>
                <div className="tcard-text">{item.event.data.message}</div>
              </div>
            );
          case 'note':
            return (
              <div key={item.key} className="note">
                {item.text}
              </div>
            );
          case 'fork':
            return <ForkNote key={item.key} from={item.from} />;
          case 'output':
            return (
              <div key={item.key} className="command-output">
                <b>/{item.command}</b>
                <pre>{item.text}</pre>
              </div>
            );
          case 'raw':
            return <RawRow key={item.key} event={item.event} />;
        }
      })}
    </FileLinks.Provider>
  );
});
