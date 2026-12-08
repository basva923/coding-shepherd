// The file browser and editor for a session's working copy, or for another
// worktree of its repository (see ../worktrees).
//
// Left: the directory tree, loaded one directory at a time. Right: the
// selected file — text in the editor (with a rendered preview for
// Markdown), images as pictures. Big and binary files are not opened, only
// offered for download. Files can be uploaded (button or drag and drop),
// created, saved and deleted.

import { useCallback, useEffect, useRef, useState } from 'react';
import { ApiError, api, errorMessage } from '../api';
import { languageOf } from '../highlight';
import { formatBytes, pictureType, setPrefs, usePrefs, type FileTarget } from '../lib';
import { FileFolder, FileLinks, FileWorktree, Markdown } from '../markdown';
import { commentsIn, removeComment, saveComment, useReview } from '../review';
import { attempt, notify } from '../store';
import type { FsEntry, FsListing, Session } from '../types';
import { Banner, Button, Dialog, Empty, Field, Icon, IconButton, Spinner } from '../ui';
import { useWorktrees, worktreeQuery } from '../worktrees';
import { Editor } from './Editor';
import { Picture } from './Picture';
import { CommentBox, ReviewButton } from './Review';
import { WorktreePicker } from './Worktrees';

/** Pictures larger than this are offered for download instead of shown. */
const MAX_IMAGE = 12 * 1024 * 1024;

const parentOf = (path: string) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);

/** The file open in the viewer. */
type Doc =
  | { kind: 'loading'; path: string }
  | { kind: 'text'; path: string; text: string; saved: string; mtime: number }
  | { kind: 'image'; path: string; type: string; mtime: number }
  | { kind: 'closed'; path: string; reason: string };

/** What the browser remembers per session and worktree while the app is open. */
interface Memory {
  expanded: Set<string>;
  doc: Doc | null;
  /** Where uploads and new files go: the folder last clicked. */
  folder: string;
}
const memories = new Map<string, Memory>();
function memoryOf(sessionId: string, worktree: string): Memory {
  const key = `${sessionId}\n${worktree}`;
  let memory = memories.get(key);
  if (!memory) {
    memory = { expanded: new Set(), doc: null, folder: '' };
    memories.set(key, memory);
  }
  return memory;
}

function NewFile({ folder, onCreate, onClose }: { folder: string; onCreate: (path: string) => Promise<void>; onClose: () => void }) {
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  return (
    <Dialog title="New file" onClose={onClose}>
      <form
        className="form"
        onSubmit={async (event) => {
          event.preventDefault();
          setBusy(true);
          await onCreate(join(folder, name.trim().replace(/^\/+/, '')));
          setBusy(false);
        }}
      >
        <Field label={folder ? `Name, in ${folder}/` : 'Name'} hint="A path such as docs/notes.md creates the folders too.">
          <input value={name} onChange={(event) => setName(event.target.value)} placeholder="notes.md" spellCheck={false} autoComplete="off" />
        </Field>
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" busy={busy} disabled={!name.trim()}>
            Create
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

interface Props {
  session: Session;
  online: boolean;
  target?: FileTarget;
}

export function Files(props: Props) {
  const { session, online } = props;
  // Listed anew when the agent finished a turn: it may have made a worktree.
  const { list, chosen } = useWorktrees(session.id, `${online} ${session.state === 'idle'}`);
  // Another worktree is other files: nothing of the one shown before applies.
  return <Tree key={chosen} {...props} worktree={chosen} trees={<WorktreePicker sessionId={session.id} list={list} chosen={chosen} />} />;
}

/** The files of one working copy: `worktree` is its folder, or empty for the session's own. */
function Tree({ session, online, target, worktree, trees }: Props & { worktree: string; trees: React.ReactNode }) {
  const memory = memoryOf(session.id, worktree);
  const base = `/api/sessions/${session.id}/files`;
  /** The address of a file, or of what else there is to ask about one (`/text`, `/raw`). */
  const url = useCallback((path: string, what = '') => `${base}${what}?path=${encodeURIComponent(path)}${worktreeQuery(worktree, '&')}`, [base, worktree]);
  const [listings, setListings] = useState<Record<string, FsListing | { error: string } | undefined>>({});
  const [expanded, setExpanded] = useState(memory.expanded);
  const [folder, setFolder] = useState(memory.folder);
  const [doc, setDocState] = useState<Doc | null>(memory.doc);
  const [conflict, setConflict] = useState(false);
  const [saving, setSaving] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [dropping, setDropping] = useState(false);
  const [creating, setCreating] = useState(false);
  const [preview, setPreview] = useState(false);
  /** The lines a review comment is being written on. */
  const [commenting, setCommenting] = useState<{ line: number; endLine: number } | null>(null);
  const [reveal, setReveal] = useState<{ line: number; nonce: number } | undefined>();
  const comments = commentsIn(useReview(session.id), worktree);
  const { wrapLines } = usePrefs();
  const picker = useRef<HTMLInputElement>(null);
  const docRef = useRef(doc);
  docRef.current = doc;

  const setDoc = useCallback(
    (next: Doc | null) => {
      memory.doc = next;
      setDocState(next);
    },
    [memory],
  );

  const loadDir = useCallback(
    async (path: string) => {
      try {
        const listing = await api.get<FsListing>(url(path));
        setListings((current) => ({ ...current, [path]: listing }));
      } catch (error) {
        setListings((current) => ({ ...current, [path]: { error: errorMessage(error) } }));
      }
    },
    [url],
  );

  const refresh = useCallback(() => {
    void loadDir('');
    for (const path of memory.expanded) void loadDir(path);
  }, [loadDir, memory]);

  const dirty = doc?.kind === 'text' && doc.text !== doc.saved;

  const open = useCallback(
    async (path: string, entry?: FsEntry) => {
      setConflict(false);
      setPreview(false);
      setCommenting(null);
      const type = pictureType(path);
      if (type) {
        // The picture fetches itself; it is another one when the file changed.
        if (entry && entry.size > MAX_IMAGE) return setDoc({ kind: 'closed', path, reason: `This picture is too large to show here (${formatBytes(entry.size)}).` });
        return setDoc({ kind: 'image', path, type, mtime: entry?.mtime ?? Date.now() });
      }
      setDoc({ kind: 'loading', path });
      try {
        const file = await api.get<{ text: string; mtime: number }>(url(path, '/text'));
        if (docRef.current?.path === path) setDoc({ kind: 'text', path, text: file.text, saved: file.text, mtime: file.mtime });
      } catch (error) {
        if (docRef.current?.path !== path) return;
        const status = error instanceof ApiError ? error.status : 0;
        const reason = status === 413 ? 'This file is too large to open here.' : status === 415 ? 'This is a binary file.' : errorMessage(error);
        setDoc({ kind: 'closed', path, reason });
      }
    },
    [url, setDoc],
  );

  const select = (path: string, entry: FsEntry) => {
    if (dirty && !confirm(`Discard the unsaved changes to ${doc.path}?`)) return;
    void open(path, entry);
  };

  // First visit, another session, or the agent finished a turn: look again.
  const idle = session.state === 'idle';
  useEffect(() => {
    if (!online) return;
    refresh();
    const current = docRef.current;
    if (current?.kind === 'text' && current.text === current.saved) void open(current.path);
    if (current?.kind === 'image') void open(current.path);
  }, [session.id, idle, online, refresh, open]);

  // A link to a file (and line) — from a review, or from what the agent wrote.
  const targetPath = target?.path ?? '';
  const targetLine = target?.line ?? 0;
  useEffect(() => {
    if (!targetPath || !online) return;
    const show = () => {
      if (targetLine > 0) setReveal({ line: targetLine, nonce: Date.now() });
    };
    const current = docRef.current;
    if (current?.path === targetPath && current.kind === 'text') {
      show();
      return;
    }
    // Unsaved work in another file is not thrown away for a link.
    if (current?.kind === 'text' && current.text !== current.saved && !confirm(`Discard the unsaved changes to ${current.path}?`)) return;
    void open(targetPath).then(show);
    // Show where the file is in the tree.
    const next = new Set(memory.expanded);
    for (let dir = parentOf(targetPath); dir; dir = parentOf(dir)) {
      if (!next.has(dir)) void loadDir(dir);
      next.add(dir);
    }
    memory.expanded = next;
    setExpanded(next);
  }, [targetPath, targetLine, online, open, loadDir, memory]);

  const toggle = (path: string) => {
    const next = new Set(expanded);
    if (next.has(path)) next.delete(path);
    else {
      next.add(path);
      void loadDir(path);
    }
    memory.expanded = next;
    memory.folder = path;
    setExpanded(next);
    setFolder(path);
  };

  const save = async (overwrite = false) => {
    const current = docRef.current;
    if (current?.kind !== 'text' || saving) return;
    setSaving(true);
    try {
      const written = await api.put<{ mtime: number }>(url(current.path, '/text'), { text: current.text, mtime: overwrite ? undefined : current.mtime });
      setConflict(false);
      // Keep whatever was typed while the save was under way.
      const latest = docRef.current;
      if (latest?.kind === 'text' && latest.path === current.path) setDoc({ ...latest, saved: current.text, mtime: written.mtime });
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) setConflict(true);
      else notify('error', errorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const upload = async (files: FileList | File[]) => {
    setUploading(true);
    let done = 0;
    for (const file of Array.from(files)) {
      const uploaded = await attempt(() => api.upload(url(join(folder, file.name), '/raw'), file));
      if (uploaded) done++;
    }
    setUploading(false);
    if (done > 0) notify('info', `Uploaded ${done} file${done === 1 ? '' : 's'} to ${folder || 'the top folder'}.`);
    void loadDir(folder);
  };

  const create = async (path: string) => {
    const created = await attempt(() => api.put(url(path, '/text'), { text: '' }));
    if (!created) return;
    setCreating(false);
    // Show the new file where it landed.
    const next = new Set(expanded);
    for (let dir = parentOf(path); dir; dir = parentOf(dir)) next.add(dir);
    memory.expanded = next;
    setExpanded(next);
    for (const dir of ['', ...next]) void loadDir(dir);
    void open(path);
  };

  const remove = async () => {
    if (!doc || !confirm(`Delete ${doc.path}? This cannot be undone.`)) return;
    const removed = await attempt(() => api.delete(url(doc.path)));
    if (!removed) return;
    void loadDir(parentOf(doc.path));
    setDoc(null);
  };

  const rows = (path: string, depth: number): React.ReactNode => {
    const listing = listings[path];
    if (!listing) return <div className="tree-note" style={{ paddingLeft: 14 + depth * 14 }}><Spinner /></div>;
    if ('error' in listing) return <div className="tree-note" style={{ paddingLeft: 14 + depth * 14 }}>{listing.error}</div>;
    return (
      <>
        {listing.entries.map((entry) => {
          const full = join(path, entry.name);
          const isOpen = expanded.has(full);
          return (
            <div key={full}>
              <button
                type="button"
                className={`tree-row ${doc?.path === full ? 'active' : ''}`}
                style={{ paddingLeft: 8 + depth * 14 }}
                title={entry.dir ? full : `${full} · ${formatBytes(entry.size)}`}
                aria-expanded={entry.dir ? isOpen : undefined}
                onClick={() => (entry.dir ? toggle(full) : select(full, entry))}
              >
                <span className={`tree-caret ${isOpen ? 'open' : ''}`}>{entry.dir && <Icon name="chevron" size={14} />}</span>
                <Icon name={entry.dir ? 'folder' : pictureType(entry.name) ? 'image' : 'file'} size={16} />
                <span className="tree-name">{entry.name}</span>
              </button>
              {entry.dir && isOpen && rows(full, depth + 1)}
            </div>
          );
        })}
        {listing.entries.length === 0 && <div className="tree-note" style={{ paddingLeft: 30 + depth * 14 }}>Empty</div>}
        {listing.truncated && <div className="tree-note" style={{ paddingLeft: 30 + depth * 14 }}>More files are not shown</div>}
      </>
    );
  };

  const rawUrl = doc ? url(doc.path, '/raw') : '';
  const markdown = doc?.kind === 'text' && languageOf(doc.path) === 'md';

  // Review comments on the open file.
  const here = doc ? comments.filter((c) => c.path === doc.path && c.side === 'new') : [];
  const marks = new Set(here.flatMap((c) => Array.from({ length: (c.endLine ?? c.line) - c.line + 1 }, (_, i) => c.line + i)));
  let widget: { line: number; node: React.ReactNode } | undefined;
  if (doc?.kind === 'text' && commenting) {
    const existing = here.find((c) => c.line === commenting.line && (c.endLine ?? c.line) === commenting.endLine) ?? here.find((c) => commenting.line === commenting.endLine && c.line <= commenting.line && (c.endLine ?? c.line) >= commenting.line);
    const { line, endLine } = existing ? { line: existing.line, endLine: existing.endLine ?? existing.line } : commenting;
    const label = `${doc.path}:${line}${endLine > line ? `-${endLine}` : ''}`;
    widget = {
      line: endLine,
      node: (
        <CommentBox
          key={existing?.id ?? label}
          label={label}
          initial={existing?.text}
          onSave={(text) => {
            const quote = doc.text.split('\n').slice(line - 1, endLine).join('\n');
            saveComment(session.id, { id: existing?.id, worktree: worktree || undefined, path: doc.path, line, endLine: endLine > line ? endLine : undefined, side: 'new', quote, text });
            setCommenting(null);
          }}
          onCancel={() => setCommenting(null)}
          onRemove={
            existing
              ? () => {
                  removeComment(session.id, existing.id);
                  setCommenting(null);
                }
              : undefined
          }
        />
      ),
    };
  }
  return (
    <div className="files">
      <div className="tree">
        <div className="tree-head">
          <b title={worktree || session.spec.cwd}>{folder ? `${folder}/` : 'Files'}</b>
          <ReviewButton session={session} compact />
          <IconButton icon="plus" label={`New file in ${folder || 'the top folder'}`} onClick={() => setCreating(true)} disabled={!online} />
          <IconButton icon="upload" label={`Upload to ${folder || 'the top folder'}`} busy={uploading} onClick={() => picker.current?.click()} disabled={!online} />
          <IconButton icon="refresh" label="Refresh" onClick={refresh} disabled={!online} />
          <input
            ref={picker}
            type="file"
            multiple
            hidden
            aria-label="Upload files"
            onChange={(event) => {
              if (event.target.files?.length) void upload(event.target.files);
              event.target.value = '';
            }}
          />
        </div>
        {trees}
        <div
          className={`tree-scroll ${dropping ? 'dropping' : ''}`}
          onDragOver={(event) => {
            event.preventDefault();
            setDropping(true);
          }}
          onDragLeave={() => setDropping(false)}
          onDrop={(event) => {
            event.preventDefault();
            setDropping(false);
            if (event.dataTransfer.files.length) void upload(event.dataTransfer.files);
          }}
        >
          {online ? rows('', 0) : <div className="tree-note">The worker is offline.</div>}
        </div>
      </div>

      <div className="viewer">
        {!doc ? (
          <Empty icon="code" title="Pick a file">
            Text files open in the editor, pictures are shown. Drop files on the list to upload them. Click a line number to comment on that line for a review.
          </Empty>
        ) : (
          <>
            <div className="viewer-bar">
              <div className="viewer-path">
                <code title={doc.path}>{doc.path}</code>
                {dirty && <span className="viewer-dirty" title="Unsaved changes" />}
              </div>
              {markdown && <IconButton icon="eye" label={preview ? 'Edit' : 'Preview'} active={preview} onClick={() => setPreview(!preview)} />}
              {doc.kind === 'text' && !preview && <IconButton icon="wrap" label="Wrap long lines" active={wrapLines} onClick={() => setPrefs({ wrapLines: !wrapLines })} />}
              {doc.kind === 'text' && (
                <Button variant={dirty ? 'filled' : 'text'} icon="save" busy={saving} disabled={!dirty || !online} onClick={() => void save()} title="Save (Ctrl+S)">
                  Save
                </Button>
              )}
              <a className="icon-btn" href={rawUrl} download={doc.path.split('/').pop()} title="Download" aria-label="Download">
                <Icon name="download" size={20} />
              </a>
              <IconButton icon="trash" label="Delete this file" danger onClick={remove} disabled={!online} />
            </div>
            <div className="viewer-body">
              {conflict && (
                <Banner kind="warn">
                  This file changed on disk since you opened it (the agent may be editing it).{' '}
                  <button type="button" className="link" onClick={() => void open(doc.path)}>
                    Load the new version
                  </button>{' '}
                  or{' '}
                  <button type="button" className="link" onClick={() => void save(true)}>
                    overwrite it with yours
                  </button>
                  .
                </Banner>
              )}
              {doc.kind === 'loading' && (
                <Empty icon="file" title="Opening…">
                  <Spinner />
                </Empty>
              )}
              {doc.kind === 'closed' && (
                <Empty icon="file" title={doc.reason}>
                  <a className="btn btn-tonal" href={rawUrl} download={doc.path.split('/').pop()}>
                    <Icon name="download" size={18} />
                    <span>Download</span>
                  </a>
                </Empty>
              )}
              {doc.kind === 'image' && (
                <div className="viewer-image">
                  <Picture key={doc.mtime} src={rawUrl} type={doc.type} alt={doc.path} className="picture-fit" info />
                </div>
              )}
              {doc.kind === 'text' &&
                (preview ? (
                  <div className="viewer-scroll">
                    {/* The pictures and files a document names are those next to it. */}
                    <FileLinks.Provider value={session.id}>
                      <FileWorktree.Provider value={worktree}>
                        <FileFolder.Provider value={parentOf(doc.path)}>
                          <Markdown text={doc.text} />
                        </FileFolder.Provider>
                      </FileWorktree.Provider>
                    </FileLinks.Provider>
                  </div>
                ) : (
                  <Editor
                    value={doc.text}
                    language={languageOf(doc.path)}
                    onChange={(text) => setDoc({ ...doc, text })}
                    onSave={() => void save()}
                    readOnly={!online}
                    wrap={wrapLines}
                    marks={marks}
                    onComment={(line, endLine) => setCommenting({ line, endLine })}
                    widget={widget}
                    reveal={reveal}
                  />
                ))}
            </div>
          </>
        )}
      </div>
      {creating && <NewFile folder={folder} onCreate={create} onClose={() => setCreating(false)} />}
    </div>
  );
}
