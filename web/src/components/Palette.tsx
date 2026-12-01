// The command palette (Ctrl/⌘ K) and the keyboard-shortcut overview (?):
// the two things that make the app fast for someone who knows it.

import { useMemo, useState } from 'react';
import { stateLabel } from '../lib';
import { display, type Shortcut } from '../shortcuts';
import { useStore } from '../store';
import { Dialog, Icon, Keys, StateDot, type IconName } from '../ui';

export interface PaletteAction {
  id: string;
  label: string;
  /** Shown dimmed after the label. */
  detail?: string;
  icon: IconName;
  /** The shortcut that does the same, as a reminder. */
  keys?: string;
  run: () => void;
}

/** How well `text` matches what was typed: every word must occur; earlier and whole-word matches rank higher. */
function score(text: string, words: string[]): number {
  const lower = text.toLowerCase();
  let total = 0;
  for (const word of words) {
    const at = lower.indexOf(word);
    if (at < 0) return -1;
    total += 100 - Math.min(at, 60) + (at === 0 || /[\s/_-]/.test(lower[at - 1]!) ? 40 : 0);
  }
  return total;
}

export function Palette({ actions, onOpenSession, onClose }: { actions: PaletteAction[]; onOpenSession: (id: string) => void; onClose: () => void }) {
  const sessions = useStore((s) => s.sessions);
  const projects = useStore((s) => s.projects);
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(0);

  const results = useMemo(() => {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    const entries: (PaletteAction & { rank: number; state?: string })[] = [];
    for (const action of actions) {
      const rank = words.length ? score(`${action.label} ${action.detail ?? ''}`, words) : 1;
      if (rank >= 0) entries.push({ ...action, rank: rank + 5 });
    }
    const recent = Object.values(sessions).sort((a, b) => b.updated_at - a.updated_at);
    for (const session of recent) {
      const project = (session.project_id && projects[session.project_id]?.name) || '';
      const rank = words.length ? score(`${session.title} ${project}`, words) : session.archived_at ? -1 : 0;
      if (rank < 0) continue;
      entries.push({
        id: session.id,
        label: session.title,
        detail: [session.kind === 'orchestrator' ? 'Shepherd' : project, session.archived_at ? 'archived' : stateLabel[session.state]].filter(Boolean).join(' · '),
        icon: session.kind === 'orchestrator' ? 'crook' : 'chat',
        state: session.state,
        rank,
        run: () => onOpenSession(session.id),
      });
    }
    // Without a query: the actions first, then sessions by recency. With one: best match first.
    if (words.length) entries.sort((a, b) => b.rank - a.rank);
    return entries.slice(0, 50);
  }, [query, actions, sessions, projects, onOpenSession]);

  const choose = (index: number) => {
    const entry = results[index];
    if (!entry) return;
    onClose();
    entry.run();
  };

  return (
    <Dialog title="Go to or do" onClose={onClose} wide className="palette">
      <input
        data-autofocus
        value={query}
        role="combobox"
        aria-expanded="true"
        aria-controls="palette-list"
        aria-label="Search sessions and actions"
        placeholder="Search sessions and actions…"
        spellCheck={false}
        autoComplete="off"
        onChange={(event) => {
          setQuery(event.target.value);
          setSelected(0);
        }}
        onKeyDown={(event) => {
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            const step = event.key === 'ArrowDown' ? 1 : results.length - 1;
            setSelected(results.length ? (selected + step) % results.length : 0);
          }
          if (event.key === 'Enter') {
            event.preventDefault();
            choose(selected);
          }
        }}
      />
      <div className="palette-list" id="palette-list" role="listbox" aria-label="Results">
        {results.length === 0 && <div className="menu-label">Nothing matches “{query}”</div>}
        {results.map((entry, index) => (
          <button
            type="button"
            role="option"
            aria-selected={index === selected}
            key={entry.id}
            className={`palette-item ${index === selected ? 'selected' : ''}`}
            ref={index === selected ? (el) => el?.scrollIntoView({ block: 'nearest' }) : undefined}
            onMouseMove={() => setSelected(index)}
            onClick={() => choose(index)}
          >
            {entry.state ? <StateDot state={entry.state as never} /> : <Icon name={entry.icon} size={16} />}
            <span className="palette-label">{entry.label}</span>
            {entry.detail && <span className="palette-detail">{entry.detail}</span>}
            {entry.keys && <Keys keys={display(entry.keys)} />}
          </button>
        ))}
      </div>
    </Dialog>
  );
}

export function ShortcutHelp({ shortcuts, onClose }: { shortcuts: Shortcut[]; onClose: () => void }) {
  const groups: Shortcut['group'][] = ['Anywhere', 'Go to', 'In a session', 'Voice', 'Message box'];
  return (
    <Dialog title="Keyboard shortcuts" onClose={onClose} wide>
      <div className="shortcut-groups">
        {groups.map((group) => (
          <section key={group}>
            <h3>{group}</h3>
            <dl className="shortcut-list">
              {shortcuts
                .filter((s) => s.group === group)
                .map((shortcut) => (
                  <div key={shortcut.keys + shortcut.label}>
                    <dt>{shortcut.label}</dt>
                    <dd>
                      <Keys keys={display(shortcut.keys)} />
                    </dd>
                  </div>
                ))}
            </dl>
          </section>
        ))}
      </div>
      <p className="muted small" style={{ marginTop: 12 }}>
        Keys without Ctrl or Alt work while you are not typing. Every slash command is listed under /help.
      </p>
    </Dialog>
  );
}
