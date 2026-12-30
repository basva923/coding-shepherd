// The secrets of the projects: what their code signs in to other services
// with. They are managed here, in one place, and set as environment
// variables for the agents that work in the projects they are shared with.
// The server can only read them while they are unlocked (`vault.rs`).

import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { navigate, copyText } from '../lib';
import { addVaultPasskey, attempt, changeVault, createVault, notify, unlockVault, useStore } from '../store';
import type { SecretInfo } from '../types';
import { Banner, Button, Dialog, Empty, Field, FieldGroup, Icon, IconButton } from '../ui';

const HOURS = [1, 2, 4, 8, 12, 24];
/** A value that is shown is hidden again after this long. */
const SHOWN_FOR = 30_000;

const copy = async (text: string) => ((await copyText(text)) ? notify('info', 'Copied.') : notify('error', 'This browser did not let the page copy it.'));

const time = (at: number) => new Date(at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** The recovery code, which is there this once. */
function RecoveryCode({ code, onClose }: { code: string; onClose: () => void }) {
  return (
    <Dialog title="Your recovery code" onClose={onClose}>
      <div className="form">
        <p>It unlocks the secrets when your passkeys cannot. Keep it in a password manager, not on the server. It is not shown again.</p>
        <code className="recovery-code">{code}</code>
        <div className="dialog-actions">
          <Button variant="text" icon="copy" onClick={() => void copy(code)}>
            Copy
          </Button>
          <Button variant="filled" onClick={onClose}>
            I have kept it
          </Button>
        </div>
      </div>
    </Dialog>
  );
}

/** Unlock with a passkey, or with the recovery code. */
function Unlock({ onDone }: { onDone?: () => void }) {
  const passkeys = useStore((s) => s.vault.passkeys);
  const [byCode, setByCode] = useState(passkeys.length === 0);
  const [code, setCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const unlock = async (recovery?: string) => {
    setBusy(true);
    setError('');
    try {
      await unlockVault(recovery);
      onDone?.();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="stack">
      {byCode ? (
        <form
          className="row"
          style={{ flexWrap: 'wrap' }}
          onSubmit={(event) => {
            event.preventDefault();
            void unlock(code);
          }}
        >
          <input className="recovery-input" aria-label="Recovery code" placeholder="XXXX-XXXX-…" value={code} onChange={(event) => setCode(event.target.value)} autoComplete="off" spellCheck={false} />
          <Button variant="filled" type="submit" icon="unlock" busy={busy} disabled={!code.trim()}>
            Unlock
          </Button>
        </form>
      ) : (
        <div>
          <Button variant="filled" icon="unlock" busy={busy} onClick={() => void unlock()}>
            Unlock with a passkey
          </Button>
        </div>
      )}
      {passkeys.length > 0 && (
        <button type="button" className="link" onClick={() => setByCode(!byCode)}>
          {byCode ? 'Use a passkey' : 'Use the recovery code'}
        </button>
      )}
      {error && <Banner kind="error">{error}</Banner>}
    </div>
  );
}

function SetUp({ onCode }: { onCode: (code: string) => void }) {
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const create = async (how: 'passkey' | 'code') => {
    setBusy(how);
    setError('');
    try {
      onCode(await createVault(how === 'passkey'));
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy('');
    }
  };
  return (
    <section className="card" aria-label="Set up secrets">
      <h2>
        <Icon name="lock" /> Secrets
      </h2>
      <p className="muted">
        Keep the keys and passwords your projects need here. Agents, terminals and <code>!</code> commands get them as environment variables, in memory only. They are stored encrypted, and your passkey unlocks them:
        signing in is enough. When you are away they are locked, while work that is under way goes on.
      </p>
      <div className="row" style={{ flexWrap: 'wrap' }}>
        <Button variant="filled" icon="key" busy={busy === 'passkey'} disabled={!!busy} onClick={() => void create('passkey')}>
          Set up with a passkey
        </Button>
        <Button variant="text" busy={busy === 'code'} disabled={!!busy} onClick={() => void create('code')}>
          Use a recovery code only
        </Button>
      </div>
      {error && <Banner kind="error">{error}</Banner>}
    </section>
  );
}

/** The projects something is shared with, as chips to switch on and off. */
function ProjectChoice({ chosen, onChange }: { chosen: string[]; onChange: (projects: string[]) => void }) {
  const projects = useStore((s) => s.projects);
  const workers = useStore((s) => s.workers);
  const list = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name)), [projects]);
  const names = list.map((p) => p.name);
  return (
    <FieldGroup label="Shared with" hint={list.length ? 'Agents in these projects get it. No others do.' : 'Add a project first; the secret can be shared with it later.'}>
      <div className="chips">
        {list.map((project) => {
          const on = chosen.includes(project.id);
          // Two projects can have one name, on two workers.
          const twin = names.indexOf(project.name) !== names.lastIndexOf(project.name);
          return (
            <button type="button" key={project.id} className={`chip chip-choice ${on ? 'active' : ''}`} aria-pressed={on} title={project.dir} onClick={() => onChange(on ? chosen.filter((id) => id !== project.id) : [...chosen, project.id])}>
              {on && <Icon name="check" size={14} />} {project.name}
              {twin && ` (${workers[project.worker_id]?.name ?? project.worker_id})`}
            </button>
          );
        })}
      </div>
    </FieldGroup>
  );
}

function EditSecret({ secret, project, onClose }: { secret?: SecretInfo; project: string; onClose: () => void }) {
  const [name, setName] = useState(secret?.name ?? '');
  const [value, setValue] = useState('');
  const [note, setNote] = useState(secret?.note ?? '');
  const [shared, setShared] = useState<string[]>(secret?.projects ?? (project ? [project] : []));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const save = async () => {
    setBusy(true);
    setError('');
    try {
      const body = { name, note, projects: shared, ...(value || !secret ? { value } : {}) };
      await changeVault(secret ? 'patch' : 'post', secret ? `/secrets/${secret.id}` : '/secrets', body);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };
  return (
    <Dialog title={secret ? `Change ${secret.name}` : 'Add a secret'} onClose={onClose}>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        <Field label="Name" hint="The environment variable it is set as">
          <input value={name} placeholder="STRIPE_KEY" onChange={(event) => setName(event.target.value)} autoComplete="off" spellCheck={false} />
        </Field>
        <Field label="Value" hint={secret ? 'Leave empty to keep the value it has' : undefined}>
          <textarea rows={2} className="mono" value={value} onChange={(event) => setValue(event.target.value)} autoComplete="off" spellCheck={false} />
        </Field>
        <Field label="Note" hint="What it is for. Agents read this; do not put anything secret here.">
          <input value={note} placeholder="Test account, read only" onChange={(event) => setNote(event.target.value)} />
        </Field>
        <ProjectChoice chosen={shared} onChange={setShared} />
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" busy={busy} disabled={!name.trim() || (!secret && !value)}>
            Save
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

function ImportEnv({ project, onClose }: { project: string; onClose: () => void }) {
  const [text, setText] = useState('');
  const [shared, setShared] = useState<string[]>(project ? [project] : []);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const run = async () => {
    setBusy(true);
    setError('');
    try {
      const { added } = await changeVault<{ added: number }>('post', '/import', { text, projects: shared });
      notify('info', `${added} secret${added === 1 ? '' : 's'} added. You can delete the .env file now.`);
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };
  return (
    <Dialog title="Import a .env file" onClose={onClose}>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void run();
        }}
      >
        <Field label="Contents of the file" hint="Every NAME=value line becomes a secret">
          <textarea rows={8} className="mono" value={text} onChange={(event) => setText(event.target.value)} autoComplete="off" spellCheck={false} />
        </Field>
        <ProjectChoice chosen={shared} onChange={setShared} />
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" busy={busy} disabled={!text.trim()}>
            Import
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

function SecretRow({ secret, open, onEdit }: { secret: SecretInfo; open: boolean; onEdit: () => void }) {
  const projects = useStore((s) => s.projects);
  const [value, setValue] = useState<string | null>(null);
  const hide = useRef<number | undefined>(undefined);
  useEffect(() => () => clearTimeout(hide.current), []);
  useEffect(() => setValue(null), [open, secret.updated_at]);
  const read = () => attempt(async () => (await api.post<{ value: string }>(`/api/vault/secrets/${secret.id}/value`)).value);
  const show = async () => {
    clearTimeout(hide.current);
    if (value !== null) return setValue(null);
    const text = await read();
    if (text === undefined) return;
    setValue(text);
    hide.current = window.setTimeout(() => setValue(null), SHOWN_FOR);
  };
  const remove = async () => {
    if (!confirm(`Remove ${secret.name}? Agents no longer get it.`)) return;
    await attempt(() => changeVault('delete', `/secrets/${secret.id}`));
  };
  return (
    <li aria-label={secret.name}>
      <Icon name="key" />
      <span className="rows-main">
        <strong className="mono">{secret.name}</strong>
        {value !== null && <code className="secret-value">{value}</code>}
        <span className="muted small">
          {secret.note && `${secret.note} · `}
          {secret.last_used_at ? `last used ${new Date(secret.last_used_at).toLocaleString()}` : 'not used yet'}
        </span>
        <span className="chips" style={{ marginTop: 4 }}>
          {secret.projects.map((id) => (
            <span className="chip" key={id}>
              {projects[id]?.name ?? 'a removed project'}
            </span>
          ))}
          {secret.projects.length === 0 && <span className="muted small">Not shared with a project</span>}
        </span>
      </span>
      {open && (
        <>
          <IconButton icon="eye" label={value === null ? 'Show the value' : 'Hide the value'} active={value !== null} onClick={() => void show()} />
          <IconButton icon="copy" label="Copy the value" onClick={() => void read().then((text) => (text === undefined ? undefined : copy(text)))} />
          <IconButton icon="edit" label="Change" onClick={onEdit} />
          <IconButton icon="trash" label="Remove" danger onClick={() => void remove()} />
        </>
      )}
    </li>
  );
}

export function Secrets() {
  const vault = useStore((s) => s.vault);
  const projects = useStore((s) => s.projects);
  const [code, setCode] = useState('');
  const [editing, setEditing] = useState<SecretInfo | 'new' | null>(null);
  const [importing, setImporting] = useState(false);
  const [only, setOnly] = useState('');
  const [busy, setBusy] = useState('');
  const list = useMemo(() => Object.values(projects).sort((a, b) => a.name.localeCompare(b.name)), [projects]);
  const shown = vault.secrets.filter((s) => !only || s.projects.includes(only));
  const act = async (what: string, action: () => Promise<unknown>) => {
    setBusy(what);
    await attempt(action);
    setBusy('');
  };
  const recovery = code && <RecoveryCode code={code} onClose={() => setCode('')} />;

  if (!vault.exists)
    return (
      <>
        <SetUp onCode={setCode} />
        {recovery}
      </>
    );
  return (
    <>
      <section className="card" aria-label="Lock">
        <h2>
          <Icon name={vault.open ? 'unlock' : 'lock'} /> {vault.open ? `Unlocked until ${time(vault.until ?? 0)}` : 'Locked'}
        </h2>
        {vault.open ? (
          <>
            <p className="muted">Agents that start now get the secrets of their project. When you lock, or the time is up, nobody can get them any more; agents that are at work keep theirs until they are done, and are stopped soon after.</p>
            <div className="row" style={{ flexWrap: 'wrap' }}>
              <Button variant="tonal" icon="lock" busy={busy === 'lock'} onClick={() => void act('lock', () => changeVault('post', '/lock'))}>
                Lock
              </Button>
              <label className="row">
                <span className="muted" style={{ whiteSpace: 'nowrap' }}>
                  Stay unlocked for
                </span>
                <select className="select-fit" value={vault.hours} aria-label="Stay unlocked for" onChange={(event) => void act('hours', () => changeVault('patch', '', { hours: Number(event.target.value) }))}>
                  {[...new Set([...HOURS, vault.hours])]
                    .sort((a, b) => a - b)
                    .map((hours) => (
                      <option key={hours} value={hours}>
                        {hours} hour{hours === 1 ? '' : 's'}
                      </option>
                    ))}
                </select>
              </label>
            </div>
          </>
        ) : (
          <Unlock />
        )}
      </section>

      <section className="card" aria-label="Secrets">
        <h2>
          <Icon name="key" /> Secrets
        </h2>
        <div className="row" style={{ flexWrap: 'wrap', marginBottom: 8 }}>
          {list.length > 0 && (
            <select className="select-fit" value={only} aria-label="Show the secrets of" onChange={(event) => setOnly(event.target.value)}>
              <option value="">All projects</option>
              {list.map((project) => (
                <option key={project.id} value={project.id}>
                  {project.name}
                </option>
              ))}
            </select>
          )}
          <span className="spacer" />
          <Button variant="text" icon="upload" disabled={!vault.open} onClick={() => setImporting(true)}>
            Import .env
          </Button>
          <Button variant="tonal" icon="plus" disabled={!vault.open} onClick={() => setEditing('new')}>
            Add a secret
          </Button>
        </div>
        {shown.length ? (
          <ul className="rows">
            {shown.map((secret) => (
              <SecretRow key={secret.id} secret={secret} open={vault.open} onEdit={() => setEditing(secret)} />
            ))}
          </ul>
        ) : (
          <Empty icon="key" title={only ? 'This project has no secrets' : 'No secrets yet'}>
            Add them one by one, or paste a project's .env file.
          </Empty>
        )}
      </section>

      <section className="card" aria-label="Ways to unlock">
        <h2>
          <Icon name="shield" /> Ways to unlock
        </h2>
        <p className="muted">
          {vault.passkeys.length === 0 ? 'No passkey unlocks the secrets, only the recovery code.' : `${vault.passkeys.length} passkey${vault.passkeys.length === 1 ? '' : 's'} and the recovery code unlock the secrets.`} Do this on each device you sign in with.
        </p>
        <div className="row" style={{ flexWrap: 'wrap' }}>
          <Button
            variant="tonal"
            icon="key"
            disabled={!vault.open}
            busy={busy === 'passkey'}
            onClick={() =>
              void act('passkey', async () => {
                await addVaultPasskey();
                notify('info', 'This passkey unlocks the secrets now, also when you sign in with it.');
              })
            }
          >
            Let a passkey unlock them
          </Button>
          <Button
            variant="text"
            icon="refresh"
            disabled={!vault.open}
            busy={busy === 'recovery'}
            onClick={() => confirm('Make a new recovery code? The one you have stops working.') && void act('recovery', async () => setCode((await api.post<{ recovery: string }>('/api/vault/recovery')).recovery))}
          >
            New recovery code
          </Button>
          <Button variant="text" icon="trash" busy={busy === 'remove'} onClick={() => confirm('Remove every secret, and every way to unlock them? This cannot be undone.') && void act('remove', () => changeVault('delete', ''))}>
            Remove everything
          </Button>
        </div>
      </section>
      {editing && <EditSecret secret={editing === 'new' ? undefined : editing} project={only} onClose={() => setEditing(null)} />}
      {importing && <ImportEnv project={only} onClose={() => setImporting(false)} />}
      {recovery}
    </>
  );
}

/**
 * An agent, a command or a terminal had to start without its project's
 * secrets: say so, wherever the person is, with the way to help it.
 */
export function SecretsWanted() {
  const vault = useStore((s) => s.vault);
  const ended = useStore((s) => s.signInEnded);
  const project = useStore((s) => s.projects[s.vault.wanted?.project_id ?? '']);
  const [dismissed, setDismissed] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const wanted = vault.wanted;
  // One thing at a time: signing in unlocks them as well.
  if (!wanted || vault.open || ended || dismissed === wanted.at) return null;
  const unlock = async () => {
    if (vault.passkeys.length === 0) {
      setDismissed(wanted.at);
      return navigate('/settings/secrets');
    }
    setBusy(true);
    setError('');
    try {
      await unlockVault();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="sign-in-again" role="dialog" aria-label="Secrets are locked">
      <div className="sign-in-again-text">
        <strong>{project?.name ?? 'A project'} works without its secrets</strong>
        <span className="muted">They are locked. Unlock them, and its sessions get them with their next message.</span>
      </div>
      <div className="sign-in-again-actions">
        <Button variant="filled" icon="unlock" busy={busy} onClick={() => void unlock()}>
          Unlock
        </Button>
        <button type="button" className="link" onClick={() => setDismissed(wanted.at)}>
          Not now
        </button>
      </div>
      {error && <Banner kind="error">{error}</Banner>}
    </div>
  );
}
