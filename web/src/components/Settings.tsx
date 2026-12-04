// Settings: the models new conversations start with, how Shepherd behaves,
// appearance, voice, notifications, the network proxy, updates and what's
// new, passkeys, the security log and sign-out.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../api';
import { KNOWN_AGENTS, agentLabel, navigate, setPrefs, tierLabel, usePrefs, type Prefs } from '../lib';
import { Markdown } from '../markdown';
import { attempt, notificationsEnabled, notify, refreshVoice, setDefaults, setNotifications, setTimezone, signOut, useStore } from '../store';
import type { ModelInfo, ProxySettings, ServerSettings, UpdateStatus, Worker } from '../types';
import { Banner, Button, Field, FieldGroup, Icon, IconButton, Segmented, Spinner, Switch } from '../ui';
import { PAUSES, loadPrefs, savePrefs, speak } from '../voice';
import { addPasskey } from '../webauthn';
import { Spend } from './Spend';

/** The version headings of the changelog, without its preamble and link list. */
function changelogBody(text: string): string {
  const start = text.indexOf('\n## ');
  const end = text.search(/\n\[[^\]]+\]: /);
  return text.slice(start < 0 ? 0 : start, end < 0 ? undefined : end).trim();
}

function Updates() {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [busy, setBusy] = useState('');
  const [showLog, setShowLog] = useState(false);
  const load = useCallback(async () => {
    const result = await attempt(() => api.get<UpdateStatus>('/api/update'));
    if (result) setStatus(result);
  }, []);
  useEffect(() => void load(), [load]);
  // While an update installs the server restarts; keep looking until it is back.
  useEffect(() => {
    if (!status?.installing) return;
    const timer = setInterval(() => void api.get<UpdateStatus>('/api/update').then(setStatus, () => {}), 2500);
    return () => clearInterval(timer);
  }, [status?.installing]);

  const act = async (what: 'check' | 'install') => {
    setBusy(what);
    const result = await attempt(() => api.post<UpdateStatus>(`/api/update/${what}`));
    if (result) setStatus(result);
    setBusy('');
  };

  return (
    <section className="card" aria-label="Updates">
      <h2>
        <Icon name="download" /> Updates
      </h2>
      {!status ? (
        <Spinner />
      ) : (
        <div className="stack">
          <div className="row" style={{ flexWrap: 'wrap' }}>
            <span>
              You are running <strong>Coding Shepherd {status.current}</strong>.
            </span>
            <span className="spacer" />
            {status.enabled && (
              <Button variant="text" icon="refresh" busy={busy === 'check'} onClick={() => act('check')}>
                Check for updates
              </Button>
            )}
          </div>
          {status.installing && (
            <Banner>
              <span className="row">
                <Spinner /> Installing the update. The server restarts in a moment and this page reconnects by itself.
              </span>
            </Banner>
          )}
          {status.available && !status.installing && (
            <Banner kind="ok">
              <strong>Version {status.available.version} is available.</strong>
              {status.available.notes && (
                <div className="changelog" style={{ marginTop: 6 }}>
                  <Markdown text={status.available.notes} />
                </div>
              )}
              <div className="row" style={{ marginTop: 10 }}>
                {status.can_install ? (
                  <Button variant="filled" icon="download" busy={busy === 'install'} onClick={() => act('install')}>
                    Update now
                  </Button>
                ) : (
                  status.command && (
                    <span>
                      Install it on the server with <code>{status.command}</code>.
                    </span>
                  )
                )}
              </div>
            </Banner>
          )}
          {status.error && <Banner kind="warn">{status.error}</Banner>}
          {!status.enabled && <p className="muted small">Update checks are turned off on this server.</p>}
          {status.enabled && !status.available && !status.error && status.checked_at && <p className="muted small">Up to date. Last checked {new Date(status.checked_at).toLocaleString()}. Workers update themselves from this server.</p>}
          <div>
            <button type="button" className="link" aria-expanded={showLog} onClick={() => setShowLog(!showLog)}>
              {showLog ? 'Hide what’s new' : 'What’s new'}
            </button>
            {showLog && (
              <div className="changelog" style={{ marginTop: 8 }}>
                <Markdown text={changelogBody(status.changelog)} />
              </div>
            )}
          </div>
        </div>
      )}
    </section>
  );
}

function Appearance() {
  const prefs = usePrefs();
  return (
    <section className="card" aria-label="Appearance">
      <h2>
        <Icon name="eye" /> Appearance and typing
      </h2>
      <div className="stack">
        <FieldGroup label="Theme">
          <Segmented<Prefs['theme']>
            label="Theme"
            value={prefs.theme}
            onChange={(theme) => setPrefs({ theme })}
            options={[
              { id: 'system', label: 'System' },
              { id: 'light', label: 'Light' },
              { id: 'dark', label: 'Dark' },
            ]}
          />
        </FieldGroup>
        <Switch
          checked={prefs.enterSends}
          onChange={(enterSends) => setPrefs({ enterSends })}
          label="Enter sends the message"
          hint={prefs.enterSends ? 'Shift+Enter starts a new line' : 'Enter starts a new line; Ctrl+Enter sends'}
        />
        <p className="muted small">
          Press <kbd>?</kbd> anywhere for the keyboard shortcuts and <kbd>{navigator.platform.startsWith('Mac') ? '⌘' : 'Ctrl'}</kbd> <kbd>K</kbd> to jump to a session or action.
        </p>
      </div>
    </section>
  );
}

// ---- settings kept on the server ------------------------------------------------------

/** The agents the given workers offer, the real ones first. */
function agentsOf(workers: Worker[]): string[] {
  const names = new Set(workers.flatMap((w) => w.info.backends.map((b) => b.name)));
  return [...names].sort((a, b) => Number(a === 'mock') - Number(b === 'mock') || a.localeCompare(b));
}

/** What a default agent can be: the known agents always (a worker that
 *  offers one may connect later), then whatever else the workers offer. */
function agentChoices(offered: string[], chosen: string): string[] {
  return [...new Set([...KNOWN_AGENTS, ...offered.filter((name) => name !== 'mock'), ...offered, ...(chosen ? [chosen] : [])])];
}

/** Every model the given workers' agents offer (only `agent`'s when one is chosen), once each. */
function modelsOf(workers: Worker[], agent = ''): ModelInfo[] {
  const seen = new Map<string, ModelInfo>();
  for (const worker of workers) {
    for (const backend of worker.info.backends) {
      if (agent && backend.name !== agent) continue;
      // The scripted test agent's models are not something to default to,
      // unless it is the agent chosen.
      if (!agent && backend.name === 'mock' && workers.some((w) => w.info.backends.some((b) => b.name !== 'mock' && b.models.length))) continue;
      for (const model of backend.models) if (!seen.has(model.id)) seen.set(model.id, model);
    }
  }
  return [...seen.values()];
}

interface Choice {
  agent: string;
  model: string;
  effort: string;
  tier: string;
}

function ModelPair({
  label,
  hint,
  agents,
  absent,
  workers,
  choice,
  onChange,
}: {
  label: string;
  hint: string;
  agents: string[];
  /** Said of an agent no worker offers right now. */
  absent: string;
  workers: Worker[];
  choice: Choice;
  onChange: (choice: Choice) => void;
}) {
  const { agent, model, effort, tier } = choice;
  const models = modelsOf(workers, agent);
  // A stored default stays selectable even while no worker that offers it is connected.
  const options = model && !models.some((m) => m.id === model) ? [{ id: model, name: `${model} (not offered right now)` } as ModelInfo, ...models] : models;
  const efforts = models.find((m) => m.id === model)?.efforts ?? (model ? [] : [...new Set(models.flatMap((m) => m.efforts ?? []))]);
  const effortOptions = effort && !efforts.includes(effort) ? [effort, ...efforts] : efforts;
  // Without a model, the windows of any model; named, as their sizes differ.
  const tiers = models.find((m) => m.id === model)?.tiers ?? (model ? [] : [...new Set(models.flatMap((m) => (m.tiers ?? []).map((t) => t.id)))].map((id) => ({ id })));
  const tierOptions = tier && !tiers.some((t) => t.id === tier) ? [{ id: tier }, ...tiers] : tiers;
  return (
    <FieldGroup label={label} hint={hint}>
      <div className="form-grid">
        <select aria-label={`${label}: agent`} value={agent} onChange={(event) => onChange({ agent: event.target.value, model: '', effort: '', tier: '' })}>
          <option value="">The first agent that is ready</option>
          {agentChoices(agents, agent).map((name) => (
            <option key={name} value={name}>
              {agentLabel(name)}
              {agents.includes(name) ? '' : ` (${absent})`}
            </option>
          ))}
        </select>
        <select aria-label={`${label}: model`} value={model} onChange={(event) => onChange({ agent, model: event.target.value, effort: '', tier: '' })}>
          <option value="">The agent's default model</option>
          {options.map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
              {m.cost ? ` · ${m.cost}` : ''}
            </option>
          ))}
        </select>
        <select aria-label={`${label}: reasoning`} value={effort} disabled={effortOptions.length === 0} onChange={(event) => onChange({ agent, model, effort: event.target.value, tier })}>
          <option value="">{effortOptions.length === 0 ? 'Reasoning is not adjustable' : "The model's default reasoning"}</option>
          {effortOptions.map((e) => (
            <option key={e} value={e}>
              {e} reasoning
            </option>
          ))}
        </select>
        {tierOptions.length > 0 && (
          <select aria-label={`${label}: context window`} value={tier} onChange={(event) => onChange({ agent, model, effort, tier: event.target.value })}>
            <option value="">The model's default context window</option>
            {tierOptions.map((t) => (
              <option key={t.id} value={t.id}>
                {tierLabel(t)} context window
              </option>
            ))}
          </select>
        )}
      </div>
    </FieldGroup>
  );
}

interface Loaded {
  settings: ServerSettings;
  proxy_environment: ProxySettings;
}

/** The zone this browser is in, and the zones it knows, where it can say. */
const browserZone = (() => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || '';
  } catch {
    return '';
  }
})();
const timezones: string[] = (() => {
  try {
    return (Intl as unknown as { supportedValuesOf(key: string): string[] }).supportedValuesOf('timeZone');
  } catch {
    return [];
  }
})();

/** The three cards whose settings live on the server. Each saves on its own. */
function ServerSettingsCards() {
  const workers = useStore((s) => s.workers);
  const localWorker = useStore((s) => s.localWorker);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [draft, setDraft] = useState<ServerSettings | null>(null);
  const [saving, setSaving] = useState('');
  const [error, setError] = useState<{ card: string; message: string } | null>(null);
  useEffect(() => {
    void attempt(() => api.get<Loaded>('/api/settings')).then((result) => {
      if (!result) return;
      setLoaded(result);
      setDraft(result.settings);
    });
  }, []);
  const sessionWorkers = useMemo(() => Object.values(workers).filter((w) => w.online), [workers]);
  const shepherdWorkers = useMemo(() => Object.values(workers).filter((w) => w.id === localWorker), [workers, localWorker]);

  if (!loaded || !draft) {
    return (
      <section className="card" aria-label="Models">
        <h2>
          <Icon name="tune" /> Models
        </h2>
        <Spinner />
      </section>
    );
  }
  const saved = loaded.settings;
  const edit = (patch: Partial<ServerSettings>) => setDraft({ ...draft, ...patch });
  /** Store the fields of one card; the other cards keep what the server has. */
  const save = async (card: string, fields: (keyof ServerSettings)[]) => {
    setSaving(card);
    setError(null);
    try {
      const wanted = { ...saved, ...Object.fromEntries(fields.map((field) => [field, draft[field]])) };
      const result = await api.put<Loaded>('/api/settings', wanted);
      setLoaded(result);
      setDraft({ ...draft, ...Object.fromEntries(fields.map((field) => [field, result.settings[field]])) });
      setDefaults(result.settings);
      setTimezone(result.settings.timezone);
      notify('info', 'Saved.');
    } catch (e) {
      setError({ card, message: errorMessage(e) });
    } finally {
      setSaving('');
    }
  };
  const changed = (fields: (keyof ServerSettings)[]) => fields.some((field) => JSON.stringify(draft[field]) !== JSON.stringify(saved[field]));
  const footer = (card: string, fields: (keyof ServerSettings)[]) => (
    <>
      {error?.card === card && <Banner kind="error">{error.message}</Banner>}
      <div className="card-actions">
        {changed(fields) && (
          <Button variant="text" onClick={() => setDraft({ ...draft, ...Object.fromEntries(fields.map((field) => [field, saved[field]])) })}>
            Undo
          </Button>
        )}
        <Button variant="filled" type="submit" busy={saving === card} disabled={!changed(fields)}>
          Save
        </Button>
      </div>
    </>
  );
  const form = (card: string, fields: (keyof ServerSettings)[]) => ({
    className: 'stack',
    // The server checks what is stored and says what is wrong in words.
    noValidate: true,
    onSubmit: (event: React.FormEvent) => {
      event.preventDefault();
      void save(card, fields);
    },
  });
  const modelFields: (keyof ServerSettings)[] = [
    'session_agent',
    'session_model',
    'session_effort',
    'session_context_tier',
    'shepherd_agent',
    'shepherd_model',
    'shepherd_effort',
    'shepherd_context_tier',
  ];
  const shepherdFields: (keyof ServerSettings)[] = ['shepherd_instructions', 'shepherd_context_limit', 'shepherd_may_approve'];
  const environment = loaded.proxy_environment;

  return (
    <>
      <section className="card" aria-label="Models">
        <h2>
          <Icon name="tune" /> Models
        </h2>
        <p className="muted">What new conversations start with: the agent (GitHub Copilot or Claude Code), its model, how hard it reasons and, where the model offers more than one, the size of its context window. Where the chosen agent is not ready, the first agent that is takes over. A session's own model, reasoning and context window can still be chosen when it starts and changed while it runs; its agent stays the one it started with.</p>
        <form {...form('models', modelFields)}>
          <ModelPair
            label="Coding sessions"
            hint="Used where a worker's agent offers this model; elsewhere that agent's own default applies. Shepherd starts sessions with it too, unless you ask it for another."
            agents={agentsOf(sessionWorkers)}
            absent="on no worker online now"
            workers={sessionWorkers}
            choice={{ agent: draft.session_agent, model: draft.session_model, effort: draft.session_effort, tier: draft.session_context_tier }}
            onChange={(c) => edit({ session_agent: c.agent, session_model: c.model, session_effort: c.effort, session_context_tier: c.tier })}
          />
          <ModelPair
            label="Shepherd"
            hint="For new Shepherd conversations. A smaller, faster model is usually enough: Shepherd passes work on and reports back."
            agents={agentsOf(shepherdWorkers)}
            absent="not installed on this server"
            workers={shepherdWorkers}
            choice={{ agent: draft.shepherd_agent, model: draft.shepherd_model, effort: draft.shepherd_effort, tier: draft.shepherd_context_tier }}
            onChange={(c) => edit({ shepherd_agent: c.agent, shepherd_model: c.model, shepherd_effort: c.effort, shepherd_context_tier: c.tier })}
          />
          {footer('models', modelFields)}
        </form>
      </section>

      <section className="card" aria-label="Shepherd">
        <h2>
          <Icon name="crook" /> Shepherd
        </h2>
        <p className="muted">
          How Shepherd behaves, always. For instructions that only matter for one kind of request, write a <a href="#/skills">skill</a> instead: skills are read when needed, these lines are part of every exchange.
        </p>
        <form {...form('shepherd', shepherdFields)}>
          <Field label="Standing instructions" hint="For example: “Answer in Dutch.” or “Every session that changes code gets its own worktree.”">
            <textarea rows={4} value={draft.shepherd_instructions} onChange={(event) => edit({ shepherd_instructions: event.target.value })} />
          </Field>
          <Field
            label="Compact the conversation beyond"
            hint="Shepherd runs for days. When its context grows past this many tokens it is summarised, which keeps every later exchange quick and cheap. 0 leaves that to the agent."
          >
            <div className="row">
              <input
                type="number"
                className="short"
                min={0}
                step={1000}
                value={draft.shepherd_context_limit}
                aria-label="Compact the conversation beyond this many tokens"
                onChange={(event) => edit({ shepherd_context_limit: Math.max(0, Math.round(Number(event.target.value) || 0)) })}
              />
              <span className="muted">tokens</span>
            </div>
          </Field>
          <Switch
            checked={draft.shepherd_may_approve}
            onChange={(shepherd_may_approve) => edit({ shepherd_may_approve })}
            label="Shepherd may approve tool requests"
            hint="For sessions that ask before running tools. Off: Shepherd passes each request on to you. Shepherd reads what those sessions write, so only turn this on for work you trust."
          />
          {footer('shepherd', shepherdFields)}
        </form>
      </section>

      <section className="card" aria-label="Routines">
        <h2>
          <Icon name="clock" /> Routines
        </h2>
        <p className="muted">
          <a href="#/routines">Routines</a> start sessions on a schedule. The schedule is read in your time zone, so nine o'clock stays nine o'clock when the clocks change. It is also where a day of <a href="#/settings/spending">spending</a> begins and ends.
        </p>
        <form {...form('routines', ['timezone'])}>
          <Field
            label="Time zone"
            hint={
              <>
                A name from the time zone database, such as Europe/Brussels; empty means UTC.
                {browserZone && browserZone !== draft.timezone && (
                  <>
                    {' '}
                    <button type="button" className="link" onClick={() => edit({ timezone: browserZone })}>
                      Use this browser's: {browserZone}
                    </button>
                  </>
                )}
              </>
            }
          >
            <input value={draft.timezone ?? ''} list="timezones" spellCheck={false} autoComplete="off" placeholder="UTC" onChange={(event) => edit({ timezone: event.target.value })} />
          </Field>
          <datalist id="timezones">
            {timezones.map((zone) => (
              <option key={zone} value={zone} />
            ))}
          </datalist>
          {footer('routines', ['timezone'])}
        </form>
      </section>

      <section className="card" aria-label="Network">
        <h2>
          <Icon name="globe" /> Network
        </h2>
        <p className="muted">
          A proxy for what this server fetches itself (updates, the voice models) and for the agents of its built-in worker. Empty fields follow the server's environment (<code>HTTPS_PROXY</code>, <code>HTTP_PROXY</code>,{' '}
          <code>NO_PROXY</code>). Other workers take their proxy from their own environment when they join.
        </p>
        <form {...form('proxy', ['proxy'])}>
          <div className="form-grid">
            <Field label="HTTPS proxy">
              <input value={draft.proxy.https ?? ''} spellCheck={false} autoComplete="off" placeholder={environment.https || 'http://proxy.example.com:3128'} onChange={(event) => edit({ proxy: { ...draft.proxy, https: event.target.value } })} />
            </Field>
            <Field label="HTTP proxy">
              <input value={draft.proxy.http ?? ''} spellCheck={false} autoComplete="off" placeholder={environment.http || 'http://proxy.example.com:3128'} onChange={(event) => edit({ proxy: { ...draft.proxy, http: event.target.value } })} />
            </Field>
          </div>
          <Field label="No proxy for" hint="Host names, domains (.example.com), addresses and networks (10.0.0.0/8), separated by commas. This machine itself is never reached through a proxy.">
            <input value={draft.proxy.no_proxy ?? ''} spellCheck={false} autoComplete="off" placeholder={environment.no_proxy || 'localhost,.internal.example.com'} onChange={(event) => edit({ proxy: { ...draft.proxy, no_proxy: event.target.value } })} />
          </Field>
          {footer('proxy', ['proxy'])}
        </form>
      </section>
    </>
  );
}

interface PasskeyRow {
  id: string;
  name: string;
  created_at: number;
  last_used_at: number | null;
}

function Passkeys() {
  const [keys, setKeys] = useState<PasskeyRow[] | null>(null);
  /** The passkey this browser signed in with. */
  const [current, setCurrent] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const load = useCallback(async () => {
    const result = await attempt(() => api.get<{ passkeys: PasskeyRow[]; current: string | null }>('/api/auth/passkeys'));
    if (!result) return;
    setKeys(result.passkeys);
    setCurrent(result.current);
  }, []);
  useEffect(() => void load(), [load]);

  const add = async () => {
    setBusy(true);
    await attempt(async () => {
      await addPasskey();
      notify('info', 'Passkey added.');
    });
    setBusy(false);
    void load();
  };
  const remove = async (key: PasskeyRow) => {
    const own = key.id === current;
    const consequence = own ? 'It is the one you are signed in with here: you will be signed out.' : 'The device that uses it is signed out and can no longer sign in.';
    if (!confirm(`Remove the passkey "${key.name || 'unnamed'}"? ${consequence}`)) return;
    const removed = await attempt(async () => {
      await api.delete(`/api/auth/passkeys/${key.id}`);
      return true;
    });
    // Removing a passkey ends the sign-ins made with it, this one included.
    if (removed && own) return void signOut();
    void load();
  };

  return (
    <section className="card" aria-label="Passkeys">
      <h2>
        <Icon name="key" /> Passkeys
      </h2>
      <p className="muted">
        Sign-in uses passkeys only. Add one per device you use; to add a device that is not signed in, run <code>shepherd token</code> on the server and use the token on that device's sign-in page.
      </p>
      {!keys ? (
        <Spinner />
      ) : (
        <ul className="rows">
          {keys.map((key) => (
            <li key={key.id}>
              <Icon name="key" />
              <span className="rows-main">
                <strong>
                  {key.name || 'Passkey'} {key.id === current && <span className="chip">this sign-in</span>}
                </strong>
                <span className="muted small">
                  Added {new Date(key.created_at).toLocaleDateString()} · {key.last_used_at ? `last used ${new Date(key.last_used_at).toLocaleString()}` : 'never used'}
                </span>
              </span>
              <IconButton icon="trash" label="Remove this passkey" danger onClick={() => remove(key)} disabled={keys.length <= 1} />
            </li>
          ))}
        </ul>
      )}
      <div className="row" style={{ flexWrap: 'wrap' }}>
        <Button variant="tonal" icon="plus" busy={busy} onClick={add}>
          Add a passkey on this device
        </Button>
        <Button
          variant="text"
          icon="logout"
          title="Ends the sign-in of every other browser and device. Removing a passkey also signs out the device that used it."
          onClick={async () => {
            const result = await attempt(() => api.post<{ ended: number }>('/api/auth/logout-others'));
            if (result) notify('info', result.ended ? `Signed out ${result.ended} other browser${result.ended === 1 ? '' : 's'}.` : 'No other browser was signed in.');
          }}
        >
          Sign out everywhere else
        </Button>
      </div>
    </section>
  );
}

function Voice() {
  const voice = useStore((s) => s.voice);
  const [prefs, setVoicePrefs] = useState(loadPrefs);
  const [testing, setTesting] = useState(false);
  const update = (patch: Partial<typeof prefs>) => {
    const next = { ...prefs, ...patch };
    setVoicePrefs(next);
    savePrefs(next);
  };
  // Poll while the models download so the progress line moves.
  useEffect(() => {
    if (voice.state !== 'loading') return;
    const timer = setInterval(refreshVoice, 1500);
    return () => clearInterval(timer);
  }, [voice.state]);
  // The models picked here, before the server has taken them over.
  const [picked, setPicked] = useState({ stt: '', tts: '' });
  const chosen = { stt: picked.stt || voice.stt || '', tts: picked.tts || voice.tts || '' };
  const enable = (models = chosen) => attempt(async () => void (await api.post('/api/voice/enable', models), await refreshVoice()));
  const model = (kind: 'stt' | 'tts', label: string, hint: string) => {
    const offered = (kind === 'stt' ? voice.stt_models : voice.tts_models) ?? [];
    return (
      offered.length > 1 && (
        <Field label={label} hint={hint}>
          <select
            value={chosen[kind]}
            disabled={voice.state === 'loading'}
            onChange={(event) => {
              const next = { ...chosen, [kind]: event.target.value };
              setPicked(next);
              // While voice is on a choice takes effect at once; before that, with "Enable".
              if (voice.state === 'ready') void enable(next);
            }}
          >
            {offered.map((m) => (
              <option key={m.id} value={m.id}>
                {m.name} ({m.download_mb} MB)
              </option>
            ))}
          </select>
        </Field>
      )
    );
  };
  const recognition = (
    <>
      {model('stt', 'Speech recognition', 'Parakeet 110M understands English and runs on a fraction of one core. Parakeet 0.6B v3 understands 25 European languages, more accurately, and needs about twice the memory.')}
      {model('tts', 'Speech synthesis', 'Supertonic 2 answers almost at once. Kokoro sounds more natural, in American English; a sentence takes it several times as long and it needs about 450 MB more memory.')}
    </>
  );
  const voices = voice.voices ?? [];

  return (
    <section className="card" aria-label="Voice">
      <h2>
        <Icon name="wave" /> Voice
      </h2>
      <p className="muted">Talk to Shepherd and have replies read aloud. Speech recognition and synthesis run on the server's own CPU with small local models; audio is not sent to any third party.</p>
      {!voice.available && <Banner>This server was built without voice support.</Banner>}
      {voice.available && voice.state === 'off' && (
        <div className="stack">
          {recognition}
          <div>
            <Button variant="tonal" onClick={() => void enable()}>
              Enable voice (downloads the speech models once)
            </Button>
          </div>
        </div>
      )}
      {voice.state === 'loading' && (
        <Banner>
          <span className="row">
            <Spinner /> Preparing voice… {voice.progress}
          </span>
        </Banner>
      )}
      {voice.state === 'failed' && (
        <Banner kind="error">
          {voice.error}{' '}
          <button type="button" className="link" onClick={() => void enable()}>
            Try again
          </button>
        </Banner>
      )}
      {voice.state === 'ready' && (
        <div className="stack">
          {recognition}
          <div className="form-grid">
            <Field label="Voice">
              {/* Each speech model has voices of its own: one chosen for another model reads as the default. */}
              <select value={voices.includes(prefs.voice) ? prefs.voice : ''} onChange={(event) => update({ voice: event.target.value })}>
                <option value="">Default</option>
                {voices.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </Field>
            <Field label={`Speed: ${prefs.speed.toFixed(2)}×`}>
              <input type="range" min="0.7" max="1.6" step="0.05" value={prefs.speed} onChange={(event) => update({ speed: Number(event.target.value) })} />
            </Field>
          </div>
          <Field label="Your turn ends after" hint="How long you may pause in a voice conversation before what you said is sent. Shorter answers sooner; longer leaves room to think.">
            <select value={PAUSES.some((pause) => pause.ms === prefs.pause) ? prefs.pause : 700} onChange={(event) => update({ pause: Number(event.target.value) })}>
              {PAUSES.map((pause) => (
                <option key={pause.ms} value={pause.ms}>
                  {pause.label} — {(pause.ms / 1000).toFixed(1)} s of silence
                </option>
              ))}
            </select>
          </Field>
          <Switch checked={prefs.sounds} onChange={(sounds) => update({ sounds })} label="Sounds" hint="A soft tone when what you said was taken in, so you know without looking" />
          <div>
            <Button
              variant="tonal"
              icon="speaker"
              busy={testing}
              onClick={async () => {
                setTesting(true);
                await attempt(() => speak('Two sessions finished and one is waiting for your approval.'));
                setTesting(false);
              }}
            >
              Test voice
            </Button>
          </div>
          <p className="muted small">
            In a conversation: the microphone dictates a message; the waveform starts a hands-free conversation. Talk over a reply to interrupt it — or say “stop”, click the pulsing circle or press S. Headphones, or a browser with echo
            cancellation, make interrupting by voice work best.
          </p>
        </div>
      )}
    </section>
  );
}

function Notifications() {
  const [enabled, setEnabled] = useState(notificationsEnabled);
  const supported = 'Notification' in window;
  return (
    <section className="card" aria-label="Notifications">
      <h2>
        <Icon name="bolt" /> Notifications
      </h2>
      <Switch
        checked={enabled}
        disabled={!supported}
        onChange={async (wanted) => {
          const granted = await setNotifications(wanted);
          setEnabled(granted);
          if (wanted && !granted) notify('warn', 'The browser did not allow notifications for this site.');
        }}
        label="Notify me on this device"
        hint={supported ? 'When a session finishes, fails or needs me while I am in another tab' : 'This browser does not support notifications'}
      />
    </section>
  );
}

interface AuditEntry {
  id: number;
  ts: number;
  actor: string;
  action: string;
  detail: string;
}

function Audit() {
  const [entries, setEntries] = useState<AuditEntry[] | null>(null);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (open && !entries) void attempt(() => api.get<{ entries: AuditEntry[] }>('/api/audit')).then((result) => result && setEntries(result.entries));
  }, [open, entries]);
  return (
    <section className="card" aria-label="Security log">
      <h2>
        <Icon name="shield" /> Security log
      </h2>
      <p className="muted">Sign-ins, rejected attempts, passkey changes, worker enrollments and updates.</p>
      <button type="button" className="link" aria-expanded={open} onClick={() => setOpen(!open)}>
        {open ? 'Hide the log' : 'Show the log'}
      </button>
      {open &&
        (!entries ? (
          <Spinner />
        ) : (
          <div className="table-wrap" style={{ marginTop: 8 }}>
            <table className="log">
              <tbody>
                {entries.map((entry) => (
                  <tr key={entry.id} className={/rejected/.test(entry.action) ? 'log-bad' : ''}>
                    <td>{new Date(entry.ts).toLocaleString()}</td>
                    <td>
                      <code>{entry.action}</code>
                    </td>
                    <td>{entry.actor}</td>
                    <td>{entry.detail}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ))}
    </section>
  );
}

/** The settings, and beside them what all of it costs: `section` says which is shown. */
export function Settings({ section }: { section?: 'spending' }) {
  const user = useStore((s) => s.user);
  const publicUrl = useStore((s) => s.publicUrl);
  return (
    <div className={section === 'spending' ? 'page spend' : 'page'}>
      <div className="page-inner">
        <div className="page-title">
          <h1>Settings</h1>
          <Segmented
            label="Settings"
            value={section ?? 'general'}
            onChange={(chosen) => navigate(chosen === 'spending' ? '/settings/spending' : '/settings')}
            options={[
              { id: 'general', label: 'General', icon: 'settings' },
              { id: 'spending', label: 'Spending', icon: 'chart', hint: 'What your sessions used and cost, per project' },
            ]}
          />
          <span className="spacer" />
          <span className="muted small row" style={{ gap: 4 }}>
            <Icon name="user" size={14} /> {user?.name} · {publicUrl}
          </span>
          <Button variant="outlined" icon="logout" onClick={() => void signOut()}>
            Sign out
          </Button>
        </div>
        {section === 'spending' ? (
          <Spend />
        ) : (
          <>
            <ServerSettingsCards />
            <Appearance />
            <Voice />
            <Notifications />
            <Updates />
            <Passkeys />
            <Audit />
          </>
        )}
      </div>
    </div>
  );
}
