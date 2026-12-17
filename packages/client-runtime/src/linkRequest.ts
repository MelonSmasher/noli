import { errorDisplayMessage } from "./errors/translatable.ts";
import {
  type AuthMcpClientAccess,
  type EnvironmentId,
  type EnvironmentMachineKind,
  meshPeerLinkInstanceId,
  meshPeerLinkUrl,
  type OrchestrationV2TurnItem,
  type PeerLinkRequestAnswerInput,
  type PeerLinkName,
  type PeerLinkSummary,
  resolveEnvironmentMachineKind,
  type ServerConfig,
} from "@noli/contracts";

import { meshInstanceId } from "./connection/mesh.ts";
import type { EnvironmentPresentation } from "./connection/presentation.ts";
import { connectionRoutes } from "./connection/routes.ts";
import { mFallback, msg } from "gt-i18n";
import type { M } from "gt-i18n";

export type LinkRequestItem = Extract<OrchestrationV2TurnItem, { readonly type: "link_request" }>;

/** Whether an environment offers links: it supports them and no managed policy turns them off. */
export const offersLinkedEnvironments = (
  config: Pick<ServerConfig, "environment" | "managedPolicy"> | null | undefined,
): boolean =>
  config?.environment.capabilities.peerLinks === true &&
  config.managedPolicy?.limits?.linkedEnvironments !== false;

/** Whether an environment links to paired servers over Noli Mesh, which needs no pairing code. */
export const offersMeshLinks = (
  config: Pick<ServerConfig, "environment" | "managedPolicy"> | null | undefined,
): boolean =>
  offersLinkedEnvironments(config) && config?.environment.capabilities.meshLinks === true;

/**
 * The machines an environment's agents can work on, by name: its unexpired links (the server
 * leaves out expired ones), named as this client names them, else as the link does.
 */
export function linkedEnvironmentNames(input: {
  readonly links: ReadonlyArray<PeerLinkName>;
  readonly environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly label: string;
  }>;
}): ReadonlyMap<EnvironmentId, string> {
  const names = new Map(
    input.environments.map((environment) => [environment.environmentId, environment.label]),
  );
  return new Map(
    input.links.map(
      (link) => [link.environmentId, names.get(link.environmentId) ?? link.label] as const,
    ),
  );
}

/** The access a request opens with: the agent's suggestion, else supervised. */
export const linkRequestDefaultAccess = (
  item: Pick<LinkRequestItem, "requestedAccess">,
): AuthMcpClientAccess => item.requestedAccess ?? "approval-required";

const parsedUrl = (url: string) => {
  try {
    return new URL(url);
  } catch {
    return undefined;
  }
};

/** The http or https origin of an address: what the server links, and nothing else in it. */
const originOf = (url: string) => {
  const parsed = parsedUrl(url);
  return parsed?.protocol === "http:" || parsed?.protocol === "https:" ? parsed.origin : undefined;
};

/** Where a link to `address` sends its pairing code, which a username or path in it can hide. */
export const linkDestination = (address: string): string => originOf(address) ?? address.trim();

/** What the card calls the other environment: where the address asked for leads, never a name it answers with. */
export const linkRequestTargetName = (
  item: Pick<LinkRequestItem, "url">,
  resolve: M = mFallback,
): string => (item.url === undefined ? resolve(msg("a machine")) : linkDestination(item.url));

/** A machine the user could link a thread's environment to. */
export interface LinkableMachine {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly machine: EnvironmentMachineKind;
  readonly connected: boolean;
  /** Found on the user's Noli Connect account rather than saved in this client. */
  readonly connectOnly: boolean;
  /** Whether the thread's environment already has a link to it. */
  readonly linked: boolean;
  /** `mesh://<instance>`: the linking server reaches the paired server through its own pairing. */
  readonly urls: ReadonlyArray<string>;
}

/**
 * The catalog's paired servers other than the thread's own, in catalog order, each at its
 * `mesh://` address: Noli Mesh is the only route a link takes. `links` are the thread
 * environment's; an expired one no longer counts as linked.
 */
export function linkableMachines(input: {
  readonly environments: ReadonlyArray<
    EnvironmentPresentation & { readonly environmentId: EnvironmentId }
  >;
  /** Null lists every machine, for a view that is not about one environment. */
  readonly threadEnvironmentId: EnvironmentId | null;
  readonly links: ReadonlyArray<Pick<PeerLinkSummary, "environmentId" | "status">>;
}): ReadonlyArray<LinkableMachine> {
  const linkedIds = new Set(
    input.links.flatMap((link) => (link.status === "expired" ? [] : [link.environmentId])),
  );
  return input.environments
    .filter((environment) => environment.environmentId !== input.threadEnvironmentId)
    .map((environment) => ({
      environmentId: environment.environmentId,
      label: environment.entry.target.label,
      machine: resolveEnvironmentMachineKind(environment.serverConfig),
      connected: environment.connection.phase === "connected",
      connectOnly: false,
      linked: linkedIds.has(environment.environmentId),
      urls: connectionRoutes(environment.entry).flatMap((route) => {
        const instanceId = meshInstanceId(route.target);
        return instanceId === null ? [] : [meshPeerLinkUrl(instanceId)];
      }),
    }))
    .filter((machine) => machine.urls.length > 0);
}

/** Whether a server lets a full-control Mesh controller answer a link request by linking itself. */
export const offersControllerLinkAnswers = (
  config: Pick<ServerConfig, "environment" | "managedPolicy"> | null | undefined,
): boolean =>
  offersMeshLinks(config) && config?.environment.capabilities.meshControllerLinkAnswers === true;

/**
 * The machine a controller's answer links: this client's own server, which opened the Mesh route
 * the thread's environment is reached through. Null when that environment is reached any other
 * way, or when the client has no server of its own (a phone only dials out).
 */
export function controllerLinkMachine(input: {
  readonly thread: EnvironmentPresentation | null;
  readonly local: (EnvironmentPresentation & { readonly environmentId: EnvironmentId }) | null;
}): LinkableMachine | null {
  const { thread, local } = input;
  if (
    thread === null ||
    local === null ||
    local.entry.target.environmentId === thread.entry.target.environmentId ||
    !connectionRoutes(thread.entry).some((route) => meshInstanceId(route.target) !== null)
  ) {
    return null;
  }
  return {
    environmentId: local.environmentId,
    label: local.entry.target.label,
    machine: resolveEnvironmentMachineKind(local.serverConfig),
    connected: local.connection.phase === "connected",
    connectOnly: false,
    // The server answers with a live link as it is; the client does not ask first.
    linked: false,
    // The server takes the address from the connection, never from the answer.
    urls: [],
  };
}

/** The words a card matches machines by: the agent's hint, else the host of an address it named. */
export const linkRequestHint = (item: Pick<LinkRequestItem, "hint" | "url">): string | undefined =>
  item.hint ?? (item.url === undefined ? undefined : (parsedUrl(item.url)?.hostname ?? item.url));

const words = (text: string) =>
  ` ${text
    .toLowerCase()
    .split(/[^\p{L}\p{N}]+/u)
    .join(" ")
    .trim()} `;
const NO_MATCH = 4;

/**
 * How well a machine's name matches the agent's hint, which is often the
 * user's own words ("my box"): exact, prefix, substring, then a hint that
 * names it among other words ("the box on hetzner").
 */
const hintRank = (label: string, hint: string) => {
  const name = label.trim().toLowerCase();
  const wanted = hint
    .trim()
    .toLowerCase()
    .replace(/^(?:my|our|the)\s+/, "");
  if (name === wanted) return 0;
  if (name.startsWith(wanted)) return 1;
  if (name.includes(wanted)) return 2;
  if (words(wanted).includes(words(name))) return 3;
  return NO_MATCH;
};

/** The machines best match for the agent's hint first, each rank in catalog order. */
export function rankMachinesByHint<T extends { readonly label: string }>(
  machines: ReadonlyArray<T>,
  hint: string | undefined,
): ReadonlyArray<T> {
  if (hint === undefined || hint.trim().length === 0) return machines;
  return machines
    .map((machine, index) => ({ machine, index, rank: hintRank(machine.label, hint) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map(({ machine }) => machine);
}

/** The machine a card opens on: the one it names, else the best match for its hint or address. */
export function linkRequestInitialMachine(
  item: Pick<LinkRequestItem, "environmentId" | "hint" | "url">,
  machines: ReadonlyArray<LinkableMachine>,
): EnvironmentId | null {
  // Beside an address, an id is what answered there on an older server: unauthenticated.
  if (item.environmentId !== undefined && item.url === undefined) {
    return machines.some((machine) => machine.environmentId === item.environmentId)
      ? item.environmentId
      : null;
  }
  const hint = linkRequestHint(item);
  if (hint === undefined) return null;
  const [best] = rankMachinesByHint(machines, hint);
  return best !== undefined && hintRank(best.label, hint) < NO_MATCH ? best.environmentId : null;
}

/** The machine choice for linking by an address typed in. */
export const ANOTHER_ADDRESS = "another-address";

/**
 * What a link request links: a machine from the client's catalog, or an address.
 * `urls` is empty when the client knows no direct address for the machine,
 * so the user types one.
 */
export type LinkRequestTarget =
  | { readonly kind: "none" }
  | {
      readonly kind: "machine";
      readonly environmentId: EnvironmentId;
      readonly label: string;
      readonly urls: ReadonlyArray<string>;
      readonly linked: boolean;
    }
  | { readonly kind: "address" };

/**
 * Anything can answer at an address as any machine, so an address the agent
 * gave is a machine only where this client already reaches that machine. Its
 * pairing code is minted for, and sent to, the client's own addresses alone.
 */
export function linkRequestTarget(
  item: Pick<LinkRequestItem, "environmentId" | "url">,
  machines: ReadonlyArray<LinkableMachine>,
  choice: string | null,
  resolve: M = mFallback,
): LinkRequestTarget {
  const asked = item.url === undefined ? undefined : originOf(item.url);
  // Two machines on separate networks can share a private address.
  const [reached, ...others] =
    asked === undefined
      ? []
      : machines.filter((machine) => machine.urls.some((url) => originOf(url) === asked));
  const chosen =
    item.url === undefined
      ? (item.environmentId ?? choice)
      : reached !== undefined && others.length === 0
        ? reached.environmentId
        : ANOTHER_ADDRESS;
  if (chosen === null) return { kind: "none" };
  if (chosen === ANOTHER_ADDRESS) return { kind: "address" };
  const machine = machines.find((candidate) => candidate.environmentId === chosen);
  return {
    kind: "machine",
    environmentId: machine?.environmentId ?? (chosen as EnvironmentId),
    label: machine?.label ?? linkRequestTargetName(item, resolve),
    urls: machine?.urls ?? [],
    linked: machine?.linked ?? false,
  };
}

/** What a link request card shows: the actions while pending, otherwise a one-line outcome. */
export type LinkRequestDisplay =
  | { readonly kind: "pending" }
  | { readonly kind: "pending-elsewhere"; readonly label: string }
  | {
      readonly kind: "answered";
      readonly outcome: "linked" | "declined" | "ended" | "failed";
      readonly label: string;
    };

/**
 * `visibility` is the projected row's: a request inherited from another
 * thread (a fork) can only be answered where it was asked. `accessLabel`
 * names an access level the way the client's access picker does.
 */
export function linkRequestDisplay(
  item: Pick<LinkRequestItem, "linkStatus" | "url" | "linkedLabel" | "linkedAccess" | "failure">,
  visibility: "local" | "inherited" | "synthetic",
  accessLabel: (access: AuthMcpClientAccess) => string,
  resolve: M = mFallback,
): LinkRequestDisplay {
  switch (item.linkStatus) {
    case "pending":
      return visibility === "local"
        ? { kind: "pending" }
        : {
            kind: "pending-elsewhere",
            label: resolve(msg("Waiting for an answer in the original thread")),
          };
    case "linked": {
      const target =
        item.linkedLabel ?? (item.url === undefined ? undefined : linkDestination(item.url));
      const access = item.linkedAccess === undefined ? undefined : accessLabel(item.linkedAccess);
      return {
        kind: "answered",
        outcome: "linked",
        label:
          access === undefined
            ? target === undefined
              ? resolve(msg("Linked a machine"))
              : resolve(msg`Linked ${{ target }}`)
            : target === undefined
              ? resolve(msg`Linked a machine · ${{ access }}`)
              : resolve(msg`Linked ${{ target }} · ${{ access }}`),
      };
    }
    case "declined":
      return { kind: "answered", outcome: "declined", label: resolve(msg("Declined")) };
    case "failed":
      return {
        kind: "answered",
        outcome: "failed",
        label:
          item.failure === undefined
            ? resolve(msg("Could not link: the other environment refused"))
            : resolve(msg`Could not link: ${{ failure: item.failure }}`),
      };
    case "cancelled":
      return { kind: "answered", outcome: "ended", label: resolve(msg("Request ended")) };
  }
}

/**
 * Builds the RPC payload for an answer. A paired server over Noli Mesh needs no code; an
 * address without one returns null, since the server rejects it.
 */
export function linkRequestAnswerInput(
  item: Pick<LinkRequestItem, "id" | "threadId">,
  answer:
    | {
        readonly type: "link";
        /** The machine picked, or an address typed in its place. */
        readonly target:
          | Pick<LinkableMachine, "environmentId" | "label" | "urls">
          | { readonly url: string };
        readonly access: AuthMcpClientAccess;
        readonly pairingCode?: string;
      }
    | { readonly type: "use-existing"; readonly environmentId: EnvironmentId }
    | { readonly type: "link-controller"; readonly access: AuthMcpClientAccess }
    | { readonly type: "decline" },
): PeerLinkRequestAnswerInput | null {
  const base = { threadId: item.threadId, turnItemId: item.id };
  if (answer.type !== "link") return { ...base, answer };
  const pairingCode = answer.pairingCode?.trim() ?? "";
  const code = pairingCode.length === 0 ? {} : { pairingCode };
  const { target } = answer;
  if ("url" in target) {
    const url = target.url.trim();
    if (url.length === 0 || pairingCode.length === 0) return null;
    return { ...base, answer: { type: "link", urls: [url], access: answer.access, pairingCode } };
  }
  const [first, ...rest] = target.urls;
  if (first === undefined) return null;
  if (pairingCode.length === 0 && target.urls.some((url) => meshPeerLinkInstanceId(url) === null)) {
    return null;
  }
  return {
    ...base,
    answer: {
      type: "link",
      environmentId: target.environmentId,
      label: target.label,
      urls: [first, ...rest],
      access: answer.access,
      ...code,
    },
  };
}

/** Failures whose message is written for the user and never echoes the request payload. */
const USER_FACING_FAILURE_TAGS = new Set([
  "PeerLinkRequestError",
  "EnvironmentAuthorizationError",
  "PeerPairingCodeError",
]);

/** What the card says when the thread's environment refuses a controller's answer. */
const controllerRefusal = (
  failure: object,
  environment: string,
  resolve: M,
): string | undefined => {
  if (!("_tag" in failure) || failure._tag !== "PeerLinkRequestError" || !("reason" in failure)) {
    return undefined;
  }
  switch (failure.reason) {
    case "not_a_controller":
      return resolve(
        msg`Only a machine with full control of ${{ environment }} over Noli Mesh can link itself to it.`,
      );
    case "controller_not_paired": {
      // A name that is not one safe word would change the command it is pasted into.
      const meshName =
        "meshName" in failure &&
        typeof failure.meshName === "string" &&
        /^(?!-)[\p{L}\p{N}._-]+$/u.test(failure.meshName)
          ? failure.meshName
          : "";
      return meshName === ""
        ? resolve(
            msg`Pair ${{ environment }} with this machine first: in a terminal on ${{ environment }}, run noli mesh discover, then noli mesh pair with this machine's name. Approve it here with full control, then confirm on ${{ environment }}.`,
          )
        : resolve(
            msg`Pair ${{ environment }} with this machine first: in a terminal on ${{ environment }}, run ${{ command: `noli mesh pair ${meshName}` }}. Approve it here with full control, then confirm on ${{ environment }}.`,
          );
    }
    case "mesh_unavailable":
      return resolve(msg`Noli Mesh is not answering on ${{ environment }}. Try again.`);
    default:
      return undefined;
  }
};

/**
 * Inline error copy for a failed answer. Only known errors pass their message
 * through: anything else (transport or encoding failures) gets the generic
 * copy, so the pairing code can never surface in the UI. `environment` names
 * the thread's environment in a refusal of a controller's answer.
 */
export function linkRequestFailureMessage(
  failure: unknown,
  resolve: M = mFallback,
  environment?: string,
): string {
  const refusal =
    typeof failure === "object" && failure !== null && environment !== undefined
      ? controllerRefusal(failure, environment, resolve)
      : undefined;
  if (refusal !== undefined) return refusal;
  if (
    typeof failure === "object" &&
    failure !== null &&
    "_tag" in failure &&
    typeof failure._tag === "string" &&
    USER_FACING_FAILURE_TAGS.has(failure._tag) &&
    "message" in failure &&
    typeof failure.message === "string" &&
    failure.message.trim().length > 0
  ) {
    return errorDisplayMessage(failure, resolve) ?? failure.message;
  }
  return resolve(msg("Could not answer the request. Try again."));
}
