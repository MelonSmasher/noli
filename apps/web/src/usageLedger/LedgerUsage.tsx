import { useAtom } from "@effect/atom-react";
import { useState } from "react";
import {
  AccountId,
  AuthOrchestrationReadScope,
  accountInstanceId,
  type EnvironmentId,
  type FleetUsageCost,
  type FleetUsageCostKind,
  type FleetUsageGroupBy,
  type FleetUsageOverview,
  type FleetUsagePeriod,
  type FleetUsagePlanValue,
  type FleetUsagePlanValues,
  type FleetUsageSummary,
  ProviderDriverKind,
} from "@noli/contracts";
import { formatCount, formatTokens, formatUsd } from "@noli/shared/usageFormat";
import * as Schema from "effect/Schema";
import { msg, T, useGT, useLocale, useMessages } from "gt-react";

import { providerClients } from "../components/settings/providerDriverMeta";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../components/ui/select";
import { Skeleton } from "../components/ui/skeleton";
import { BrailleSparkline } from "../components/motion/BrailleSparkline";
import { observeResize } from "~/lib/observeResize";
import { Toggle, ToggleGroup } from "../components/ui/toggle-group";
import { useEnvironmentProviders } from "../state/environments";
import { useProjects, useThreadShells } from "../state/entities";
import { useEnvironmentQuery } from "../state/query";
import { useEnvironmentScope } from "../state/session";
import {
  LEDGER_USAGE_BUCKET,
  ledgerUsageGroupByAtom,
  ledgerUsageOverview,
  ledgerUsagePeriodAtom,
} from "./atoms";

const PERIOD_OPTIONS = [
  { value: "24h", label: msg("Past 24h") },
  { value: "7d", label: msg("7 days") },
  { value: "30d", label: msg("30 days") },
  { value: "90d", label: msg("90 days") },
  { value: "365d", label: msg("365 days") },
] as const satisfies ReadonlyArray<{ value: FleetUsagePeriod; label: string }>;

const GROUP_OPTIONS = [
  { value: "account", label: msg("Account") },
  { value: "model", label: msg("Model") },
  { value: "provider", label: msg("Provider") },
  { value: "project", label: msg("Project") },
  { value: "thread", label: msg("Thread") },
  { value: "machine", label: msg("Machine") },
] as const satisfies ReadonlyArray<{ value: FleetUsageGroupBy; label: string }>;

const isAccountId = Schema.is(AccountId);
const isProviderDriverKind = Schema.is(ProviderDriverKind);

/** Known input, cache and output tokens; null when the provider reported none of them. */
function tokenTotal(summary: FleetUsageSummary): number | null {
  const { uncachedInput, cachedInput, cacheWrite, output } = summary.tokens;
  const known = [uncachedInput, cachedInput, cacheWrite, output].filter((value) => value !== null);
  return known.length === 0 ? null : known.reduce((sum, value) => sum + value, 0);
}

function CostValue({ cost }: { readonly cost: FleetUsageCost | undefined }) {
  const gt = useGT();
  const locale = useLocale();
  if (cost === undefined) return null;
  if (cost.costMicros === null) return <span className="text-muted-foreground">{gt`Unknown`}</span>;
  const amount = formatUsd(cost.costMicros / 1_000_000, locale);
  return <span>{cost.partial ? gt`At least ${{ amount }}` : amount}</span>;
}

const costOf = (summary: FleetUsageSummary, kind: FleetUsageCostKind | null) =>
  summary.costs.find((cost) => cost.kind === kind);

function PlanValueText({
  value,
}: {
  readonly value: Pick<FleetUsagePlanValue, "monthlyPriceUsd" | "ratio" | "partial">;
}) {
  const gt = useGT();
  const locale = useLocale();
  if (value.monthlyPriceUsd === null) {
    return <span className="text-muted-foreground">{gt`No plan price set`}</span>;
  }
  const price = formatUsd(value.monthlyPriceUsd, locale);
  if (value.ratio === null) {
    return <span className="text-muted-foreground">{gt`Unknown value of ${{ price }}/mo`}</span>;
  }
  const ratio = new Intl.NumberFormat(locale, {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  }).format(value.ratio);
  return (
    <span>
      {value.partial
        ? gt`At least ${{ ratio }}x of ${{ price }}/mo`
        : gt`${{ ratio }}x of ${{ price }}/mo`}
    </span>
  );
}

/** What each subscription's turns would have cost at API prices, against its plan price. */
function PlanValues({
  planValues,
  accountLabelOf,
}: {
  readonly planValues: FleetUsagePlanValues;
  readonly accountLabelOf: (accountId: string) => string;
}) {
  const gt = useGT();
  return (
    <section className="flex flex-col gap-1 text-sm tabular-nums" aria-label={gt`Plan value`}>
      <h4 className="text-xs text-muted-foreground">{gt`Plan value`}</h4>
      <ul className="flex flex-col">
        {planValues.accounts.map((account) => (
          <li key={account.accountId} className="flex gap-4 py-0.5">
            <span className="min-w-0 truncate">{accountLabelOf(account.accountId)}</span>
            <span className="ms-auto shrink-0">
              <PlanValueText value={account} />
            </span>
          </li>
        ))}
        {planValues.total === null ? null : (
          <li className="flex gap-4 border-t border-border py-0.5">
            <span>{gt`All plans`}</span>
            <span className="ms-auto shrink-0">
              <PlanValueText value={planValues.total} />
            </span>
          </li>
        )}
      </ul>
    </section>
  );
}

/**
 * One machine's ledger: a totals strip, one row per group and turns per bucket. Unknown costs
 * read "Unknown" and partial ones "At least", never $0.
 */
export function LedgerUsageView({
  overview,
  labelOf,
  accountLabelOf,
}: {
  readonly overview: FleetUsageOverview;
  readonly labelOf: (key: string | null) => string;
  readonly accountLabelOf: (accountId: string) => string;
}) {
  const gt = useGT();
  const locale = useLocale();
  const { totals } = overview;
  const unattributed = costOf(totals, null) !== undefined;
  const tokens = tokenTotal(totals);
  if (totals.turns === 0) {
    return <p className="text-sm text-muted-foreground">{gt`No turns recorded in this period.`}</p>;
  }
  const maxTurns = Math.max(...overview.points.map((point) => point.turns));
  const rows = [
    ...overview.rows.map((row) => ({
      id: JSON.stringify(row.key),
      label: labelOf(row.key),
      summary: row,
    })),
    ...(overview.rest === null
      ? []
      : [
          {
            id: "rest",
            label: gt`${{ count: formatCount(overview.rest.groups, locale) }} more`,
            summary: overview.rest,
          },
        ]),
  ];
  return (
    <div className="flex flex-col gap-3">
      <dl className="flex flex-wrap gap-x-6 gap-y-2 text-sm tabular-nums">
        <div>
          <dt className="text-xs text-muted-foreground">{gt`Turns`}</dt>
          <dd className="font-chrome tabular-nums">{formatCount(totals.turns, locale)}</dd>
        </div>
        <div>
          <dt className="text-xs text-muted-foreground">{gt`Tokens`}</dt>
          <dd className="font-chrome tabular-nums">
            {tokens === null ? (
              <span className="text-muted-foreground">{gt`Unknown`}</span>
            ) : (
              formatTokens(tokens, locale)
            )}
          </dd>
        </div>
        <div>
          <dt className="text-xs text-muted-foreground">{gt`API charges`}</dt>
          <dd className="font-chrome tabular-nums">
            <CostValue cost={costOf(totals, "api_estimate")} />
          </dd>
        </div>
        <div>
          <dt className="text-xs text-muted-foreground">{gt`Subscription value`}</dt>
          <dd className="font-chrome tabular-nums">
            <CostValue cost={costOf(totals, "subscription_equiv")} />
          </dd>
        </div>
        {unattributed ? (
          <div>
            <dt className="text-xs text-muted-foreground">{gt`Unattributed`}</dt>
            <dd className="font-chrome tabular-nums">
              <CostValue cost={costOf(totals, null)} />
            </dd>
          </div>
        ) : null}
      </dl>
      {totals.incompleteUsageTurns > 0 ? (
        <p className="text-xs text-muted-foreground">
          {gt`${{ count: formatCount(totals.incompleteUsageTurns, locale) }} turns have incomplete token counts.`}
        </p>
      ) : null}
      {overview.planValues !== undefined && overview.planValues.accounts.length > 0 ? (
        <PlanValues planValues={overview.planValues} accountLabelOf={accountLabelOf} />
      ) : null}
      <LedgerTurnsTrace turns={overview.points.map((point) => point.turns)} max={maxTurns} />
      <table className="w-full text-sm tabular-nums [&_td:not(:first-child)]:font-chrome">
        <thead className="text-left font-chrome text-2xs text-muted-foreground">
          <tr>
            <th className="py-1 font-normal">{gt`Group`}</th>
            <th className="py-1 text-right font-normal">{gt`Turns`}</th>
            <th className="py-1 text-right font-normal">{gt`Tokens`}</th>
            <th className="py-1 text-right font-normal">{gt`API charges`}</th>
            <th className="py-1 text-right font-normal">{gt`Subscription value`}</th>
            {unattributed ? (
              <th className="py-1 text-right font-normal">{gt`Unattributed`}</th>
            ) : null}
          </tr>
        </thead>
        <tbody>
          {rows.map(({ id, label, summary }) => {
            const rowTokens = tokenTotal(summary);
            return (
              <tr key={id} className="border-t border-border">
                <td className="max-w-64 truncate py-1">{label}</td>
                <td className="py-1 text-right">{formatCount(summary.turns, locale)}</td>
                <td className="py-1 text-right">
                  {rowTokens === null ? (
                    <span className="text-muted-foreground">{gt`Unknown`}</span>
                  ) : (
                    formatTokens(rowTokens, locale)
                  )}
                </td>
                <td className="py-1 text-right">
                  <CostValue cost={costOf(summary, "api_estimate")} />
                </td>
                <td className="py-1 text-right">
                  <CostValue cost={costOf(summary, "subscription_equiv")} />
                </td>
                {unattributed ? (
                  <td className="py-1 text-right">
                    <CostValue cost={costOf(summary, null)} />
                  </td>
                ) : null}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

function LedgerUsageEnvironment({
  environmentId,
  period,
  groupBy,
}: {
  readonly environmentId: EnvironmentId;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}) {
  const gt = useGT();
  const m = useMessages();
  const query = useEnvironmentQuery(
    ledgerUsageOverview({
      environmentId,
      input: { period, groupBy, bucket: LEDGER_USAGE_BUCKET[period] },
    }),
    m,
  );
  const projects = useProjects();
  const threads = useThreadShells(groupBy === "thread");
  const providers = useEnvironmentProviders().get(environmentId) ?? [];
  const overview = query.data;
  if (query.error !== null && overview === null) {
    return <p className="text-sm text-muted-foreground">{query.error}</p>;
  }
  if (overview === null) return <Skeleton className="h-24 w-full" />;

  const accountLabelOf = (key: string): string => {
    const instanceId = isAccountId(key) ? accountInstanceId(key) : null;
    return providers.find((provider) => provider.instanceId === instanceId)?.displayName ?? key;
  };
  const labelOf = (key: string | null): string => {
    if (key === null) return gt`Not recorded`;
    switch (groupBy) {
      case "machine":
        return key === overview.localMachine ? gt`This machine` : key;
      case "project":
        return (
          projects.find((project) => project.environmentId === environmentId && project.id === key)
            ?.title ?? key
        );
      case "thread":
        return (
          threads.find((thread) => thread.environmentId === environmentId && thread.id === key)
            ?.title ?? key
        );
      case "account":
        return accountLabelOf(key);
      case "provider":
        return (isProviderDriverKind(key) ? providerClients.get(key)?.label : undefined) ?? key;
      case "model":
        return key;
    }
  };
  return <LedgerUsageView overview={overview} labelOf={labelOf} accountLabelOf={accountLabelOf} />;
}

/**
 * The per-turn ledger (who ran each turn, on which account, at what pinned cost) for each shown
 * environment. A supplement to the transcript usage above it.
 */
export function LedgerUsage({
  environments,
}: {
  readonly environments: ReadonlyArray<{
    readonly environmentId: EnvironmentId;
    readonly label: string;
  }>;
}) {
  const gt = useGT();
  const m = useMessages();
  const [period, setPeriod] = useAtom(ledgerUsagePeriodAtom);
  const [groupBy, setGroupBy] = useAtom(ledgerUsageGroupByAtom);
  const groupLabel = GROUP_OPTIONS.find((option) => option.value === groupBy)?.label;
  return (
    <section className="flex flex-col gap-3" aria-labelledby="usage-ledger-heading">
      <div className="flex flex-wrap items-center gap-2">
        <h2 id="usage-ledger-heading" className="me-auto text-sm font-medium text-foreground">
          <T context="usage section for the per-turn usage ledger">Ledger</T>
        </h2>
        <ToggleGroup
          aria-label={gt`Ledger period`}
          variant="segmented"
          value={[period]}
          onValueChange={(next) => {
            const value = PERIOD_OPTIONS.find((option) => option.value === next[0])?.value;
            if (value !== undefined) setPeriod(value);
          }}
        >
          {PERIOD_OPTIONS.map((option) => (
            <Toggle key={option.value} value={option.value}>
              {m(option.label)}
            </Toggle>
          ))}
        </ToggleGroup>
        <Select
          value={groupBy}
          onValueChange={(next) => {
            const value = GROUP_OPTIONS.find((option) => option.value === next)?.value;
            if (value !== undefined) setGroupBy(value);
          }}
        >
          <SelectTrigger aria-label={gt`Group by`} size="compact" className="w-auto min-w-0">
            <SelectValue>{groupLabel && m(groupLabel)}</SelectValue>
          </SelectTrigger>
          <SelectPopup align="end" alignItemWithTrigger={false}>
            {GROUP_OPTIONS.map((option) => (
              <SelectItem key={option.value} value={option.value}>
                {m(option.label)}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
      </div>
      {environments.map((environment) => (
        <LedgerUsageEnvironmentGate
          key={environment.environmentId}
          environmentId={environment.environmentId}
          label={environments.length > 1 ? environment.label : null}
          period={period}
          groupBy={groupBy}
        />
      ))}
    </section>
  );
}

function LedgerUsageEnvironmentGate({
  environmentId,
  label,
  period,
  groupBy,
}: {
  readonly environmentId: EnvironmentId;
  readonly label: string | null;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}) {
  const canRead = useEnvironmentScope(environmentId, AuthOrchestrationReadScope);
  if (!canRead) return null;
  return (
    <div className="flex flex-col gap-2">
      {label === null ? null : (
        <h3 className="text-xs font-medium text-muted-foreground">{label}</h3>
      )}
      <LedgerUsageEnvironment environmentId={environmentId} period={period} groupBy={groupBy} />
    </div>
  );
}

/** Turns per period as a braille sparkline, the same instrument as the usage chart. */
function LedgerTurnsTrace({ turns, max }: { turns: readonly number[]; max: number }) {
  const [size, setSize] = useState({ width: 0, height: 0 });
  const measure = (node: HTMLDivElement | null) => {
    if (!node) return;
    return observeResize(node, (entries) => {
      const box = entries.at(-1)?.contentRect;
      if (!box) return;
      const next = { width: Math.floor(box.width), height: Math.floor(box.height) };
      setSize((last) => (last.width === next.width && last.height === next.height ? last : next));
    });
  };
  return (
    <div ref={measure} className="relative h-10" aria-hidden="true">
      <BrailleSparkline
        width={size.width}
        height={size.height}
        rows={8}
        max={max}
        series={[{ key: "turns", color: "var(--instrument-lit)", values: turns }]}
      />
    </div>
  );
}
