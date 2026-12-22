// The model of a session's trace in the page: the events that are loaded,
// what is still being streamed, and the rows they are drawn as.
//
// Two things keep a long conversation light. A trace is a window on the
// stored events, not a copy of them: what is far above the end is let go of
// (`dropBefore`, `keepLatest`) and fetched again when someone scrolls there.
// And the same events give the same row *objects* (`buildItems`), so that a
// word that streams in draws the row it is in and no other.
//
// Nothing here touches the page, so it is tested without a browser
// (`e2e/tests/logic.spec.ts`).

import { openPermissions } from './attention';
import type { TraceEvent } from './types';

export interface Trace {
  events: TraceEvent[];
  /** True once the first event (seq 1) is loaded. */
  complete: boolean;
  loading: boolean;
  /** Text still streaming in, keyed by message / reasoning / tool-call / side-question id. */
  streaming: {
    assistant: Record<string, string>;
    reasoning: Record<string, string>;
    tool: Record<string, string>;
    aside: Record<string, string>;
    /**
     * Where each message and reasoning preview belongs in the trace: the
     * sequence number of the last event there was when its text began, by
     * `previewKey`. What is stored later comes after it.
     */
    after: Record<string, number>;
  };
  /** What the agent says it is doing right now. */
  intent: string;
}

export const emptyTrace = (): Trace => ({ events: [], complete: false, loading: false, streaming: { assistant: {}, reasoning: {}, tool: {}, aside: {}, after: {} }, intent: '' });

/** The name a streamed preview has in `streaming.after` (and on screen). */
export const previewKey = (bucket: 'assistant' | 'reasoning', id: string) => `${bucket === 'assistant' ? 'sa' : 'sr'}${id}`;

/**
 * Merge events into a trace. Batches can arrive in any order (a live event
 * may beat the page that fills the gap before it), so the result is always
 * sorted and free of duplicates.
 */
export function mergeEvents(trace: Trace, incoming: TraceEvent[]): Trace {
  if (incoming.length === 0) return trace;
  const last = trace.events[trace.events.length - 1]?.seq ?? 0;
  let events: TraceEvent[];
  let added: TraceEvent[];
  const appendOnly = incoming[0]!.seq > last && incoming.every((e, i) => i === 0 || e.seq > incoming[i - 1]!.seq);
  if (appendOnly) {
    // The common case: the next events in order.
    added = incoming;
    events = [...trace.events, ...incoming];
  } else {
    const known = new Set(trace.events.map((e) => e.seq));
    added = incoming.filter((e) => !known.has(e.seq) && known.add(e.seq));
    if (added.length === 0) return trace;
    events = [...trace.events, ...added].sort((a, b) => a.seq - b.seq);
  }
  const streaming = {
    assistant: { ...trace.streaming.assistant },
    reasoning: { ...trace.streaming.reasoning },
    tool: { ...trace.streaming.tool },
    aside: { ...trace.streaming.aside },
    after: { ...trace.streaming.after },
  };
  const close = (bucket: 'assistant' | 'reasoning', id: string) => {
    delete streaming[bucket][id];
    delete streaming.after[previewKey(bucket, id)];
  };
  // A preview that began before any of the trace was here follows what the
  // first page holds: that page is older than the text that is streaming.
  if (last === 0) for (const key of Object.keys(streaming.after)) streaming.after[key] = events[events.length - 1]!.seq;
  let intent = trace.intent;
  for (const event of added) {
    if (event.seq <= last) continue; // history being filled in, not news
    // The complete item replaces its streamed preview.
    if (event.kind === 'assistant') close('assistant', event.data.id);
    if (event.kind === 'reasoning') {
      close('reasoning', event.data.id);
      // An agent may store a thought under another name than it streamed it
      // with (Copilot, when the thought comes with the message): the text
      // tells which preview it was (a preview may hold only the end of it).
      const stored = String(event.data.text ?? '').trim();
      for (const [id, text] of Object.entries(streaming.reasoning)) if (text.trim() && stored.endsWith(text.trim())) close('reasoning', id);
    }
    if (event.kind === 'tool_end') delete streaming.tool[event.data.id];
    if (event.kind === 'aside_done') delete streaming.aside[event.data.id];
    // A side question is answered next to the turn, so the end of a turn leaves it alone.
    if (event.kind === 'state' && event.data.state !== 'running' && event.data.state !== 'waiting') {
      streaming.assistant = {};
      streaming.reasoning = {};
      streaming.tool = {};
      streaming.after = {};
      intent = '';
    }
  }
  return { ...trace, events, streaming, intent, complete: trace.complete || events[0]?.seq === 1 };
}

/** Apply news that is only streamed, never stored. */
export function applyLive(trace: Trace, kind: string, data: Record<string, any>): Trace {
  const append = (bucket: 'assistant' | 'reasoning' | 'tool' | 'aside') => {
    const current = trace.streaming[bucket][data.id] ?? '';
    // Cap runaway tool output in memory; the full output arrives with tool_end.
    // A recap repeats what was streamed: only news to a tab that missed it.
    if (data.recap && current.length >= (data.text ?? '').length) return trace;
    const next = (data.recap ? data.text : current + (data.text ?? '')).slice(-20000);
    let after = trace.streaming.after;
    if ((bucket === 'assistant' || bucket === 'reasoning') && !(data.id in trace.streaming[bucket])) {
      after = { ...after, [previewKey(bucket, data.id)]: trace.events[trace.events.length - 1]?.seq ?? 0 };
    }
    return { ...trace, streaming: { ...trace.streaming, after, [bucket]: { ...trace.streaming[bucket], [data.id]: next } } };
  };
  switch (kind) {
    case 'assistant_delta':
      return append('assistant');
    case 'reasoning_delta':
      return append('reasoning');
    case 'tool_delta':
      return append('tool');
    case 'aside_delta':
      return append('aside');
    case 'intent':
      return { ...trace, intent: data.text ?? '' };
    default:
      return trace;
  }
}

/** The sequence number after which a trace misses events, or `null` when it
 *  is whole: a batch that was pushed before this tab watched the session, or
 *  that never arrived. (Older pages that were not asked for yet are no gap.) */
export function gapAfter(trace: Trace): number | null {
  const events = trace.events;
  if (events.length === 0) return null;
  // Loaded from the start, and yet the first event is not the first.
  if (trace.complete && events[0]!.seq > 1) return 0;
  for (let i = 1; i < events.length; i++) if (events[i]!.seq > events[i - 1]!.seq + 1) return events[i - 1]!.seq;
  return null;
}

// ---- letting go ------------------------------------------------------------------------

/** The trace without what comes before the event `seq`; it can be fetched again. */
export function dropBefore(trace: Trace, seq: number): Trace {
  const from = trace.events.findIndex((event) => event.seq >= seq);
  return from <= 0 ? trace : { ...trace, events: trace.events.slice(from), complete: false };
}

/** The trace with no more than its latest `count` events. */
export const keepLatest = (trace: Trace, count: number): Trace => (trace.events.length <= count ? trace : dropBefore(trace, trace.events[trace.events.length - count]!.seq));

// ---- rows ------------------------------------------------------------------------------

/** A step of the agent, or a command of the user. `cut`: the server left the
 *  end of a long text out; the event `seq` has all of it. */
export interface ToolCall {
  id: string;
  seq: number;
  name: string;
  title?: string;
  intent?: string;
  args: any;
  cut: boolean;
  ts: number;
  end?: { seq: number; ok: boolean; output: string; error?: string; exit_code?: number | null; cut: boolean; ts: number; images: unknown };
}

/** A row of the trace. `seq` is the event it begins with; one that is streamed comes after an event. */
export type Item = { key: string; seq: number } & (
  | { type: 'user'; event: TraceEvent }
  | { type: 'assistant'; text: string; ts: number }
  | { type: 'reasoning'; text: string }
  /** Text that is streaming in: its text is in `streaming`. `live`: nothing followed it yet. */
  | { type: 'preview'; bucket: 'assistant' | 'reasoning'; id: string; live: boolean }
  /** `running`: some of the calls have no result (yet). */
  | { type: 'tools'; calls: ToolCall[]; running: boolean }
  | { type: 'shell'; call: ToolCall }
  | { type: 'permission'; event: TraceEvent; allow?: boolean; by?: string; open: boolean }
  | { type: 'question'; event: TraceEvent; answer?: string; by?: string }
  | { type: 'aside'; id: string; question: string; answer?: string; error?: string }
  | { type: 'error'; event: TraceEvent }
  | { type: 'note'; text: string }
  | { type: 'fork'; from: string }
  | { type: 'output'; command: string; text: string }
  | { type: 'raw'; event: TraceEvent }
);

/** Kinds that only matter when inspecting the full trace. */
const BOOKKEEPING = new Set(['usage', 'cost', 'state', 'title', 'model', 'raw', 'permission_done', 'question_done', 'aside_done', 'image']);

const same = (a: unknown, b: unknown): boolean => a === b || (Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((value, i) => value === b[i]));

/** What was made of an event before, when it still is the same: then nothing has to be drawn again. */
function stable<T extends object>(made: WeakMap<TraceEvent, T>, event: TraceEvent, next: T): T {
  const known = made.get(event) as Record<string, unknown> | undefined;
  if (known) {
    const keys = Object.keys(next);
    if (keys.length === Object.keys(known).length && keys.every((key) => same(known[key], (next as Record<string, unknown>)[key]))) return known as T;
  }
  made.set(event, next);
  return next;
}
// Held by the events themselves: they go when the events do.
const madeItems = new WeakMap<TraceEvent, Item>();
const madeCalls = new WeakMap<TraceEvent, ToolCall>();
const madeEnds = new WeakMap<TraceEvent, NonNullable<ToolCall['end']>>();

function toolCall(start: TraceEvent, end?: TraceEvent): ToolCall {
  const d = start.data;
  const e = end?.data;
  return stable(madeCalls, start, {
    id: d.id,
    seq: start.seq,
    name: d.name,
    title: d.title ?? undefined,
    intent: d.intent ?? undefined,
    args: d.args,
    cut: d.cut === true,
    ts: start.ts,
    end: end && stable(madeEnds, end, { seq: end.seq, ok: e!.ok, output: e!.output ?? '', error: e!.error ?? undefined, exit_code: e!.exit_code, cut: e!.cut === true, ts: end.ts, images: e!.images }),
  });
}

/** The text being streamed that has a row, in the order of the rows. A string, so that it only changes when a row comes or goes. */
export function previewsOf({ assistant, reasoning, after }: Trace['streaming']): string {
  const list: [after: number, bucket: 'assistant' | 'reasoning', id: string][] = [];
  const place = (bucket: 'assistant' | 'reasoning', id: string) => after[previewKey(bucket, id)] ?? Number.MAX_SAFE_INTEGER;
  for (const id of Object.keys(reasoning)) list.push([place('reasoning', id), 'reasoning', id]);
  for (const [id, text] of Object.entries(assistant)) if (text) list.push([place('assistant', id), 'assistant', id]);
  return JSON.stringify(list.sort((a, b) => a[0] - b[0]));
}

/**
 * The rows of a trace. Consecutive steps are one row. `previews` (from
 * `previewsOf`) stand where their text began: after the events there were
 * then, before what was stored since (a thought between two tool calls
 * stays between them).
 */
export function buildItems(events: TraceEvent[], previews: string, full: boolean): Item[] {
  const items: Item[] = [];
  const decisions = new Map<string, { allow: boolean; by: string }>();
  const answers = new Map<string, { answer: string; by?: string }>();
  const asides = new Map<string, { text?: string; error?: string }>();
  /** Results by the call they are of: the last call of that name before them. */
  const ends = new Map<TraceEvent, TraceEvent>();
  const started = new Map<string, TraceEvent>();
  for (const event of events) {
    const d = event.data;
    // A request the agent withdrew was not decided: it expired.
    if (event.kind === 'permission_done' && !d.expired) decisions.set(d.id, { allow: d.allow, by: d.by });
    else if (event.kind === 'question_done') answers.set(d.id, { answer: d.answer, by: d.by });
    else if (event.kind === 'aside_done') asides.set(d.id, { text: d.text ?? undefined, error: d.error ?? undefined });
    else if (event.kind === 'tool_start') started.set(d.id, event);
    else if (event.kind === 'tool_end') {
      const start = started.get(d.id);
      if (start) ends.set(start, event);
    }
  }
  const undecided = openPermissions(events);
  const waiting = JSON.parse(previews) as [number, 'assistant' | 'reasoning', string][];
  const preview = ([after, bucket, id]: (typeof waiting)[number]): Item => ({ type: 'preview', key: previewKey(bucket, id), seq: after + 0.5, bucket, id, live: true });

  /** The steps in a row at the end of `items`, while more may join them. */
  let group: { first: TraceEvent; calls: ToolCall[] } | null = null;
  const closeGroup = () => {
    if (!group) return;
    const { first, calls } = group;
    items.push(stable<Item>(madeItems, first, { type: 'tools', key: `e${first.seq}`, seq: first.seq, calls, running: calls.some((call) => !call.end) }));
    group = null;
  };
  let placed = 0;
  for (const event of events) {
    for (; placed < waiting.length && waiting[placed]![0] < event.seq; placed++) {
      closeGroup();
      items.push(preview(waiting[placed]!));
    }
    const { seq } = event;
    const key = `e${seq}`;
    const d = event.data;
    const add = (item: Item) => {
      closeGroup();
      items.push(stable(madeItems, event, item));
    };
    switch (event.kind) {
      case 'tool_start': {
        const call = toolCall(event, ends.get(event));
        // A command the user ran themselves is theirs, not one of the agent's steps.
        if (d.by === 'user') add({ type: 'shell', key, seq, call });
        else if (group) group.calls.push(call);
        else group = { first: event, calls: [call] };
        break;
      }
      case 'user':
      case 'error':
        add({ type: event.kind, key, seq, event });
        break;
      case 'assistant':
        add({ type: 'assistant', key, seq, text: d.text, ts: event.ts });
        break;
      case 'reasoning':
        add({ type: 'reasoning', key, seq, text: d.text });
        break;
      case 'permission':
        add({ type: 'permission', key, seq, event, ...decisions.get(d.id), open: undecided.has(d.id) });
        break;
      case 'question':
        add({ type: 'question', key, seq, event, ...answers.get(d.id) });
        break;
      case 'aside': {
        const done = asides.get(d.id);
        add({ type: 'aside', key, seq, id: d.id, question: d.question, answer: done?.text, error: done?.error });
        break;
      }
      case 'info':
        // What a slash command printed.
        if (d.sub === 'command') add({ type: 'output', key, seq, command: d.command, text: d.text });
        // Where a fork's copy of another conversation ends and its own begins.
        else if (d.sub === 'fork') add({ type: 'fork', key, seq, from: String(d.session ?? '') });
        // Backend chatter ("Disabled tools: …") is only for the full trace.
        else if (full || d.sub !== 'info') add({ type: 'note', key, seq, text: d.text });
        break;
      default:
        if (full && BOOKKEEPING.has(event.kind)) add({ type: 'raw', key: `${key}r`, seq, event });
    }
  }
  closeGroup();
  for (; placed < waiting.length; placed++) items.push(preview(waiting[placed]!));
  // A thought that something stored has followed is no longer being thought.
  let followed = false;
  for (let index = items.length - 1; index >= 0; index--) {
    const item = items[index]!;
    if (item.type === 'preview') item.live = item.bucket === 'assistant' || !followed;
    else if (item.type !== 'raw' && item.type !== 'note' && item.type !== 'fork') followed = true;
  }
  return items;
}
