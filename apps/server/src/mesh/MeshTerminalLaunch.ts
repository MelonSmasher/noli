import { MeshError } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { isWindowsDrivePath } from "@noli/shared/path";
import { isCommandAvailable } from "@noli/shared/shell";
import { windowsPowerShellPath, windowsSystem32Path } from "@noli/shared/windowsSystem";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";

import { readEditorEnv } from "../process/externalLauncher.ts";
import { launchOnDesktop } from "./MeshEditorLaunch.ts";

// OpenSSH's own client, never one a PATH entry could put first.
const sshClient = (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) =>
  platform === "win32" ? windowsSystem32Path(env, "OpenSSH\\ssh.exe") : "/usr/bin/ssh";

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
  | { readonly kind: "iterm" }
  | { readonly kind: "windows-terminal"; readonly command: string }
  /** A console window of its own, in whichever terminal Windows opens those. */
  | { readonly kind: "windows-console"; readonly powershell: string };

const shellQuote = (text: string) => `'${text.replaceAll("'", `'\\''`)}'`;

const appleScriptQuote = (text: string) =>
  `"${text
    .replaceAll("\\", "\\\\")
    .replaceAll('"', '\\"')
    .replaceAll("\n", "\\n")
    .replaceAll("\r", "\\r")}"`;

/** One argument as every Windows program that follows `CommandLineToArgvW` reads it back. */
const windowsArgument = (text: string) =>
  text !== "" && !/[\s"]/.test(text)
    ? text
    : `"${text.replace(/(\\*)"/g, '$1$1\\"').replace(/\\+$/, "$&$&")}"`;

/** PowerShell ends a quoted string at a typographic quote too. */
const powershellQuote = (text: string) => `'${text.replace(/['\u2018-\u201b]/g, "$&$&")}'`;

/**
 * What the paired machine runs: a login shell in `path`. Only the remote user's shell reads it,
 * no remote path becomes a local folder, and a failed `cd` never opens a different one. A Windows
 * machine runs it with cmd.exe, unless its administrator chose another shell for SSH: `pushd` also
 * changes the drive, and PowerShell 7 and Git Bash read this line the same way.
 */
export const remoteShellCommand = (path: string) =>
  isWindowsDrivePath(path)
    ? `pushd "${path}" && cmd.exe`
    : `cd -- ${shellQuote(path)} && exec "\${SHELL:-/bin/sh}" -l`;

/**
 * The program that opens `terminal` running `argv`. macOS terminals take a typed command line, and
 * Windows ones a command line in place of arguments.
 */
export const terminalCommandPlan = (terminal: MeshTerminal, argv: ReadonlyArray<string>) => {
  if (terminal.kind === "linux") {
    return {
      command: terminal.terminal.command,
      args: [...terminal.terminal.prefix, terminal.terminal.execute, ...argv],
      waitForExit: false,
    };
  }
  if (terminal.kind === "windows-terminal") {
    // It joins what it is given with spaces, quoting nothing properly, and splits at `;`. Given the
    // finished command line a word at a time, it puts back exactly that line.
    const words = argv.map(windowsArgument).join(" ").replaceAll(";", "\\;").split(" ");
    return {
      command: terminal.command,
      args: ["-w", "new", "new-tab", ...words],
      waitForExit: false,
    };
  }
  if (terminal.kind === "windows-console") {
    const [program = "", ...args] = argv;
    const script = [
      "$ErrorActionPreference = 'Stop'",
      `Start-Process -FilePath ${powershellQuote(program)} -ArgumentList ${powershellQuote(args.map(windowsArgument).join(" "))}`,
    ].join("; ");
    return {
      command: terminal.powershell,
      // Encoded, so cmd.exe and PowerShell's own argument parsing never see the script. It returns
      // once the window is open, so a failure is seen.
      args: [
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
        Buffer.from(script, "utf16le").toString("base64"),
      ],
      waitForExit: true,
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

/**
 * iTerm2 when installed on a Mac, Terminal otherwise; on Linux the first catalogue entry on PATH; on
 * Windows its Terminal, or a plain console.
 */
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
  const env = yield* readEditorEnv();
  if (platform === "win32") {
    // The Store's `wt.exe` is an alias that can be run and listed, but not always read.
    const aliases =
      env.LOCALAPPDATA === undefined
        ? undefined
        : path.join(env.LOCALAPPDATA, "Microsoft", "WindowsApps");
    const names =
      aliases === undefined
        ? []
        : yield* fs.readDirectory(aliases).pipe(Effect.orElseSucceed(() => []));
    if (aliases !== undefined && names.includes("wt.exe")) {
      return { kind: "windows-terminal", command: path.join(aliases, "wt.exe") } as const;
    }
    if (yield* isCommandAvailable("wt.exe", { env })) {
      return { kind: "windows-terminal", command: "wt.exe" } as const;
    }
    return {
      kind: "windows-console",
      powershell: windowsPowerShellPath(yield* HostProcess.Environment),
    } as const;
  }
  if (platform !== "linux") return undefined;
  for (const terminal of LINUX_TERMINALS) {
    if (yield* isCommandAvailable(terminal.command, { env })) {
      return { kind: "linux", terminal } as const;
    }
  }
  return undefined;
});

/** Opens a terminal on this machine with a shell in `path` on the machine behind `host`. */
export const openRemoteTerminal = Effect.fn("MeshTerminalLaunch.openRemoteTerminal")(
  function* (input: { readonly host: string; readonly path: string }) {
    const fs = yield* FileSystem.FileSystem;
    const ssh = sshClient(yield* HostProcess.Platform, yield* HostProcess.Environment);
    if (!(yield* fs.exists(ssh).pipe(Effect.orElseSucceed(() => false)))) {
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
      ...terminalCommandPlan(terminal, [ssh, "-t", input.host, remoteShellCommand(input.path)]),
      failure: "Could not start the terminal.",
    });
  },
);
