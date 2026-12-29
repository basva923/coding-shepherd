// The file browser and editor for a session's working copy, or for another
// worktree of its repository (see ../worktrees).
//
// Left: the directory tree, loaded one directory at a time. Right: the
// selected file — text in the editor (with a rendered preview for
// Markdown), images as pictures. Big and binary files are not opened, only
// offered for download. What is typed is saved by itself (see ../openfile).
// Files and folders are made, renamed, moved, copied, uploaded and deleted
// from the menu of a row (a right click), with a key, or by dragging.

import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../api';
import { languageOf } from '../highlight';
import { copyText, setPrefs, usePrefs, type FileTarget } from '../lib';
import { FileFolder, FileLinks, FileWorktree, Markdown } from '../markdown';
import { openFileOf, useOpenFile } from '../openfile';
import { copyName, join, movedPath, nameOf, parentOf, tidyPath, within } from '../paths';
import { commentsIn, moveComments, removeComment, saveComment, useReview } from '../review';
import { attempt, notify } from '../store';
import type { FsEntry, FsListing, Session } from '../types';
import { Banner, Button, Dialog, Empty, Field, Icon, IconButton, Menu, Spinner, type MenuItem } from '../ui';
import { useWorktrees } from '../worktrees';
import { Editor, type EditorTools } from './Editor';
import { FileTree, type Listings, type Target, type TreeActions } from './FileTree';
import { Picture } from './Picture';
import { CommentBox, ReviewButton } from './Review';
import { WorktreePicker } from './Worktrees';

/** What the browser remembers per session and worktree while the app is open. */
interface Memory {
  expanded: Set<string>;
  /** Where uploads and new files go: the folder last clicked, or that of the file. */
  folder: string;
}
const memories = new Map<string, Memory>();
function memoryOf(sessionId: string, worktree: string): Memory {
  const key = `${sessionId}\n${worktree}`;
  let memory = memories.get(key);
  if (!memory) {
    memory = { expanded: new Set(), folder: '' };
    memories.set(key, memory);
  }
  return memory;
}

/** Asks for a name or a path. `onDone` answers whether the dialog may go. */
function NameDialog({ title, label, hint, action, initial = '', onDone, onClose }: { title: string; label: string; hint: string; action: string; initial?: string; onDone: (path: string) => Promise<boolean>; onClose: () => void }) {
  const [name, setName] = useState(initial);
  const [busy, setBusy] = useState(false);
  const box = useRef<HTMLInputElement>(null);
  // Only the name is selected, without the folders before it and the ending after it.
  useEffect(() => {
    const from = initial.lastIndexOf('/') + 1;
    const dot = initial.lastIndexOf('.');
    box.current?.setSelectionRange(from, dot > from ? dot : initial.length);
  }, [initial]);
  const path = tidyPath(name);
  return (
    <Dialog title={title} onClose={onClose}>
      <form
        className="form"
        onSubmit={async (event) => {
          event.preventDefault();
          setBusy(true);
          if (await onDone(path)) onClose();
          else setBusy(false);
        }}
      >
        <Field label={label} hint={hint}>
          <input ref={box} value={name} onChange={(event) => setName(event.target.value)} spellCheck={false} autoComplete="off" autoCapitalize="off" />
        </Field>
        <div className="dialog-actions">
          <Button variant="text" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" type="submit" busy={busy} disabled={!path || (action === 'Rename' && path === initial)}>
            {action}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

/** What a name is being asked for. */
type Asking = { what: 'file' | 'folder'; folder: string } | { what: 'move'; path: string; initial: string } | { what: 'copy'; path: string; initial: string };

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
  return <Tree key={`${session.id}\n${chosen}`} {...props} worktree={chosen} trees={<WorktreePicker sessionId={session.id} list={list} chosen={chosen} />} />;
}

/** The files of one working copy: `worktree` is its folder, or empty for the session's own. */
function Tree({ session, online, target, worktree, trees }: Props & { worktree: string; trees: React.ReactNode }) {
  const memory = memoryOf(session.id, worktree);
  const file = openFileOf(session.id, worktree);
  const { doc, preview, conflict, problem } = useOpenFile(file);
  const { url } = file;
  const [listings, setListings] = useState<Listings>({});
  const [expanded, setExpanded] = useState(memory.expanded);
  const [folder, setFolder] = useState(memory.folder);
  const [uploading, setUploading] = useState(false);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [menu, setMenu] = useState<(Target & { x: number; y: number }) | null>(null);
  const tools = useRef<EditorTools>(null);
  /** The lines a review comment is being written on. */
  const [commenting, setCommenting] = useState<{ line: number; endLine: number } | null>(null);
  const [reveal, setReveal] = useState<{ line: number; nonce: number } | undefined>();
  const comments = commentsIn(useReview(session.id), worktree);
  const { wrapLines } = usePrefs();
  const picker = useRef<HTMLInputElement>(null);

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

  const dirty = file.dirty;

  const open = useCallback(
    (path: string, entry?: FsEntry) => {
      setCommenting(null);
      return file.open(path, entry);
    },
    [file],
  );

  /** Before another file is shown: this one is saved, or what cannot be saved may go. */
  const leave = useCallback(async () => (await file.settle()) || confirm(`Discard the unsaved changes to ${file.now().doc?.path}?`), [file]);

  const into = (path: string) => {
    memory.folder = path;
    setFolder(path);
  };
  const entryOf = (path: string) => {
    const listing = listings[parentOf(path)];
    return listing && 'entries' in listing ? listing.entries.find((entry) => entry.name === nameOf(path)) : undefined;
  };

  const select = async (path: string) => {
    if (!(await leave())) return;
    into(parentOf(path));
    void open(path, entryOf(path));
  };

  // Leaving the view does not wait for the pause in the typing.
  useEffect(() => () => void file.settle(), [file]);

  // What could not be saved while the worker was away is saved when it is back.
  useEffect(() => {
    if (online) file.saveSoon();
  }, [online, file]);

  // First visit, another session, or the agent finished a turn: look again.
  const idle = session.state === 'idle';
  useEffect(() => {
    if (!online) return;
    refresh();
    void file.refresh();
  }, [idle, online, refresh, file]);

  // A link to a file (and line) — from a review, or from what the agent wrote.
  const targetPath = target?.path ?? '';
  const targetLine = target?.line ?? 0;
  /** The link that was followed: once, not again whenever the worker comes back. */
  const followed = useRef('');
  useEffect(() => {
    const link = `${targetPath}\n${targetLine}`;
    if (!targetPath) followed.current = '';
    if (!targetPath || !online || followed.current === link) return;
    const show = () => {
      followed.current = link;
      if (targetLine === 0) return;
      // A line is one of the source, not of what is rendered from it.
      file.setPreview(false);
      setReveal({ line: targetLine, nonce: Date.now() });
    };
    const current = file.now().doc;
    if (current?.path === targetPath && current.kind === 'text') {
      show();
      return;
    }
    let stale = false;
    void leave().then(async (left) => {
      if (!left || stale) return;
      await open(targetPath);
      show();
    });
    // Show where the file is in the tree.
    const next = new Set(memory.expanded);
    for (let dir = parentOf(targetPath); dir; dir = parentOf(dir)) {
      if (!next.has(dir)) void loadDir(dir);
      next.add(dir);
    }
    memory.expanded = next;
    setExpanded(next);
    return () => {
      stale = true;
    };
  }, [targetPath, targetLine, online, open, leave, file, loadDir, memory]);

  const toggle = (path: string) => {
    const next = new Set(expanded);
    if (next.has(path)) next.delete(path);
    else {
      next.add(path);
      void loadDir(path);
    }
    memory.expanded = next;
    setExpanded(next);
    into(path);
  };

  /** Open the folders on the way to `path`, and list what is in them anew. */
  const showWay = (path: string) => {
    const next = new Set(memory.expanded);
    for (let dir = parentOf(path); dir; dir = parentOf(dir)) next.add(dir);
    memory.expanded = next;
    setExpanded(next);
    void loadDir('');
    for (let dir = parentOf(path); dir; dir = parentOf(dir)) void loadDir(dir);
  };

  const upload = async (files: FileList | File[], folder: string) => {
    const list = Array.from(files);
    // The folder may never have been opened here, or have changed since.
    const now = await api.get<FsListing>(url(folder)).catch(() => null);
    const names = new Set(now?.entries.map((entry) => entry.name));
    const there = list.filter((one) => names.has(one.name));
    if (there.length && !confirm(`${there.length === 1 ? `${there[0]!.name} is` : `${there.length} of these files are`} already in ${folder || 'the top folder'}. Replace ${there.length === 1 ? 'it' : 'them'}?`)) return;
    setUploading(true);
    let done = 0;
    for (const one of list) {
      const uploaded = await attempt(() => api.upload(url(join(folder, one.name), '/raw'), one));
      if (uploaded) done++;
    }
    setUploading(false);
    if (done > 0) notify('info', `Uploaded ${done} file${done === 1 ? '' : 's'} to ${folder || 'the top folder'}.`);
    if (folder) showWay(join(folder, ''));
    else void loadDir('');
    // One of them may be the file that is open.
    void file.refresh();
  };

  /** Give a file or folder another path, and what the page knows of it as well. */
  const move = async (from: string, to: string, undo = true): Promise<boolean> => {
    if (from === to) return true;
    if (!(await attempt(async () => (await file.move(from, to), true)))) return false;
    moveComments(session.id, worktree, from, to);
    memory.expanded = new Set([...memory.expanded].map((dir) => movedPath(dir, from, to)));
    into(movedPath(memory.folder, from, to));
    void loadDir(parentOf(from));
    showWay(to);
    for (const dir of memory.expanded) if (within(dir, to)) void loadDir(dir);
    if (undo) notify('info', `${from} is now ${to}.`, { label: 'Undo', run: () => void move(to, from, false) });
    return true;
  };

  const answered = async (path: string): Promise<boolean> => {
    if (!asking) return true;
    if (asking.what === 'move') return move(asking.path, path);
    if (asking.what === 'copy') {
      if (!(await attempt(() => api.post(url(asking.path, '/copy'), { to: path })))) return false;
      showWay(path);
      if (await leave()) void open(path);
      return true;
    }
    const full = join(asking.folder, path);
    if (asking.what === 'folder') {
      if (!(await attempt(() => api.post(url(full, '/folder'))))) return false;
      showWay(join(full, ''));
      into(full);
      return true;
    }
    if (!(await leave())) return false;
    if (!(await attempt(() => api.put(url(full, '/text'), { text: '', create: true })))) return false;
    // Show the new file where it landed.
    showWay(full);
    into(parentOf(full));
    void open(full);
    return true;
  };

  const remove = async ({ path, dir }: Target) => {
    if (!path || !confirm(dir ? `Delete the folder ${path} and everything in it? This cannot be undone.` : `Delete ${path}? This cannot be undone.`)) return;
    if (!(await attempt(async () => (await file.remove(path, dir), true)))) return;
    memory.expanded = new Set([...memory.expanded].filter((one) => !within(one, path)));
    setExpanded(memory.expanded);
    if (within(memory.folder, path)) into(parentOf(path));
    void loadDir(parentOf(path));
  };

  // The tree is not drawn again because these are: it asks for the latest.
  const actions = useRef<TreeActions>(null!);
  actions.current = {
    open: ({ path }) => void select(path),
    toggle,
    menu: (target, x, y) => online && setMenu({ ...target, x, y }),
    rename: ({ path }) => online && setAsking({ what: 'move', path, initial: path }),
    remove: (target) => online && void remove(target),
    move: (path, folder) => void (online && !within(folder, path) && move(path, join(folder, nameOf(path)))),
    upload: (files, folder) => void (online && upload(files, folder)),
  };

  /** What the menu offers for a file, a folder, or (an empty path) the top folder. */
  const itemsFor = ({ path, dir }: Target): MenuItem[] => {
    const folder = dir ? path : parentOf(path);
    const items: MenuItem[] = [];
    if (!dir) items.push({ label: 'Open', icon: 'file', run: () => void select(path) });
    items.push(
      { label: 'New file…', icon: 'plus', apart: !dir, run: () => setAsking({ what: 'file', folder }) },
      { label: 'New folder…', icon: 'folder-plus', run: () => setAsking({ what: 'folder', folder }) },
    );
    if (dir) {
      items.push({
        label: 'Upload here…',
        icon: 'upload',
        run: () => {
          into(path);
          picker.current?.click();
        },
      });
    }
    if (!path) return [...items, { label: 'Refresh', icon: 'refresh', apart: true, run: refresh }];
    items.push({ label: 'Rename or move…', icon: 'edit', keys: 'F2', apart: true, run: () => setAsking({ what: 'move', path, initial: path }) });
    if (!dir) items.push({ label: 'Duplicate…', icon: 'copy', run: () => setAsking({ what: 'copy', path, initial: copyName(path, (name) => !!entryOf(join(parentOf(path), name))) }) });
    items.push({ label: 'Copy path', icon: 'link', run: () => void copyText(path).then((copied) => notify(copied ? 'info' : 'warn', copied ? `Copied ${path}` : 'The browser did not allow copying.')) });
    if (!dir) items.push({ label: 'Download', icon: 'download', href: url(path, '/raw') });
    items.push({ label: 'Delete', icon: 'trash', keys: 'Del', danger: true, apart: true, run: () => void remove({ path, dir }) });
    return items;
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
          <IconButton icon="plus" label={`New file in ${folder || 'the top folder'}`} onClick={() => setAsking({ what: 'file', folder })} disabled={!online} />
          <IconButton icon="folder-plus" label={`New folder in ${folder || 'the top folder'}`} onClick={() => setAsking({ what: 'folder', folder })} disabled={!online} />
          <IconButton icon="upload" label={`Upload to ${folder || 'the top folder'}`} busy={uploading} onClick={() => picker.current?.click()} disabled={!online} />
          <IconButton icon="refresh" label="Refresh" onClick={refresh} disabled={!online} />
          <input
            ref={picker}
            type="file"
            multiple
            hidden
            aria-label="Upload files"
            onChange={(event) => {
              if (event.target.files?.length) void upload(event.target.files, folder);
              event.target.value = '';
            }}
          />
        </div>
        {trees}
        {online ? <FileTree listings={listings} expanded={expanded} active={doc?.path ?? ''} pointed={menu ? menu.path : null} actions={actions} /> : <div className="tree-note">The worker is offline.</div>}
      </div>

      <div className="viewer">
        {!doc ? (
          <Empty icon="code" title="Pick a file">
            Text files open in the editor, pictures are shown. Drop files on the list to upload them. Click a line number to comment on that line for a review.
          </Empty>
        ) : (
          <>
            <div className="viewer-bar">
              <div
                className="viewer-path"
                onContextMenu={(event) => {
                  event.preventDefault();
                  actions.current.menu({ path: doc.path, dir: false }, event.clientX, event.clientY);
                }}
              >
                <code title={doc.path}>{doc.path}</code>
                {dirty && <span className="viewer-dirty" title="Unsaved changes" />}
              </div>
              {markdown && <IconButton icon="eye" label={preview ? 'Edit' : 'Preview'} active={preview} onClick={() => file.setPreview(!preview)} />}
              {doc.kind === 'text' && !preview && <IconButton icon="search" label="Find (Ctrl+F)" onClick={() => tools.current?.find()} />}
              {doc.kind === 'text' && !preview && <IconButton icon="wrap" label="Wrap long lines" active={wrapLines} onClick={() => setPrefs({ wrapLines: !wrapLines })} />}
              {doc.kind === 'text' && (
                <Button variant="text" icon="save" disabled={!dirty || !online} onClick={() => void file.save()} title="Save now (Ctrl+S); it is also done by itself">
                  Save
                </Button>
              )}
              <a className="icon-btn" href={rawUrl} download={doc.path.split('/').pop()} title="Download" aria-label="Download">
                <Icon name="download" size={20} />
              </a>
              <IconButton icon="trash" label="Delete this file" danger onClick={() => void remove({ path: doc.path, dir: false })} disabled={!online} />
            </div>
            <div className="viewer-body">
              {conflict && (
                <Banner kind="warn">
                  This file changed on disk since you opened it (the agent may be editing it).{' '}
                  <button type="button" className="link" onClick={() => void open(doc.path)}>
                    Load the new version
                  </button>{' '}
                  or{' '}
                  <button type="button" className="link" onClick={() => void file.save(true)}>
                    overwrite it with yours
                  </button>
                  .
                </Banner>
              )}
              {problem && (
                <Banner kind="warn">
                  Your changes are not saved: {problem}{' '}
                  {online && (
                    <button type="button" className="link" onClick={() => void file.save()}>
                      Try again
                    </button>
                  )}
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
                    onChange={(text) => file.edit(text)}
                    onSave={() => void file.save()}
                    readOnly={!online}
                    wrap={wrapLines}
                    marks={marks}
                    onComment={(line, endLine) => setCommenting({ line, endLine })}
                    widget={widget}
                    reveal={reveal}
                    tools={tools}
                  />
                ))}
            </div>
          </>
        )}
      </div>
      {menu && <Menu key={`${menu.path}\n${menu.x}\n${menu.y}`} label={menu.path || 'Files'} x={menu.x} y={menu.y} items={itemsFor(menu)} onClose={() => setMenu(null)} />}
      {asking && (
        <NameDialog
          {...{
            file: { title: 'New file', action: 'Create', hint: 'A path such as docs/notes.md creates the folders too.' },
            folder: { title: 'New folder', action: 'Create', hint: 'A path such as docs/images creates the folders on the way too.' },
            move: { title: 'Rename or move', action: 'Rename', hint: 'The path from the top folder: another folder in it moves it there.' },
            copy: { title: 'Duplicate', action: 'Duplicate', hint: 'The path of the copy, from the top folder.' },
          }[asking.what]}
          label={'folder' in asking ? (asking.folder ? `Name, in ${asking.folder}/` : 'Name') : 'Path'}
          initial={'initial' in asking ? asking.initial : ''}
          onDone={answered}
          onClose={() => setAsking(null)}
        />
      )}
    </div>
  );
}
