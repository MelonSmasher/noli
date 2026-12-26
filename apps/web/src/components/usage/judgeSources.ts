import type {
  EnvironmentId,
  ProviderDriverKind,
  ServerProvider,
  UsageJudgeSource,
  UsageSummary,
} from "@noli/contracts";
import { formatModelSlugName } from "@noli/shared/model";

import { providerClients } from "../settings/providerDriverMeta";

/** One source of judge calls over every machine that used it. */
export interface JudgeRow {
  readonly key: string;
  /** The account's label, else its harness's name; null when the instance is gone. */
  readonly account: string | null;
  readonly driver: ProviderDriverKind | null;
  readonly model: string | null;
  readonly calls: number;
  readonly answered: number;
  readonly late: number;
  readonly failed: number;
  readonly averageLatencyMs: number;
  /** Null when no call's session reported tokens, as Antigravity's never do. */
  readonly tokens: number | null;
}

const tokenTotal = ({ tokens }: UsageJudgeSource) =>
  tokens.uncachedInputTokens +
  tokens.cachedInputTokens +
  tokens.cacheCreationTokens +
  tokens.outputTokens;

/**
 * Judge calls by account and model. An account has the same instance id on every machine, so its
 * calls add up across the fleet, and the wait is averaged over calls, not over machines.
 */
export function judgeRows(
  environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly summary: Pick<UsageSummary, "judge"> | null;
  }>,
  providersByEnvironment: ReadonlyMap<
    EnvironmentId,
    ReadonlyArray<Pick<ServerProvider, "instanceId" | "driver" | "displayName">>
  >,
): JudgeRow[] {
  const rows = new Map<string, JudgeRow>();
  for (const { environmentId, summary } of environments) {
    for (const source of summary?.judge ?? []) {
      const provider = providersByEnvironment
        .get(environmentId)
        ?.find((candidate) => candidate.instanceId === source.instanceId);
      const key = JSON.stringify([
        source.instanceId ?? null,
        source.model === undefined ? null : formatModelSlugName(source.model),
      ]);
      const held = rows.get(key);
      const calls = (held?.calls ?? 0) + source.calls;
      rows.set(key, {
        key,
        account:
          held?.account ??
          (provider === undefined
            ? null
            : (provider.displayName ??
              providerClients.get(provider.driver)?.label ??
              provider.driver)),
        driver: held?.driver ?? provider?.driver ?? null,
        model: held?.model ?? source.model ?? null,
        calls,
        answered: (held?.answered ?? 0) + source.outcomes.opinion,
        late: (held?.late ?? 0) + source.outcomes.late,
        failed: (held?.failed ?? 0) + source.outcomes.failed + source.outcomes.unreadable,
        averageLatencyMs:
          calls === 0
            ? 0
            : ((held?.averageLatencyMs ?? 0) * (held?.calls ?? 0) +
                source.averageLatencyMs * source.calls) /
              calls,
        tokens:
          source.callsWithTokens === 0
            ? (held?.tokens ?? null)
            : (held?.tokens ?? 0) + tokenTotal(source),
      });
    }
  }
  return [...rows.values()].toSorted((left, right) => right.calls - left.calls);
}
