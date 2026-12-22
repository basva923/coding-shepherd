// A picture: a file of a session, one side of a diff, or what an agent was
// shown. The server hands every one of them out as an opaque download, so
// that nothing from a repository or an agent is ever a page of this site;
// the picture is drawn here, from the bytes, as the type we say it is.
//
// The bytes are fetched when the picture comes on screen and let go of when
// it is far from it, so a trace with a hundred screenshots costs what is
// looked at. A click opens it at full size.

import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { formatBytes, useNear } from '../lib';
import { Dialog, Icon, Spinner } from '../ui';

/** A picture larger than this is not shown. */
const MAX_BYTES = 32 * 1024 * 1024;

/** The types an agent's pictures can be: what the server keeps (see `shepherd_protocol::image`). */
const SHOWN_TYPES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp']);

/** A picture an event of a trace names. */
export interface NamedPicture {
  id: string;
  mime: string;
  size: number;
}

/** The pictures an event names, as far as they can be pictures: what is in a trace is not trusted to be. */
export function namedPictures(images: unknown): NamedPicture[] {
  if (!Array.isArray(images)) return [];
  return images.filter((image): image is NamedPicture => typeof image?.id === 'string' && /^[0-9a-f]{32}$/.test(image.id) && SHOWN_TYPES.has(image.mime));
}

export const tracePicture = (sessionId: string, id: string) => `/api/sessions/${sessionId}/images/${id}`;

/** Pixels from the screen at which a picture is fetched, and at which it is let go of. */
const NEAR = 300;
const FAR = 4000;

type Loaded = { state: 'waiting' } | { state: 'loading' } | { state: 'shown'; url: string; bytes: number } | { state: 'failed'; reason: string };

interface Props {
  /** Where the bytes are. */
  src: string;
  /** The type they are drawn as. */
  type: string;
  /** What the picture is, in words: for whoever cannot see it, and above its full view. */
  alt: string;
  className?: string;
  /** Say below it how large it is. */
  info?: boolean;
}

function describe(type: string, size: { width: number; height: number } | null, bytes: number): string {
  const kind = type.replace(/^image\/(x-)?/, '').replace(/\+xml$/, '').replace('jpeg', 'jpg').toUpperCase();
  return [size && `${size.width} × ${size.height}`, kind, formatBytes(bytes)].filter(Boolean).join(' · ');
}

export function Picture({ src, type, alt, className = '', info = false }: Props) {
  const box = useRef<HTMLSpanElement>(null);
  const [loaded, setLoaded] = useState<Loaded>({ state: 'waiting' });
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  const [open, setOpen] = useState(false);
  // Nothing is fetched for a picture nobody has scrolled to.
  // One that is looked at in full stays, wherever its place scrolls to.
  const near = useNear(box, NEAR, FAR, open);

  useEffect(() => {
    if (!near) return;
    const stop = new AbortController();
    let url = '';
    setLoaded({ state: 'loading' });
    api
      .blob(src, type, MAX_BYTES, stop.signal)
      .then((blob) => {
        if (stop.signal.aborted) return;
        url = URL.createObjectURL(blob);
        setLoaded({ state: 'shown', url, bytes: blob.size });
      })
      .catch((error) => stop.signal.aborted || setLoaded({ state: 'failed', reason: errorMessage(error) }));
    return () => {
      stop.abort();
      if (url) URL.revokeObjectURL(url);
      setLoaded({ state: 'waiting' });
    };
  }, [near, src, type]);
  // Another picture has another size.
  useEffect(() => setSize(null), [src]);

  const said = loaded.state === 'shown' ? describe(type, size, loaded.bytes) : '';
  return (
    <span className={`picture picture-${loaded.state} ${className}`} ref={box}>
      {loaded.state === 'shown' ? (
        <button type="button" className="picture-open" onClick={() => setOpen(true)} title={`${alt} — ${said}`} aria-label={`Show ${alt} at full size`}>
          <img
            src={loaded.url}
            alt={alt}
            draggable={false}
            onLoad={(event) => setSize({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })}
            // Bytes that are no picture after all.
            onError={() => setLoaded({ state: 'failed', reason: 'This is not a picture a browser can show.' })}
          />
        </button>
      ) : loaded.state === 'failed' ? (
        <span className="picture-note" role="img" aria-label={alt} title={loaded.reason}>
          <Icon name="image" size={18} />
          <span>{loaded.reason}</span>
        </span>
      ) : (
        // One that was here before leaves its place as wide as it was.
        <span className="picture-note" role="img" aria-label={alt} style={size && !info ? { width: 'auto', aspectRatio: size.width / size.height } : undefined}>
          {loaded.state === 'loading' && <Spinner />}
        </span>
      )}
      {info && <span className="picture-info">{said || ' '}</span>}
      {open && loaded.state === 'shown' && <FullPicture url={loaded.url} alt={alt} said={said} onClose={() => setOpen(false)} />}
    </span>
  );
}

/** A picture as large as the window allows; a click shows it at its own size. */
function FullPicture({ url, alt, said, onClose }: { url: string; alt: string; said: string; onClose: () => void }) {
  const [actual, setActual] = useState(false);
  return (
    <Dialog title={alt} onClose={onClose} className="dialog-picture">
      <div className={`picture-full ${actual ? 'picture-actual' : ''}`}>
        <button type="button" onClick={() => setActual(!actual)} title={actual ? 'Fit to the window' : 'Show at its own size'} data-autofocus>
          <img src={url} alt={alt} />
        </button>
      </div>
      <div className="picture-caption">
        <span>{said}</span>
        <a className="btn btn-text" href={url} download={alt.slice(alt.lastIndexOf('/') + 1)}>
          <Icon name="download" size={18} />
          <span>Download</span>
        </a>
      </div>
    </Dialog>
  );
}
