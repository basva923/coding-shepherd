// Routines: prompts that start a coding session in a project on a schedule.
// This page lists them with when each runs next and what its last runs came
// to, and makes, changes, runs and removes them. A run is an ordinary
// session, so its history is where every session's is.

import { useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../api';
import { navigate, sessionPath, timeAgo, useNow } from '../lib';
import { attempt, notify, removeRoutine, runRoutine, saveRoutine, setTimezone, useStore } from '../store';
import type { Routine, ServerSettings, Session } from '../types';
import { Banner, Button, Dialog, Empty, Field, FieldGroup, Icon, IconButton, StateDot, Switch } from '../ui';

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

/** Make a routine, or change `routine`. */
function EditRoutine({ routine, onClose }: { routine?: Routine; onClose: () => void }) {
  const projects = useStore((s) => s.projects);
  const workers = useStore((s) => s.workers);
  const timezone = useStore((s) => s.timezone);
  const list = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name)), [projects]);
  const [name, setName] = useState(routine?.name ?? '');
  const [prompt, setPrompt] = useState(routine?.prompt ?? '');
  const [project, setProject] = useState(routine?.project_id ?? list[0]?.id ?? '');
  const [schedule, setSchedule] = useState(routine?.schedule ?? '0 9 * * 1-5');
  const [worktree, setWorktree] = useState(routine?.worktree ?? false);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const preview = useSchedulePreview(schedule);
  // What the server refused is no longer what is in the form.
  useEffect(() => setError(''), [schedule, prompt, project, name]);

  const save = async () => {
    setBusy(true);
    setError('');
    try {
      await saveRoutine(routine?.id ?? '', { name: name.trim(), prompt, schedule, project_id: project, worktree });
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  if (list.length === 0) {
    return (
      <Dialog title="New routine" onClose={onClose}>
        <div className="form">
          <p>A routine runs in a project: a folder on one of your workers. There are no projects yet.</p>
          <div className="dialog-actions">
            <Button
              variant="filled"
              onClick={() => {
                onClose();
                navigate('/projects');
              }}
            >
              Add a project
            </Button>
          </div>
        </div>
      </Dialog>
    );
  }

  const chosen = projects[project];
  return (
    <Dialog title={routine ? 'Change the routine' : 'New routine'} onClose={onClose} wide>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <Field label="What should the agent do each time?">
          <textarea data-autofocus rows={4} value={prompt} onChange={(event) => setPrompt(event.target.value)} placeholder="For example: update the dependencies, run the tests and say what changed." />
        </Field>
        <div className="form-grid">
          <Field label="Project" hint={chosen && !workers[chosen.worker_id]?.online ? 'Its worker is offline now: a run only starts while the worker is there.' : undefined}>
            <select value={project} onChange={(event) => setProject(event.target.value)}>
              {!chosen && <option value="">Choose a project</option>}
              {list.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Name" hint="Taken from the first line when empty">
            <input value={name} onChange={(event) => setName(event.target.value)} />
          </Field>
        </div>
        <FieldGroup label="Schedule" hint={<>Cron: minute, hour, day of the month, month, day of the week. Times are in {timezone}.</>}>
          <input value={schedule} aria-label="Schedule" spellCheck={false} autoComplete="off" className="mono" onChange={(event) => setSchedule(event.target.value)} placeholder="0 9 * * 1-5" />
          <div className="chips">
            {PRESETS.map((preset) => (
              <button type="button" key={preset.schedule} className={`chip chip-choice ${schedule.trim() === preset.schedule ? 'active' : ''}`} onClick={() => setSchedule(preset.schedule)}>
                {preset.label}
              </button>
            ))}
          </div>
          <span className={`field-hint ${preview?.error ? 'field-hint-error' : ''}`} role="status" aria-label="When it runs">
            {!preview ? ' ' : preview.error ? preview.error : `Runs next: ${preview.next.map((ts) => when(ts, timezone)).join(' · ')}`}
          </span>
        </FieldGroup>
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
          <Button variant="filled" type="submit" icon={routine ? 'check' : 'plus'} busy={busy} disabled={!prompt.trim() || !project || !schedule.trim()}>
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

  return (
    <article className={`card entity routine ${routine.enabled ? '' : 'entity-offline'}`} aria-label={routine.name}>
      <div className="entity-head">
        <Icon name="clock" size={18} />
        <h3 onClick={onEdit} title="Click to change">
          {routine.name}
        </h3>
        <span className="spacer" />
        <label className="switch switch-bare" title={routine.enabled ? 'Runs on its schedule' : 'Switched off'}>
          <input type="checkbox" role="switch" aria-label="On" checked={routine.enabled} onChange={(event) => void attempt(() => saveRoutine(routine.id, { enabled: event.target.checked }))} />
          <span className="switch-track" aria-hidden="true" />
        </label>
        <Button variant="tonal" icon="play" busy={running} disabled={!worker?.online} onClick={run} title="Start a run now, whatever the schedule says">
          Run now
        </Button>
        <IconButton icon="edit" label="Change this routine" onClick={onEdit} />
        <IconButton icon="trash" label="Remove this routine" danger onClick={remove} />
      </div>
      <div className="entity-meta">
        <code>{routine.schedule}</code> · {routine.enabled && routine.next_run_at ? `next ${when(routine.next_run_at, timezone)}` : 'switched off'} · in {project?.name ?? 'a removed project'}
        {worker && !worker.online ? ' (worker offline)' : ''}
        {routine.worktree ? ' · own worktree' : ''}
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
          Prompts that start a coding session in a project on a schedule. Times are in {timezone}
          {here && here !== timezone ? ` (this browser is in ${here})` : ''}; change that under <a href="#/settings">Settings</a>.
        </p>
        {list.length === 0 ? (
          <Empty icon="clock" title="No routines yet">
            Have an agent do something every morning, every hour or every Monday: update dependencies, triage what came in, look at what failed overnight.
          </Empty>
        ) : (
          list.map((routine) => <RoutineCard key={routine.id} routine={routine} runs={runs[routine.id] ?? []} now={now} onEdit={() => setEditing(routine)} />)
        )}
      </div>
      {editing && <EditRoutine routine={editing === 'new' ? undefined : editing} onClose={() => setEditing(null)} />}
    </div>
  );
}
