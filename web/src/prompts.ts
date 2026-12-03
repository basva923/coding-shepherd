// Using a routine by hand: a slash and its name puts its prompt in a message
// box. This is what such a prompt becomes when it is used; where routines
// are kept is `store.ts`, and nothing here touches the page (see
// e2e/tests/logic.spec.ts).

import { parseCommand } from './slash';

/** A prompt as the message box has it: under the word typed after a slash. */
export interface KeptPrompt {
  name: string;
  text: string;
}

/** Where what is typed after the name goes, as in the agents' own command files. */
export const ARGUMENTS = '$ARGUMENTS';

/** Whether a prompt has a place for what is typed after its name. */
export const takesInput = (prompt: Pick<KeptPrompt, 'text'>) => prompt.text.includes(ARGUMENTS);

/**
 * The prompts a message box offers: every routine whose name can be typed
 * after a slash, under that word (the server says which: `slash`).
 */
export function kept(routines: { slash?: string; prompt: string }[]): KeptPrompt[] {
  return routines
    .filter((routine) => routine.slash)
    .map((routine) => ({ name: routine.slash!, text: routine.prompt }))
    .sort((a, b) => a.name.localeCompare(b.name));
}

/**
 * The message a prompt makes with what was typed after its name: put where
 * the prompt says (`$ARGUMENTS`), or else after it.
 */
export function fillPrompt(prompt: Pick<KeptPrompt, 'text'>, input = ''): string {
  const typed = input.trim();
  if (takesInput(prompt)) return prompt.text.split(ARGUMENTS).join(typed).trim();
  return typed ? `${prompt.text}\n\n${typed}` : prompt.text;
}

/** `/name and more` as the message it stands for, when `name` is a kept prompt. */
export function expandPrompt(text: string, prompts: KeptPrompt[]): string | null {
  const command = parseCommand(text);
  const prompt = command && prompts.find((p) => p.name === command.name);
  return prompt ? fillPrompt(prompt, command.input) : null;
}

/** A prompt in a line: its first words. */
export function summary(text: string, max = 90): string {
  const line =
    text
      .split('\n')
      .map((l) => l.trim())
      .find(Boolean) ?? '';
  return line.length > max ? `${line.slice(0, max - 1).trimEnd()}…` : line;
}
