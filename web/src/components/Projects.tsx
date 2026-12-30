// Projects: the folders, on your workers, that coding sessions run in. A
// project is a name, a folder and the worker the folder is on. This page
// lists them with what their sessions are doing, and adds, renames and
// removes them; the dialog that adds one is also used where a session is
// started.

import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { needs } from '../attention';
import { isActive, navigate, setPrefs, shortPath } from '../lib';
import { attempt, createProject, endsWithProject, removeProject, renameProject, useStore } from '../store';
import type { DirListing, Project, Session } from '../types';
import { Banner, Button, Dialog, Empty, Field, FieldGroup, Icon, IconButton } from '../ui';

/** Walk the folders of a worker and choose one. */
function FolderPicker({ workerId, value, onChange }: { workerId: string; value: string; onChange: (path: string) => void }) {
  const [listing, setListing] = useState<DirListing | null>(null);
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(false);
  const latest = useRef(0);
  // What the box holds now: an answer that was asked for before the user
  // typed must not replace what they typed.
  const typed = useRef(value);
  typed.current = value;

  const open = async (path: string) => {
    // Only the answer to the newest request counts.
    const request = ++latest.current;
    const before = typed.current;
    setLoading(true);
    setError('');
    try {
      const result = await api.get<DirListing>(`/api/workers/${workerId}/dirs?path=${encodeURIComponent(path)}`);
      if (request !== latest.current || typed.current !== before) return;
      setListing(result);
      onChange(result.path);
    } catch (e) {
      if (request === latest.current) setError(errorMessage(e));
    } finally {
      if (request === latest.current) setLoading(false);
    }
  };

  // Start where the worker starts: its home, or the folder it is limited to.
  useEffect(() => {
    void open(value);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workerId]);

  return (
    <div className="stack" style={{ gap: 6 }}>
      <div className="row">
        <input
          value={value}
          aria-label="Folder"
          onChange={(event) => onChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              void open(value);
            }
          }}
          placeholder="/path/to/project"
          spellCheck={false}
        />
        <Button variant="tonal" busy={loading} onClick={() => open(value)}>
          Open
        </Button>
      </div>
      {error && (
        <span className="field-hint" style={{ color: 'var(--error)' }}>
          {error}
        </span>
      )}
      {listing && (
        <div className="menu" style={{ maxHeight: 180, boxShadow: 'none', border: '1px solid var(--outline-variant)' }}>
          {listing.parent && (
            <button type="button" className="menu-item" onClick={() => open(listing.parent!)}>
              <Icon name="folder" size={16} /> <span>..</span>
            </button>
          )}
          {listing.dirs.map((dir) => (
            <button type="button" className="menu-item" key={dir.name} onClick={() => open(`${listing.path.replace(/\/$/, '')}/${dir.name}`)}>
              <Icon name={dir.is_git ? 'git' : 'folder'} size={16} />
              <span style={{ color: 'var(--on-surface)' }}>{dir.name}</span>
            </button>
          ))}
          {listing.dirs.length === 0 && <div className="menu-label">No sub-folders</div>}
        </div>
      )}
    </div>
  );
}

const folderName = (path: string) => path.split('/').filter(Boolean).pop() ?? '';

/** Make a folder on a worker a project. `workerId` fixes the worker. */
export function AddProject({ workerId, onClose, onCreated }: { workerId?: string; onClose: () => void; onCreated?: (project: Project) => void }) {
  const workers = useStore((s) => s.workers);
  const online = useMemo(() => Object.values(workers).filter((w) => w.online && (!workerId || w.id === workerId)), [workers, workerId]);
  const [chosen, setChosen] = useState('');
  const worker = online.find((w) => w.id === chosen) ?? online[0];
  const [dir, setDir] = useState('');
  const [name, setName] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const add = async () => {
    if (!worker) return;
    setBusy(true);
    setError('');
    try {
      const project = await createProject({ worker_id: worker.id, dir, name: name.trim() || undefined });
      onCreated?.(project);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  if (!worker) {
    return (
      <Dialog title="Add a project" onClose={onClose}>
        <div className="form">
          <p>{workerId ? 'This worker is offline.' : 'No worker is online.'} A project is a folder on a worker, and the worker has to be there to choose it.</p>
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

  return (
    <Dialog title="Add a project" onClose={onClose} wide>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <p className="muted">A project is a folder on one of your workers. Coding sessions run in it, and conversations held there in the agent's own terminal come along.</p>
        {online.length > 1 && (
          <Field label="Worker">
            <select
              value={worker.id}
              onChange={(event) => {
                setChosen(event.target.value);
                setDir('');
              }}
            >
              {online.map((w) => (
                <option key={w.id} value={w.id}>
                  {w.name}
                  {w.info.hostname && w.info.hostname !== w.name ? ` — ${w.info.hostname}` : ''}
                </option>
              ))}
            </select>
          </Field>
        )}
        <FieldGroup label={online.length > 1 ? 'Folder' : `Folder on ${worker.name}`} hint="The folder of one project — never a home directory.">
          <FolderPicker key={worker.id} workerId={worker.id} value={dir} onChange={setDir} />
        </FieldGroup>
        <Field label="Name" hint="The folder's name when left empty">
          <input value={name} placeholder={folderName(dir)} onChange={(event) => setName(event.target.value)} />
        </Field>
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" icon="plus" busy={busy} disabled={!dir.trim()}>
            Add project
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

/** What the sessions of a project are doing, in a few words. */
function activity(sessions: Session[]): string {
  const live = sessions.filter((s) => !s.archived_at);
  if (live.length === 0) return sessions.length ? `${sessions.length} archived` : 'no sessions yet';
  const waiting = live.filter((s) => needs(s)).length;
  const working = live.filter((s) => !needs(s) && isActive(s.state)).length;
  const done = live.length - waiting - working;
  return [waiting && `${waiting} need${waiting === 1 ? 's' : ''} you`, working && `${working} working`, done && `${done} done`].filter(Boolean).join(' · ');
}

function ProjectCard({ project, sessions, onNew }: { project: Project; sessions: Session[]; onNew: (projectId: string) => void }) {
  const worker = useStore((s) => s.workers[project.worker_id]);
  const routines = useStore((s) => Object.values(s.routines).filter((r) => endsWithProject(r, project.id)).length);
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(project.name);
  useEffect(() => setName(project.name), [project.name]);

  const rename = async () => {
    setEditing(false);
    if (name.trim() && name !== project.name) await attempt(() => renameProject(project.id, name));
    else setName(project.name);
  };
  const remove = async () => {
    const gone = routines ? ` ${routines === 1 ? 'The routine that only runs' : `The ${routines} routines that only run`} there on a schedule ${routines === 1 ? 'is' : 'are'} removed with it.` : '';
    if (!confirm(`Remove the project "${project.name}"? Its sessions are archived and stay readable.${gone} Nothing on ${worker?.name ?? 'the worker'} is deleted.`)) return;
    await attempt(() => removeProject(project.id));
  };
  const show = () => {
    setPrefs({ project: project.id });
    navigate('/board');
  };

  return (
    <article className={`card entity ${worker?.online ? '' : 'entity-offline'}`} aria-label={project.name}>
      <div className="entity-head">
        <Icon name="folder" size={18} />
        {editing ? (
          <input value={name} aria-label="Project name" autoFocus onChange={(event) => setName(event.target.value)} onBlur={rename} onKeyDown={(event) => event.key === 'Enter' && void rename()} />
        ) : (
          <h3 onClick={() => setEditing(true)} title="Click to rename">
            {project.name}
          </h3>
        )}
        <span className="spacer" />
        <Button variant="tonal" icon="plus" disabled={!worker?.online} onClick={() => onNew(project.id)}>
          New session
        </Button>
        <IconButton icon="trash" label="Remove this project" danger onClick={remove} />
      </div>
      <div className="entity-meta">
        <span className={`dot ${worker?.online ? 'dot-online' : 'dot-offline'}`} style={{ display: 'inline-block', marginRight: 6 }} />
        {worker?.name ?? 'removed worker'}
        {worker && !worker.online ? ' (offline)' : ''} · <span title={project.dir}>{shortPath(project.dir, worker?.info.home)}</span> ·{' '}
        <button type="button" className="link" onClick={show} title="Show its sessions on the board">
          {activity(sessions)}
        </button>
      </div>
    </article>
  );
}

export function Projects({ onNew }: { onNew: (projectId: string) => void }) {
  const projects = useStore((s) => s.projects);
  const sessions = useStore((s) => s.sessions);
  const [adding, setAdding] = useState(false);
  const list = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name) || a.created_at - b.created_at), [projects]);
  const byProject = useMemo(() => {
    const map: Record<string, Session[]> = {};
    for (const session of Object.values(sessions)) if (session.project_id) (map[session.project_id] ??= []).push(session);
    return map;
  }, [sessions]);

  return (
    <div className="page">
      <div className="page-inner">
        <div className="page-title">
          <h1>Projects</h1>
          <span className="spacer" />
          <Button variant="filled" icon="plus" onClick={() => setAdding(true)}>
            Add project
          </Button>
        </div>
        <p className="muted">The folders, on your workers, that coding sessions run in.</p>
        {list.length === 0 ? (
          <Empty icon="folder" title="No projects yet">
            Add the folder of a project on one of your workers, and start sessions in it.
          </Empty>
        ) : (
          list.map((project) => <ProjectCard key={project.id} project={project} sessions={byProject[project.id] ?? []} onNew={onNew} />)
        )}
      </div>
      {adding && <AddProject onClose={() => setAdding(false)} />}
    </div>
  );
}
