// Slash commands for the composer.
//
// Two sources share one menu:
// - app commands, defined here, act on the app or the session through the
//   same API the buttons use (`/model`, `/stop`, `/files`, …);
// - agent commands come from the session's agent (`/compact`, `/review`, …)
//   and are run by it on its worker.
// An app command wins when both have the same name, because the app's
// version also updates the UI's own state.

import { api } from './api';
import { navigate, sessionPath, type SessionView } from './lib';
import { archiveSessions, deleteSession, getState, notify, patchSession } from './store';
import type { AgentCommand, Delivery, Session, Worker } from './types';

/** What a command may use; provided by the composer. */
export interface CommandContext {
  session: Session;
  worker?: Worker;
  send: (text: string, mode: Delivery) => Promise<void>;
  openNewSession: (prompt: string) => void;
  toggleFullTrace: () => void;
  startVoice: () => void;
  showHelp: () => void;
  showShortcuts: () => void;
}

export interface AppCommand {
  name: string;
  description: string;
  /** What to type after the name; absent when the command takes nothing. */
  hint?: string;
  /** Not offered in orchestrator conversations. */
  codingOnly?: boolean;
  run: (context: CommandContext, input: string) => void | Promise<unknown>;
}

const configure = (session: Session, patch: object) => api.post(`/api/sessions/${session.id}/config`, patch);
const view = (target: SessionView) => (context: CommandContext) => navigate(sessionPath(context.session.id, target));

function models(context: CommandContext) {
  return context.worker?.info.backends.find((b) => b.name === context.session.spec.backend)?.models ?? [];
}

export const appCommands: AppCommand[] = [
  { name: 'help', description: 'Show the commands', run: (c) => c.showHelp() },
  {
    name: 'ask',
    hint: 'question',
    description: 'Ask a side question: answered from this conversation, without becoming part of it',
    run: (c, input) => (input.trim() ? api.post(`/api/sessions/${c.session.id}/aside`, { question: input.trim() }) : notify('info', 'Usage: /ask <question>')),
  },
  { name: 'new', hint: 'first message', description: 'Start a new coding session', run: (c, input) => c.openNewSession(input) },
  { name: 'stop', description: 'Stop the current turn', run: (c) => api.post(`/api/sessions/${c.session.id}/abort`) },
  { name: 'steer', hint: 'message', description: 'Inject a message into the running turn', run: (c, input) => c.send(input, 'steer') },
  { name: 'queue', hint: 'message', description: 'Send a message for after the current turn', run: (c, input) => c.send(input, 'enqueue') },
  {
    name: 'model',
    hint: 'model',
    description: 'Switch the model',
    run: (c, input) => {
      const wanted = input.trim().toLowerCase();
      const available = models(c);
      const model = available.find((m) => m.id.toLowerCase() === wanted) ?? available.find((m) => m.name.toLowerCase() === wanted);
      if (!model) {
        notify('info', available.length ? `Models: ${available.map((m) => m.id).join(', ')}` : 'This agent offers no choice of model.');
        return;
      }
      return configure(c.session, { model: model.id });
    },
  },
  {
    name: 'effort',
    hint: 'level',
    description: 'Set the reasoning effort',
    run: (c, input) => {
      const model = c.session.spec.model ?? models(c)[0]?.id;
      const efforts = models(c).find((m) => m.id === model)?.efforts ?? [];
      const effort = input.trim().toLowerCase();
      if (effort && !efforts.includes(effort)) {
        notify('info', efforts.length ? `Effort levels: ${efforts.join(', ')}` : 'This model has no effort levels.');
        return;
      }
      return configure(c.session, { model, effort });
    },
  },
  { name: 'auto', description: 'Let the agent run tools without asking', codingOnly: true, run: (c) => configure(c.session, { permission_mode: 'auto' }) },
  { name: 'confirm', description: 'Make the agent ask before running tools', codingOnly: true, run: (c) => configure(c.session, { permission_mode: 'ask' }) },
  { name: 'rename', hint: 'title', description: 'Rename this session', run: (c, input) => (input.trim() ? patchSession(c.session.id, { title: input.trim() }) : notify('info', 'Usage: /rename <title>')) },
  { name: 'chat', description: 'Show the conversation', run: view('chat') },
  { name: 'files', description: 'Browse and edit the files', codingOnly: true, run: view('files') },
  { name: 'changes', description: 'Show what this session changed', codingOnly: true, run: view('changes') },
  { name: 'trace', description: 'Show or hide every stored event', run: (c) => c.toggleFullTrace() },
  { name: 'voice', description: 'Start a hands-free voice conversation', run: (c) => c.startVoice() },
  {
    name: 'archive',
    description: 'Archive this session',
    run: async (c) => {
      const archived = await archiveSessions({ ids: [c.session.id] });
      if (archived.length) navigate('/');
    },
  },
  {
    name: 'delete',
    description: 'Delete this session and its history',
    run: async (c) => {
      if (!confirm(`Delete "${c.session.title}" and its whole history? This cannot be undone.`)) return;
      await deleteSession(c.session.id);
      navigate('/');
    },
  },
  {
    name: 'shepherd',
    description: 'Go to the Shepherd conversation',
    run: () => {
      const shepherd = Object.values(getState().sessions)
        .filter((s) => s.kind === 'orchestrator' && !s.archived_at)
        .sort((a, b) => b.updated_at - a.updated_at)[0];
      navigate(shepherd ? sessionPath(shepherd.id) : '/');
    },
  },
  { name: 'board', description: 'Open the board', run: () => navigate('/board') },
  { name: 'projects', description: 'Open the projects', run: () => navigate('/projects') },
  { name: 'workers', description: 'Open the workers', run: () => navigate('/workers') },
  { name: 'skills', description: "Open Shepherd's skills", run: () => navigate('/skills') },
  { name: 'shortcuts', description: 'Show the keyboard shortcuts', run: (c) => c.showShortcuts() },
  { name: 'settings', description: 'Open the settings', run: () => navigate('/settings') },
];

/** One line of the command menu. */
export interface MenuEntry {
  name: string;
  description: string;
  hint?: string;
  source: 'app' | 'agent';
  /** Usable while the agent is in the middle of a turn. */
  whileBusy: boolean;
}

/** The commands offered in a session, app commands first. */
export function commandsFor(session: Session, agent: AgentCommand[]): MenuEntry[] {
  const app = appCommands.filter((c) => !(c.codingOnly && session.kind !== 'coding'));
  const taken = new Set(app.map((c) => c.name));
  return [
    ...app.map((c): MenuEntry => ({ name: c.name, description: c.description, hint: c.hint, source: 'app', whileBusy: true })),
    ...agent.filter((c) => !taken.has(c.name)).map((c): MenuEntry => ({ name: c.name, description: c.description, hint: c.hint, source: 'agent', whileBusy: c.while_busy })),
  ];
}

/**
 * Split `/name the rest` into its parts. Only text that starts with a slash
 * and a command-like word counts, so a path such as `/etc/hosts is wrong`
 * stays a message unless `etc` happens to be a command.
 */
export function parseCommand(text: string): { name: string; input: string } | null {
  const found = /^\/([A-Za-z][\w-]*)(?:\s+([\s\S]*))?$/.exec(text.trim());
  return found ? { name: found[1]!.toLowerCase(), input: found[2] ?? '' } : null;
}

/** The entries matching what has been typed so far (`/mo` → model, …). */
export function matching(entries: MenuEntry[], typed: string): MenuEntry[] {
  const prefix = typed.slice(1).toLowerCase();
  const starts = entries.filter((e) => e.name.startsWith(prefix));
  const contains = entries.filter((e) => !e.name.startsWith(prefix) && e.name.includes(prefix));
  return [...starts, ...contains];
}

// ---- the agent's commands, fetched once per session -----------------------------------

const agentCommands = new Map<string, { at: number; list: AgentCommand[] }>();
const FRESH_FOR = 5 * 60_000;

export async function loadAgentCommands(sessionId: string): Promise<AgentCommand[]> {
  const cached = agentCommands.get(sessionId);
  if (cached && Date.now() - cached.at < FRESH_FOR) return cached.list;
  try {
    const { commands } = await api.get<{ commands: AgentCommand[] }>(`/api/sessions/${sessionId}/commands`);
    agentCommands.set(sessionId, { at: Date.now(), list: commands });
    return commands;
  } catch {
    // An offline worker simply offers no agent commands right now.
    return cached?.list ?? [];
  }
}
