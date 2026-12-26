// oxlint-disable effecttsgo/node-builtin-import -- the SSH proxy pipes raw node:net sockets and checks absolute paths.
import * as NodePath from "node:path";
import type * as NodeNet from "node:net";

import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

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

/** The SSH stream broke before the paired server closed it. */
export class SshProxyStreamError extends Schema.TaggedError<SshProxyStreamError>()(
  "SshProxyStreamError",
  { code: Schema.String },
) {
  override get message(): string {
    return `The Noli Mesh SSH stream to the paired machine broke (${this.code}).`;
  }
}

/**
 * Bridges this process's standard input and output to a dialled SSH stream until the stream
 * closes. End of input half-closes the stream so the server still sends what it owes; the
 * stream closing ends the process even while input stays open, once its output is flushed.
 */
const relayStdio = (socket: NodeNet.Socket) =>
  Effect.callback<void, SshProxyStreamError>((resume) => {
    const { stdin, stdout } = process;
    let broken: SshProxyStreamError | undefined;
    socket.pipe(stdout, { end: false });
    // A Windows pipe has no half-close: Node flushes it, then closes it once nothing arrives. SSH
    // ends a session's input with its own message, so OpenSSH closes this one only when it is done.
    stdin.pipe(socket);
    socket.on("error", (error: NodeJS.ErrnoException) => {
      broken ??= new SshProxyStreamError({ code: error.code ?? error.name });
      socket.destroy();
    });
    // OpenSSH closed its end: nothing more can be delivered.
    stdout.on("error", () => socket.destroy());
    socket.once("close", () => {
      stdin.unpipe(socket);
      stdin.destroy();
      // An empty write's callback runs once everything written before it is flushed.
      stdout.write("", () => resume(broken === undefined ? Effect.void : Effect.fail(broken)));
    });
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
