import {
  EventId,
  NodeId,
  OrchestrationV2TurnItem,
  RuntimeRequestId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2RuntimeRequest,
  type OrchestrationV2ShellStreamItem,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2ThreadShell,
  type OrchestrationV2ThreadStreamItem,
} from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as DateTime from "effect/DateTime";
import * as Schema from "effect/Schema";

import {
  DOCKER_APPROVAL_ANSWERED_NOTICE,
  DOCKER_APPROVAL_WAITING_NOTICE,
  hideDockerApprovalsInShellStreamItem,
  hideDockerApprovalsInThreadStreamItem,
} from "./dockerApprovalsWire.ts";

const decodeTurnItem = Schema.decodeUnknownSync(OrchestrationV2TurnItem);
const at = DateTime.makeUnsafe("2026-12-01T00:00:00.000Z");
const threadId = ThreadId.make("thread-docker");
const nodeId = NodeId.make("node-docker");
const requestId = RuntimeRequestId.make("request-docker");

const dockerApproval = decodeTurnItem({
  id: TurnItemId.make("item-docker"),
  type: "approval_request",
  threadId,
  runId: null,
  nodeId,
  providerThreadId: null,
  providerTurnId: null,
  nativeItemRef: null,
  parentItemId: null,
  ordinal: 7,
  status: "waiting",
  title: "Docker",
  startedAt: at,
  completedAt: null,
  updatedAt: at,
  requestId,
  requestKind: "docker",
  docker: {
    operation: "container.create",
    resource: "postgres:16",
    breaks: [],
    source: "proxy",
    answers: ["allowOnce", "decline"],
  },
});
const providerApproval = decodeTurnItem({
  ...dockerApproval,
  id: TurnItemId.make("item-command"),
  requestId: RuntimeRequestId.make("request-command"),
  requestKind: "command",
  docker: undefined,
});
const dockerRequest = {
  id: requestId,
  nodeId,
  providerTurnId: null,
  nativeRequestRef: null,
  kind: "docker",
  status: "pending",
  responseCapability: { type: "server" },
  createdAt: at,
  resolvedAt: null,
} as unknown as OrchestrationV2RuntimeRequest;

// What an older client decodes: no Docker literal may reach it anywhere in a frame.
const carriesDocker = (value: unknown) =>
  /"(requestKind|kind)":"docker"|"type":"server"|"docker":/.test(JSON.stringify(value));

describe("Docker approvals for clients without the capability", () => {
  it("turns thread frames into notices and drops Docker runtime requests", () => {
    const projection = {
      runtimeRequests: [dockerRequest],
      turnItems: [dockerApproval, providerApproval],
      visibleTurnItems: [
        {
          position: 0,
          visibility: "local",
          sourceThreadId: threadId,
          sourceItemId: dockerApproval.id,
          item: dockerApproval,
        },
      ],
    } as unknown as OrchestrationV2ThreadProjection;
    const snapshot = hideDockerApprovalsInThreadStreamItem({
      kind: "snapshot",
      snapshotSequence: 3,
      projection,
    });
    if (snapshot?.kind !== "snapshot") throw new Error("expected a snapshot");
    expect(carriesDocker(snapshot)).toBe(false);
    expect(snapshot.projection.runtimeRequests).toEqual([]);
    const [notice, untouched] = snapshot.projection.turnItems;
    expect(notice).toMatchObject({
      id: dockerApproval.id,
      ordinal: 7,
      nodeId,
      type: "system_notice",
      status: "waiting",
      message: DOCKER_APPROVAL_WAITING_NOTICE,
    });
    expect(decodeTurnItem(notice)).toEqual(notice);
    expect(untouched).toBe(providerApproval);
    expect(snapshot.projection.visibleTurnItems[0]?.item).toBe(notice);

    const event = (payload: unknown, type: string): OrchestrationV2ThreadStreamItem =>
      ({
        kind: "event",
        sequence: 4,
        event: { id: EventId.make("event-docker"), threadId, occurredAt: at, type, payload },
      }) as OrchestrationV2ThreadStreamItem;
    expect(
      hideDockerApprovalsInThreadStreamItem(event(dockerRequest, "runtime-request.updated")),
    ).toBeUndefined();
    const answered = hideDockerApprovalsInThreadStreamItem(
      event({ ...dockerApproval, status: "completed", completedAt: at }, "turn-item.updated"),
    );
    expect(carriesDocker(answered)).toBe(false);
    expect(answered).toMatchObject({
      event: {
        payload: {
          type: "system_notice",
          status: "completed",
          message: DOCKER_APPROVAL_ANSWERED_NOTICE,
        },
      },
    });
    const providerEvent = event(providerApproval, "turn-item.updated");
    expect(hideDockerApprovalsInThreadStreamItem(providerEvent)).toBe(providerEvent);
  });

  it("leaves a pending Docker approval off shells", () => {
    const shell = {
      id: threadId,
      pendingRuntimeRequest: { id: requestId, kind: "docker", createdAt: at },
    } as unknown as OrchestrationV2ThreadShell;
    const item: OrchestrationV2ShellStreamItem = {
      kind: "thread.updated",
      sequence: 5,
      location: "active",
      thread: shell,
    };
    expect(hideDockerApprovalsInShellStreamItem(item)).toMatchObject({
      thread: { id: threadId, pendingRuntimeRequest: null },
    });
    const patched = hideDockerApprovalsInShellStreamItem({
      kind: "thread.patched",
      sequence: 6,
      location: "active",
      threadId,
      patch: { pendingRuntimeRequest: shell.pendingRuntimeRequest },
    } as OrchestrationV2ShellStreamItem);
    expect(carriesDocker(patched)).toBe(false);
  });
});

describe("Docker approval asks for clients without their capability", () => {
  const withAsks = decodeTurnItem({
    ...dockerApproval,
    docker: {
      ...(dockerApproval.type === "approval_request" ? dockerApproval.docker : {}),
      asks: [{ rule: "bindMounts", value: "/srv/fixtures" }],
    },
  });
  const frame = (payload: unknown): OrchestrationV2ThreadStreamItem =>
    ({
      kind: "event",
      sequence: 8,
      event: {
        id: EventId.make("event-asks"),
        threadId,
        occurredAt: at,
        type: "turn-item.updated",
        payload,
      },
    }) as OrchestrationV2ThreadStreamItem;

  it("keeps the row and leaves its asks off", () => {
    const shown = hideDockerApprovalsInThreadStreamItem(frame(withAsks), "rows");
    expect(JSON.stringify(shown)).not.toContain('"asks"');
    expect(shown).toMatchObject({
      event: { payload: { type: "approval_request", docker: { resource: "postgres:16" } } },
    });
  });

  it("sends a client that reads them the frame unchanged", () => {
    const item = frame(withAsks);
    expect(hideDockerApprovalsInThreadStreamItem(item, "asks")).toBe(item);
  });
});
