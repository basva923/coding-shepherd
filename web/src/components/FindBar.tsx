// The small bar over the editor to find and replace text, and to go to a
// line. It floats over the code: a row of its own would cost every file one.

import { useEffect, useRef, useState } from 'react';
import { MAX_FOUND } from '../find';
import { Button, IconButton } from '../ui';

export interface Finding {
  mode: 'find' | 'replace' | 'line';
  query: string;
  /** What comes instead. */
  by: string;
  matchCase: boolean;
  /** Another number each time it is asked for: the keyboard goes to it. */
  nonce: number;
}

interface Props {
  finding: Finding;
  count: number;
  /** Which of them is pointed out; -1 for none. */
  index: number;
  lines: number;
  readOnly?: boolean;
  onChange: (change: Partial<Finding>) => void;
  onStep: (by: 1 | -1) => void;
  onReplace: (by: string) => void;
  onReplaceAll: (by: string) => void;
  onLine: (line: number) => void;
  onClose: () => void;
}

export function FindBar({ finding, count, index, lines, readOnly, onChange, onStep, onReplace, onReplaceAll, onLine, onClose }: Props) {
  const { mode, query, by, matchCase, nonce } = finding;
  const box = useRef<HTMLInputElement>(null);
  const [line, setLine] = useState('');
  useEffect(() => {
    box.current?.focus();
    box.current?.select();
  }, [nonce]);
  const wanted = Math.min(lines, parseInt(line, 10) || 0);
  const plain = { spellCheck: false, autoComplete: 'off', autoCapitalize: 'off' } as const;
  return (
    <div
      className="find-bar"
      role="search"
      aria-label={mode === 'line' ? 'Go to line' : 'Find in this file'}
      onKeyDown={(event) => {
        const key = event.key.toLowerCase();
        const command = (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey;
        if (event.key === 'Escape') onClose();
        else if (command && (key === 'f' || key === 'h')) onChange({ mode: key === 'f' ? 'find' : 'replace', nonce: nonce + 1 });
        else return;
        event.preventDefault();
        event.stopPropagation();
      }}
    >
      {mode === 'line' ? (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (wanted > 0) onLine(wanted);
          }}
        >
          <input ref={box} {...plain} inputMode="numeric" value={line} onChange={(event) => setLine(event.target.value)} placeholder={`Line, 1 to ${lines}`} aria-label="Line" />
          <IconButton icon="x" label="Close" size={18} onClick={onClose} />
        </form>
      ) : (
        <>
          <div>
            <input
              ref={box}
              {...plain}
              value={query}
              onChange={(event) => onChange({ query: event.target.value })}
              onKeyDown={(event) => {
                if (event.key !== 'Enter' || event.nativeEvent.isComposing) return;
                event.preventDefault();
                onStep(event.shiftKey ? -1 : 1);
              }}
              placeholder="Find"
              aria-label="Find"
            />
            <span className="find-count" role="status">
              {query && (count ? `${index < 0 ? '–' : index + 1}/${count}${count >= MAX_FOUND ? '+' : ''}` : 'None')}
            </span>
            <button type="button" className={`icon-btn find-case ${matchCase ? 'active' : ''}`} aria-pressed={matchCase} aria-label="Match case" title="Match case" onClick={() => onChange({ matchCase: !matchCase })}>
              Aa
            </button>
            <IconButton icon="chevron-up" label="Previous (Shift+Enter)" size={18} disabled={!count} onClick={() => onStep(-1)} />
            <IconButton icon="chevron-down" label="Next (Enter)" size={18} disabled={!count} onClick={() => onStep(1)} />
            <IconButton icon="replace" label="Replace…" size={18} active={mode === 'replace'} disabled={readOnly} onClick={() => onChange({ mode: mode === 'replace' ? 'find' : 'replace' })} />
            <IconButton icon="x" label="Close" size={18} onClick={onClose} />
          </div>
          {mode === 'replace' && !readOnly && (
            <div>
              <input
                {...plain}
                value={by}
                onChange={(event) => onChange({ by: event.target.value })}
                onKeyDown={(event) => {
                  if (event.key !== 'Enter' || event.nativeEvent.isComposing) return;
                  event.preventDefault();
                  onReplace(by);
                }}
                placeholder="Replace with"
                aria-label="Replace with"
              />
              <Button variant="text" disabled={!count} onClick={() => onReplace(by)}>
                Replace
              </Button>
              {/* Beyond what is counted there may be more: "all" would not be. */}
              <Button variant="text" disabled={!count || count >= MAX_FOUND} onClick={() => onReplaceAll(by)}>
                All
              </Button>
            </div>
          )}
        </>
      )}
    </div>
  );
}
