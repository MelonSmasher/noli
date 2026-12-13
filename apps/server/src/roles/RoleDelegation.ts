import {
  type CommandId,
  type EnvironmentId,
  OrchestratorMcpFailure,
  type OrchestratorMcpDelegateTaskInput,
  type OrchestratorMcpTarget,
  resolveRoutingRole,
  type ServerProvider,
  type ThreadId,
} from "@noli/contracts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as Effect from "effect/Effect";

import { firstLineTitle } from "../mcp/firstLineTitle.ts";
import { roleView } from "../mcp/ModelRoles.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as RoleThreads from "./RoleThreads.ts";

const failure = (code: OrchestratorMcpFailure["code"], message: string) =>
  new OrchestratorMcpFailure({ code, message });

/** What a `delegate_task` call runs on and is called, and the mark its child needs before it runs. */
export interface RoleDelegationPlan {
  readonly target: OrchestratorMcpTarget | undefined;
  readonly title: string | undefined;
  /** Marks the child `commandId` will create read-only. Call it before dispatching. */
  readonly markChild: (
    commandId: CommandId,
    parentThreadId: ThreadId,
  ) => Effect.Effect<void, OrchestratorMcpFailure>;
}

/**
 * Routing roles for `delegate_task` and `noli_model_roles`. A role child runs on the role's model,
 * as `resolveRoutingRole` picks it, and read-only for its whole life: it is marked before its
 * first run, so no turn of it ever sees the thread unmarked.
 */
export const make = Effect.gen(function* () {
  const roles = yield* RoleThreads.RoleThreads;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const readSettings = serverSettings.getSettings.pipe(
    Effect.mapError(() => failure("orchestration_error", "Unable to read server settings.")),
  );

  const plan = Effect.fn("RoleDelegation.plan")(function* (
    input: OrchestratorMcpDelegateTaskInput,
    environmentId: EnvironmentId | undefined,
  ): Effect.fn.Return<RoleDelegationPlan, OrchestratorMcpFailure> {
    const title = firstLineTitle(input.title);
    const role = input.modelRole;
    if (role === undefined) {
      return { target: input.target, title, markChild: () => Effect.void };
    }
    if (environmentId !== undefined) {
      return yield* failure(
        "invalid_request",
        "`modelRole` names a model on this machine. Omit `target.environmentId`, or omit `modelRole` and pick that environment's provider and model.",
      );
    }
    if (
      input.target?.providerInstanceId !== undefined ||
      input.target?.driverKind !== undefined ||
      input.target?.model !== undefined
    ) {
      return yield* failure(
        "invalid_request",
        `Pass \`modelRole\` "${role}" or a target provider and model, not both.`,
      );
    }
    const settings = yield* readSettings;
    const resolved = resolveRoutingRole(
      settings.accountRouting,
      settings.defaultModelSelection,
      role,
    );
    if (resolved === undefined) {
      return yield* failure(
        "invalid_request",
        `The ${role} role is not configured. Tell the user to set it in Settings; do not substitute another model.`,
      );
    }
    const { selection } = resolved;
    const options = input.target?.options ?? selection.options;
    return {
      target: {
        ...input.target,
        providerInstanceId: selection.instanceId,
        model: selection.model,
        ...(options === undefined ? {} : { options }),
      },
      title:
        title ??
        `${role === "review" ? "Review" : `Council ${role.slice("council-".length)}`} · ${selection.model}`,
      markChild: (commandId, parentThreadId) =>
        roles
          .mark({
            threadId: IdAllocator.derive.delegatedTaskThread({ commandId }),
            role,
            parentThreadId,
          })
          .pipe(
            Effect.mapError(() =>
              failure("orchestration_error", "Unable to record the review task as read-only."),
            ),
          ),
    };
  });

  return {
    plan,
    modelRoles: Effect.fn("RoleDelegation.modelRoles")(function* (
      providers: ReadonlyArray<ServerProvider>,
    ) {
      return roleView(yield* readSettings, providers);
    }),
  };
});
