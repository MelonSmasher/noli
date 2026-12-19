/**
 * Codex's sandbox blocks the thread's Docker socket, so Codex asks to run a Docker command
 * outside it. Noli words that approval for Docker only for one literal command that can reach no
 * engine but the one `DOCKER_HOST` names: plain words, no expansion, redirection, pipe, list or
 * newline, `docker` or `docker-compose` with nothing set before it and nothing aiming it elsewhere.
 */

/** Characters that make a command more than one literal: expansion, redirection, pipes, lists. */
const NOT_PLAIN = /[$`<>|;&\n\r]/;
const SHELLS = /^(?:\/(?:usr\/)?bin\/)?(?:bash|sh|zsh)$/;
const ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*=/;
/** Global options that pick another engine or configuration. */
const AIMING = /^(?:-H|--host|-c|--context|--config)(?:=|$)|^-H./;
/** docker-compose's global options that take a value and don't change the engine. */
const COMPOSE_OPTIONS = new Set([
  "-f",
  "--file",
  "-p",
  "--project-name",
  "--project-directory",
  "--env-file",
  "--profile",
]);

/** Shell words with quotes removed, or null when the text isn't only quoted and plain words. */
export function shellWords(text: string): ReadonlyArray<string> | null {
  const words: Array<string> = [];
  let current = "";
  let inWord = false;
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index]!;
    if (char === "'") {
      const end = text.indexOf("'", index + 1);
      if (end < 0) return null;
      current += text.slice(index + 1, end);
      inWord = true;
      index = end;
    } else if (char === '"') {
      let end = index + 1;
      for (; end < text.length && text[end] !== '"'; end += 1) {
        if (text[end] === "\\" && end + 1 < text.length) {
          const next = text[end + 1]!;
          if ('"\\$`'.includes(next)) {
            current += next;
            end += 1;
            continue;
          }
        }
        current += text[end];
      }
      if (end >= text.length) return null;
      inWord = true;
      index = end;
    } else if (char === "\\") {
      if (index + 1 >= text.length) return null;
      current += text[index + 1];
      inWord = true;
      index += 1;
    } else if (char === " " || char === "\t") {
      if (inWord) words.push(current);
      current = "";
      inWord = false;
    } else {
      current += char;
      inWord = true;
    }
  }
  if (inWord) words.push(current);
  return words;
}

/** The script a `bash -lc '…'` wrapper runs, or the command itself. */
function unwrapShell(command: string): string | null {
  const words = shellWords(command.trim());
  if (words === null) return null;
  if (words.length === 3 && SHELLS.test(words[0]!) && /^-l?c$/.test(words[1]!)) {
    return words[2]!;
  }
  return command.trim();
}

/**
 * The Docker command Codex asks to run, as the script it runs, when it meets every condition;
 * otherwise null and Codex's usual prompt shows.
 */
export function codexDockerCommand(command: string | null | undefined): string | null {
  if (typeof command !== "string") return null;
  const script = unwrapShell(command);
  if (script === null || script === "" || NOT_PLAIN.test(script)) return null;
  const words = shellWords(script);
  if (words === null || words.length < 2) return null;
  const [executable, ...args] = words;
  if (ASSIGNMENT.test(executable!)) return null;
  if (executable !== "docker" && executable !== "docker-compose") return null;
  if (args.some((arg) => arg === "--builder" || arg.startsWith("--builder="))) return null;
  let subcommand = 0;
  if (executable === "docker") {
    // No option at all before the subcommand: one taking a value would hide the next.
    if (args[0]!.startsWith("-")) return null;
  } else {
    while (subcommand < args.length && args[subcommand]!.startsWith("-")) {
      const option = args[subcommand]!;
      if (AIMING.test(option)) return null;
      const name = option.split("=")[0]!;
      if (!COMPOSE_OPTIONS.has(name)) return null;
      subcommand += option.includes("=") ? 1 : 2;
    }
    if (subcommand >= args.length) return null;
  }
  const [first, second] = args.slice(subcommand);
  if (first === "buildx" && (second === "create" || second === "use")) return null;
  return script;
}
