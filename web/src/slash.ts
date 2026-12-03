// What is typed after a slash, or after an exclamation mark: the parts of
// the message box that are not a message. Nothing here touches the page, so
// it is tested on its own (e2e/tests/logic.spec.ts).

/** One line of the command menu. */
export interface MenuEntry {
  name: string;
  description: string;
  hint?: string;
  /** Whose it is: the app's, a prompt the owner saved, or the agent's. */
  source: 'app' | 'prompt' | 'agent';
  /** Usable while the agent is in the middle of a turn. */
  whileBusy: boolean;
}

/**
 * Split `/name the rest` into its parts. Only text that starts with a slash
 * and a command-like word counts, so a path such as `/etc/hosts is wrong`
 * stays a message unless `etc` happens to be a command.
 */
export function parseCommand(text: string): { name: string; input: string } | null {
  const found = /^\/([A-Za-z][\w-]*)(?:\s+([\s\S]*))?$/.exec(text.trim());
  return found ? { name: found[1]!.toLowerCase(), input: found[2] ?? '' } : null;
}

/** The entries matching what has been typed so far (`/mo` → model, …). */
export function matching(entries: MenuEntry[], typed: string): MenuEntry[] {
  const prefix = typed.slice(1).toLowerCase();
  const starts = entries.filter((e) => e.name.startsWith(prefix));
  const contains = entries.filter((e) => !e.name.startsWith(prefix) && e.name.includes(prefix));
  return [...starts, ...contains];
}

/**
 * The command in `!command`: what a line that starts with an exclamation
 * mark runs in the session's folder. `null` for anything else — also for a
 * lone `!`, and for `!!` and `!=`, which start sentences more often than
 * commands.
 */
export function parseShell(text: string): string | null {
  const found = /^!(?![!=])\s*(\S[\s\S]*)$/.exec(text.trimStart());
  return found ? found[1]!.trimEnd() : null;
}
