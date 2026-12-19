import { CLIENT_CAPABILITIES_QUERY_PARAM, DOCKER_APPROVALS_CAPABILITY } from "@noli/contracts";
import type {
  OrchestrationV2DomainEvent,
  OrchestrationV2ProjectedTurnItem,
  OrchestrationV2RuntimeRequest,
  OrchestrationV2ShellStreamItem,
  OrchestrationV2ThreadProjection,
  OrchestrationV2ThreadShell,
  OrchestrationV2ThreadStreamItem,
  OrchestrationV2TurnItem,
} from "@noli/contracts";
import * as Result from "effect/Result";
import * as Stream from "effect/Stream";

/**
 * Docker approvals for a client that did not advertise `DOCKER_APPROVALS_CAPABILITY` (an older
 * app or peer). It would fail to decode them, so it never receives their runtime requests and
 * sees each approval as a notice (Noli rule 7). Callers skip all of this for capable clients.
 */

export const DOCKER_APPROVAL_WAITING_NOTICE =
  "A Docker request is waiting for an answer in an up-to-date Noli app.";
export const DOCKER_APPROVAL_ANSWERED_NOTICE =
  "A Docker request was answered in an up-to-date Noli app.";

export function acceptsDockerApprovals(params: URLSearchParams): boolean {
  return (
    params
      .get(CLIENT_CAPABILITIES_QUERY_PARAM)
      ?.split(",")
      .includes(DOCKER_APPROVALS_CAPABILITY) === true
  );
}

const isDockerRequest = (request: OrchestrationV2RuntimeRequest) =>
  request.kind === "docker" || request.responseCapability.type === "server";

export function hideDockerApprovalTurnItem(item: OrchestrationV2TurnItem): OrchestrationV2TurnItem {
  if (item.type !== "approval_request" || item.requestKind !== "docker") return item;
  const {
    type: _type,
    requestId: _requestId,
    requestKind: _requestKind,
    docker: _docker,
    prompt: _prompt,
    reason: _reason,
    fullAccessOverride: _fullAccessOverride,
    appName: _appName,
    pushHooks: _pushHooks,
    options: _options,
    ...base
  } = item;
  const waiting = item.status === "waiting";
  return {
    ...base,
    type: "system_notice",
    status: waiting ? "waiting" : "completed",
    level: waiting ? "warning" : "info",
    message: waiting ? DOCKER_APPROVAL_WAITING_NOTICE : DOCKER_APPROVAL_ANSWERED_NOTICE,
  };
}

function hideInProjectedItems<T extends OrchestrationV2ProjectedTurnItem>(
  rows: ReadonlyArray<T>,
  hide: (item: OrchestrationV2TurnItem) => OrchestrationV2TurnItem,
): ReadonlyArray<T> {
  let changed = false;
  const next = rows.map((row) => {
    const item = hide(row.item);
    if (item === row.item) return row;
    changed = true;
    return { ...row, item };
  });
  return changed ? next : rows;
}

export function hideDockerApprovalsInProjection(
  projection: OrchestrationV2ThreadProjection,
): OrchestrationV2ThreadProjection {
  // Shared so an item in both lists stays one object, as the wire projection leaves it.
  const hidden = new Map<OrchestrationV2TurnItem, OrchestrationV2TurnItem>();
  const hide = (item: OrchestrationV2TurnItem) => {
    const cached = hidden.get(item);
    if (cached !== undefined) return cached;
    const next = hideDockerApprovalTurnItem(item);
    if (next !== item) hidden.set(item, next);
    return next;
  };
  const turnItems = projection.turnItems.map(hide);
  const visibleTurnItems = hideInProjectedItems(projection.visibleTurnItems, hide);
  const hasDockerRequest = projection.runtimeRequests.some(isDockerRequest);
  if (hidden.size === 0 && !hasDockerRequest) return projection;
  return {
    ...projection,
    runtimeRequests: hasDockerRequest
      ? projection.runtimeRequests.filter((request) => !isDockerRequest(request))
      : projection.runtimeRequests,
    turnItems,
    visibleTurnItems,
  };
}

/** Undefined when the client must not receive the event at all. */
export function hideDockerApprovalsInEvent(
  event: OrchestrationV2DomainEvent,
): OrchestrationV2DomainEvent | undefined {
  if (event.type === "runtime-request.updated") {
    return isDockerRequest(event.payload) ? undefined : event;
  }
  if (event.type !== "turn-item.updated") return event;
  const payload = hideDockerApprovalTurnItem(event.payload);
  return payload === event.payload ? event : { ...event, payload };
}

export function hideDockerApprovalsInThreadStreamItem(
  item: OrchestrationV2ThreadStreamItem,
): OrchestrationV2ThreadStreamItem | undefined {
  switch (item.kind) {
    case "snapshot": {
      const projection = hideDockerApprovalsInProjection(item.projection);
      return projection === item.projection ? item : { ...item, projection };
    }
    case "event": {
      const event = hideDockerApprovalsInEvent(item.event);
      if (event === undefined) return undefined;
      return event === item.event ? item : { ...item, event };
    }
    default:
      return item;
  }
}

export const hideDockerApprovalsInThreadStream = <E, R>(
  stream: Stream.Stream<OrchestrationV2ThreadStreamItem, E, R>,
): Stream.Stream<OrchestrationV2ThreadStreamItem, E, R> =>
  Stream.filterMap(stream, (item) => {
    const hidden = hideDockerApprovalsInThreadStreamItem(item);
    return hidden === undefined ? Result.failVoid : Result.succeed(hidden);
  });

/** For history pages and transcripts: any value whose `items` are projected turn items. */
export function hideDockerApprovalsInItems<
  T extends { readonly items: ReadonlyArray<OrchestrationV2ProjectedTurnItem> },
>(value: T): T {
  const items = hideInProjectedItems(value.items, hideDockerApprovalTurnItem);
  return items === value.items ? value : { ...value, items };
}

export function hideDockerApprovalInShell(
  shell: OrchestrationV2ThreadShell,
): OrchestrationV2ThreadShell {
  return shell.pendingRuntimeRequest?.kind === "docker"
    ? { ...shell, pendingRuntimeRequest: null }
    : shell;
}

const hideInShells = (shells: ReadonlyArray<OrchestrationV2ThreadShell>) => {
  const next = shells.map(hideDockerApprovalInShell);
  return next.some((shell, index) => shell !== shells[index]) ? next : shells;
};

/** For shell snapshots and pages: `threads`, and `archivedThreads` where present. */
export function hideDockerApprovalsInShells<
  T extends {
    readonly threads: ReadonlyArray<OrchestrationV2ThreadShell>;
    readonly archivedThreads?: ReadonlyArray<OrchestrationV2ThreadShell>;
  },
>(value: T): T {
  const threads = hideInShells(value.threads);
  const archivedThreads =
    value.archivedThreads === undefined ? undefined : hideInShells(value.archivedThreads);
  if (threads === value.threads && archivedThreads === value.archivedThreads) return value;
  return {
    ...value,
    threads,
    ...(archivedThreads === undefined ? {} : { archivedThreads }),
  };
}

export function hideDockerApprovalsInShellStreamItem(
  item: OrchestrationV2ShellStreamItem,
): OrchestrationV2ShellStreamItem {
  switch (item.kind) {
    case "snapshot": {
      const snapshot = hideDockerApprovalsInShells(item.snapshot);
      return snapshot === item.snapshot ? item : { ...item, snapshot };
    }
    case "thread.updated": {
      const thread = hideDockerApprovalInShell(item.thread);
      return thread === item.thread ? item : { ...item, thread };
    }
    case "thread.patched":
      return item.patch.pendingRuntimeRequest?.kind === "docker"
        ? { ...item, patch: { ...item.patch, pendingRuntimeRequest: null } }
        : item;
    default:
      return item;
  }
}
