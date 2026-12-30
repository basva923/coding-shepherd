// Material building blocks shared across the app. Styling lives in
// styles.css; these components only fix the markup and behaviour.

import { cloneElement, isValidElement, useEffect, useId, useLayoutEffect, useRef, type ButtonHTMLAttributes, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import type { SessionState } from './types';

const paths: Record<string, ReactNode> = {
  plus: <path d="M12 5v14M5 12h14" />,
  send: <path d="M5 12h13M12 5l7 7-7 7" />,
  stop: <rect x="7" y="7" width="10" height="10" rx="2" fill="currentColor" stroke="none" />,
  mic: (
    <>
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21" />
    </>
  ),
  'mic-off': (
    <>
      <path d="M9 9V6a3 3 0 0 1 5.7-1.3M15 10.5V11a3 3 0 0 1-4.6 2.5" />
      <path d="M5.5 11a6.5 6.5 0 0 0 10.4 5.2M18.5 11a6.5 6.5 0 0 1-.4 2.2M12 17.5V21M4 4l16 16" />
    </>
  ),
  wave: <path d="M4 10v4M8 6v12M12 3v18M16 7v10M20 10v4" />,
  speaker: (
    <>
      <path d="M4 9.5v5h3.5L12 18V6L7.5 9.5H4z" />
      <path d="M16 9a4.5 4.5 0 0 1 0 6M18.5 6.5a8 8 0 0 1 0 11" />
    </>
  ),
  search: (
    <>
      <circle cx="11" cy="11" r="6.5" />
      <path d="m20 20-4.2-4.2" />
    </>
  ),
  chevron: <path d="m9 6 6 6-6 6" />,
  'chevron-left': <path d="m15 6-6 6 6 6" />,
  'chevron-up': <path d="m6 15 6-6 6 6" />,
  'chevron-down': <path d="m6 9 6 6 6-6" />,
  check: <path d="m5 12.5 4.5 4.5L19 7.5" />,
  x: <path d="M6 6l12 12M18 6 6 18" />,
  terminal: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="m7 9 3.5 3L7 15M13 15h4" />
    </>
  ),
  file: (
    <>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
      <path d="M14 3v5h5" />
    </>
  ),
  folder: <path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />,
  'folder-plus': <path d="M21 11V9.5a2 2 0 0 0-2-2h-8L9 5H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h8M18 14v6M15 17h6" />,
  replace: <path d="M4 9h13l-3.5-3.5M20 15H7l3.5 3.5" />,
  columns: <path d="M5 4.5h14a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1v-13a1 1 0 0 1 1-1zM12 4.5v15" />,
  wrap: <path d="M4 5h16M4 12h12.5a3.5 3.5 0 0 1 0 7H12m2.5-2.5L12 19l2.5 2.5M4 19h4" />,
  tree: <path d="M5 4v14.5h5M5 9h5M13.5 9H20M13.5 18.5H20M5 4h8" />,
  fold: <path d="m7 4 5 5 5-5M7 20l5-5 5 5" />,
  unfold: <path d="m7 9 5-5 5 5M7 15l5 5 5-5" />,
  git: (
    <>
      <circle cx="6" cy="6" r="2.2" />
      <circle cx="6" cy="18" r="2.2" />
      <circle cx="18" cy="9" r="2.2" />
      <path d="M6 8.2v7.6M18 11.2c0 3-3 3.3-6 3.6-3 .3-6 .2-6 1" />
    </>
  ),
  server: (
    <>
      <rect x="3" y="4" width="18" height="7" rx="2" />
      <rect x="3" y="13" width="18" height="7" rx="2" />
      <path d="M7 7.5h.01M7 16.5h.01" />
    </>
  ),
  settings: (
    <>
      <circle cx="12" cy="12" r="3" />
      <path d="M19 12a7 7 0 0 0-.1-1.3l2-1.5-2-3.4-2.3.9a7 7 0 0 0-2.2-1.3L14 3h-4l-.4 2.4a7 7 0 0 0-2.2 1.3l-2.3-.9-2 3.4 2 1.5a7 7 0 0 0 0 2.6l-2 1.5 2 3.4 2.3-.9a7 7 0 0 0 2.2 1.3L10 21h4l.4-2.4a7 7 0 0 0 2.2-1.3l2.3.9 2-3.4-2-1.5c.1-.4.1-.9.1-1.3z" />
    </>
  ),
  grid: (
    <>
      <rect x="3.5" y="3.5" width="7" height="7" rx="1.5" />
      <rect x="13.5" y="3.5" width="7" height="7" rx="1.5" />
      <rect x="3.5" y="13.5" width="7" height="7" rx="1.5" />
      <rect x="13.5" y="13.5" width="7" height="7" rx="1.5" />
    </>
  ),
  brain: <path d="M9 4a3 3 0 0 0-3 3 3 3 0 0 0-2 5 3 3 0 0 0 2 5 3 3 0 0 0 6 0V7a3 3 0 0 0-3-3zM15 4a3 3 0 0 1 3 3 3 3 0 0 1 2 5 3 3 0 0 1-2 5 3 3 0 0 1-6 0" />,
  copy: (
    <>
      <rect x="8" y="8" width="12" height="12" rx="2" />
      <path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2" />
    </>
  ),
  link: <path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3A4 4 0 0 0 11 18.7l1-1" />,
  trash: <path d="M4 7h16M9 7V4h6v3M6.5 7l1 13h9l1-13M10 11v5M14 11v5" />,
  archive: (
    <>
      <rect x="3" y="4" width="18" height="5" rx="1.5" />
      <path d="M5 9v9a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V9M10 13h4" />
    </>
  ),
  menu: <path d="M4 7h16M4 12h16M4 17h16" />,
  key: (
    <>
      <circle cx="8" cy="15" r="4" />
      <path d="m11 12 9-9M16 7l3 3M14 9l2 2" />
    </>
  ),
  lock: (
    <>
      <rect x="5" y="10.5" width="14" height="10" rx="2" />
      <path d="M8 10.5V8a4 4 0 0 1 8 0v2.5M12 14.5v2" />
    </>
  ),
  unlock: (
    <>
      <rect x="5" y="10.5" width="14" height="10" rx="2" />
      <path d="M8 10.5V8a4 4 0 0 1 7.6-1.7M12 14.5v2" />
    </>
  ),
  shield: <path d="M12 3 5 6v6c0 4.5 3 7.7 7 9 4-1.3 7-4.5 7-9V6z" />,
  alert: (
    <>
      <path d="M12 4 2.5 20h19z" />
      <path d="M12 10v4.5M12 17.5v.01" />
    </>
  ),
  info: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 11v5.5M12 7.8v.01" />
    </>
  ),
  refresh: <path d="M20 12a8 8 0 1 1-2.6-5.9M20 4v5h-5" />,
  bolt: <path d="M13 3 5 13.5h6L10 21l8-10.5h-6z" />,
  clock: <path d="M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17zM12 7.5V12l3 2" />,
  play: <path d="M8 5.5v13l10.5-6.5z" />,
  edit: <path d="M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4" />,
  sparkle: <path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8zM19 16l.8 2.2L22 19l-2.2.8L19 22l-.8-2.2L16 19l2.2-.8z" />,
  logout: <path d="M10 4H6a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h4M15 8l4 4-4 4M19 12H9" />,
  user: (
    <>
      <circle cx="12" cy="8" r="4" />
      <path d="M4 21a8 8 0 0 1 16 0" />
    </>
  ),
  chat: <path d="M5 5h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8.5L6 20.5V17H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z" />,
  download: <path d="M12 4v11M7.5 10.5 12 15l4.5-4.5M5 20h14" />,
  upload: <path d="M12 16V5M7.5 9.5 12 5l4.5 4.5M5 20h14" />,
  save: <path d="M5 5a1 1 0 0 1 1-1h10l3 3v12a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1zM8.5 4v5h6V4M8 20v-6h8v6" />,
  'panel-right': (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="M15 4v16" />
    </>
  ),
  'panel-left': (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="M9 4v16" />
    </>
  ),
  image: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <circle cx="9" cy="10" r="1.6" />
      <path d="m4 18 5-5 3.5 3.5L15 14l5 5" />
    </>
  ),
  external: <path d="M14 5h5v5M19 5l-8 8M11 6H7a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2v-4" />,
  eye: (
    <>
      <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z" />
      <circle cx="12" cy="12" r="2.8" />
    </>
  ),
  code: <path d="m8.5 7-5 5 5 5M15.5 7l5 5-5 5" />,
  box: <path d="M12 3 4 7v10l8 4 8-4V7zM4 7l8 4 8-4M12 11v10" />,
  slash: <path d="M15 4 9 20" />,
  comment: <path d="M5 4.5h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-6.5L8 20.5v-4H5a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2zM8 9h8M8 12.5h5" />,
  keyboard: (
    <>
      <rect x="2.5" y="6" width="19" height="12" rx="2.5" />
      <path d="M6.5 10h.01M10 10h.01M13.5 10h.01M17 10h.01M7 14h10" />
    </>
  ),
  book: <path d="M5 4.5A1.5 1.5 0 0 1 6.5 3H19v15H6.5A1.5 1.5 0 0 0 5 19.5zM5 19.5A1.5 1.5 0 0 0 6.5 21H19M9 7.5h6M9 11h4" />,
  globe: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M3.5 12h17M12 3.5c2.6 2.4 2.6 14.6 0 17M12 3.5c-2.6 2.4-2.6 14.6 0 17" />
    </>
  ),
  tune: <path d="M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4" />,
  help: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M9.6 9.3a2.5 2.5 0 1 1 3.6 2.3c-.8.4-1.2 1-1.2 1.9M12 16.8v.01" />
    </>
  ),
  // The shepherd's crook.
  crook: <path d="M8.5 21V9.5a4.5 4.5 0 1 1 9 0V11a1.8 1.8 0 0 1-3.6 0V9.5" />,
  bookmark: <path d="M7 4h10a1 1 0 0 1 1 1v15l-6-4-6 4V5a1 1 0 0 1 1-1z" />,
  chart: <path d="M4 20h16M7 20v-7M12 20V5M17 20v-10" />,
  fork: (
    <>
      <circle cx="6" cy="5" r="2.2" />
      <circle cx="18" cy="5" r="2.2" />
      <circle cx="12" cy="19" r="2.2" />
      <path d="M6 7.2v2.3a3 3 0 0 0 3 3h6a3 3 0 0 0 3-3V7.2M12 12.5v4.3" />
    </>
  ),
};

export type IconName = keyof typeof paths;

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {paths[name]}
    </svg>
  );
}

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  /** Emphasis, from most to least: filled, tonal, outlined, text. */
  variant?: 'filled' | 'tonal' | 'outlined' | 'text' | 'danger';
  icon?: IconName;
  busy?: boolean;
};

export function Button({ variant = 'outlined', icon, busy, children, className = '', type = 'button', ...rest }: ButtonProps) {
  return (
    <button type={type} className={`btn btn-${variant} ${className}`} {...rest} disabled={rest.disabled || busy}>
      {busy ? <Spinner /> : icon && <Icon name={icon} size={18} />}
      {children && <span>{children}</span>}
    </button>
  );
}

type IconButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  icon: IconName;
  /** Tooltip and accessible name. */
  label: string;
  size?: number;
  active?: boolean;
  danger?: boolean;
  busy?: boolean;
};

export function IconButton({ icon, label, size = 20, active, danger, busy, className = '', ...rest }: IconButtonProps) {
  return (
    <button type="button" className={`icon-btn ${active ? 'active' : ''} ${danger ? 'danger' : ''} ${className}`} title={label} aria-label={label} aria-pressed={active} {...rest} disabled={rest.disabled || busy}>
      {busy ? <Spinner /> : <Icon name={icon} size={size} />}
    </button>
  );
}

export function Switch({ checked, onChange, label, hint, disabled }: { checked: boolean; onChange: (checked: boolean) => void; label: ReactNode; hint?: ReactNode; disabled?: boolean }) {
  return (
    <label className={`switch ${disabled ? 'disabled' : ''}`}>
      <span className="switch-text">
        <span className="switch-label">{label}</span>
        {hint && <span className="switch-hint">{hint}</span>}
      </span>
      <input type="checkbox" role="switch" checked={checked} disabled={disabled} onChange={(event) => onChange(event.target.checked)} />
      <span className="switch-track" aria-hidden="true" />
    </label>
  );
}

/**
 * A labelled form control.
 *
 * A control that is the field's only child is named by the label text alone
 * and described by the hint: left to the surrounding `<label>`, its name
 * would also contain the hint and — for a `<select>` — every option.
 */
export function Field({ label, hint, error, children }: { label: string; hint?: ReactNode; error?: string; children: ReactNode }) {
  const id = useId();
  const note = error || hint;
  const control =
    isValidElement<Record<string, unknown>>(children) && typeof children.type === 'string' && /^(input|select|textarea)$/.test(children.type) && !children.props['aria-label']
      ? cloneElement(children, { 'aria-labelledby': `${id}l`, 'aria-describedby': note ? `${id}h` : undefined, 'aria-invalid': error ? true : undefined })
      : children;
  return (
    <label className={`field ${error ? 'field-invalid' : ''}`}>
      <span className="field-label" id={`${id}l`}>
        {label}
      </span>
      {control}
      {note && (
        <span className="field-hint" id={`${id}h`}>
          {note}
        </span>
      )}
    </label>
  );
}

/**
 * A labelled group of controls. Unlike [`Field`] it is not a `<label>`: a
 * label around several buttons would name (and click) only the first.
 */
export function FieldGroup({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <div className="field" role="group" aria-label={label}>
      <span className="field-label">{label}</span>
      {children}
      {hint && <span className="field-hint">{hint}</span>}
    </div>
  );
}

export function Segmented<T extends string>({ options, value, onChange, label }: { options: { id: T; label: string; icon?: IconName; hint?: string }[]; value: T; onChange: (value: T) => void; label: string }) {
  return (
    <div className="segmented" role="tablist" aria-label={label}>
      {options.map((option) => (
        <button type="button" role="tab" key={option.id} aria-selected={value === option.id} className={value === option.id ? 'active' : ''} title={option.hint} onClick={() => onChange(option.id)}>
          {option.icon && <Icon name={option.icon} size={16} />}
          <span>{option.label}</span>
        </button>
      ))}
    </div>
  );
}

/** `unread`: its turn ended and nobody read how — the dot of something to read. */
export function StateDot({ state, offline, unread }: { state: SessionState; offline?: boolean; unread?: boolean }) {
  return <span className={`dot dot-${offline ? 'offline' : unread ? 'unread' : state}`} title={offline ? 'Worker offline' : unread ? 'Finished, not read yet' : state} />;
}

export function Spinner() {
  return <span className="spinner" role="progressbar" aria-label="Loading" />;
}

/** A key or key combination, as in "press ⌘ K". */
export function Keys({ keys }: { keys: string }) {
  return (
    <span className="keys">
      {keys.split(' ').map((key, index) => (
        <kbd key={index}>{key}</kbd>
      ))}
    </span>
  );
}

/**
 * A modal dialog. It is rendered at the top of the document, not where it is
 * used, so nothing around it — a narrow column, a scrolling panel — can
 * decide where it ends up.
 */
export function Dialog({ title, onClose, children, wide, className = '' }: { title: string; onClose: () => void; children: ReactNode; wide?: boolean; className?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  // Keep the latest callback without re-running the effect: re-running would
  // move focus away from whatever the user is typing in.
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const onKey = (event: KeyboardEvent) => {
      // The dialog on top handles the key; anything underneath never sees it.
      if (ref.current?.closest('.scrim') !== [...document.querySelectorAll('.scrim')].at(-1)) return;
      if (event.key === 'Escape') {
        event.stopPropagation();
        close.current();
      }
      // Tab stays inside the dialog.
      if (event.key === 'Tab' && ref.current) {
        const stops = [...ref.current.querySelectorAll<HTMLElement>('a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex="0"]')];
        const first = stops[0];
        const last = stops.at(-1);
        if (!first || !last) return;
        if (event.shiftKey && document.activeElement === first) {
          event.preventDefault();
          last.focus();
        } else if (!event.shiftKey && document.activeElement === last) {
          event.preventDefault();
          first.focus();
        }
      }
    };
    window.addEventListener('keydown', onKey, true);
    // Start in the dialog's first field so the keyboard works immediately.
    ref.current?.querySelector<HTMLElement>('[data-autofocus], .dialog-body textarea, .dialog-body input, .dialog-body select, .dialog-body button')?.focus();
    return () => {
      window.removeEventListener('keydown', onKey, true);
      // Back to where the user was.
      if (before?.isConnected) before.focus();
    };
  }, []);
  return createPortal(
    <div className="scrim" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div className={`dialog ${wide ? 'dialog-wide' : ''} ${className}`} role="dialog" aria-modal="true" aria-label={title} ref={ref}>
        <header className="dialog-head">
          <h2>{title}</h2>
          <IconButton icon="x" label="Close" onClick={onClose} />
        </header>
        <div className="dialog-body">{children}</div>
      </div>
    </div>,
    document.body,
  );
}

export interface MenuItem {
  label: string;
  icon: IconName;
  /** The key that does the same. */
  keys?: string;
  danger?: boolean;
  disabled?: boolean;
  /** Begins another group. */
  apart?: boolean;
  /** Follow this address instead of `run`: a download. */
  href?: string;
  run?: () => void;
}

/**
 * A menu at a place on the page, as a right click opens. It has the keyboard
 * while it is there, and goes at the first thing that happens elsewhere.
 */
export function Menu({ label, x, y, items, onClose }: { label: string; x: number; y: number; items: MenuItem[]; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  // Where it was asked for, moved as far as it takes to fit.
  useLayoutEffect(() => {
    const el = ref.current!;
    el.style.left = `${Math.max(4, Math.min(x, window.innerWidth - el.offsetWidth - 4))}px`;
    el.style.top = `${Math.max(4, Math.min(y, window.innerHeight - el.offsetHeight - 4))}px`;
  }, [x, y, items.length]);
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const el = ref.current!;
    el.focus();
    const elsewhere = (event: Event) => {
      if (!el.contains(event.target as Node | null)) close.current();
    };
    const gone = () => close.current();
    document.addEventListener('pointerdown', elsewhere, true);
    document.addEventListener('scroll', elsewhere, true);
    window.addEventListener('resize', gone);
    window.addEventListener('blur', gone);
    return () => {
      document.removeEventListener('pointerdown', elsewhere, true);
      document.removeEventListener('scroll', elsewhere, true);
      window.removeEventListener('resize', gone);
      window.removeEventListener('blur', gone);
      // Back to where the user was, unless they went on already.
      if (before?.isConnected && (document.activeElement === document.body || !document.activeElement)) before.focus({ preventScroll: true });
    };
  }, []);
  const onKeyDown = (event: ReactKeyboardEvent) => {
    const rows = [...ref.current!.querySelectorAll<HTMLElement>('[role=menuitem]:not(:disabled)')];
    const at = rows.indexOf(document.activeElement as HTMLElement);
    if (event.key === 'ArrowDown') rows[(at + 1) % rows.length]?.focus();
    else if (event.key === 'ArrowUp') rows[(Math.max(at, 0) - 1 + rows.length) % rows.length]?.focus();
    else if (event.key === 'Home') rows[0]?.focus();
    else if (event.key === 'End') rows.at(-1)?.focus();
    else if (event.key === 'Escape' || event.key === 'Tab') onClose();
    else return event.stopPropagation();
    event.preventDefault();
    event.stopPropagation();
  };
  return createPortal(
    <div className="menu context-menu" role="menu" aria-label={label} tabIndex={-1} ref={ref} onKeyDown={onKeyDown} onContextMenu={(event) => event.preventDefault()}>
      {items.map(({ label, icon, keys, danger, disabled, apart, href, run }) => {
        const look = `menu-item ${danger ? 'danger' : ''} ${apart ? 'apart' : ''}`;
        const content = (
          <>
            <Icon name={icon} size={18} />
            <span>{label}</span>
            {keys && <i>{keys}</i>}
          </>
        );
        const done = () => {
          onClose();
          run?.();
        };
        return href ? (
          <a key={label} role="menuitem" tabIndex={-1} className={look} href={href} download="" onClick={done}>
            {content}
          </a>
        ) : (
          <button key={label} type="button" role="menuitem" tabIndex={-1} className={look} disabled={disabled} onClick={done}>
            {content}
          </button>
        );
      })}
    </div>,
    document.body,
  );
}

export function Empty({ icon, title, children }: { icon: IconName; title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <div className="empty-icon">
        <Icon name={icon} size={28} />
      </div>
      <h3>{title}</h3>
      {children && <div className="empty-body">{children}</div>}
    </div>
  );
}

/** A message inside the page: information, a warning or an error. */
export function Banner({ kind = 'info', children }: { kind?: 'info' | 'ok' | 'warn' | 'error'; children: ReactNode }) {
  return (
    <div className={`banner banner-${kind}`} role={kind === 'error' ? 'alert' : 'status'}>
      <Icon name={kind === 'ok' ? 'check' : kind === 'info' ? 'info' : 'alert'} size={18} />
      <div>{children}</div>
    </div>
  );
}
