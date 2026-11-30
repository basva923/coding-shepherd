// Shepherd's skills: named instructions it loads when a request calls for
// them. A few ship with the app; all can be changed, switched off, and
// added to. What is written here is what Shepherd reads.

import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { navigate } from '../lib';
import { Markdown } from '../markdown';
import { attempt, notify } from '../store';
import type { Skill } from '../types';
import { Banner, Button, Empty, Field, Icon, IconButton, Spinner, Switch } from '../ui';

const NEW = '+';
const blank: Skill = { name: '', description: '', body: '', enabled: true, builtin: false, modified: false };
const slug = (text: string) =>
  text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+/, '')
    .slice(0, 48);

function SkillEditor({ skill, isNew, onSaved, onRemoved }: { skill: Skill; isNew: boolean; onSaved: (skill: Skill) => void; onRemoved: (skill: Skill | null) => void }) {
  const [draft, setDraft] = useState(skill);
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    setDraft(skill);
    setError('');
    setPreview(false);
  }, [skill]);
  const dirty = draft.description !== skill.description || draft.body !== skill.body || draft.enabled !== skill.enabled || (isNew && draft.name !== '');
  const name = isNew ? draft.name.replace(/-+$/, '') : skill.name;

  const save = async (patch: Partial<Skill> = {}) => {
    const wanted = { ...draft, ...patch };
    setBusy(true);
    setError('');
    try {
      const { skill: saved } = await api.put<{ skill: Skill }>(`/api/skills/${encodeURIComponent(name)}`, { description: wanted.description, body: wanted.body, enabled: wanted.enabled });
      onSaved(saved);
      notify('info', `Saved. Shepherd uses “${saved.name}” as it is now from its next message.`);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  // A new skill starts with its name.
  const nameInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (isNew) nameInput.current?.focus();
  }, [isNew]);
  const remove = async () => {
    const question = skill.builtin ? `Put “${skill.name}” back to the text that ships with Coding Shepherd? Your changes are lost.` : `Delete the skill “${skill.name}”?`;
    if (!confirm(question)) return;
    const result = await attempt(() => api.delete<{ skill: Skill | null }>(`/api/skills/${encodeURIComponent(skill.name)}`));
    if (result) onRemoved(result.skill);
  };

  return (
    <form
      className="skill-editor"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <div className="skill-fields">
        <Field label="Name" hint={isNew ? 'Lower-case words with dashes; Shepherd calls the skill by it' : undefined}>
          <input value={isNew ? draft.name : skill.name} readOnly={!isNew} ref={nameInput} spellCheck={false} placeholder="release-notes" onChange={(event) => setDraft({ ...draft, name: slug(event.target.value) })} />
        </Field>
        <Field label="Description" hint="One simple sentence: what the skill is about and when to use it. It is all Shepherd sees until it uses the skill.">
          <input value={draft.description} maxLength={200} placeholder="How to write release notes from what sessions changed; use it when the user asks for release notes." onChange={(event) => setDraft({ ...draft, description: event.target.value })} />
        </Field>
      </div>
      <div className="skill-body-bar">
        <span className="field-label">Instructions</span>
        {skill.builtin && <span className="chip">{skill.modified ? 'changed by you' : 'ships with Coding Shepherd'}</span>}
        <span className="spacer" />
        <IconButton icon="eye" label={preview ? 'Edit' : 'Preview'} active={preview} onClick={() => setPreview(!preview)} />
      </div>
      <div className="skill-body">
        {preview ? (
          <div className="viewer-scroll">
            <Markdown text={draft.body} />
          </div>
        ) : (
          <textarea
            value={draft.body}
            aria-label="Instructions"
            spellCheck={false}
            placeholder={'Use this when …\n\n1. …\n2. …'}
            onChange={(event) => setDraft({ ...draft, body: event.target.value })}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
                event.preventDefault();
                void save();
              }
            }}
          />
        )}
      </div>
      {error && <Banner kind="error">{error}</Banner>}
      <div className="skill-actions">
        {!isNew && <Switch checked={draft.enabled} onChange={(enabled) => void save({ enabled })} label="Shepherd may use this skill" />}
        <span className="spacer" />
        {!isNew && (skill.builtin ? skill.modified : true) && (
          <Button variant="text" icon={skill.builtin ? 'refresh' : 'trash'} onClick={remove}>
            {skill.builtin ? 'Back to the shipped text' : 'Delete'}
          </Button>
        )}
        <Button variant="filled" type="submit" icon="save" busy={busy} disabled={!dirty || !name || !draft.description.trim() || !draft.body.trim()}>
          {isNew ? 'Create skill' : 'Save'}
        </Button>
      </div>
    </form>
  );
}

export function Skills({ selected }: { selected?: string }) {
  const [skills, setSkills] = useState<Skill[] | null>(null);
  const load = useCallback(async () => {
    const result = await attempt(() => api.get<{ skills: Skill[] }>('/api/skills'));
    if (result) setSkills(result.skills);
  }, []);
  useEffect(() => void load(), [load]);

  const isNew = selected === NEW;
  const current = isNew ? blank : skills?.find((s) => s.name === selected);
  const put = (skill: Skill) => {
    setSkills((list) => [...(list ?? []).filter((s) => s.name !== skill.name), skill].sort((a, b) => a.name.localeCompare(b.name)));
    navigate(`/skills/${encodeURIComponent(skill.name)}`);
  };

  return (
    <div className="skills">
      <div className="tree">
        <div className="tree-head">
          <b>Skills</b>
          <IconButton icon="plus" label="New skill" onClick={() => navigate(`/skills/${encodeURIComponent(NEW)}`)} />
        </div>
        <div className="tree-scroll">
          {!skills ? (
            <div className="tree-note">
              <Spinner />
            </div>
          ) : (
            skills.map((skill) => (
              <a key={skill.name} className={`skill-row ${skill.name === selected ? 'active' : ''} ${skill.enabled ? '' : 'skill-off'}`} href={`#/skills/${encodeURIComponent(skill.name)}`}>
                <span className="skill-row-name">
                  {skill.name}
                  {!skill.enabled && <span className="chip">off</span>}
                  {skill.modified && <span className="chip">changed</span>}
                  {!skill.builtin && <span className="chip chip-tonal">yours</span>}
                </span>
                <span className="skill-row-text">{skill.description}</span>
              </a>
            ))
          )}
        </div>
      </div>
      <div className="viewer">
        {current ? (
          <SkillEditor
            key={isNew ? NEW : current.name}
            skill={current}
            isNew={isNew}
            onSaved={put}
            onRemoved={(restored) => {
              if (restored) return put(restored);
              setSkills((list) => (list ?? []).filter((s) => s.name !== current.name));
              navigate('/skills');
            }}
          />
        ) : (
          <Empty icon="book" title="Skills teach Shepherd how you work">
            <p>
              A skill is a short set of instructions for one kind of request: handing over work, reviewing a session, shipping its changes. Shepherd knows each skill by its name and one line, and reads the instructions only when a
              request calls for them — so its conversation stays small however many skills there are.
            </p>
            <p>Pick one on the left to read or change it, or write your own.</p>
            <Button variant="tonal" icon="plus" onClick={() => navigate(`/skills/${encodeURIComponent(NEW)}`)}>
              New skill
            </Button>
            <p className="small">
              Instructions that always apply, whatever the request, belong under{' '}
              <a href="#/settings">
                Settings <Icon name="chevron" size={12} /> Shepherd
              </a>
              .
            </p>
          </Empty>
        )}
      </div>
    </div>
  );
}
