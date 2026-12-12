import type {
  EnvironmentId,
  ServerProvider,
  UsageJudgeSource,
  UsageSummary,
} from "@noli/contracts";
import { formatTokens } from "@noli/shared/usageFormat";
import { T, useGT, useLocale } from "gt-react";

import { useEnvironmentProviders } from "../../state/environments";
import { providerClients } from "../settings/providerDriverMeta";

const tokenTotal = (source: UsageJudgeSource) =>
  source.tokens.uncachedInputTokens +
  source.tokens.cachedInputTokens +
  source.tokens.cacheCreationTokens +
  source.tokens.outputTokens;

/**
 * The source as the rest of the app names it: the instance's display name (an account's label),
 * else its harness's name, with the model after it; the model alone when the instance is gone.
 */
export function judgeSourceName(
  source: Pick<UsageJudgeSource, "instanceId" | "model">,
  providers: ReadonlyArray<Pick<ServerProvider, "instanceId" | "driver" | "displayName">>,
): string | undefined {
  const provider = providers.find((candidate) => candidate.instanceId === source.instanceId);
  const name =
    provider === undefined
      ? undefined
      : (provider.displayName ?? providerClients.get(provider.driver)?.label ?? provider.driver);
  if (name === undefined) return source.model;
  return source.model === undefined ? name : `${name} · ${source.model}`;
}

/**
 * Judge calls (plan §6.7 item 6): the quick questions asked before a turn, which spend the
 * source's allowance but leave no transcript. One row per source, from every shown environment.
 */
export function UsageJudge({
  environments,
}: {
  readonly environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly summary: UsageSummary | null;
  }>;
}) {
  const gt = useGT();
  const locale = useLocale();
  const providersByEnvironment = useEnvironmentProviders();
  // A source can answer in several environments, so its key names the environment.
  const rows = environments.flatMap(({ environmentId, summary }) =>
    (summary?.judge ?? []).map((source) => ({
      key: [environmentId, source.instanceId, source.accountId, source.model].join(":"),
      name: judgeSourceName(source, providersByEnvironment.get(environmentId) ?? []),
      source,
    })),
  );
  if (rows.length === 0) return null;
  // Under 10 s with one decimal ("2.1 s"), whole seconds above.
  const tenths = new Intl.NumberFormat(locale, {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  });
  const whole = new Intl.NumberFormat(locale, { maximumFractionDigits: 0 });
  return (
    <section className="flex flex-col gap-2" aria-labelledby="usage-judge-heading">
      <h2 id="usage-judge-heading" className="text-sm font-medium text-foreground">
        <T context="usage section for judge calls">Judge</T>
      </h2>
      <table className="w-full text-sm tabular-nums">
        <thead className="text-left text-xs text-muted-foreground">
          <tr>
            <th className="py-1 font-normal">{gt`Source`}</th>
            <th className="py-1 text-right font-normal">{gt`Calls`}</th>
            <th className="py-1 text-right font-normal">{gt`Answered`}</th>
            <th className="py-1 text-right font-normal">{gt`Late`}</th>
            <th className="py-1 text-right font-normal">{gt`Failed`}</th>
            <th className="py-1 text-right font-normal">{gt`Average wait`}</th>
            <th className="py-1 text-right font-normal">{gt`Tokens`}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(({ key, name, source }) => (
            <tr key={key} className="border-t border-border">
              <td className="py-1">{name ?? gt`No source`}</td>
              <td className="py-1 text-right">{source.calls}</td>
              <td className="py-1 text-right">{source.outcomes.opinion}</td>
              <td className="py-1 text-right">{source.outcomes.late}</td>
              <td className="py-1 text-right">
                {source.outcomes.failed + source.outcomes.unreadable}
              </td>
              <td className="py-1 text-right">
                {gt`${{
                  seconds: (source.averageLatencyMs < 10_000 ? tenths : whole).format(
                    source.averageLatencyMs / 1000,
                  ),
                }} s`}
              </td>
              {/* Blank when no call's session reported tokens, as Antigravity's never do. */}
              <td className="py-1 text-right">
                {source.callsWithTokens === 0 ? null : formatTokens(tokenTotal(source), locale)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}
