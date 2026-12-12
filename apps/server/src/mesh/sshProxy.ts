// oxlint-disable effecttsgo/node-builtin-import -- the SSH proxy pipes raw node:net sockets and checks absolute paths.
import * as NodePath from "node:path";
import type * as NodeNet from "node:net";

import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as MeshControl from "./MeshControl.ts";
import * as MeshPaths from "./MeshPaths.ts";

const INSTANCE_ID = /^[0-9a-f]{64}$/;

/** The CLI arguments OpenSSH's ProxyCommand runs to reach a paired server's SSH service. */
export const sshProxyArgs = (controlPath: string, instanceId: string) => [
  "mesh",
  "ssh-proxy",
  "--control",
  controlPath,
  instanceId,
];

/**
 * The control socket and paired server named after `mesh ssh-proxy`, or undefined. Only the
 * helper's own absolute socket and a canonical instance id: nothing here names an address.
 */
export const parseSshProxyArgs = (args: ReadonlyArray<string>) => {
  const [flag, controlPath, instanceId, ...rest] = args;
  return flag === "--control" &&
    controlPath !== undefined &&
    NodePath.isAbsolute(controlPath) &&
    instanceId !== undefined &&
    INSTANCE_ID.test(instanceId) &&
    rest.length === 0
    ? { controlPath, instanceId }
    : undefined;
};

/**
 * Bridges this process's standard input and output to a dialled SSH stream until the stream
 * closes. End of input half-closes the stream so the server still sends what it owes; the
 * stream closing ends the process even while input stays open.
 */
const relayStdio = (socket: NodeNet.Socket) =>
  Effect.callback<void>((resume) => {
    const { stdin, stdout } = process;
    socket.pipe(stdout, { end: false });
    stdin.pipe(socket);
    socket.once("close", () => {
      stdin.unpipe(socket);
      stdin.destroy();
      resume(Effect.void);
    });
    socket.once("error", () => socket.destroy());
    // The dial hands the socket over paused.
    socket.resume();
    return Effect.sync(() => socket.destroy());
  });

/** `mesh ssh-proxy`: one SSH connection to a paired server, through the helper's `ssh_dial`. */
export const sshProxy = (controlPath: string, instanceId: string) =>
  MeshControl.MeshControl.pipe(
    Effect.flatMap((control) => control.sshDial(instanceId)),
    Effect.flatMap(relayStdio),
    Effect.provide(
      MeshControl.layer.pipe(
        Layer.provide(
          Layer.succeed(
            MeshPaths.MeshPaths,
            MeshPaths.MeshPaths.of({
              stateDir: "",
              controlPath,
              ingressPath: "",
            }),
          ),
        ),
      ),
    ),
  );

/** The fast path: OpenSSH starts one of these per connection, so it skips the full CLI. */
export async function runSshProxy(args: ReadonlyArray<string>): Promise<void> {
  const { stderr } = process;
  const parsed = parseSshProxyArgs(args);
  if (parsed === undefined) {
    stderr.write("mesh ssh-proxy requires --control <absolute socket path> <instance id>.\n");
    process.exitCode = 2;
    return;
  }
  await Effect.runPromise(
    sshProxy(parsed.controlPath, parsed.instanceId).pipe(
      Effect.catch((error) =>
        Effect.sync(() => {
          stderr.write(`${error.message}\n`);
          process.exitCode = 1;
        }),
      ),
    ),
  );
}
