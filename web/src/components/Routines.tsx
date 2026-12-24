// Routines: the prompts you keep. With a schedule one starts a coding
// session in a project by itself; without, it waits to be used — a slash
// and its name in a message box, or "Run now". This page lists them with
// when each runs next and what its last runs came to, and makes, changes,
// runs and removes them. A run is an ordinary session, so its history is
// where every session's is.

import { useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../api';
import { RESERVED_NAMES } from '../commands';
import { agentLabel, defaultAgent, navigate, sessionPath, tierLabel, timeAgo, useNow } from '../lib';
import { ARGUMENTS, takesInput } from '../prompts';
import { attempt, notify, removeRoutine, runRoutine, saveRoutine, setTimezone, useStore } from '../store';
import type { Routine, ServerSettings, Session, Worker } from '../types';
import { Banner, Button, Dialog, Empty, Field, FieldGroup, Icon, IconButton, StateDot, Switch } from '../ui';
import { AgentChoice, agentsOf, type Choice } from './AgentChoice';

/** Schedules people ask for most, so that cron need not be remembered. */
const PRESETS: { label: string; schedule: string }[] = [
  { label: 'Every hour', schedule: '0 * * * *' },
  { label: 'Every day at 9:00', schedule: '0 9 * * *' },
  { label: 'Weekdays at 9:00', schedule: '0 9 * * 1-5' },
  { label: 'Mondays at 9:00', schedule: '0 9 * * 1' },
  { label: 'The 1st of the month', schedule: '0 9 1 * *' },
];

/** A moment as the clocks of a time zone show it: "Tue 2 Dec, 09:00". */
function when(ts: number, timezone: string): string {
  const format = (timeZone?: string) => new Date(ts).toLocaleString(undefined, { timeZone, weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
  try {
    return format(timezone);
  } catch {
    // A zone this browser does not know: its own will have to do.
    return format();
  }
}

/** What the runs of a routine work with, where that is not your default: "Mock 2 · high reasoning". */
function worksWith(routine: Routine, worker?: Worker): string {
  const models = (worker?.info.backends ?? []).filter((b) => !routine.agent || b.name === routine.agent).flatMap((b) => b.models);
  const model = models.find((m) => m.id === routine.model);
  const tier = routine.context_tier && (model?.tiers?.find((t) => t.id === routine.context_tier) ?? { id: routine.context_tier });
  return [
    routine.agent && agentLabel(routine.agent),
    routine.model && (model?.name ?? routine.model),
    routine.effort && `${routine.effort} reasoning`,
    tier && `${tierLabel(tier)} context window`,
  ]
    .filter(Boolean)
    .join(' · ');
}

/** Ask the server whether a schedule is one, and when it would run. */
function useSchedulePreview(schedule: string): { next: number[]; error: string } | null {
  const [preview, setPreview] = useState<{ next: number[]; error: string } | null>(null);
  useEffect(() => {
    setPreview(null);
    if (!schedule.trim()) return;
    // Debounce typing; ignore answers to what was typed before.
    let cancelled = false;
    const timer = setTimeout(async () => {
      try {
        const result = await api.post<{ next: number[] }>('/api/routines/preview', { schedule });
        if (!cancelled) setPreview({ next: result.next, error: '' });
      } catch (e) {
        if (!cancelled) setPreview({ next: [], error: errorMessage(e) });
      }
    }, 250);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [schedule]);
  return preview;
}

/** The schedule a routine made on this page starts with: most are made to run by themselves. */
const USUAL = '0 9 * * 1-5';

/**
 * Make a routine, or change `routine`. `prompt`: what a new one starts with —
 * a message that was sent and is kept from its conversation; such a one
 * starts without a schedule.
 */
export function EditRoutine({ routine, prompt: kept, onClose }: { routine?: Routine; prompt?: string; onClose: () => void }) {
  const projects = useStore((s) => s.projects);
  const workers = useStore((s) => s.workers);
  const defaults = useStore((s) => s.defaults);
  const timezone = useStore((s) => s.timezone);
  const list = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name)), [projects]);
  const [name, setName] = useState(routine?.name ?? '');
  const [prompt, setPrompt] = useState(routine?.prompt ?? kept ?? '');
  const [schedule, setSchedule] = useState(routine?.schedule ?? (kept === undefined ? USUAL : ''));
  const [project, setProject] = useState(routine?.project_id ?? (kept === undefined ? (list[0]?.id ?? '') : ''));
  const scheduled = schedule.trim() !== '';
  const [worktree, setWorktree] = useState(routine?.worktree ?? false);
  const [work, setWork] = useState<Choice>({ agent: routine?.agent ?? '', model: routine?.model ?? '', effort: routine?.effort ?? '', tier: routine?.context_tier ?? '' });
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const preview = useSchedulePreview(schedule);
  // What the server refused is no longer what is in the form.
  useEffect(() => setError(''), [schedule, prompt, project, name, work]);

  const save = async () => {
    setBusy(true);
    setError('');
    try {
      const saved = await saveRoutine(routine?.id ?? '', { name: name.trim(), prompt, schedule, project_id: project, agent: work.agent, model: work.model, effort: work.effort, context_tier: work.tier, worktree });
      // What to type to have it: the server made the word of its name.
      if (saved.slash && !RESERVED_NAMES.includes(saved.slash)) notify('info', `Saved. Type /${saved.slash} in a message box to use it.`);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  const chosen = projects[project];
  const worker = chosen && workers[chosen.worker_id];
  const machine = useMemo(() => (worker ? [worker] : []), [worker]);
  const fills = takesInput({ text: prompt });
  return (
    <Dialog title={routine ? 'Change the routine' : 'New routine'} onClose={onClose} wide>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <Field label="What should the agent do?" hint={scheduled ? undefined : `Where the prompt says ${ARGUMENTS}, what you type after its name is filled in.`}>
          <textarea data-autofocus rows={kept === undefined ? 4 : 8} value={prompt} onChange={(event) => setPrompt(event.target.value)} placeholder="For example: update the dependencies, run the tests and say what changed." />
        </Field>
        <div className="form-grid">
          <Field
            label="Project"
            hint={
              chosen && !worker?.online
                ? 'Its worker is offline now: a run only starts while the worker is there.'
                : !chosen && !scheduled
                  ? 'Not needed to use it in a message box; with one, it can be run from here.'
                  : undefined
            }
          >
            <select value={project} onChange={(event) => setProject(event.target.value)}>
              {(!chosen || !scheduled) && <option value="">{scheduled ? 'Choose a project' : 'No project'}</option>}
              {list.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Name" hint="A slash and this name, as one word, puts the prompt in a message box. Taken from the first line when empty.">
            <input value={name} onChange={(event) => setName(event.target.value)} />
          </Field>
        </div>
        <FieldGroup
          label="Schedule"
          hint={scheduled ? <>Cron: minute, hour, day of the month, month, day of the week. Times are in {timezone}.</> : <>You use it yourself: a slash and its name in a message box, or “Run now”.</>}
        >
          <input value={schedule} aria-label="Schedule" spellCheck={false} autoComplete="off" className="mono" onChange={(event) => setSchedule(event.target.value)} placeholder="No schedule — or cron, such as 0 9 * * 1-5" />
          <div className="chips">
            <button type="button" className={`chip chip-choice ${scheduled ? '' : 'active'}`} onClick={() => setSchedule('')}>
              No schedule
            </button>
            {PRESETS.map((preset) => (
              <button type="button" key={preset.schedule} className={`chip chip-choice ${schedule.trim() === preset.schedule ? 'active' : ''}`} onClick={() => setSchedule(preset.schedule)}>
                {preset.label}
              </button>
            ))}
          </div>
          <span className={`field-hint ${preview?.error || (scheduled && fills) ? 'field-hint-error' : ''}`} role="status" aria-label="When it runs">
            {scheduled && fills
              ? `This prompt has a place to fill in (${ARGUMENTS}), so it cannot run by itself.`
              : !scheduled
                ? 'Does not run by itself.'
                : !preview
                  ? ' '
                  : preview.error
                    ? preview.error
                    : `Runs next: ${preview.next.map((ts) => when(ts, timezone)).join(' · ')}`}
          </span>
        </FieldGroup>
        {/* What there is to choose is what the project's machine has; without a project nothing runs. */}
        {chosen && (
          <AgentChoice
            label="Runs with"
            hint="What is left at your default follows Settings. A run does not start when the worker no longer offers what is chosen here."
            agents={agentsOf(machine)}
            absent="not on this worker"
            workers={machine}
            choice={work}
            fallback={{ agent: defaultAgent(worker?.info.backends ?? [], defaults.session_agent)?.name ?? '', model: defaults.session_model }}
            onChange={setWork}
          />
        )}
        <Switch
          checked={worktree}
          onChange={setWorktree}
          label="Own git worktree"
          hint="Each run works on a branch and checkout of its own, apart from the project's files and from other sessions (the project has to be a git repository)"
        />
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" icon={routine ? 'check' : 'plus'} busy={busy} disabled={!prompt.trim() || (scheduled && (!project || fills))}>
            {routine ? 'Save' : 'Add routine'}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

const RUNS_SHOWN = 3;

function RoutineCard({ routine, runs, now, onEdit }: { routine: Routine; runs: Session[]; now: number; onEdit: () => void }) {
  const project = useStore((s) => s.projects[routine.project_id]);
  const worker = useStore((s) => (project ? s.workers[project.worker_id] : undefined));
  const timezone = useStore((s) => s.timezone);
  const [running, setRunning] = useState(false);

  const run = async () => {
    setRunning(true);
    const session = await attempt(() => runRoutine(routine.id));
    setRunning(false);
    if (session) notify('info', `“${routine.name}” started.`, { label: 'Open', run: () => navigate(sessionPath(session.id)) });
  };
  const remove = async () => {
    if (!confirm(`Remove the routine "${routine.name}"? The sessions it started stay.`)) return;
    await attempt(() => removeRoutine(routine.id));
  };
  const failed = routine.last_result?.startsWith('not started');
  const scheduled = routine.schedule !== '';
  const fills = takesInput({ text: routine.prompt });
  const runsWith = worksWith(routine, worker);
  // The word of its name is the app's own command: that one answers to it.
  const shadowed = !!routine.slash && RESERVED_NAMES.includes(routine.slash);
  const cannotRun = !routine.project_id
    ? 'Give it a project to run it from here'
    : fills
      ? `Its prompt has a place to fill in (${ARGUMENTS}): use it from a message box`
      : !worker?.online
        ? 'The worker of its project is offline'
        : '';

  return (
    <article className={`card entity routine ${routine.enabled || !scheduled ? '' : 'entity-offline'}`} aria-label={routine.name}>
      <div className="entity-head">
        <Icon name={scheduled ? 'clock' : 'bookmark'} size={18} />
        <h3 onClick={onEdit} title="Click to change">
          {routine.name}
        </h3>
        {routine.slash && (
          <code className={`routine-slash ${shadowed ? 'routine-slash-shadowed' : ''}`} title={shadowed ? `/${routine.slash} is a command of Coding Shepherd: rename this routine to reach it with a slash` : 'Type this in a message box to get the prompt'}>
            /{routine.slash}
          </code>
        )}
        <span className="spacer" />
        {scheduled && (
          <label className="switch switch-bare" title={routine.enabled ? 'Runs on its schedule' : 'Switched off'}>
            <input type="checkbox" role="switch" aria-label="On" checked={routine.enabled} onChange={(event) => void attempt(() => saveRoutine(routine.id, { enabled: event.target.checked }))} />
            <span className="switch-track" aria-hidden="true" />
          </label>
        )}
        <Button variant="tonal" icon="play" busy={running} disabled={!!cannotRun} onClick={run} title={cannotRun || (scheduled ? 'Start a run now, whatever the schedule says' : 'Start a session with this prompt in its project')}>
          Run now
        </Button>
        <IconButton icon="edit" label="Change this routine" onClick={onEdit} />
        <IconButton icon="trash" label="Remove this routine" danger onClick={remove} />
      </div>
      <div className="entity-meta">
        {scheduled ? (
          <>
            <code>{routine.schedule}</code> · {routine.enabled && routine.next_run_at ? `next ${when(routine.next_run_at, timezone)}` : 'switched off'}
          </>
        ) : (
          'no schedule: used by hand'
        )}
        {routine.project_id ? ` · in ${project?.name ?? 'a removed project'}` : ''}
        {worker && !worker.online ? ' (worker offline)' : ''}
        {runsWith && ` · ${runsWith}`}
        {routine.worktree ? ' · own worktree' : ''}
        {fills ? ' · takes what you type after its name' : ''}
      </div>
      <div className="routine-prompt">{routine.prompt}</div>
      {(runs.length > 0 || failed) && (
        <div className="routine-runs">
          {failed && routine.last_run_at && (
            <span className="routine-missed" title={when(routine.last_run_at, timezone)}>
              <Icon name="alert" size={14} /> {timeAgo(routine.last_run_at, now)} ago: {routine.last_result}
            </span>
          )}
          {runs.slice(0, RUNS_SHOWN).map((session) => (
            <a key={session.id} className="routine-run" href={`#${sessionPath(session.id)}`} title={session.preview}>
              <StateDot state={session.state} />
              {when(session.created_at, timezone)}
            </a>
          ))}
          {runs.length > RUNS_SHOWN && <span className="muted">and {runs.length - RUNS_SHOWN} earlier</span>}
        </div>
      )}
    </article>
  );
}

/** The zone this browser is in, as the time zone database names it. */
const browserZone = (): string => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || '';
  } catch {
    return '';
  }
};

interface LoadedSettings {
  settings: ServerSettings;
}

export function Routines() {
  const routines = useStore((s) => s.routines);
  const sessions = useStore((s) => s.sessions);
  const timezone = useStore((s) => s.timezone);
  const [editing, setEditing] = useState<Routine | 'new' | null>(null);
  const now = useNow();
  const list = useMemo(() => Object.values(routines).sort((a, b) => a.name.localeCompare(b.name) || a.created_at - b.created_at), [routines]);
  const runs = useMemo(() => {
    const map: Record<string, Session[]> = {};
    for (const session of Object.values(sessions)) if (session.routine_id) (map[session.routine_id] ??= []).push(session);
    for (const list of Object.values(map)) list.sort((a, b) => b.created_at - a.created_at);
    return map;
  }, [sessions]);

  // Schedules are in the owner's time zone. Until one is chosen that is
  // where this browser is — nine o'clock should mean nine o'clock here.
  useEffect(() => {
    const here = browserZone();
    if (!here) return;
    void (async () => {
      try {
        const { settings } = await api.get<LoadedSettings>('/api/settings');
        if (settings.timezone) return;
        const stored = await api.put<LoadedSettings>('/api/settings', { ...settings, timezone: here });
        setTimezone(stored.settings.timezone);
      } catch {
        /* a server without data for this zone keeps UTC, and says so below */
      }
    })();
  }, []);
  const here = browserZone();

  return (
    <div className="page">
      <div className="page-inner">
        <div className="page-title">
          <h1>Routines</h1>
          <span className="spacer" />
          <Button variant="filled" icon="plus" onClick={() => setEditing('new')}>
            New routine
          </Button>
        </div>
        <p className="muted">
          Prompts you keep. A slash and the name of one puts its prompt in any message box; with a schedule it also starts a coding session in a project by itself. Times are in {timezone}
          {here && here !== timezone ? ` (this browser is in ${here})` : ''}; change that under <a href="#/settings">Settings</a>.
        </p>
        {list.length === 0 ? (
          <Empty icon="clock" title="No routines yet">
            Keep what you say often — how to review a change, the checks before a merge — and have an agent do something every morning, every hour or every Monday: update dependencies, triage what came in, look at what failed overnight.
          </Empty>
        ) : (
          list.map((routine) => <RoutineCard key={routine.id} routine={routine} runs={runs[routine.id] ?? []} now={now} onEdit={() => setEditing(routine)} />)
        )}
      </div>
      {editing && <EditRoutine routine={editing === 'new' ? undefined : editing} onClose={() => setEditing(null)} />}
    </div>
  );
}
