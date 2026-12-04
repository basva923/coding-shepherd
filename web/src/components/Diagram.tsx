// A Mermaid diagram in a Markdown text: a fenced block whose language is
// `mermaid`, in an agent's answer or in the preview of a Markdown file.
//
// The text is the model's or a repository's, so it is not trusted:
// - Mermaid is loaded only when a diagram is first on screen; a page without
//   one never downloads it.
// - It runs with `securityLevel: 'strict'` (its output is sanitized, click
//   handlers and links in a diagram are off) and without HTML labels.
// - What it draws is shown as a picture (`<img>`), never put into the page:
//   an SVG drawn as a picture runs no script and fetches nothing.
// While the block is still being streamed, or when Mermaid cannot read it,
// it is shown as the code it is.

import { useEffect, useRef, useState } from 'react';
import { copyText, useDarkTheme } from '../lib';
import { CodeBlock } from '../markdown';

type Mermaid = typeof import('mermaid').default;

let loading: Promise<Mermaid> | null = null;
const load = () => (loading ??= import('mermaid').then((module) => module.default));

/** Drawn diagrams by theme and source, so that a trace drawn again does not draw them again. */
const drawn = new Map<string, Drawn>();
const KEEP = 64;

interface Drawn {
  url: string;
  width: number;
  height: number;
}

let counter = 0;

async function draw(source: string, dark: boolean): Promise<Drawn> {
  const key = `${dark ? 'd' : 'l'}\n${source}`;
  const known = drawn.get(key);
  if (known) return known;
  const mermaid = await load();
  // One configuration for every diagram: what a text says in an `%%{init}%%`
  // cannot loosen these (Mermaid keeps `secure` keys out of reach).
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    secure: ['secure', 'securityLevel', 'startOnLoad', 'maxTextSize', 'maxEdges', 'suppressErrorRendering', 'htmlLabels', 'fontFamily'],
    suppressErrorRendering: true,
    theme: dark ? 'dark' : 'default',
    htmlLabels: false,
    flowchart: { htmlLabels: false },
    // A font every picture has: text is measured in the page and drawn in the picture.
    fontFamily: 'sans-serif',
    maxTextSize: 50_000,
    maxEdges: 500,
  });
  const id = `mermaid-${++counter}`;
  try {
    const { svg } = await mermaid.render(id, source);
    const size = /viewBox="[-\d.e]+ [-\d.e]+ ([\d.e]+) ([\d.e]+)"/.exec(svg);
    const result: Drawn = {
      url: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`,
      width: Math.ceil(Number(size?.[1] ?? 0)),
      height: Math.ceil(Number(size?.[2] ?? 0)),
    };
    drawn.set(key, result);
    if (drawn.size > KEEP) drawn.delete(drawn.keys().next().value!);
    return result;
  } finally {
    // What Mermaid leaves behind when it cannot draw a text.
    document.getElementById(id)?.remove();
    document.getElementById(`d${id}`)?.remove();
  }
}

type State = { state: 'waiting' } | { state: 'shown'; drawn: Drawn } | { state: 'failed'; reason: string };

export function Diagram({ code }: { code: string }) {
  const box = useRef<HTMLDivElement>(null);
  const dark = useDarkTheme();
  const [near, setNear] = useState(false);
  const [shown, setShown] = useState<State>({ state: 'waiting' });
  const [source, setSource] = useState(false);
  const [copied, setCopied] = useState(false);

  // Nothing is loaded or drawn for a diagram nobody has scrolled to.
  useEffect(() => {
    const el = box.current;
    if (!el || near) return;
    const observer = new IntersectionObserver((entries) => entries.some((entry) => entry.isIntersecting) && setNear(true), { rootMargin: '300px' });
    observer.observe(el);
    return () => observer.disconnect();
  }, [near]);

  useEffect(() => {
    if (!near) return;
    let stale = false;
    draw(code, dark).then(
      (result) => stale || setShown({ state: 'shown', drawn: result }),
      (error) => stale || setShown({ state: 'failed', reason: error instanceof Error ? error.message : String(error) }),
    );
    return () => {
      stale = true;
    };
  }, [near, code, dark]);

  if (shown.state === 'failed')
    return (
      <div className="diagram-failed">
        <CodeBlock code={code} language="mermaid" />
        <div className="diagram-error" title={shown.reason}>
          This diagram could not be drawn: {shown.reason.split('\n')[0]}
        </div>
      </div>
    );
  return (
    <div className="codeblock diagram" ref={box}>
      <div className="codeblock-bar">
        <span>mermaid</span>
        <span>
          <button type="button" onClick={() => setSource(!source)} aria-pressed={source}>
            {source ? 'Diagram' : 'Code'}
          </button>
          <button
            type="button"
            onClick={async () => {
              if (await copyText(code)) {
                setCopied(true);
                setTimeout(() => setCopied(false), 1500);
              }
            }}
          >
            {copied ? 'Copied' : 'Copy'}
          </button>
        </span>
      </div>
      {source ? (
        <pre>
          <code>{code}</code>
        </pre>
      ) : shown.state === 'shown' ? (
        <div className="diagram-picture">
          <img src={shown.drawn.url} alt="Diagram" width={shown.drawn.width || undefined} height={shown.drawn.height || undefined} draggable={false} />
        </div>
      ) : (
        <div className="diagram-picture diagram-waiting" aria-busy="true" />
      )}
    </div>
  );
}
