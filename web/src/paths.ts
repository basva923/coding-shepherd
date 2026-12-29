// Paths in a working copy: relative to its top, which is the empty path.

export const parentOf = (path: string) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
export const nameOf = (path: string) => path.slice(path.lastIndexOf('/') + 1);
export const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);

/** Whether `path` is `dir` or somewhere in it. */
export const within = (path: string, dir: string) => path === dir || path.startsWith(`${dir}/`);

/** Where `path` is after `from` became `to`. */
export const movedPath = (path: string, from: string, to: string) => (within(path, from) ? to + path.slice(from.length) : path);

/** A path as it was typed, without what does not change where it leads. */
export const tidyPath = (typed: string) => typed.trim().split('/').filter((part) => part && part !== '.').join('/');

/** A name next to `path` that is not in `taken`: `notes copy.md`, `notes copy 2.md`. */
export function copyName(path: string, taken: (name: string) => boolean): string {
  const name = nameOf(path);
  const dot = name.lastIndexOf('.');
  const [stem, ending] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ''];
  for (let n = 1; ; n++) {
    const next = `${stem} copy${n > 1 ? ` ${n}` : ''}${ending}`;
    if (!taken(next)) return join(parentOf(path), next);
  }
}
