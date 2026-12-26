// oxlint-disable effecttsgo/node-builtin-import -- runs Docker's CLI over plain stdio as one side of a byte pipe.
import * as Context from "effect/Context";
import * as NodeChildProcess from "node:child_process";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import * as NodeStream from "node:stream";

/**
 * How Noli reaches a Windows engine for a call that takes the connection over (`attach`, `exec`,
 * BuildKit), where each side ends its output while the other still speaks. Docker's pipe says so
 * with an empty message, which Node never reports. `docker system dial-stdio` turns it into EOF.
 */
export type DockerCliFinder = (env: NodeJS.ProcessEnv) => Promise<string | null>;

/** Installed copies first, which only an administrator can replace, then the ones on `PATH`. */
export function dockerCliPaths(env: NodeJS.ProcessEnv): ReadonlyArray<string> {
  const join = NodePath.win32.join;
  const programs = env.ProgramW6432 || env.ProgramFiles;
  return [
    ...(programs
      ? [
          join(programs, "Docker", "Docker", "resources", "bin", "docker.exe"),
          join(programs, "Docker", "docker.exe"),
        ]
      : []),
    ...(env.LOCALAPPDATA
      ? [join(env.LOCALAPPDATA, "Programs", "DockerDesktop", "resources", "bin", "docker.exe")]
      : []),
    ...(env.PATH ?? env.Path ?? "")
      .split(";")
      .map((entry) => entry.trim().replace(/^"(.*)"$/, "$1"))
      // A relative entry would run whatever the current folder holds.
      .filter((entry) => /^[A-Za-z]:[\\/]/.test(entry))
      .map((entry) => join(entry, "docker.exe")),
  ];
}

/** Finds Docker's CLI; a test gives its own. */
export const DockerCli = Context.Reference<DockerCliFinder>("noli/docker/DockerCli", {
  defaultValue: () => async (env) => {
    for (const path of dockerCliPaths(env)) {
      const found = await NodeFSP.stat(path).then(
        (stats) => stats.isFile(),
        () => false,
      );
      if (found) return path;
    }
    return null;
  },
});

const engineHost = (path: string) =>
  path.startsWith("\\\\") ? `npipe://${path.replaceAll("\\", "/")}` : `unix://${path}`;

/** One raw connection to the engine at `enginePath`; destroying it ends the process. */
export function dialStdio(
  cli: string,
  env: NodeJS.ProcessEnv,
  enginePath: string,
): NodeStream.Duplex {
  // The user's own Docker settings must not send this anywhere but the engine named.
  const clean = Object.fromEntries(
    Object.entries(env).filter(([name]) => !name.toUpperCase().startsWith("DOCKER_")),
  );
  const child = NodeChildProcess.spawn(
    cli,
    ["--host", engineHost(enginePath), "system", "dial-stdio"],
    { env: clean, stdio: ["pipe", "pipe", "ignore"], windowsHide: true },
  );
  const { stdin, stdout } = child;
  const duplex = new NodeStream.Duplex({
    allowHalfOpen: true,
    read() {
      stdout.resume();
    },
    write(chunk: Buffer, _encoding, callback) {
      if (chunk.length === 0) callback();
      else stdin.write(chunk, callback);
    },
    final(callback) {
      stdin.end(callback);
    },
    destroy(error, callback) {
      child.kill();
      callback(error);
    },
  });
  stdout.on("data", (chunk: Buffer) => {
    if (!duplex.push(chunk)) stdout.pause();
  });
  stdout.once("end", () => duplex.push(null));
  stdin.on("error", () => duplex.destroy());
  child.once("error", (error) => duplex.destroy(error));
  // The engine has gone for good, but what it said last may still wait to be read.
  child.once("close", () => {
    if (duplex.readableEnded) duplex.destroy();
    else duplex.once("end", () => duplex.destroy());
  });
  return duplex;
}
