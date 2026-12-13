// oxlint-disable effecttsgo/node-builtin-import -- runs the planned commands through a real shell in a temp folder.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { afterEach, describe, expect, it } from "vite-plus/test";

import { LINUX_TERMINALS, remoteShellCommand, terminalCommandPlan } from "./MeshTerminalLaunch.ts";

const HOST = "noli-build-box";
const temporary: Array<string> = [];
afterEach(() => {
  for (const directory of temporary.splice(0)) {
    NodeFS.rmSync(directory, { recursive: true, force: true });
  }
});
const fixture = () => {
  const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-mesh-terminal-"));
  temporary.push(directory);
  return directory;
};
const linux = (command: string) => ({
  kind: "linux" as const,
  terminal: LINUX_TERMINALS.find((terminal) => terminal.command === command)!,
});

describe("terminalCommandPlan", () => {
  it("opens each Linux terminal in a new window running ssh with the remote command", () => {
    const argv = ["/usr/bin/ssh", "-t", HOST, remoteShellCommand("/srv/app")];
    expect(terminalCommandPlan(linux("gnome-terminal"), argv)).toEqual({
      command: "gnome-terminal",
      args: ["--window", "--", ...argv],
      waitForExit: false,
    });
    expect(terminalCommandPlan(linux("wezterm"), argv).args).toEqual([
      "start",
      "--always-new-process",
      "--",
      ...argv,
    ]);
    expect(terminalCommandPlan(linux("xfce4-terminal"), argv).args).toEqual([
      "--window",
      "--execute",
      ...argv,
    ]);
    expect(terminalCommandPlan(linux("xterm"), argv).args).toEqual(["-e", ...argv]);
    // Each one ends with its execute flag, then the command untouched.
    for (const terminal of LINUX_TERMINALS) {
      const { args } = terminalCommandPlan({ kind: "linux", terminal }, argv);
      expect(args.slice(-argv.length - 1)).toEqual([terminal.execute, ...argv]);
    }
  });

  it("hands a terminal its command as literal arguments, never through a local shell", () => {
    const directory = fixture();
    const payload = "' ; $(touch INJECTED)\n雪";
    const { args } = terminalCommandPlan(linux("x-terminal-emulator"), [
      "/bin/sh",
      "-c",
      "printf '%s' \"$1\"",
      "probe",
      payload,
    ]);
    // What the terminal runs after its -e flag.
    const output = NodeChildProcess.spawnSync(args[1]!, args.slice(2), {
      cwd: directory,
      encoding: "utf8",
    });
    expect(output.stdout).toBe(payload);
    expect(NodeFS.existsSync(NodePath.join(directory, "INJECTED"))).toBe(false);
  });

  it("types one AppleScript-quoted command line into Terminal or iTerm2", () => {
    const argv = ["/usr/bin/ssh", "-t", HOST, remoteShellCommand('/srv/"quoted" \\ dir')];
    const line =
      "\"'/usr/bin/ssh' '-t' 'noli-build-box' 'cd -- '\\\\''/srv/\\\"quoted\\\" \\\\ dir'\\\\'' && exec \\\"${SHELL:-/bin/sh}\\\" -l'\"";
    expect(terminalCommandPlan({ kind: "terminal-app" }, argv)).toEqual({
      command: "/usr/bin/osascript",
      args: ["-e", `tell application "Terminal"\nactivate\ndo script ${line}\nend tell`],
      waitForExit: true,
    });
    expect(terminalCommandPlan({ kind: "iterm" }, argv).args).toEqual([
      "-e",
      `tell application "iTerm"\nactivate\nset newWindow to (create window with default profile)\ntell current session of newWindow\nwrite text ${line}\nend tell\nend tell`,
    ]);
  });
});

describe("remoteShellCommand", () => {
  it("opens the login shell in the folder, which only the remote shell reads", () => {
    const home = fixture();
    const folder = NodePath.join(home, "quote' ; $(touch INJECTED)");
    NodeFS.mkdirSync(folder);
    const output = NodeChildProcess.spawnSync("/bin/sh", ["-c", remoteShellCommand(folder)], {
      cwd: home,
      env: { SHELL: "/bin/sh", HOME: home, PATH: process.env.PATH },
      input: "pwd -P\nexit\n",
      encoding: "utf8",
    });
    expect(output.status).toBe(0);
    expect(output.stdout.trim()).toBe(NodeFS.realpathSync(folder));
    expect(NodeFS.existsSync(NodePath.join(home, "INJECTED"))).toBe(false);
    expect(NodeFS.existsSync(NodePath.join(folder, "INJECTED"))).toBe(false);
  });
});
