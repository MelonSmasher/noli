import type { EnvironmentId, UsageSummary } from "@noli/contracts";
import { formatCount, formatTokens } from "@noli/shared/usageFormat";
import { T, useGT, useLocale } from "gt-react";

import { useEnvironmentProvidersIgnoringCheckedAt } from "../../state/environments";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import { type JudgeRow, judgeRows } from "./judgeSources";
import { UsageModelName, UsageRowName } from "./UsageRowName";
import { modelsNamedAlike } from "./usageBreakdown";

function JudgeSourceName({ row, showId }: { readonly row: JudgeRow; readonly showId: boolean }) {
  const gt = useGT();
  if (row.model !== null) {
    return (
      <UsageModelName
        model={row.model}
        driver={row.driver ?? undefined}
        detail={[row.account, showId ? row.model : null].filter(Boolean).join(" · ")}
      />
    );
  }
  return (
    <UsageRowName
      icon={
        row.driver === null ? null : (
          <ProviderInstanceIcon
            standsFor="account"
            driverKind={row.driver}
            displayName={row.account ?? row.driver}
            iconClassName="size-3.5"
          />
        )
      }
      label={row.account ?? gt`No source`}
    />
  );
}

/**
 * Judge calls (plan §6.7 item 6): the quick questions asked before a turn, which spend the
 * source's allowance but leave no transcript. One row per source, added up over every shown
 * environment.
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
  const rows = judgeRows(environments, useEnvironmentProvidersIgnoringCheckedAt());
  const clashingModels = modelsNamedAlike(rows.flatMap((row) => row.model ?? []));
  if (rows.length === 0) return null;
  // Under 10 s with one decimal ("2.1 s"), whole seconds above.
  const tenths = new Intl.NumberFormat(locale, {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  });
  const whole = new Intl.NumberFormat(locale, { maximumFractionDigits: 0 });
  const head = "py-2 ps-4 text-right font-normal";
  const cell = "py-2 ps-4 text-right";
  return (
    <section className="@container flex flex-col gap-2">
      <h2 id="usage-judge-heading" className="text-base font-semibold text-foreground">
        <T context="usage section for judge calls">Judge</T>
      </h2>
      <div
        className="overflow-x-auto rounded-xs"
        role="region"
        tabIndex={0}
        aria-labelledby="usage-judge-heading"
      >
        <table className="w-full font-chrome text-chrome whitespace-nowrap tabular-nums">
          <thead className="text-xs text-muted-foreground">
            <tr className="border-b border-border">
              <th className="w-full py-2 text-left font-normal">{gt`Source`}</th>
              <th className={head}>{gt`Calls`}</th>
              <th className={head}>{gt`Answered`}</th>
              <th className={head}>{gt`Late`}</th>
              <th className={head}>{gt`Failed`}</th>
              <th className={head}>{gt`Average wait`}</th>
              <th className={head}>{gt`Tokens`}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.key} className="border-b border-border">
                <td className="py-2 font-sans text-sm">
                  <JudgeSourceName
                    row={row}
                    showId={row.model !== null && clashingModels.has(row.model)}
                  />
                </td>
                <td className={cell}>{formatCount(row.calls, locale)}</td>
                <td className={cell}>{formatCount(row.answered, locale)}</td>
                <td className={cell}>{formatCount(row.late, locale)}</td>
                <td className={cell}>{formatCount(row.failed, locale)}</td>
                <td className={cell}>
                  {gt`${{
                    seconds: (row.averageLatencyMs < 10_000 ? tenths : whole).format(
                      row.averageLatencyMs / 1000,
                    ),
                  }} s`}
                </td>
                <td className={cell}>
                  {row.tokens === null ? null : formatTokens(row.tokens, locale)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}
