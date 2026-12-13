import { type MeshControllerRole, type MeshError, meshOffersFleetSync } from "@noli/contracts";
import { comparisonEmoji } from "@noli/shared/meshComparison";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Argument from "effect/cli/Argument";
import * as CliError from "effect/cli/CliError";
import * as Command from "effect/cli/Command";
import * as Flag from "effect/cli/Flag";
import * as GlobalFlag from "effect/cli/GlobalFlag";

import * as ServerConfig from "../config.ts";
import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshPaths from "../mesh/MeshPaths.ts";
import * as MeshSsh from "../mesh/MeshSsh.ts";
import { sshProxy } from "../mesh/sshProxy.ts";
import { authLocationFlags, type CliAuthLocationFlags, resolveCliAuthConfig } from "./config.ts";

/**
 * The running server owns the helper; these commands talk to that helper's private control
 * socket, so a machine with no browser can still sign in, approve a pairing and revoke one.
 */
const runWithHelper = Effect.fn("mesh.runWithHelper")(function* <A>(
  flags: CliAuthLocationFlags,
  run: (
    control: MeshControl.MeshControl["Service"],
    ssh: MeshSsh.MeshSsh["Service"],
  ) => Effect.Effect<A, MeshControl.MeshControlError | MeshError>,
) {
  const logLevel = yield* GlobalFlag.LogLevel;
  const config = yield* resolveCliAuthConfig(flags, logLevel, { quietLogs: true });
  return yield* Effect.all([MeshControl.MeshControl, MeshSsh.MeshSsh]).pipe(
    Effect.flatMap(([control, ssh]) => run(control, ssh)),
    Effect.mapError(
      (error) =>
        new CliError.UserError({
          cause: error,
          userMessage:
            error._tag === "MeshHelperUnavailableError" ||
            (error._tag === "MeshError" && error.reason === "unavailable")
              ? "Noli Mesh is not running. Start this environment's server, then retry."
              : error.message,
        }),
    ),
    Effect.provide(
      MeshSsh.layer.pipe(
        Layer.provideMerge(MeshControl.layer),
        Layer.provideMerge(MeshPaths.layer),
        Layer.provide(ServerConfig.layer(config)),
      ),
    ),
  );
});

const comparisonLine = (code: string) =>
  comparisonEmoji(code)
    ?.map((entry) => `${entry.emoji} ${entry.name}`)
    .join("  ") ?? "";

const section = (title: string, lines: ReadonlyArray<string>) =>
  lines.length === 0 ? [] : ["", title, ...lines.map((line) => `  ${line}`)];

const formatStatus = (status: MeshControl.HelperStatus) =>
  [
    status.state === "online"
      ? `Noli Mesh is online. Other machines see this one as ${status.name}.`
      : `Noli Mesh is ${status.state.replaceAll("_", " ")}.`,
    ...(status.auth_url === null ? [] : [`Sign in to Tailscale: ${status.auth_url}`]),
    ...(status.error === null ? [] : [status.error]),
    ...section(
      "Pairing requests (compare the emoji on both machines before approving)",
      status.pairings.flatMap((pairing) => [
        `${pairing.request_id}  ${pairing.direction === "incoming" ? "from" : "to"} ${pairing.name}  ${pairing.state}`,
        ...(pairing.code === "" ? [] : [`  ${comparisonLine(pairing.code)}`]),
        ...(pairing.state === "pending" &&
        meshOffersFleetSync(
          { peers: status.peers.map((peer) => ({ instanceId: peer.instance_id })) },
          { direction: pairing.direction, instanceId: pairing.instance_id },
        )
          ? ["  A server on your tailnet: `mesh approve --fleet-sync` also lets it sync."]
          : []),
      ]),
    ),
    ...section(
      "Machines this one can use",
      status.servers.map((server) => `${server.name}  ${server.instance_id}`),
    ),
    ...section(
      "Devices that can use this machine",
      status.controllers.map(
        (controller) =>
          `${controller.name}  ${controller.controller_id}  ${controller.role.replaceAll("_", " ")}`,
      ),
    ),
    ...section(
      "On your tailnet, not paired",
      status.peers
        .filter((peer) => !peer.paired)
        .map((peer) => `${peer.name}  ${peer.peer_id}  ${peer.online ? "online" : "offline"}`),
    ),
    "",
  ].join("\n");

const printStatus = (status: MeshControl.HelperStatus, json: boolean) =>
  Console.log(json ? `${JSON.stringify(status)}\n` : formatStatus(status));

const jsonFlag = Flag.Boolean("json").pipe(
  Flag.withDescription("Emit the helper's status as JSON."),
  Flag.withDefault(false),
);

const statusCommand = (name: string, description: string, request: MeshControl.HelperRequest) =>
  Command.make(name, { ...authLocationFlags, json: jsonFlag }).pipe(
    Command.withDescription(description),
    Command.withHandler((flags) =>
      runWithHelper(flags, (control) => control.statusAfter(request)).pipe(
        Effect.flatMap((status) => printStatus(status, flags.json)),
      ),
    ),
  );

const requestIdArgument = Argument.String("request-id").pipe(
  Argument.withDescription("The pairing request's id, from `mesh status`."),
);

const decisionCommand = (name: string, description: string, op: "pair_confirm" | "pair_reject") =>
  Command.make(name, { ...authLocationFlags, requestId: requestIdArgument }).pipe(
    Command.withDescription(description),
    Command.withHandler((flags) =>
      runWithHelper(flags, (control) =>
        control.request({ op, request_id: flags.requestId }).pipe(Effect.andThen(control.status)),
      ).pipe(Effect.flatMap((status) => printStatus(status, false))),
    ),
  );

/** The role `mesh approve` grants, or why the flags conflict. */
export const approvalRole = (flags: {
  readonly fleetSync: boolean;
  readonly chatOnly: boolean;
}): MeshControllerRole | { readonly conflict: string } =>
  flags.chatOnly && flags.fleetSync
    ? { conflict: "--chat-only and --fleet-sync cannot be combined: chat only never syncs." }
    : flags.chatOnly
      ? "control_no_ssh"
      : flags.fleetSync
        ? "control_fleet_sync"
        : "control";

const approveCommand = Command.make("approve", {
  ...authLocationFlags,
  requestId: requestIdArgument,
  fleetSync: Flag.Boolean("fleet-sync").pipe(
    Flag.withDescription(
      "Also let it sync with this machine. Only for a server this machine found with `mesh discover`, never a phone.",
    ),
    Flag.withDefault(false),
  ),
  chatOnly: Flag.Boolean("chat-only").pipe(
    Flag.withDescription(
      "Let it chat only: no SSH, terminals, files or previews on this machine. Not with --fleet-sync.",
    ),
    Flag.withDefault(false),
  ),
}).pipe(
  Command.withDescription("Let the requesting device use this machine. Only when the emoji match."),
  Command.withHandler((flags) => {
    const role = approvalRole(flags);
    if (typeof role !== "string") {
      return Effect.fail(new CliError.UserError({ cause: role, userMessage: role.conflict }));
    }
    return runWithHelper(flags, (control) =>
      MeshControl.approvePairing(control, flags.requestId, role).pipe(
        Effect.andThen(control.status),
      ),
    ).pipe(Effect.flatMap((status) => printStatus(status, false)));
  }),
);

const pairCommand = Command.make("pair", {
  ...authLocationFlags,
  peer: Argument.String("machine").pipe(
    Argument.withDescription("The other machine's name or peer id, from `mesh discover`."),
  ),
}).pipe(
  Command.withDescription(
    "Ask another machine to let this one use it. Compare the emoji, approve there, then confirm here.",
  ),
  Command.withHandler((flags) =>
    runWithHelper(flags, (control) =>
      Effect.gen(function* () {
        const { peers } = yield* control.status;
        const matches = peers.filter(
          (peer) => peer.peer_id === flags.peer || peer.name === flags.peer,
        );
        const [peer] = matches;
        if (peer === undefined || matches.length > 1) {
          return yield* new MeshControl.MeshHelperRejectedError({
            detail:
              matches.length > 1
                ? `More than one machine is named ${flags.peer}. Use its peer id.`
                : `No machine ${flags.peer} on your tailnet. Run \`mesh discover\` first.`,
          });
        }
        return yield* control.startPairing(peer.peer_id);
      }),
    ).pipe(
      Effect.flatMap((pairing) =>
        Console.log(
          [
            `Pairing with ${pairing.name}. Both machines must show these emoji in this order:`,
            `  ${comparisonLine(pairing.code)}`,
            `Approve on ${pairing.name}, then run: mesh confirm ${pairing.request_id}`,
            "",
          ].join("\n"),
        ),
      ),
    ),
  ),
);

const revokeCommand = Command.make("revoke", {
  ...authLocationFlags,
  controllerId: Argument.String("controller-id").pipe(
    Argument.withDescription("The device's id, from `mesh status`."),
  ),
}).pipe(
  Command.withDescription("Stop a paired device from using this machine and end its session."),
  Command.withHandler((flags) =>
    runWithHelper(flags, (control) =>
      control
        .request({ op: "revoke", controller_id: flags.controllerId })
        .pipe(Effect.andThen(control.status)),
    ).pipe(Effect.flatMap((status) => printStatus(status, false))),
  ),
);

const forgetCommand = Command.make("forget", {
  ...authLocationFlags,
  instanceId: Argument.String("instance-id").pipe(
    Argument.withDescription("The paired machine's id, from `mesh status`."),
  ),
}).pipe(
  Command.withDescription("Forget a machine this one was paired to use."),
  Command.withHandler((flags) =>
    runWithHelper(flags, (control, ssh) =>
      control
        .request({ op: "forget", instance_id: flags.instanceId })
        .pipe(Effect.andThen(ssh.prune), Effect.andThen(control.status)),
    ).pipe(Effect.flatMap((status) => printStatus(status, false))),
  ),
);

const sshConfigCommand = Command.make("ssh-config", { ...authLocationFlags }).pipe(
  Command.withDescription(
    "Write or refresh an OpenSSH alias, noli-<name>, for each paired machine (`ssh noli-<name>`), adding Noli's lines at the top of ~/.ssh/config.",
  ),
  Command.withHandler((flags) =>
    runWithHelper(flags, (_control, ssh) => ssh.refresh).pipe(
      Effect.flatMap((status) =>
        Console.log(
          [
            status.aliases.length === 0
              ? "No paired machine serves SSH to this device yet."
              : "SSH aliases for paired machines:",
            ...status.aliases.map((alias) => `  ${alias.host}  ${alias.instanceId}`),
            "",
          ].join("\n"),
        ),
      ),
    ),
  ),
);

const sshProxyCommand = Command.make("ssh-proxy", {
  ...authLocationFlags,
  control: Flag.String("control").pipe(
    Flag.withDescription("The helper's control socket. Defaults to this environment's."),
    Flag.optional,
  ),
  instanceId: Argument.String("instance-id").pipe(
    Argument.withDescription("The paired machine's id, from `mesh status`."),
  ),
}).pipe(
  Command.withDescription(
    "Carry one SSH connection to a paired machine over Noli Mesh. OpenSSH runs this as the ProxyCommand of a `mesh ssh-config` alias.",
  ),
  Command.withHandler((flags) =>
    Effect.gen(function* () {
      const controlPath = Option.isSome(flags.control)
        ? flags.control.value
        : (yield* MeshPaths.MeshPaths.pipe(
            Effect.provide(
              MeshPaths.layer.pipe(
                Layer.provide(
                  ServerConfig.layer(
                    yield* resolveCliAuthConfig(flags, yield* GlobalFlag.LogLevel, {
                      quietLogs: true,
                    }),
                  ),
                ),
              ),
            ),
          )).controlPath;
      return yield* sshProxy(controlPath, flags.instanceId).pipe(
        Effect.mapError(
          (error) => new CliError.UserError({ cause: error, userMessage: error.message }),
        ),
      );
    }),
  ),
);

export const meshCommand = Command.make("mesh").pipe(
  Command.withDescription(
    "Reach your other machines over Noli Mesh: sign in, pair by comparing emoji, and revoke.",
  ),
  Command.withSubcommands([
    statusCommand("status", "Show Noli Mesh, pairing requests and paired machines.", {
      op: "status",
    }),
    statusCommand(
      "login",
      "Sign this machine in to Noli Mesh and turn it on. Prints a Tailscale sign-in link if needed.",
      { op: "login" },
    ),
    statusCommand("disconnect", "Turn Noli Mesh off on this machine.", { op: "disconnect" }),
    statusCommand("discover", "Look for your other machines on the tailnet.", { op: "discover" }),
    pairCommand,
    approveCommand,
    decisionCommand("confirm", "Finish a pairing this machine started.", "pair_confirm"),
    decisionCommand("reject", "Reject or cancel a pairing request.", "pair_reject"),
    revokeCommand,
    forgetCommand,
    sshConfigCommand,
    sshProxyCommand,
  ]),
);
