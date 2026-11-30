// Workers: the machines and dev containers where coding agents run. A
// machine has one worker; the folders its agents work in are its projects.
// Add a machine with a one-line command, or hand out a join key so
// containers add themselves; sign its agents in; rename, refresh or
// uninstall it.

import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { agentLabel, copyText, timeAgo, useNow } from '../lib';
import { attempt, notify, useStore } from '../store';
import type { BackendInfo, JoinKey, LoginPrompt, Worker } from '../types';
import { Banner, Button, Dialog, Field, FieldGroup, Icon, IconButton, Segmented, Spinner } from '../ui';
import { AddProject } from './Projects';

function Copyable({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="command">
      <pre>{text}</pre>
      <IconButton
        icon={copied ? 'check' : 'copy'}
        label={`Copy ${label}`}
        onClick={async () => {
          if (await copyText(text)) {
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          } else {
            notify('warn', 'Copy failed — select the text and copy it by hand.');
          }
        }}
      />
    </div>
  );
}

/** One machine, added by hand with a command that works once. */
function AddOnce({ onClose, onAddProject }: { onClose: () => void; onAddProject: (workerId: string) => void }) {
  const workers = useStore((s) => s.workers);
  const [name, setName] = useState('');
  const [command, setCommand] = useState('');
  const [expiresAt, setExpiresAt] = useState(0);
  const [targets, setTargets] = useState<string[]>([]);
  const [error, setError] = useState('');
  const known = useRef(new Set(Object.keys(workers)));
  const now = useNow(1000);

  // The first worker that shows up after the command was created is ours.
  const joined = command ? Object.values(workers).find((w) => !known.current.has(w.id)) : undefined;

  const generate = async () => {
    setError('');
    try {
      const result = await api.post<{ command: string; expires_at: number; targets: string[] }>('/api/workers/enroll', { name });
      setCommand(result.command);
      setExpiresAt(result.expires_at);
      setTargets(result.targets);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const remaining = Math.max(0, Math.round((expiresAt - now) / 1000));
  if (!command) {
    return (
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void generate();
        }}
      >
        <p className="muted">
          You get a one-line command to paste into a terminal on the machine. It works once and for 15 minutes. A machine needs one worker, however many projects it holds.
        </p>
        <Field label="Name" hint="Defaults to the machine's host name">
          <input value={name} onChange={(event) => setName(event.target.value)} />
        </Field>
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit">
            Create command
          </Button>
        </div>
      </form>
    );
  }
  if (joined) {
    return (
      <div className="form">
        <Banner kind="ok">
          <strong>{joined.name}</strong> is connected ({joined.info.hostname}).
        </Banner>
        <p className="muted">Next, tell it where to work: a project is a folder on this machine.</p>
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Done
          </Button>
          <Button
            variant="filled"
            icon="plus"
            onClick={() => {
              onClose();
              onAddProject(joined.id);
            }}
          >
            Add a project
          </Button>
        </div>
      </div>
    );
  }
  return (
    <div className="form">
      <p>On the Linux machine, as the user the agents should work as, run:</p>
      <Copyable text={command} label="the command" />
      <ul className="hints">
        <li>It downloads the worker, creates a key pair on that machine, registers the public key here and keeps the worker running as a service of that user.</li>
        <li>Where its agents work is up to you: you add the machine's projects here afterwards. Uninstalling it is done from this page too.</li>
        <li>The one-time code is an argument of the script, not part of the address it is fetched from: nothing in between gets to see it.</li>
        <li>
          Append <code>--project ~/code/shop</code> to add a folder as a project right away, <code>--root ~/code</code> to allow projects only inside that folder, and <code>--proxy http://…</code> when the machine reaches this server through a proxy.
        </li>
        {targets.length === 0 && <li>This server has no worker build to hand out. Place a shepherd-worker binary next to the server executable.</li>}
      </ul>
      <div className="row muted">
        {remaining > 0 ? (
          <>
            <Spinner /> Waiting for the worker to connect… ({Math.floor(remaining / 60)}:{String(remaining % 60).padStart(2, '0')})
          </>
        ) : (
          <>
            This command has expired.
            <button type="button" className="link" onClick={generate}>
              Create a new one
            </button>
          </>
        )}
      </div>
    </div>
  );
}

/** Machines that come and go add themselves with a reusable key. */
function AddWithKey({ onClose, onCreated }: { onClose: () => void; onCreated: () => void }) {
  const [name, setName] = useState('');
  const [created, setCreated] = useState<{ key: string; command: string } | null>(null);
  const [error, setError] = useState('');

  const generate = async () => {
    setError('');
    try {
      setCreated(await api.post<{ key: string; command: string }>('/api/join-keys', { name }));
      onCreated();
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  if (!created) {
    return (
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void generate();
        }}
      >
        <p className="muted">
          A join key lets machines add themselves: put it in a dev container's configuration and the container shows up here every time it starts — no terminal, no codes. It works until you revoke it.
        </p>
        <Field label="What is this key for?" hint="Shown in the list of keys, for example “dev containers”">
          <input value={name} onChange={(event) => setName(event.target.value)} />
        </Field>
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit">
            Create join key
          </Button>
        </div>
      </form>
    );
  }

  return <JoinKeyInstructions created={created} onClose={onClose} />;
}

/** How a dev container gets the key: from a file in the project, or from the developer's own environment. */
function JoinKeyInstructions({ created, onClose }: { created: { key: string; command: string }; onClose: () => void }) {
  const [where, setWhere] = useState<'file' | 'shell'>('file');
  // The container is a machine of its own, and its workspace is its project.
  const join = `${created.command} -s -- --name \${localWorkspaceFolderBasename} --project \${containerWorkspaceFolder}`;
  const fromFile = `"postStartCommand": "${join} --env-file \${containerWorkspaceFolder}/.env"`;
  const fromShell = `"containerEnv": {
  "SHEPHERD_JOIN_KEY": "\${localEnv:SHEPHERD_JOIN_KEY}",
  "COPILOT_GITHUB_TOKEN": "\${localEnv:COPILOT_GITHUB_TOKEN}"
},
"postStartCommand": "${join}"`;
  return (
    <div className="form">
      <Banner kind="warn">This key is shown only now. Anyone who has it can add a worker, so it must never be committed.</Banner>
      <Segmented
        label="Where the key is kept"
        value={where}
        onChange={setWhere}
        options={[
          { id: 'file', label: 'In the project’s .env file', icon: 'file' },
          { id: 'shell', label: 'In your shell environment', icon: 'terminal' },
        ]}
      />
      {where === 'file' ? (
        <>
          <FieldGroup label="1. In the project's .env file" hint="Make sure .env is listed in .gitignore; the worker warns when it is not. A line COPILOT_GITHUB_TOKEN=… in the same file signs the agent in as well.">
            <Copyable text={`SHEPHERD_JOIN_KEY=${created.key}`} label="the key" />
          </FieldGroup>
          <FieldGroup label="2. In the project's .devcontainer/devcontainer.json" hint="The container needs the GitHub Copilot CLI (npm install -g @github/copilot). Without a token in .env you sign it in from this page.">
            <Copyable text={fromFile} label="the configuration" />
          </FieldGroup>
        </>
      ) : (
        <>
          <FieldGroup label="1. On your own computer (for example in your shell profile)">
            <Copyable text={`export SHEPHERD_JOIN_KEY=${created.key}`} label="the key" />
          </FieldGroup>
          <FieldGroup label="2. In the project's .devcontainer/devcontainer.json" hint="The container needs the GitHub Copilot CLI (npm install -g @github/copilot). The token line signs it in; leave it out to sign in from this page instead.">
            <Copyable text={fromShell} label="the configuration" />
          </FieldGroup>
        </>
      )}
      <FieldGroup label="Any other machine" hint="With the key in its environment, or in a file named with --env-file.">
        <Copyable text={`${created.command} -s -- --name <name> --project <folder>`} label="the command" />
      </FieldGroup>
      <div className="dialog-actions">
        <Button variant="filled" onClick={onClose}>
          Done
        </Button>
      </div>
    </div>
  );
}

function AddWorker({ onClose, onKeyCreated, onAddProject }: { onClose: () => void; onKeyCreated: () => void; onAddProject: (workerId: string) => void }) {
  const [how, setHow] = useState<'once' | 'key'>('once');
  return (
    <Dialog title="Add a worker" onClose={onClose} wide>
      <div className="form">
        <Segmented
          label="How"
          value={how}
          onChange={setHow}
          options={[
            { id: 'once', label: 'One machine', icon: 'server' },
            { id: 'key', label: 'Dev containers', icon: 'box' },
          ]}
        />
        {how === 'once' ? <AddOnce onClose={onClose} onAddProject={onAddProject} /> : <AddWithKey onClose={onClose} onCreated={onKeyCreated} />}
      </div>
    </Dialog>
  );
}

const host = (url: string) => {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
};

/** Sign an agent in on a worker: the owner enters a code at the provider. */
function SignIn({ worker, backend, onClose }: { worker: Worker; backend: BackendInfo; onClose: () => void }) {
  const [prompt, setPrompt] = useState<LoginPrompt | null>(null);
  const [error, setError] = useState('');
  const ready = worker.info.backends.find((b) => b.name === backend.name)?.ready;
  const finished = useRef(false);
  finished.current = !!ready;

  useEffect(() => {
    void api
      .post<LoginPrompt>(`/api/workers/${worker.id}/login`, { backend: backend.name })
      .then(setPrompt)
      .catch((e) => setError(errorMessage(e)));
    // Closing the dialog before the sign-in completed abandons it.
    return () => {
      if (!finished.current) void api.delete(`/api/workers/${worker.id}/login?backend=${encodeURIComponent(backend.name)}`).catch(() => {});
    };
  }, [worker.id, backend.name]);

  return (
    <Dialog title={`Sign in ${agentLabel(backend.name)} on ${worker.name}`} onClose={onClose}>
      <div className="form">
        {ready ? (
          <Banner kind="ok">
            {agentLabel(backend.name)} on {worker.name} is signed in.
          </Banner>
        ) : error ? (
          <Banner kind="error">{error}</Banner>
        ) : !prompt ? (
          <div className="row muted">
            <Spinner /> Asking the worker for a sign-in code…
          </div>
        ) : (
          <>
            <p>Enter this code on the sign-in page:</p>
            <div className="usercode" aria-label="Sign-in code">
              {prompt.user_code}
            </div>
            <div className="row" style={{ justifyContent: 'center' }}>
              <Button variant="tonal" icon="copy" onClick={() => void copyText(prompt.user_code)}>
                Copy code
              </Button>
              <a className="btn btn-filled" href={prompt.verification_uri} target="_blank" rel="noreferrer noopener">
                <Icon name="external" size={18} />
                <span>Open sign-in page</span>
              </a>
            </div>
            <p className="muted small" style={{ textAlign: 'center' }}>
              The page is at <strong>{host(prompt.verification_uri)}</strong>. Check that it is your agent provider's before you enter the code.
            </p>
            <div className="row muted">
              <Spinner /> Waiting for you to finish there…
            </div>
            <p className="muted small">The sign-in stays on that machine, with the agent's own files; this server never sees it.</p>
          </>
        )}
        <div className="dialog-actions">
          <Button variant={ready ? 'filled' : 'text'} onClick={onClose}>
            {ready ? 'Done' : 'Cancel'}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}

/** Uninstall a worker: it removes itself from its machine, and is removed here. */
function UninstallWorker({ worker, projects, onClose }: { worker: Worker; projects: number; onClose: () => void }) {
  const [busy, setBusy] = useState(false);
  const where = `${worker.info.user ? `${worker.info.user}@` : ''}${worker.info.hostname || 'its machine'}`;
  const uninstall = async () => {
    setBusy(true);
    const result = await attempt(() => api.delete<{ uninstalling: boolean }>(`/api/workers/${worker.id}`));
    if (!result) return setBusy(false);
    notify('info', result.uninstalling ? `${worker.name} is uninstalling itself on ${where}.` : `${worker.name} is removed. It uninstalls itself when it next connects.`);
    onClose();
  };
  return (
    <Dialog title={`Uninstall ${worker.name}`} onClose={onClose}>
      <div className="form">
        <p>
          The worker stops and removes itself from <strong>{where}</strong>: its service, its identity and its session records. Worktrees of its sessions are kept, as they may hold uncommitted work.
        </p>
        <p>
          Here, {projects === 0 ? 'the worker is removed' : `the worker and its ${projects === 1 ? 'project are' : `${projects} projects are`} removed`}; its sessions are archived and stay readable.
        </p>
        {!worker.online && <Banner kind="info">It is offline now. It is removed here at once, and uninstalls itself the next time it connects.</Banner>}
        {worker.joined_with_key && <Banner kind="warn">It joined with a join key: a machine that holds that key can add itself again. Revoke the key as well to keep it out.</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="danger" icon="trash" busy={busy} onClick={uninstall}>
            Uninstall
          </Button>
        </div>
      </div>
    </Dialog>
  );
}

function WorkerCard({ worker, onAddProject }: { worker: Worker; onAddProject: (workerId: string) => void }) {
  const sessions = useStore((s) => s.sessions);
  const allProjects = useStore((s) => s.projects);
  const projects = Object.values(allProjects)
    .filter((p) => p.worker_id === worker.id)
    .sort((a, b) => a.name.localeCompare(b.name));
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(worker.name);
  const [refreshing, setRefreshing] = useState(false);
  const [signIn, setSignIn] = useState('');
  const [removing, setRemoving] = useState(false);
  const now = useNow();
  const count = Object.values(sessions).filter((s) => s.worker_id === worker.id && !s.archived_at).length;
  useEffect(() => setName(worker.name), [worker.name]);

  const rename = async () => {
    setEditing(false);
    if (name.trim() && name !== worker.name) await attempt(() => api.patch(`/api/workers/${worker.id}`, { name }));
  };
  const refresh = async () => {
    setRefreshing(true);
    await attempt(() => api.post(`/api/workers/${worker.id}/refresh`));
    setRefreshing(false);
  };
  // Until the worker's description says so itself: which update was asked for.
  const [asking, setAsking] = useState('');
  const update = async (backend: BackendInfo) => {
    setAsking(backend.name);
    const begun = await attempt(() => api.post(`/api/workers/${worker.id}/update-agent`, { backend: backend.name }));
    if (begun) notify('info', `${worker.name} is updating ${agentLabel(backend.name)}.`);
    setAsking('');
  };
  const signingIn = worker.info.backends.find((b) => b.name === signIn);

  return (
    <article className={`card entity ${worker.online ? '' : 'entity-offline'}`} aria-label={worker.name}>
      <div className="entity-head">
        <span className={`dot ${worker.online ? 'dot-online' : 'dot-offline'}`} title={worker.online ? 'Online' : 'Offline'} />
        {editing ? (
          <input value={name} aria-label="Worker name" autoFocus onChange={(event) => setName(event.target.value)} onBlur={rename} onKeyDown={(event) => event.key === 'Enter' && void rename()} />
        ) : (
          <h3 onClick={() => setEditing(true)} title="Click to rename">
            {worker.name}
          </h3>
        )}
        {worker.kind === 'embedded' && <span className="chip">built in</span>}
        <span className="spacer" />
        <IconButton icon="refresh" label="Check agents and models again" onClick={refresh} disabled={!worker.online} busy={refreshing} />
        {worker.kind !== 'embedded' && <IconButton icon="trash" label="Uninstall this worker" danger onClick={() => setRemoving(true)} />}
      </div>
      <div className="entity-meta">
        {worker.info.user && `${worker.info.user}@`}
        {worker.info.hostname || 'unknown host'} · {worker.info.os} {worker.info.arch} · v{worker.info.version || '?'} · {count} session{count === 1 ? '' : 's'} ·{' '}
        {worker.online ? 'online' : worker.last_seen_at ? `last seen ${timeAgo(worker.last_seen_at, now)} ago` : 'never connected'}
        {worker.info.roots?.length ? ` · projects only in ${worker.info.roots.join(', ')}` : ''}
      </div>
      <div className="entity-meta entity-projects row" style={{ flexWrap: 'wrap', gap: 6 }}>
        <span>{projects.length === 0 ? 'No projects yet' : 'Projects'}</span>
        {projects.map((project) => (
          <span key={project.id} className="chip" title={project.dir}>
            <Icon name="folder" size={14} /> {project.name}
          </span>
        ))}
        <button type="button" className="link" disabled={!worker.online} onClick={() => onAddProject(worker.id)}>
          Add project
        </button>
      </div>
      <div className="agents">
        {worker.info.backends.length === 0 && <span className="muted small">{worker.online ? 'Looking for agents…' : 'No agent information yet'}</span>}
        {worker.info.backends.map((backend) => (
          <div key={backend.name} className="agent">
            <strong>{agentLabel(backend.name)}</strong>
            <span className={`chip ${backend.ready ? 'chip-ok' : 'chip-bad'}`}>{backend.ready ? 'ready' : 'not ready'}</span>
            <span className="muted small">
              {backend.version ? `${backend.version} · ` : ''}
              {backend.detail ?? ''}
            </span>
            {!backend.ready && backend.can_login && worker.online && (
              <Button variant="tonal" icon="key" onClick={() => setSignIn(backend.name)}>
                Sign in
              </Button>
            )}
            {backend.can_update && worker.online && (
              <Button
                variant="text"
                icon="download"
                title={`Have ${agentLabel(backend.name)} update itself to its latest version on this machine`}
                busy={backend.updating || asking === backend.name}
                onClick={() => void update(backend)}
              >
                {backend.updating ? 'Updating…' : 'Update'}
              </Button>
            )}
            {backend.models.length > 0 && <span className="muted small">Models: {backend.models.map((m) => m.name).join(', ')}</span>}
          </div>
        ))}
      </div>
      {signingIn && <SignIn worker={worker} backend={signingIn} onClose={() => setSignIn('')} />}
      {removing && <UninstallWorker worker={worker} projects={projects.length} onClose={() => setRemoving(false)} />}
    </article>
  );
}

function JoinKeys({ keys, reload }: { keys: JoinKey[]; reload: () => void }) {
  if (keys.length === 0) return null;
  const revoke = async (key: JoinKey) => {
    if (!confirm(`Revoke the join key "${key.name || 'unnamed'}"? Machines can no longer join with it. Workers that already joined stay.`)) return;
    await attempt(() => api.delete(`/api/join-keys/${key.id}`));
    reload();
  };
  return (
    <section className="card">
      <h2>
        <Icon name="key" /> Join keys
      </h2>
      <p className="muted">Machines holding one of these keys can add themselves as workers.</p>
      <ul className="rows" style={{ marginBottom: 0 }}>
        {keys.map((key) => (
          <li key={key.id}>
            <span className="rows-main">
              <strong>{key.name || 'Join key'}</strong>
              <span className="muted small">
                Created {new Date(key.created_at).toLocaleDateString()} · used {key.uses} time{key.uses === 1 ? '' : 's'}
                {key.last_used_at ? `, last ${new Date(key.last_used_at).toLocaleString()}` : ''}
              </span>
            </span>
            <Button variant="text" onClick={() => revoke(key)}>
              Revoke
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function Workers() {
  const workers = useStore((s) => s.workers);
  const [adding, setAdding] = useState(false);
  // The worker a project is being added to.
  const [projectFor, setProjectFor] = useState('');
  const [keys, setKeys] = useState<JoinKey[]>([]);
  const loadKeys = () => void attempt(() => api.get<{ keys: JoinKey[] }>('/api/join-keys')).then((result) => result && setKeys(result.keys));
  useEffect(loadKeys, []);
  const list = Object.values(workers).sort((a, b) => Number(b.kind === 'embedded') - Number(a.kind === 'embedded') || a.created_at - b.created_at);
  return (
    <div className="page">
      <div className="page-inner">
        <div className="page-title">
          <h1>Workers</h1>
          <span className="spacer" />
          <Button variant="filled" icon="plus" onClick={() => setAdding(true)}>
            Add worker
          </Button>
        </div>
        <p className="muted">Machines and dev containers that run coding agents, one worker each. The built-in worker runs on the server itself and hosts Shepherd.</p>
        {list.map((worker) => (
          <WorkerCard key={worker.id} worker={worker} onAddProject={setProjectFor} />
        ))}
        <JoinKeys keys={keys} reload={loadKeys} />
      </div>
      {adding && <AddWorker onClose={() => setAdding(false)} onKeyCreated={loadKeys} onAddProject={setProjectFor} />}
      {projectFor && <AddProject workerId={projectFor} onClose={() => setProjectFor('')} />}
    </div>
  );
}
