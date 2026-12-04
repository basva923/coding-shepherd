// Starting a coding session takes two answers: what to do, and in which
// project. The model and its reasoning effort are shown too, set to your
// defaults: they decide what a session costs and how well it does, so they
// should never be a surprise. Everything else has a sensible default and
// sits behind "Options".

import { useMemo, useState } from 'react';
import { errorMessage } from '../api';
import { agentLabel, defaultAgent, navigate, sessionPath, shortPath, tierLabel, usePrefs } from '../lib';
import { expandPrompt, fillPrompt, kept } from '../prompts';
import { createSession, useStore } from '../store';
import type { Worker } from '../types';
import { Banner, Button, Dialog, Field, Switch } from '../ui';
import { AddProject } from './Projects';

const NEW_PROJECT = 'new';

export function NewSession({ prompt: initialPrompt, project: initialProject, onClose }: { prompt: string; project?: string; onClose: () => void }) {
  const workers = useStore((s) => s.workers);
  const projects = useStore((s) => s.projects);
  const sessions = useStore((s) => s.sessions);
  const defaults = useStore((s) => s.defaults);
  const routines = useStore((s) => s.routines);
  const savedList = useMemo(() => kept(Object.values(routines)), [routines]);
  const prefs = usePrefs();
  const anyOnline = useMemo(() => Object.values(workers).some((w) => w.online), [workers]);

  // Projects whose worker is there first, each group by name.
  const list = useMemo(
    () => Object.values(projects).sort((a, b) => Number(!!workers[b.worker_id]?.online) - Number(!!workers[a.worker_id]?.online) || a.name.localeCompare(b.name)),
    [projects, workers],
  );
  // The project asked for, the one the lists show, or the one used last.
  const [choice, setChoice] = useState(() => {
    const usable = (id?: string | null) => (id && projects[id] && workers[projects[id].worker_id]?.online ? id : '');
    const latest = Object.values(sessions)
      .filter((s) => s.kind === 'coding' && usable(s.project_id))
      .sort((a, b) => b.created_at - a.created_at)[0];
    return usable(initialProject) || usable(prefs.project) || usable(latest?.project_id) || list.find((p) => usable(p.id))?.id || '';
  });
  const [adding, setAdding] = useState(false);
  const project = projects[choice];
  const worker: Worker | undefined = project ? workers[project.worker_id] : undefined;

  const [prompt, setPrompt] = useState(initialPrompt);
  const [options, setOptions] = useState(false);
  const [backend, setBackend] = useState('');
  // `null`: not chosen by hand, so the default for this agent applies.
  const [chosenModel, setModel] = useState<string | null>(null);
  const [chosenEffort, setEffort] = useState<string | null>(null);
  const [chosenTier, setTier] = useState<string | null>(null);
  const [worktree, setWorktree] = useState(false);
  const [ask, setAsk] = useState(false);
  const [title, setTitle] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const backends = worker?.info.backends ?? [];
  // The real agent when it is ready, otherwise whatever is.
  const activeBackend = backends.find((b) => b.name === backend) ?? defaultAgent(backends, defaults.session_agent);
  const models = activeBackend?.models ?? [];
  // Your default model where this agent offers it, otherwise the agent's first.
  const model = chosenModel !== null && models.some((m) => m.id === chosenModel) ? chosenModel : (models.find((m) => m.id === defaults.session_model)?.id ?? models[0]?.id ?? '');
  const efforts = models.find((m) => m.id === model)?.efforts ?? [];
  const effort = chosenEffort !== null && (chosenEffort === '' || efforts.includes(chosenEffort)) ? chosenEffort : efforts.includes(defaults.session_effort) ? defaults.session_effort : '';
  // The context window: one the model offers, your default, else the model's own.
  const tiers = models.find((m) => m.id === model)?.tiers ?? [];
  const offers = (id: string | null) => id !== null && tiers.some((t) => t.id === id);
  const tier = offers(chosenTier) ? chosenTier! : offers(defaults.session_context_tier) ? defaults.session_context_tier : (tiers[0]?.id ?? '');

  const create = async () => {
    setBusy(true);
    setError('');
    try {
      const session = await createSession({
        kind: 'coding',
        project_id: choice,
        backend: activeBackend?.name,
        model: model || undefined,
        effort: effort || undefined,
        context_tier: tier || undefined,
        permission_mode: ask ? 'ask' : 'auto',
        // What is sent is what this dialog showed: the server adds nothing.
        defaults: false,
        worktree,
        // `/name` of a routine stands for its prompt here too.
        prompt: (expandPrompt(prompt, savedList) ?? prompt.trim()) || undefined,
        title: title.trim() || undefined,
      });
      onClose();
      navigate(sessionPath(session.id));
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  if (!anyOnline) {
    return (
      <Dialog title="New session" onClose={onClose}>
        <div className="form">
          <p>No worker is online. A worker is a machine (or dev container) that runs the coding agents.</p>
          <div className="dialog-actions">
            <Button
              variant="filled"
              onClick={() => {
                onClose();
                navigate('/workers');
              }}
            >
              Add or check workers
            </Button>
          </div>
        </div>
      </Dialog>
    );
  }

  if (list.length === 0) {
    return (
      <>
        <Dialog title="New session" onClose={onClose}>
          <div className="form">
            <p>A coding session runs in a project: a folder on one of your workers. There are no projects yet.</p>
            <div className="dialog-actions">
              <Button variant="text" onClick={onClose}>
                Cancel
              </Button>
              <Button variant="filled" icon="plus" onClick={() => setAdding(true)}>
                Add a project
              </Button>
            </div>
          </div>
        </Dialog>
        {adding && <AddProject onClose={() => setAdding(false)} onCreated={(created) => setChoice(created.id)} />}
      </>
    );
  }

  return (
    <Dialog title="New session" onClose={onClose} wide>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void create();
        }}
      >
        <Field label="What should the agent do?" hint={savedList.length > 0 ? 'A slash and the name of a routine stands for its prompt.' : undefined}>
          <textarea
            data-autofocus
            rows={4}
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
            placeholder="Describe the task. You can also leave this empty and start the conversation afterwards."
            onKeyDown={(event) => {
              if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) void create();
            }}
          />
        </Field>

        {savedList.length > 0 && (
          <select
            className="dense"
            aria-label="Prompt of a routine"
            value=""
            onChange={(event) => {
              const chosen = savedList.find((p) => p.name === event.target.value);
              if (chosen) setPrompt((current) => (current.trim() ? `${current.trimEnd()}\n\n${fillPrompt(chosen)}` : fillPrompt(chosen)));
            }}
          >
            <option value="">Put in the prompt of a routine…</option>
            {savedList.map((p) => (
              <option key={p.name} value={p.name}>
                /{p.name}
              </option>
            ))}
          </select>
        )}

        <Field label="Project" hint={project ? `${worker?.name ?? 'removed worker'} · ${shortPath(project.dir, worker?.info.home)}` : undefined}>
          <select value={choice} onChange={(event) => (event.target.value === NEW_PROJECT ? setAdding(true) : setChoice(event.target.value))}>
            {!project && <option value="">Choose a project</option>}
            {list.map((p) => (
              <option key={p.id} value={p.id} disabled={!workers[p.worker_id]?.online}>
                {p.name}
                {workers[p.worker_id]?.online ? '' : ' (worker offline)'}
              </option>
            ))}
            <option value={NEW_PROJECT}>New project…</option>
          </select>
        </Field>

        <div className="form-grid">
          <Field label="Model">
            <select
              value={model}
              disabled={models.length < 2}
              onChange={(event) => {
                setModel(event.target.value);
                setEffort(null);
                setTier(null);
              }}
            >
              {models.length === 0 && <option value="">The agent's default</option>}
              {models.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.name}
                  {m.cost ? ` · ${m.cost}` : ''}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Reasoning">
            <select value={effort} disabled={efforts.length === 0} onChange={(event) => setEffort(event.target.value)}>
              <option value="">{efforts.length === 0 ? 'Not adjustable for this model' : "The model's default"}</option>
              {efforts.map((e) => (
                <option key={e} value={e}>
                  {e}
                </option>
              ))}
            </select>
          </Field>
          {tiers.length > 0 && (
            <Field label="Context window">
              <select value={tier} onChange={(event) => setTier(event.target.value)}>
                {tiers.map((t) => (
                  <option key={t.id} value={t.id}>
                    {tierLabel(t)}
                  </option>
                ))}
              </select>
            </Field>
          )}
        </div>

        <button type="button" className="link" style={{ alignSelf: 'flex-start' }} aria-expanded={options} onClick={() => setOptions(!options)}>
          {options ? 'Fewer options' : 'Options'}
        </button>
        {options && (
          <>
            {backends.length > 1 && (
              <Field label="Agent">
                <select
                  value={activeBackend?.name ?? ''}
                  onChange={(event) => {
                    setBackend(event.target.value);
                    setModel(null);
                    setEffort(null);
                    setTier(null);
                  }}
                >
                  {backends.map((b) => (
                    <option key={b.name} value={b.name} disabled={!b.ready}>
                      {agentLabel(b.name)}
                      {b.ready ? '' : ' (not ready)'}
                    </option>
                  ))}
                </select>
              </Field>
            )}
            <Switch
              checked={worktree}
              onChange={setWorktree}
              label="Own git worktree"
              hint="A separate branch and checkout, so several sessions can change one repository at once (the project has to be a git repository)"
            />
            <Switch checked={ask} onChange={setAsk} label="Ask before running tools" hint="Every command and edit waits for your approval" />
            <Field label="Name" hint="Taken from the first message when empty">
              <input value={title} onChange={(event) => setTitle(event.target.value)} />
            </Field>
          </>
        )}

        {activeBackend && !activeBackend.ready && <Banner kind="warn">The {activeBackend.name} agent on {worker?.name} is not ready: {activeBackend.detail ?? 'unknown reason'}. See Workers.</Banner>}
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" icon="bolt" busy={busy} disabled={!project || !activeBackend?.ready}>
            Start
          </Button>
        </div>
      </form>
      {adding && <AddProject onClose={() => setAdding(false)} onCreated={(created) => setChoice(created.id)} />}
    </Dialog>
  );
}
