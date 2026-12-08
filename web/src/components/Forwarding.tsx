// Port forwarding: a port of a worker's machine as localhost on another
// machine, so that what an agent runs there can be opened in the browser
// here. The machine that listens is another worker, or a computer that runs
// the forwarding script because a worker cannot be installed on it.

import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { timeAgo, useNow } from '../lib';
import { attempt, notify, useStore } from '../store';
import type { Forward, Forwarder } from '../types';
import { Banner, Button, Dialog, Field, Icon, IconButton, Spinner } from '../ui';
import { Copyable } from './Copyable';

/** A machine a port can be forwarded to, as the choice of one: `worker:<id>` or `forwarder:<id>`. */
const target = (kind: Forward['to_kind'], id: string) => `${kind}:${id}`;

/** The lowest port a machine listens on for a forward: the ones below belong to the system. */
const MIN_LOCAL_PORT = 1024;

const isPort = (text: string, min = 1) => /^\d{1,5}$/.test(text) && Number(text) >= min && Number(text) <= 65535;

function AddForward({ to, onClose, onAddComputer }: { to: string; onClose: () => void; onAddComputer: () => void }) {
  const workers = useStore((s) => s.workers);
  const forwarders = useStore((s) => s.forwarding.forwarders);
  const local = useStore((s) => s.localWorker);
  const sources = Object.values(workers).sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name));
  const [from, setFrom] = useState(sources[0]?.id ?? '');
  const [port, setPort] = useState('');
  const [chosen, setChosen] = useState(to);
  const [localPort, setLocalPort] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  // Anything but the machine the port is on. The server itself is rarely
  // where a browser is, so it comes last.
  const targets = [
    ...forwarders.map((f) => ({ id: target('forwarder', f.id), label: `${f.name} (forwarding script)` })),
    ...Object.values(workers)
      .filter((w) => w.id !== from)
      .sort((a, b) => Number(a.id === local) - Number(b.id === local) || a.name.localeCompare(b.name))
      .map((w) => ({ id: target('worker', w.id), label: `${w.name} (worker)` })),
  ];
  const toId = targets.some((t) => t.id === chosen) ? chosen : (targets[0]?.id ?? '');
  const there = localPort || port;
  const valid = isPort(port) && isPort(there, MIN_LOCAL_PORT) && from && toId;

  const submit = async () => {
    setError('');
    setBusy(true);
    try {
      const [to_kind, to_id] = toId.split(':');
      await api.post<Forward>('/api/forwards', { worker_id: from, port: Number(port), to_kind, to_id, local_port: Number(there) });
      onClose();
    } catch (e) {
      setError(errorMessage(e));
      setBusy(false);
    }
  };

  return (
    <Dialog title="Forward a port" onClose={onClose}>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          if (valid) void submit();
        }}
      >
        <p className="muted">A program that listens on a worker's machine becomes reachable as localhost on another of your machines, and only there.</p>
        <Field label="Worker" hint="The machine the program runs on">
          <select value={from} onChange={(event) => setFrom(event.target.value)}>
            {sources.map((w) => (
              <option key={w.id} value={w.id}>
                {w.name}
                {w.online ? '' : ' (offline)'}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Port" hint="The port it listens on there, for example 3000 or 5173">
          <input value={port} inputMode="numeric" autoFocus onChange={(event) => setPort(event.target.value.trim())} />
        </Field>
        <Field
          label="Forward to"
          hint={
            <>
              The machine your browser is on.{' '}
              <button type="button" className="link" onClick={onAddComputer}>
                Add a computer without a worker
              </button>
            </>
          }
        >
          <select value={toId} onChange={(event) => setChosen(event.target.value)}>
            {targets.length === 0 && <option value="">No other machine yet</option>}
            {targets.map((t) => (
              <option key={t.id} value={t.id}>
                {t.label}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Port there" hint={`Where it appears on that machine's localhost; ${MIN_LOCAL_PORT} or higher`} error={there && !isPort(there, MIN_LOCAL_PORT) ? `A port from ${MIN_LOCAL_PORT} to 65535` : undefined}>
          <input value={localPort} inputMode="numeric" placeholder={port || 'The same port'} onChange={(event) => setLocalPort(event.target.value.trim())} />
        </Field>
        {error && <Banner kind="error">{error}</Banner>}
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" busy={busy} disabled={!valid}>
            Forward
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

interface Added {
  forwarder: Forwarder;
  download: string;
  fetch: string;
  command: string;
}

/** A computer that cannot have a worker gets the forwarding script: one file, one command. */
function AddComputer({ onClose, onForward }: { onClose: () => void; onForward: (to: string) => void }) {
  const forwarders = useStore((s) => s.forwarding.forwarders);
  const [name, setName] = useState('');
  const [added, setAdded] = useState<Added | null>(null);
  const [error, setError] = useState('');
  const now = useNow(1000);
  const current = added && forwarders.find((f) => f.id === added.forwarder.id);
  // Closing before the script ever ran leaves nothing behind.
  const pending = useRef('');
  pending.current = added && !current?.enrolled ? added.forwarder.id : '';
  useEffect(
    () => () => {
      if (pending.current) void api.delete(`/api/forwarders/${pending.current}`).catch(() => {});
    },
    [],
  );

  const create = async () => {
    setError('');
    try {
      setAdded(await api.post<Added>('/api/forwarders', { name }));
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  if (!added) {
    return (
      <Dialog title="Add a computer without a worker" onClose={onClose} wide>
        <form
          className="form"
          onSubmit={(event) => {
            event.preventDefault();
            if (name.trim()) void create();
          }}
        >
          <p className="muted">
            For a computer on which you cannot install a worker, such as a company laptop. It gets a small Python script that does one thing: listen on its own localhost for the ports you forward to it. It runs no agents and
            no commands.
          </p>
          <Field label="Name" hint="For example “work laptop”">
            <input value={name} autoFocus onChange={(event) => setName(event.target.value)} />
          </Field>
          {error && <Banner kind="error">{error}</Banner>}
          <div className="dialog-actions">
            <Button variant="text" onClick={onClose}>
              Cancel
            </Button>
            <Button variant="filled" type="submit" disabled={!name.trim()}>
              Create command
            </Button>
          </div>
        </form>
      </Dialog>
    );
  }

  const remaining = Math.max(0, Math.round(((added.forwarder.code_expires_at ?? 0) - now) / 1000));
  return (
    <Dialog title="Add a computer without a worker" onClose={onClose} wide>
      <div className="form">
        {current?.online ? (
          <>
            <Banner kind="ok">
              <strong>{added.forwarder.name}</strong> is connected.
            </Banner>
            <p className="muted">It listens for nothing yet. Forward a port to it, and keep the script running while you use it.</p>
            <div className="dialog-actions">
              <Button variant="text" onClick={onClose}>
                Done
              </Button>
              <Button variant="filled" icon="plus" onClick={() => onForward(target('forwarder', added.forwarder.id))}>
                Forward a port to it
              </Button>
            </div>
          </>
        ) : (
          <>
            <p>
              1. On that computer, save the script:{' '}
              <a href={added.download} download="shepherd-forward.py">
                shepherd-forward.py
              </a>
              , or in a terminal:
            </p>
            <Copyable text={added.fetch} label="the download command" />
            <p>2. Run it there, once with this code:</p>
            <Copyable text={added.command} label="the command" />
            <ul className="hints">
              <li>It needs Python 3.8 or later and nothing else, and is one file you can read before you run it.</li>
              <li>It trades the code for a token of its own, kept in a file only you can read. Afterwards you start it without arguments.</li>
              <li>It makes one outgoing connection to this server and listens on that computer's localhost only. Removing the computer here cuts it off.</li>
            </ul>
            <div className="row muted">
              {current?.enrolled ? (
                <>The script ran. Start it again to connect.</>
              ) : remaining > 0 ? (
                <>
                  <Spinner /> Waiting for the script to connect… ({Math.floor(remaining / 60)}:{String(remaining % 60).padStart(2, '0')})
                </>
              ) : (
                <>This code has expired. Close this and add the computer again.</>
              )}
            </div>
          </>
        )}
      </div>
    </Dialog>
  );
}

export function Forwarding() {
  const workers = useStore((s) => s.workers);
  const { forwards, forwarders } = useStore((s) => s.forwarding);
  // The machine a port is being forwarded to; ' ' when none was chosen yet.
  const [adding, setAdding] = useState('');
  const [addingComputer, setAddingComputer] = useState(false);
  const now = useNow();

  const nameOf = (kind: Forward['to_kind'], id: string) => (kind === 'worker' ? workers[id]?.name : forwarders.find((f) => f.id === id)?.name) ?? 'a machine that is gone';
  const stateOf = (forward: Forward): { text: string; kind: string } => {
    const source = workers[forward.worker_id];
    if (forward.state === 'error') return { text: forward.error ?? 'cannot listen', kind: 'chip-bad' };
    if (forward.state === 'offline') {
      const script = forward.to_kind === 'forwarder';
      return { text: script ? 'the script is not running' : `${nameOf(forward.to_kind, forward.to_id)} is offline`, kind: 'chip-warn' };
    }
    if (source && !source.online) return { text: `${source.name} is offline`, kind: 'chip-warn' };
    return forward.state === 'listening' ? { text: 'listening', kind: 'chip-ok' } : { text: 'starting', kind: '' };
  };
  const stop = async (forward: Forward) => {
    if (await attempt(() => api.delete(`/api/forwards/${forward.id}`))) notify('info', `localhost:${forward.local_port} on ${nameOf(forward.to_kind, forward.to_id)} is no longer forwarded.`);
  };
  const removeComputer = async (forwarder: Forwarder) => {
    const count = forwards.filter((f) => f.to_kind === 'forwarder' && f.to_id === forwarder.id).length;
    const also = count === 0 ? '' : ` The ${count === 1 ? 'port' : `${count} ports`} forwarded to it ${count === 1 ? 'stops' : 'stop'} being forwarded.`;
    if (!confirm(`Remove "${forwarder.name}"? Its script can no longer connect.${also}`)) return;
    await attempt(() => api.delete(`/api/forwarders/${forwarder.id}`));
  };

  return (
    <section className="card" aria-label="Port forwarding">
      <h2>
        <Icon name="external" /> Port forwarding
        <span className="spacer" />
        <Button variant="tonal" icon="plus" onClick={() => setAdding(' ')}>
          Forward a port
        </Button>
      </h2>
      <p className="muted">
        Open what an agent runs on a worker in the browser on your own computer: a port of the worker's machine becomes localhost there. Nothing is exposed to anyone else — it travels over the connections the machines already
        have with this server.
      </p>
      {forwards.length > 0 && (
        <ul className="rows" aria-label="Forwarded ports">
          {forwards.map((forward) => {
            const state = stateOf(forward);
            return (
              <li key={forward.id}>
                <span className="rows-main">
                  <strong>
                    <a href={`http://localhost:${forward.local_port}`} target="_blank" rel="noreferrer noopener" title="Opens on the machine that listens">
                      localhost:{forward.local_port}
                    </a>{' '}
                    on {nameOf(forward.to_kind, forward.to_id)}
                  </strong>
                  <span className="muted small">
                    port {forward.port} on {workers[forward.worker_id]?.name ?? 'a worker that is gone'}
                  </span>
                </span>
                <span className={`chip ${state.kind}`}>{state.text}</span>
                <IconButton icon="trash" label={`Stop forwarding localhost:${forward.local_port}`} onClick={() => void stop(forward)} />
              </li>
            );
          })}
        </ul>
      )}
      {forwarders.length > 0 && (
        <>
          <p className="muted" style={{ marginBottom: 0 }}>
            Computers without a worker, which run the forwarding script:
          </p>
          <ul className="rows" aria-label="Computers without a worker">
            {forwarders.map((forwarder) => (
              <li key={forwarder.id}>
                <span className={`dot ${forwarder.online ? 'dot-online' : 'dot-offline'}`} />
                <span className="rows-main">
                  <strong>{forwarder.name}</strong>
                  <span className="muted small">
                    {forwarder.online
                      ? 'connected'
                      : !forwarder.enrolled
                        ? 'waiting for the script to run with its code'
                        : forwarder.last_seen_at
                          ? `the script is not running · last seen ${timeAgo(forwarder.last_seen_at, now)} ago`
                          : 'the script is not running'}
                  </span>
                </span>
                <Button variant="text" onClick={() => void removeComputer(forwarder)}>
                  Remove
                </Button>
              </li>
            ))}
          </ul>
        </>
      )}
      <button type="button" className="link" onClick={() => setAddingComputer(true)}>
        Add a computer without a worker
      </button>
      {adding && !addingComputer && (
        <AddForward
          to={adding.trim()}
          onClose={() => setAdding('')}
          onAddComputer={() => {
            setAdding('');
            setAddingComputer(true);
          }}
        />
      )}
      {addingComputer && (
        <AddComputer
          onClose={() => setAddingComputer(false)}
          onForward={(to) => {
            setAddingComputer(false);
            setAdding(to);
          }}
        />
      )}
    </section>
  );
}
