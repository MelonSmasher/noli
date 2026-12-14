import { MeshError } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { isCommandAvailable } from "@noli/shared/shell";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { readEditorEnv } from "../process/externalLauncher.ts";
import { launchOnDesktop } from "./MeshEditorLaunch.ts";

// OpenSSH's own client, never one a PATH entry could put first.
const SSH = "/usr/bin/ssh";

export interface LinuxTerminal {
  readonly command: string;
  /** Arguments that open a new window. */
  readonly prefix: ReadonlyArray<string>;
  /** The flag after which the terminal runs the rest of its arguments as the command. */
  readonly execute: string;
}

/** Tried in order: the desktop's own choice first, then common terminals, xterm last. */
export const LINUX_TERMINALS: ReadonlyArray<LinuxTerminal> = [
  { command: "xdg-terminal-exec", prefix: [], execute: "--" },
  { command: "x-terminal-emulator", prefix: [], execute: "-e" },
  { command: "gnome-terminal", prefix: ["--window"], execute: "--" },
  { command: "konsole", prefix: ["--separate"], execute: "-e" },
  { command: "kgx", prefix: [], execute: "--" },
  { command: "ptyxis", prefix: ["--new-window"], execute: "--" },
  { command: "xfce4-terminal", prefix: ["--window"], execute: "--execute" },
  { command: "mate-terminal", prefix: ["--window"], execute: "--execute" },
  { command: "tilix", prefix: ["--action=app-new-window"], execute: "-e" },
  { command: "kitty", prefix: [], execute: "--" },
  { command: "alacritty", prefix: [], execute: "-e" },
  { command: "wezterm", prefix: ["start", "--always-new-process"], execute: "--" },
  { command: "ghostty", prefix: [], execute: "-e" },
  { command: "foot", prefix: [], execute: "--" },
  { command: "xterm", prefix: [], execute: "-e" },
];

export type MeshTerminal =
  | { readonly kind: "linux"; readonly terminal: LinuxTerminal }
  | { readonly kind: "terminal-app" }
  | { readonly kind: "iterm" };

const shellQuote = (text: string) => `'${text.replaceAll("'", `'\\''`)}'`;

const appleScriptQuote = (text: string) =>
  `"${text
    .replaceAll("\\", "\\\\")
    .replaceAll('"', '\\"')
    .replaceAll("\n", "\\n")
    .replaceAll("\r", "\\r")}"`;

/**
 * What the paired machine runs: a login shell in `path`. Only the remote user's shell reads it,
 * no remote path becomes a local folder, and a failed `cd` never opens a different one.
 */
export const remoteShellCommand = (path: string) =>
  `cd -- ${shellQuote(path)} && exec "\${SHELL:-/bin/sh}" -l`;

/** The program that opens `terminal` running `argv`. macOS terminals take a typed command line. */
export const terminalCommandPlan = (terminal: MeshTerminal, argv: ReadonlyArray<string>) => {
  if (terminal.kind === "linux") {
    return {
      command: terminal.terminal.command,
      args: [...terminal.terminal.prefix, terminal.terminal.execute, ...argv],
      waitForExit: false,
    };
  }
  const line = appleScriptQuote(argv.map(shellQuote).join(" "));
  const source =
    terminal.kind === "iterm"
      ? `tell application "iTerm"\nactivate\nset newWindow to (create window with default profile)\ntell current session of newWindow\nwrite text ${line}\nend tell\nend tell`
      : `tell application "Terminal"\nactivate\ndo script ${line}\nend tell`;
  // osascript returns once the window has the command, so a refusal is seen.
  return { command: "/usr/bin/osascript", args: ["-e", source], waitForExit: true };
};

/** iTerm2 when installed on a Mac, Terminal otherwise; on Linux the first catalogue entry on PATH. */
const resolveTerminal = Effect.fnUntraced(function* () {
  const platform = yield* HostProcess.Platform;
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if (platform === "darwin") {
    const home = yield* HostProcess.HomeDirectory;
    for (const app of ["/Applications/iTerm.app", path.join(home, "Applications", "iTerm.app")]) {
      if (yield* fs.exists(app).pipe(Effect.orElseSucceed(() => false))) {
        return { kind: "iterm" } as const;
      }
    }
    return { kind: "terminal-app" } as const;
  }
  if (platform !== "linux") return undefined;
  const env = yield* readEditorEnv();
  for (const terminal of LINUX_TERMINALS) {
    if (yield* isCommandAvailable(terminal.command, { env })) {
      return { kind: "linux", terminal } as const;
    }
  }
  return undefined;
});

/** Opens a terminal on this machine with a login shell in `path` on the machine behind `host`. */
export const openRemoteTerminal = Effect.fn("MeshTerminalLaunch.openRemoteTerminal")(
  function* (input: { readonly host: string; readonly path: string }) {
    const fs = yield* FileSystem.FileSystem;
    if (!(yield* fs.exists(SSH).pipe(Effect.orElseSucceed(() => false)))) {
      return yield* new MeshError({
        reason: "rejected",
        detail: "OpenSSH is not installed on this machine. Install its client, then try again.",
      });
    }
    const terminal = yield* resolveTerminal();
    if (terminal === undefined) {
      return yield* new MeshError({
        reason: "rejected",
        detail: "No supported terminal is installed on this machine.",
      });
    }
    yield* launchOnDesktop({
      ...terminalCommandPlan(terminal, [SSH, "-t", input.host, remoteShellCommand(input.path)]),
      failure: "Could not start the terminal.",
    });
  },
);
