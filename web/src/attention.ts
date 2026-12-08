// What needs you: one answer for the navigation, the board, the keyboard and
// the tab's title.
//
// A session needs its owner when it waits for them (a question, a request
// for approval), when it failed, or when its turn ended and they have not
// read how. The server keeps what was read (`read_seq`) and what is news
// (`news_seq`); see `SessionRow::needs` in `crates/server/src/store.rs`,
// which says the same to Shepherd.
//
// Nothing here touches the page or the store, so it is tested without a
// browser (`e2e/tests/logic.spec.ts`).

import type { Session, TraceEvent } from './types';

/** Why a session needs you, most pressing first. */
export type Need = 'answer' | 'approval' | 'look' | 'read';

const RANK: Record<Need, number> = { answer: 0, approval: 0, look: 1, read: 2 };

/** Something happened here that you have not read. */
export const unread = (session: Session) => (session.news_seq ?? 0) > (session.read_seq ?? 0);

/** Unread, and never opened: started by Shepherd or by a routine. */
export const isNew = (session: Session) => unread(session) && !session.read_seq;

/** What a session needs from you, if anything. One that is at work needs nobody; nor does one that was put away. */
export function needs(session: Session): Need | null {
  if (session.archived_at) return null;
  if (session.state === 'waiting') return session.state_reason === 'permission' ? 'approval' : 'answer';
  if (session.state === 'error') return 'look';
  if ((session.state === 'idle' || session.state === 'closed') && unread(session)) return 'read';
  return null;
}

/** A need in a word or two, for a label and for a screen reader. */
export const needLabel: Record<Need, string> = {
  answer: 'Asks you something',
  approval: 'Needs your approval',
  look: 'Failed',
  read: 'Finished, not read yet',
};

export interface Groups {
  /** The open Shepherd conversation: there is one. */
  shepherd?: Session;
  /** Coding sessions that need you: who waits for you first, then what failed, then what to read. */
  attention: Session[];
  working: Session[];
  /** Finished, and read. */
  done: Session[];
  archived: Session[];
}

/** The sessions as the lists show them, each group latest first. `only`: of one project. */
export function groups(sessions: Session[], only = ''): Groups {
  const shown = sessions.filter((s) => !only || s.kind !== 'coding' || s.project_id === only).sort((a, b) => b.updated_at - a.updated_at);
  const live = shown.filter((s) => !s.archived_at);
  const coding = live.filter((s) => s.kind === 'coding');
  const rank = (s: Session) => RANK[needs(s)!];
  return {
    shepherd: live.find((s) => s.kind === 'orchestrator'),
    // The sort is stable: within a rank the latest stays first.
    attention: coding.filter((s) => needs(s)).sort((a, b) => rank(a) - rank(b)),
    working: coding.filter((s) => !needs(s) && (s.state === 'running' || s.state === 'starting')),
    done: coding.filter((s) => !needs(s) && (s.state === 'idle' || s.state === 'closed')),
    archived: shown.filter((s) => s.archived_at),
  };
}

/** Every session in the order the navigation shows them. */
export function ordered(sessions: Session[], only = ''): Session[] {
  const { shepherd, attention, working, done } = groups(sessions, only);
  return [...(shepherd ? [shepherd] : []), ...attention, ...working, ...done];
}

/**
 * The sessions in the order the board shows them. A board holds a dozen
 * tiles and is for watching: who waits for you or failed comes first, then
 * what is at work, and only then what there is to read and what is done —
 * a board full of finished sessions would hide the ones to watch.
 */
export function boardOrder(sessions: Session[], only = ''): Session[] {
  const { attention, working, done } = groups(sessions, only);
  return [...attention.filter((s) => needs(s) !== 'read'), ...working, ...attention.filter((s) => needs(s) === 'read'), ...done];
}

/** Everything that needs you, in the order to take it: coding sessions, and Shepherd when it has something for you. */
export function queue(sessions: Session[], only = ''): Session[] {
  const { shepherd, attention } = groups(sessions, only);
  return shepherd && needs(shepherd) ? [...attention, shepherd] : attention;
}

/** The session to go to next from `current`: the one after it in the queue, the first when it is not in it. */
export function nextInQueue(sessions: Session[], current: string): Session | undefined {
  const list = queue(sessions);
  const at = list.findIndex((s) => s.id === current);
  return list.filter((s) => s.id !== current)[at < 0 ? 0 : at % Math.max(1, list.length - 1)];
}

/**
 * The question a session waits on, from its trace: the latest one that has
 * no answer. An answer names its question, so that nothing answers a
 * question its sender did not see. A turn that ended took its questions
 * with it.
 */
export function openQuestion(events: TraceEvent[]): TraceEvent | undefined {
  const answered = new Set<string>();
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i]!;
    if (event.kind === 'question_done') answered.add(event.data.id);
    else if (event.kind === 'question' && !answered.has(event.data.id)) return event;
    else if (event.kind === 'state' && event.data.state !== 'running' && event.data.state !== 'waiting' && event.data.state !== 'starting') return undefined;
  }
  return undefined;
}

/**
 * The tool requests in a trace that can still be decided, by id: those
 * nobody decided, of a turn that has not ended. Like its questions, a turn
 * that ended (or was stopped) took its requests with it: one of them never
 * waits again because a later turn asks for something.
 */
export function openPermissions(events: TraceEvent[]): Set<string> {
  const open = new Set<string>();
  for (const event of events) {
    if (event.kind === 'permission') open.add(event.data.id);
    else if (event.kind === 'permission_done') open.delete(event.data.id);
    else if (event.kind === 'state' && event.data.state !== 'running' && event.data.state !== 'waiting' && event.data.state !== 'starting') open.clear();
  }
  return open;
}

/** The title of the tab: how many sessions need you, when any do. */
export const tabTitle = (count: number) => (count > 0 ? `(${count}) Coding Shepherd` : 'Coding Shepherd');
