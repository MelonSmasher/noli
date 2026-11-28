import type { CommandOption } from "@melonsmasher/noli-contracts";

export const NOLI_COMMANDS = [
  { name: "settle", description: "Settle this thread: move it to Settled", source: "Noli" },
  { name: "unsettle", description: "Unsettle this thread: move it back to active", source: "Noli" },
  { name: "archive", description: "Archive this thread: remove it from the inbox", source: "Noli" },
] satisfies CommandOption[];

const THREAD_COMMANDS = {
  settle: "threads.settle",
  unsettle: "threads.unsettle",
  archive: "threads.archive",
} as const;

/** Reserve only complete command names; unknown slash commands belong to OMP. */
export function noliCommand(text: string) {
  const match = /^\/(\S+)([\s\S]*)$/.exec(text.trim());
  if (!match || !Object.hasOwn(THREAD_COMMANDS, match[1]!)) return null;
  const name = match[1] as keyof typeof THREAD_COMMANDS;
  return { name, command: THREAD_COMMANDS[name], hasArguments: match[2]!.trim().length > 0 };
}

/**
 * Noli owns its command names even when an extension uses the same name.
 * `local` adds host-owned Noli commands (desktop: open-in-editor), ranked and reserved like the built-ins.
 */
export function slashCommands(native: CommandOption[] | null | undefined, local: readonly CommandOption[] = []): CommandOption[] {
  const owned: CommandOption[] = [...NOLI_COMMANDS, ...local];
  const reserved = new Set(owned.map(command => command.name));
  return [...owned, ...(native ?? []).filter(command => !reserved.has(command.name))];
}
