import {
  AuthAccessReadScope,
  AuthAccessWriteScope,
  FLEET_ACCOUNTS_DOMAIN,
  FLEET_POLICY_DOMAIN,
  FLEET_SECRETS_DOMAIN,
  FLEET_USAGE_DOMAIN,
  type FleetDomain,
  type FleetView,
  type MeshControllerRole,
  type MeshError,
  fleetMachineTransports,
  fleetPeerProblemExcludes,
  meshOffersFleetSync,
} from "@noli/contracts";
import { comparisonEmoji } from "@noli/shared/meshComparison";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as References from "effect/References";
import * as Option from "effect/Option";
import * as Argument from "effect/cli/Argument";
import * as CliError from "effect/cli/CliError";
import * as Command from "effect/cli/Command";
import * as Flag from "effect/cli/Flag";
import * as GlobalFlag from "effect/cli/GlobalFlag";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import * as ServerConfig from "../config.ts";
import * as MeshControl from "../mesh/MeshControl.ts";
import * as MeshPaths from "../mesh/MeshPaths.ts";
import * as MeshSsh from "../mesh/MeshSsh.ts";
import { sshProxy } from "../mesh/sshProxy.ts";
import { authLocationFlags, type CliAuthLocationFlags, resolveCliAuthConfig } from "./config.ts";
import * as RunningServer from "./runningServer.ts";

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

// A Map, not a record: the state is the helper's string, and `constructor` must not match.
const STATE_SENTENCES = new Map([
  ["needs_login", "Noli Mesh needs a Tailscale sign-in."],
  ["starting", "Noli Mesh is starting."],
  ["disabled", "Noli Mesh is off."],
]);

const formatStatus = (status: MeshControl.HelperStatus) =>
  [
    status.state === "online"
      ? `Noli Mesh is online. Other machines see this one as ${status.name}.`
      : (STATE_SENTENCES.get(status.state) ?? `Noli Mesh is ${status.state.replaceAll("_", " ")}.`),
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
      "Available to pair",
      status.peers
        .filter(
          (peer) =>
            peer.online &&
            !peer.paired &&
            !status.pairings.some(
              (pairing) =>
                pairing.direction === "outgoing" &&
                pairing.peer_id === peer.peer_id &&
                (pairing.state === "pending" || pairing.state === "approved"),
            ),
        )
        .map((peer) => `${peer.name}  ${peer.peer_id}`),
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

/** What a new sync pairing shares, said wherever one is made. */
export const FLEET_SYNC_SHARES =
  "It will share settings, accounts, sign-ins and usage with this machine once it syncs. Turn any of them off with `noli mesh share`.";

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
      "Also let it sync with this machine, sharing settings, accounts, sign-ins and usage. Only for your own server, never a phone.",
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
    ).pipe(
      Effect.tap(() =>
        role === "control_fleet_sync" ? Console.log(FLEET_SYNC_SHARES) : Effect.void,
      ),
      Effect.flatMap((status) => printStatus(status, false)),
    );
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

/** The role `mesh access` sets: exactly one of its flags. */
export const accessRole = (flags: {
  readonly full: boolean;
  readonly fleetSync: boolean;
  readonly chatOnly: boolean;
}): MeshControllerRole | { readonly conflict: string } => {
  const chosen = (
    [
      [flags.full, "control"],
      [flags.fleetSync, "control_fleet_sync"],
      [flags.chatOnly, "control_no_ssh"],
    ] as const
  ).flatMap(([set, role]) => (set ? [role] : []));
  const [role] = chosen;
  return chosen.length === 1 && role !== undefined
    ? role
    : { conflict: "Choose one of --full, --fleet-sync or --chat-only." };
};

const accessCommand = Command.make("access", {
  ...authLocationFlags,
  controllerId: Argument.String("controller-id").pipe(
    Argument.withDescription("The device's id, from `mesh status`."),
  ),
  full: Flag.Boolean("full").pipe(
    Flag.withDescription("Full control: it can use this machine. Nothing is shared."),
    Flag.withDefault(false),
  ),
  fleetSync: Flag.Boolean("fleet-sync").pipe(
    Flag.withDescription(
      "Full control, and it may sync with this machine, sharing settings, accounts, sign-ins and usage. Only for your own server.",
    ),
    Flag.withDefault(false),
  ),
  chatOnly: Flag.Boolean("chat-only").pipe(
    Flag.withDescription("Chat only: no SSH, terminals, files or previews on this machine."),
    Flag.withDefault(false),
  ),
}).pipe(
  Command.withDescription(
    "Change what a paired device may do on this machine, without pairing again. It applies at once.",
  ),
  Command.withHandler((flags) => {
    const role = accessRole(flags);
    if (typeof role !== "string") {
      return Effect.fail(new CliError.UserError({ cause: role, userMessage: role.conflict }));
    }
    return runWithHelper(flags, (control) =>
      MeshControl.setControllerRole(control, flags.controllerId, role).pipe(
        Effect.andThen(control.status),
      ),
    ).pipe(
      Effect.tap(() =>
        role === "control_fleet_sync" ? Console.log(FLEET_SYNC_SHARES) : Effect.void,
      ),
      Effect.flatMap((status) => printStatus(status, false)),
    );
  }),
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

const SHARE_CATEGORIES = [
  { key: "settings", label: "Settings", domain: FLEET_POLICY_DOMAIN },
  { key: "accounts", label: "Accounts", domain: FLEET_ACCOUNTS_DOMAIN },
  { key: "signIns", label: "Sign-ins", domain: FLEET_SECRETS_DOMAIN },
  { key: "usage", label: "Usage", domain: FLEET_USAGE_DOMAIN },
] as const;

type ShareFlags = {
  readonly [Key in (typeof SHARE_CATEGORIES)[number]["key"]]: Option.Option<boolean>;
};

/** The grants `mesh share` flags ask for, in the order the categories are listed. */
export const requestedGrants = (flags: ShareFlags) =>
  SHARE_CATEGORIES.flatMap(({ key, domain }) =>
    Option.match(flags[key], {
      onNone: () => [],
      onSome: (granted) => [{ domain, granted }],
    }),
  );

export interface ShareMachine {
  readonly name: string;
  readonly id: string;
  /** How fleet sync names the peer: `server.<instanceId>` or `controller.<controllerId>`. */
  readonly transport: string;
}

/**
 * Paired machines as `mesh status` lists them: the ones this machine uses, then the others. A
 * machine paired both ways is listed once, under the transport this machine dials.
 */
export const shareCandidates = (
  status: Pick<MeshControl.HelperStatus, "servers" | "controllers">,
): ReadonlyArray<ShareMachine> => {
  const servers = new Set(status.servers.map((server) => server.instance_id));
  return [
    ...status.servers.map((server) => ({
      name: server.name,
      id: server.instance_id,
      transport: `server.${server.instance_id}`,
    })),
    ...status.controllers
      .filter((controller) => !servers.has(controller.controller_id))
      .map((controller) => ({
        name: controller.name,
        id: controller.controller_id,
        transport: `controller.${controller.controller_id}`,
      })),
  ];
};

/** The machine named, or the only one whose id starts with `query`; otherwise why not. */
export const resolveShareMachine = (
  candidates: ReadonlyArray<ShareMachine>,
  query: string,
): ShareMachine | { readonly problem: string } => {
  const named = candidates.filter((candidate) => candidate.name === query);
  const matches =
    named.length > 0 ? named : candidates.filter((candidate) => candidate.id.startsWith(query));
  const [match] = matches;
  if (match !== undefined && matches.length === 1) return match;
  const listed = (machines: ReadonlyArray<ShareMachine>) =>
    machines.map((machine) => `  ${machine.name}  ${machine.id}`);
  if (matches.length > 1) {
    return {
      problem: [
        `More than one paired machine matches ${query}. Name one by more of its id:`,
        ...listed(matches),
      ].join("\n"),
    };
  }
  return {
    problem:
      candidates.length === 0
        ? "No machine is paired with this one. Pair one with `mesh pair` first."
        : [`No paired machine matches ${query}. Paired machines:`, ...listed(candidates)].join(
            "\n",
          ),
  };
};

/**
 * What this machine shares with `machine`, category by category. A category changed just now
 * shows no answer from the other machine yet: that comes with their next exchange.
 */
export const formatSharing = (
  machine: ShareMachine,
  view: FleetView,
  changed: ReadonlyArray<FleetDomain>,
) => {
  const offers = view.status.peers.find((peer) => peer.transport === machine.transport)?.offers;
  return [
    `Sharing with ${machine.name}. A category is shared only when both machines turn it on.`,
    ...SHARE_CATEGORIES.map(({ label, domain }) => {
      const granted = view.grants.some(
        (grant) =>
          grant.transport === machine.transport && grant.domain === domain && grant.granted,
      );
      if (!granted) return `  ${label}: off here.`;
      if (offers === undefined || changed.includes(domain)) {
        return `  ${label}: on here. Whether ${machine.name} has it on shows after they next sync.`;
      }
      return offers.includes(domain)
        ? `  ${label}: on here and on ${machine.name}.`
        : `  ${label}: on here, waiting for ${machine.name} to turn it on.`;
    }),
    "",
  ].join("\n");
};

const onOffFlag = (name: string, what: string) =>
  Flag.ChoiceWithValue(name, [
    ["on", true],
    ["off", false],
  ]).pipe(
    Flag.withDescription(`Share ${what} with that machine (on), or stop (off).`),
    Flag.optional,
  );

const shareCommand = Command.make("share", {
  ...authLocationFlags,
  machine: Argument.String("machine").pipe(
    Argument.withDescription(
      "The paired machine's name, or the start of its id, as `mesh status` shows them.",
    ),
  ),
  settings: onOffFlag("settings", "settings"),
  accounts: onOffFlag("accounts", "provider accounts, without their sign-ins"),
  signIns: onOffFlag("sign-ins", "sign-ins, sealed for the machines you share them with"),
  usage: onOffFlag("usage", "tokens and costs of each turn"),
}).pipe(
  Command.withDescription(
    "Show or change what this machine shares with a paired machine that syncs with it. Both machines must turn a category on.",
  ),
  Command.withHandler((flags) =>
    Effect.gen(function* () {
      const config = yield* resolveCliAuthConfig(flags, yield* GlobalFlag.LogLevel, {
        quietLogs: true,
      });
      const grants = requestedGrants(flags);
      const output = yield* RunningServer.askServer(
        [AuthAccessReadScope, AuthAccessWriteScope],
        Effect.fn("mesh.share")(function* (client) {
          const view = yield* client.fleet.view({ headers: {} });
          const meshStatus = yield* runWithHelper(flags, (control) => control.status);
          const machine = resolveShareMachine(shareCandidates(meshStatus), flags.machine);
          if ("problem" in machine) {
            return yield* new CliError.UserError({ cause: machine, userMessage: machine.problem });
          }
          // Either transport of a machine paired both ways carries its one set of grants.
          const syncs = (candidate: (typeof view.status.peers)[number]) =>
            candidate.author !== null &&
            (candidate.problem === null || !fleetPeerProblemExcludes(candidate.problem));
          const reachable = fleetMachineTransports(machine.transport).flatMap(
            (transport) => view.status.peers.find((peer) => peer.transport === transport) ?? [],
          );
          const peer = reachable.find(syncs) ?? reachable[0];
          if (
            peer === undefined ||
            view.status.group === null ||
            peer.author === null ||
            (peer.problem !== null && fleetPeerProblemExcludes(peer.problem))
          ) {
            return yield* new CliError.UserError({
              cause: machine,
              userMessage: machine.transport.startsWith("server.")
                ? `${machine.name} is paired but does not sync with this machine. To share with it, run \`mesh access ${meshStatus.instance_id} --fleet-sync\` on ${machine.name}.`
                : `${machine.name} is paired but does not sync with this machine. To share with it, run \`mesh access ${machine.id} --fleet-sync\`.`,
            });
          }
          for (const grant of grants) {
            yield* client.fleet.setGrant({
              headers: {},
              payload: { transport: peer.transport, ...grant },
            });
          }
          return formatSharing(
            { ...machine, transport: peer.transport },
            grants.length === 0 ? view : yield* client.fleet.view({ headers: {} }),
            grants.map((grant) => grant.domain),
          );
        }),
      ).pipe(
        Effect.provide(
          EnvironmentAuth.layerRuntime.pipe(
            Layer.provideMerge(ServerConfig.layer(config)),
            Layer.provide(Layer.succeed(References.MinimumLogLevel, config.logLevel)),
          ),
        ),
      );
      yield* Console.log(output);
    }).pipe(
      Effect.mapError((error) =>
        CliError.isCliError(error)
          ? error
          : new CliError.UserError({ cause: error, userMessage: error.message }),
      ),
    ),
  ),
);

export const meshCommand = Command.make("mesh").pipe(
  Command.withDescription(
    "Reach your other machines over Noli Mesh: sign in, pair by comparing emoji, change access, and revoke.",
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
    accessCommand,
    revokeCommand,
    forgetCommand,
    sshConfigCommand,
    sshProxyCommand,
    shareCommand,
  ]),
);
