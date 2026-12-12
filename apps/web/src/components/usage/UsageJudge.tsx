import type { UsageJudgeSource, UsageSummary } from "@noli/contracts";
import { formatTokens } from "@noli/shared/usageFormat";
import { T, useGT, useLocale } from "gt-react";

const tokenTotal = (source: UsageJudgeSource) =>
  source.tokens.uncachedInputTokens +
  source.tokens.cachedInputTokens +
  source.tokens.cacheCreationTokens +
  source.tokens.outputTokens;

/**
 * Judge calls (plan §6.7 item 6): the quick questions asked before a turn, which spend the
 * source's allowance but leave no transcript. One row per source, from every shown environment.
 */
export function UsageJudge({
  summaries,
}: {
  readonly summaries: ReadonlyArray<UsageSummary | null>;
}) {
  const gt = useGT();
  const locale = useLocale();
  // A source can answer in several environments, so its key names the environment's place.
  const rows = summaries.flatMap((summary, environment) =>
    (summary?.judge ?? []).map((source) => ({
      key: [environment, source.instanceId, source.accountId, source.model].join(":"),
      source,
    })),
  );
  if (rows.length === 0) return null;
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
          {rows.map(({ key, source }) => (
            <tr key={key} className="border-t border-border">
              <td className="py-1">
                {source.instanceId === undefined
                  ? gt`No source`
                  : `${source.instanceId}${source.model === undefined ? "" : ` · ${source.model}`}`}
              </td>
              <td className="py-1 text-right">{source.calls}</td>
              <td className="py-1 text-right">{source.outcomes.opinion}</td>
              <td className="py-1 text-right">{source.outcomes.late}</td>
              <td className="py-1 text-right">
                {source.outcomes.failed + source.outcomes.unreadable}
              </td>
              <td className="py-1 text-right">{gt`${{ ms: source.averageLatencyMs }} ms`}</td>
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
