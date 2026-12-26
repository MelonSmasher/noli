import {
  fallbackModelChain,
  type ModelSelection,
  type OrchestratorMcpModelRolesResult,
  resolveRoutingRole,
  ROUTING_ROLES,
  type RoutingPolicy,
  type RoutingRole,
  type ServerProvider,
} from "@noli/contracts";

const ROLE_LABELS: Record<RoutingRole, string> = {
  judge: "Judge",
  review: "Review",
  "council-1": "Council 1",
  "council-2": "Council 2",
  "council-3": "Council 3",
};

/**
 * Port of `role_view` (`noli:crates/noli-server/src/model_roles.rs`): every routing role as this
 * machine resolves it. An unset review uses the main model; any other unset role stays
 * unconfigured. A council seat has no fallbacks, so two seats never end up on one model; the judge has its own.
 */
export const roleView = (
  settings: {
    readonly defaultModelSelection: ModelSelection | null;
    readonly fallbackModelSelection: ModelSelection | null;
    readonly accountRouting: RoutingPolicy;
  },
  providers: ReadonlyArray<Pick<ServerProvider, "instanceId" | "displayName" | "models">>,
): OrchestratorMcpModelRolesResult => {
  const describe = (selection: ModelSelection) => {
    const provider = providers.find((candidate) => candidate.instanceId === selection.instanceId);
    return {
      providerInstanceId: selection.instanceId,
      model: selection.model,
      providerName: provider?.displayName ?? null,
      modelName: provider?.models.find((model) => model.slug === selection.model)?.name ?? null,
    };
  };
  const chain = fallbackModelChain(settings);
  const { judgeFallback } = settings.accountRouting.autoEffort;
  const judgeChain = judgeFallback === undefined ? [] : [judgeFallback];
  return {
    roles: ROUTING_ROLES.map((name) => {
      const resolved = resolveRoutingRole(
        settings.accountRouting,
        settings.defaultModelSelection,
        name,
      );
      if (resolved === undefined) {
        return {
          name,
          label: ROLE_LABELS[name],
          configured: false,
          selection: null,
          fallbacks: [],
        };
      }
      const { selection } = resolved;
      return {
        name,
        label: ROLE_LABELS[name],
        configured: true,
        ...(resolved.inherited ? { inheritedFrom: "default" as const } : {}),
        selection: {
          ...describe(selection),
          ...(selection.options === undefined ? {} : { options: [...selection.options] }),
        },
        fallbacks: (name.startsWith("council-") ? [] : name === "judge" ? judgeChain : chain)
          .filter(
            (fallback) =>
              fallback.instanceId !== selection.instanceId || fallback.model !== selection.model,
          )
          .map(describe),
      };
    }),
  };
};
