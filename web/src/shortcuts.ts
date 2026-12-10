// Keyboard shortcuts: one table that both drives the keys and fills the
// "Keyboard shortcuts" dialog, so the two cannot drift apart.
//
// Keys without a modifier only work while nothing is being typed; keys with
// a modifier work everywhere, also in the message box. What is wanted while
// typing (or talking) therefore has Alt: the voice keys are Alt+V, S and M.
// A "g" starts a two-key sequence ("g b" = go to the board).

import { isMac } from './lib';

export interface Shortcut {
  /** As shown and as matched: "mod+k", "g b", "?", "shift+a", "alt+ArrowDown". */
  keys: string;
  label: string;
  group: 'Anywhere' | 'Go to' | 'In a session' | 'Voice' | 'Message box';
  /** Shown in the dialog only: the key is handled where it is typed. */
  passive?: boolean;
  run?: () => void;
}

/** How a combination is written for people. */
export function display(keys: string): string {
  return keys
    .split(' ')
    .map((combo) =>
      combo
        .split('+')
        .map((part) => ({ mod: isMac ? '⌘' : 'Ctrl', shift: 'Shift', alt: isMac ? '⌥' : 'Alt', ArrowDown: '↓', ArrowUp: '↑', Enter: 'Enter', Escape: 'Esc' })[part] ?? part.toUpperCase())
        .join('+'),
    )
    .join(' ');
}

const typingIn = (target: EventTarget | null) => {
  const el = target as HTMLElement | null;
  return !!el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));
};

/** The combination an event stands for, in the notation of the table. */
function combo(event: KeyboardEvent): string {
  const mods = [(event.ctrlKey || event.metaKey) && 'mod', event.altKey && 'alt'].filter(Boolean) as string[];
  // Shift is part of the character for printable keys ("?" already is shift+/).
  const named = event.key.length > 1;
  // With Alt a Mac types another character (⌥M is "µ"): go by the key itself.
  const key = event.altKey && /^Key[A-Z]$/.test(event.code) ? event.code.slice(3).toLowerCase() : named ? event.key : event.key.toLowerCase();
  if (event.shiftKey && (named || /^[a-z]$/.test(key))) mods.push('shift');
  return [...mods, key].join('+');
}

/**
 * Listen for the shortcuts of `table` (looked up on every key, so it may
 * change). Returns the function that stops listening.
 */
export function listen(table: () => Shortcut[]): () => void {
  let prefix = '';
  let prefixTimer: number | undefined;
  const onKey = (event: KeyboardEvent) => {
    if (event.defaultPrevented || event.isComposing) return;
    // A dialog owns the keyboard while it is open.
    if (document.querySelector('.scrim')) return;
    const pressed = combo(event);
    const modified = pressed.includes('mod+') || pressed.includes('alt+');
    if (!modified && typingIn(event.target)) return;
    const active = table().filter((s) => !s.passive && s.run);
    const wanted = prefix ? `${prefix} ${pressed}` : pressed;
    const match = active.find((s) => s.keys === wanted);
    clearTimeout(prefixTimer);
    if (match) {
      prefix = '';
      event.preventDefault();
      match.run!();
      return;
    }
    // The first key of a sequence: wait a moment for the second.
    if (!prefix && !modified && active.some((s) => s.keys.startsWith(`${pressed} `))) {
      prefix = pressed;
      event.preventDefault();
      prefixTimer = window.setTimeout(() => (prefix = ''), 1200);
      return;
    }
    prefix = '';
  };
  window.addEventListener('keydown', onKey);
  return () => {
    window.removeEventListener('keydown', onKey);
    clearTimeout(prefixTimer);
  };
}
