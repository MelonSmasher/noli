import { useAtom } from "@effect/atom-react";
import { type ReactNode, useId, useState } from "react";
import {
  AccountId,
  AuthOrchestrationReadScope,
  accountInstanceId,
  type EnvironmentId,
  type EnvironmentMachineKind,
  type FleetUsageBucket,
  type FleetUsageCost,
  type FleetUsageCostKind,
  type FleetUsageGroupBy,
  type FleetUsageOverview,
  type FleetUsagePeriod,
  type FleetUsagePlanValue,
  type FleetUsageSummary,
  ProviderDriverKind,
} from "@noli/contracts";
import { formatCount, formatTokens, formatUsd } from "@noli/shared/usageFormat";
import * as Schema from "effect/Schema";
import { msg, T, useGT, useLocale, useMessages } from "gt-react";
import { ArrowDownIcon, ChevronRightIcon, InfoIcon } from "lucide-react";

import { ProviderInstanceIcon } from "../components/chat/ProviderInstanceIcon";
import { EnvironmentMachineIcon } from "../components/EnvironmentMachineIcon";
import { BrailleMeter } from "../components/motion/BrailleMeter";
import { BrailleSparkline } from "../components/motion/BrailleSparkline";
import { providerClients } from "../components/settings/providerDriverMeta";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../components/ui/select";
import { Skeleton } from "../components/ui/skeleton";
import { Toggle, ToggleGroup } from "../components/ui/toggle-group";
import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";
import {
  useEnvironmentMachines,
  useEnvironmentProviders,
  usePrimaryEnvironmentId,
} from "../state/environments";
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

const REST_LINE = "rest";

/** Rows shown before the rest fold away; a fold always hides at least two. */
const LEDGER_VISIBLE_ROWS = 4;
/** Plan value meters stop here, so one busy account cannot flatten the others. */
const PLAN_METER_CAP = 2;
const PLAN_METER_CELLS = 12;
const DAY_MS = 24 * 60 * 60 * 1000;

const isAccountId = Schema.is(AccountId);
const isProviderDriverKind = Schema.is(ProviderDriverKind);

/** Known input, cache and output tokens; null when the provider reported none of them. */
function tokenTotal(summary: FleetUsageSummary): number | null {
  const { uncachedInput, cachedInput, cacheWrite, output } = summary.tokens;
  const known = [uncachedInput, cachedInput, cacheWrite, output].filter((value) => value !== null);
  return known.length === 0 ? null : known.reduce((sum, value) => sum + value, 0);
}

const costOf = (summary: FleetUsageSummary, kind: FleetUsageCostKind | null) =>
  summary.costs.find((cost) => cost.kind === kind);

type Amount = Pick<FleetUsageCost, "costMicros" | "partial">;

function Dim({ children }: { readonly children: ReactNode }) {
  return <span className="text-muted-foreground">{children}</span>;
}

function Absent() {
  return <Dim>–</Dim>;
}

/** A cost that is unknown reads "Unknown", a lower bound "≥", and an absent one a dash, never $0. */
function CostValue({ cost }: { readonly cost: Amount | undefined }) {
  const gt = useGT();
  const locale = useLocale();
  if (cost === undefined) return <Absent />;
  if (cost.costMicros === null) return <Dim>{gt`Unknown`}</Dim>;
  const amount = formatUsd(cost.costMicros / 1_000_000, locale);
  return <span>{cost.partial ? gt`≥${{ amount }}` : amount}</span>;
}

function TokenValue({ summary }: { readonly summary: FleetUsageSummary }) {
  const gt = useGT();
  const locale = useLocale();
  const tokens = tokenTotal(summary);
  return tokens === null ? <Dim>{gt`Unknown`}</Dim> : <span>{formatTokens(tokens, locale)}</span>;
}

type PlanFields = Pick<FleetUsagePlanValue, "monthlyPriceUsd" | "ratio" | "partial">;

function PlanPrice({ plan }: { readonly plan: PlanFields | null }) {
  const gt = useGT();
  const locale = useLocale();
  if (plan === null) return <Absent />;
  if (plan.monthlyPriceUsd === null) return <Dim>{gt`Not set`}</Dim>;
  return <span>{formatUsd(plan.monthlyPriceUsd, locale)}</span>;
}

/**
 * The value over the prorated plan price: a meter with a tick at 1× that stops at 2×, and the
 * uncapped multiple beside it.
 */
function PlanMultiple({ plan }: { readonly plan: PlanFields | null }) {
  const gt = useGT();
  const locale = useLocale();
  if (plan === null || plan.monthlyPriceUsd === null) return <Absent />;
  if (plan.ratio === null) return <Dim>{gt`Unknown`}</Dim>;
  const ratio = new Intl.NumberFormat(locale, {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  }).format(plan.ratio);
  return (
    <span className="inline-flex items-center justify-end gap-2.5 leading-none">
      <BrailleMeter
        value={(Math.min(plan.ratio, PLAN_METER_CAP) / PLAN_METER_CAP) * 100}
        cells={PLAN_METER_CELLS}
        mark={50}
        color="var(--foreground)"
      />
      <span data-ledger-multiple="">{plan.partial ? gt`≥${{ ratio }}×` : gt`${{ ratio }}×`}</span>
    </span>
  );
}

type AccountPresentation = {
  readonly label: string;
  readonly driver: ProviderDriverKind | null;
  readonly accentColor?: string | undefined;
};

function GroupName({
  label,
  driver,
  accentColor,
}: {
  readonly label: string;
  readonly driver: ProviderDriverKind | null;
  readonly accentColor?: string | undefined;
}) {
  const providerLabel = driver === null ? null : (providerClients.get(driver)?.label ?? driver);
  return (
    <span className="flex min-w-0 items-center gap-2">
      {driver === null ? null : (
        <span role="img" aria-label={providerLabel ?? undefined} className="inline-flex shrink-0">
          <ProviderInstanceIcon
            driverKind={driver}
            displayName={providerLabel ?? label}
            accentColor={accentColor}
            iconClassName="size-3.5"
          />
        </span>
      )}
      <span className="truncate">{label}</span>
    </span>
  );
}

/** One table row: a group, or an account's plan when the ledger is grouped by something else. */
type LedgerLine = {
  readonly id: string;
  readonly name: ReactNode;
  readonly turns: number;
  readonly summary: FleetUsageSummary | null;
  readonly subscription: Amount | undefined;
  readonly plan: PlanFields | null;
};

function foldLabel(
  gt: ReturnType<typeof useGT>,
  groupBy: FleetUsageGroupBy | "plans",
  count: string,
): string {
  switch (groupBy) {
    case "account":
    case "plans":
      return gt`${{ count }} more accounts`;
    case "model":
      return gt`${{ count }} more models`;
    case "provider":
      return gt`${{ count }} more providers`;
    case "project":
      return gt`${{ count }} more projects`;
    case "thread":
      return gt`${{ count }} more threads`;
    case "machine":
      return gt`${{ count }} more machines`;
  }
}

/**
 * Aligned rows, busiest first, the rest folded behind one control. `usage` adds the token and
 * charge columns, `plan` the price and value columns, and `total` the All plans row.
 */
function LedgerTable({
  lines,
  heading,
  groupBy,
  usage,
  unattributed,
  plan,
  total,
  label,
}: {
  readonly label: string;
  readonly lines: readonly LedgerLine[];
  readonly heading: string;
  readonly groupBy: FleetUsageGroupBy | "plans";
  readonly usage: boolean;
  readonly unattributed: boolean;
  readonly plan: boolean;
  readonly total: (PlanFields & { readonly valueMicros: number | null }) | null;
}) {
  const gt = useGT();
  const locale = useLocale();
  const [unfolded, setUnfolded] = useState(false);
  // The server's "N more groups" total can outweigh any one group, so it sits last, after the fold.
  const sorted = lines
    .filter((line) => line.id !== REST_LINE)
    .toSorted((a, b) => b.turns - a.turns);
  const rest = lines.filter((line) => line.id === REST_LINE);
  const folds = sorted.length > LEDGER_VISIBLE_ROWS + 1;
  const shown = folds && !unfolded ? sorted.slice(0, LEDGER_VISIBLE_ROWS) : sorted;
  const columns = 3 + (usage ? 2 : 0) + (unattributed ? 1 : 0) + (plan ? 2 : 0);
  const head = "py-2 ps-3 text-right font-normal first:ps-0 first:pe-3 first:text-left";
  const cell = "py-2 ps-3 text-right first:ps-0 first:pe-3 first:text-left";
  const renderRow = (line: LedgerLine) => (
    <tr key={line.id} className="border-b border-border">
      <td className={cn(cell, "font-sans text-sm")}>
        <div data-ledger-label="" className="truncate">
          {line.name}
        </div>
      </td>
      <td className={cell}>{formatCount(line.turns, locale)}</td>
      {usage ? (
        <>
          <td className={cell}>
            {line.summary === null ? <Absent /> : <TokenValue summary={line.summary} />}
          </td>
          <td className={cell}>
            <CostValue
              cost={line.summary === null ? undefined : costOf(line.summary, "api_estimate")}
            />
          </td>
        </>
      ) : null}
      <td className={cell}>
        <CostValue cost={line.subscription} />
      </td>
      {unattributed ? (
        <td className={cell}>
          <CostValue cost={line.summary === null ? undefined : costOf(line.summary, null)} />
        </td>
      ) : null}
      {plan ? (
        <>
          <td className={cell}>
            <PlanPrice plan={line.plan} />
          </td>
          <td className={cell}>
            <PlanMultiple plan={line.plan} />
          </td>
        </>
      ) : null}
    </tr>
  );
  return (
    // Focusable so the figures that scroll sideways on narrow screens stay reachable by keyboard.
    <div
      data-ledger-scroll=""
      role="region"
      tabIndex={0}
      aria-label={label}
      className="overflow-x-auto rounded-xs"
    >
      <table
        data-ledger-table=""
        className="w-full font-chrome text-chrome whitespace-nowrap tabular-nums"
      >
        <thead className="text-xs text-muted-foreground">
          <tr className="border-b border-border">
            <th className={head}>{heading}</th>
            <th className={head} aria-sort="descending">
              <span className="inline-flex items-center gap-1">
                {gt`Turns`}
                <ArrowDownIcon className="size-3" aria-hidden />
              </span>
            </th>
            {usage ? (
              <>
                <th className={head}>{gt`Tokens`}</th>
                <th className={head}>{gt`API charges`}</th>
              </>
            ) : null}
            <th className={head}>{gt`Subscription value`}</th>
            {unattributed ? <th className={head}>{gt`Unattributed`}</th> : null}
            {plan ? (
              <>
                <th className={head}>{gt`Plan / mo`}</th>
                <th className={head}>{gt`Plan value`}</th>
              </>
            ) : null}
          </tr>
        </thead>
        <tbody>
          {shown.map(renderRow)}
          {folds ? (
            <tr className="border-b border-border">
              <td colSpan={columns} className="py-1">
                <button
                  type="button"
                  aria-expanded={unfolded}
                  onClick={() => setUnfolded((open) => !open)}
                  className="inline-flex items-center gap-1.5 rounded-sm py-1 pe-1.5 text-xs text-muted-foreground hover:text-foreground"
                >
                  <ChevronRightIcon
                    className={cn("size-3.5 shrink-0", unfolded && "rotate-90")}
                    aria-hidden
                  />
                  {unfolded
                    ? gt`Show fewer`
                    : foldLabel(
                        gt,
                        groupBy,
                        formatCount(sorted.length - LEDGER_VISIBLE_ROWS, locale),
                      )}
                </button>
              </td>
            </tr>
          ) : null}
          {rest.map(renderRow)}
        </tbody>
        {plan && total !== null ? (
          <tfoot className="font-semibold">
            <tr>
              <td className={cn(cell, "pt-3 font-sans text-sm")}>{gt`All plans`}</td>
              <td colSpan={usage ? 3 : 1} />
              <td className={cn(cell, "pt-3")}>
                <CostValue cost={{ costMicros: total.valueMicros, partial: total.partial }} />
              </td>
              {unattributed ? <td className={cn(cell, "pt-3")} /> : null}
              <td className={cn(cell, "pt-3")}>
                <PlanPrice plan={total} />
              </td>
              <td className={cn(cell, "pt-3")}>
                <PlanMultiple plan={total} />
              </td>
            </tr>
          </tfoot>
        ) : null}
      </table>
    </div>
  );
}

const BUCKET_MS: Record<FleetUsageBucket, number> = {
  hour: 3_600_000,
  day: 86_400_000,
  week: 604_800_000,
};
// Weeks start on Monday, as the server buckets them: 1970-01-05 is the first Monday.
const FIRST_MONDAY_MS = 4 * 86_400_000;

function bucketStart(ms: number, bucket: FleetUsageBucket) {
  const offset = bucket === "week" ? FIRST_MONDAY_MS : 0;
  return Math.floor((ms - offset) / BUCKET_MS[bucket]) * BUCKET_MS[bucket] + offset;
}

/** Turns for every bucket in the period: the server sends only buckets with turns, so a quiet
 * stretch would otherwise close up and two bursts days apart would look continuous. */
function traceTurns(
  overview: Pick<FleetUsageOverview, "sinceMs" | "untilMs" | "points">,
  bucket: FleetUsageBucket,
): number[] {
  const byStart = new Map(overview.points.map((point) => [point.startMs, point.turns]));
  const last = bucketStart(Math.max(overview.sinceMs, overview.untilMs - 1), bucket);
  const turns: number[] = [];
  for (let at = bucketStart(overview.sinceMs, bucket); at <= last && turns.length < 400;) {
    turns.push(byStart.get(at) ?? 0);
    at += BUCKET_MS[bucket];
  }
  return turns;
}

/** Turns per bucket as a braille trace, the same instrument as the usage chart. */
function LedgerTurnsTrace({ turns }: { readonly turns: readonly number[] }) {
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
    <div ref={measure} className="relative h-7 w-full" aria-hidden="true">
      <BrailleSparkline
        width={size.width}
        height={size.height}
        rows={4}
        max={Math.max(1, ...turns)}
        series={[{ key: "turns", color: "var(--foreground)", values: turns }]}
      />
    </div>
  );
}

function SummaryStat({
  label,
  children,
}: {
  readonly label: string;
  readonly children: ReactNode;
}) {
  return (
    <div data-ledger-stat="" className="flex min-w-0 flex-col gap-1">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="text-sm font-semibold">{children}</dd>
    </div>
  );
}

function traceLabel(gt: ReturnType<typeof useGT>, bucket: FleetUsageBucket): string {
  switch (bucket) {
    case "hour":
      return gt`Turns / hour`;
    case "day":
      return gt`Turns / day`;
    case "week":
      return gt`Turns / week`;
  }
}

/**
 * One machine's ledger as a disclosure. Its summary row keeps the totals in view when folded;
 * the body lists each group with plan value joined by account. Unknown costs read "Unknown" and
 * lower bounds "≥", never $0.
 */
export function LedgerUsageView({
  overview,
  error = null,
  groupBy,
  bucket = "day",
  name,
  machine = "server",
  defaultOpen = true,
  labelOf,
  accountOf,
}: {
  readonly overview: FleetUsageOverview | null;
  readonly error?: string | null;
  readonly groupBy: FleetUsageGroupBy;
  readonly bucket?: FleetUsageBucket;
  readonly name: string;
  readonly machine?: EnvironmentMachineKind;
  readonly defaultOpen?: boolean;
  readonly labelOf: (key: string | null) => string;
  readonly accountOf: (accountId: string) => AccountPresentation;
}) {
  const gt = useGT();
  const locale = useLocale();
  const [open, setOpen] = useState(defaultOpen);
  const detailId = useId();
  const totals = overview?.totals ?? null;
  return (
    <div
      data-ledger-machine=""
      data-open={open || undefined}
      className="overflow-hidden rounded-xl border border-border"
    >
      <div data-ledger-summary="" className="relative bg-card px-4 py-3 font-chrome tabular-nums">
        <div data-ledger-name="" className="flex min-w-0 items-center">
          <button
            type="button"
            aria-expanded={open}
            aria-controls={detailId}
            onClick={() => setOpen((value) => !value)}
            className="flex min-w-0 items-center gap-2 font-sans text-sm font-medium text-foreground after:absolute after:inset-0"
          >
            <ChevronRightIcon
              className={cn("size-4 shrink-0 text-muted-foreground", open && "rotate-90")}
              aria-hidden
            />
            <EnvironmentMachineIcon kind={machine} className="size-4 shrink-0" aria-hidden />
            <span className="truncate">{name}</span>
          </button>
        </div>
        <div data-ledger-trace="" className="flex min-w-0 flex-col items-center gap-1">
          <span className="text-xs text-muted-foreground">{traceLabel(gt, bucket)}</span>
          {overview !== null ? (
            <LedgerTurnsTrace turns={traceTurns(overview, bucket)} />
          ) : error === null ? (
            <Skeleton className="h-7 w-full" />
          ) : (
            <Absent />
          )}
        </div>
        <dl className="contents">
          {[
            [gt`Turns`, totals === null ? null : formatCount(totals.turns, locale)],
            [gt`Tokens`, totals === null ? null : <TokenValue summary={totals} />],
            [
              gt`API charges`,
              totals === null ? null : <CostValue cost={costOf(totals, "api_estimate")} />,
            ],
            [
              gt`Subscription value`,
              totals === null ? null : <CostValue cost={costOf(totals, "subscription_equiv")} />,
            ],
            [gt`Unattributed`, totals === null ? null : <CostValue cost={costOf(totals, null)} />],
          ].map(([label, value]) => (
            <SummaryStat key={String(label)} label={String(label)}>
              {value ?? (error === null ? <Skeleton className="ms-auto h-4 w-14" /> : <Absent />)}
            </SummaryStat>
          ))}
        </dl>
      </div>
      {open ? (
        <div id={detailId} data-ledger-detail="" className="flex flex-col gap-3 px-4 pt-3 pb-3">
          {overview === null ? (
            error === null ? (
              <Skeleton className="h-24 w-full" />
            ) : (
              <p className="text-sm text-muted-foreground">{error}</p>
            )
          ) : (
            <LedgerDetail
              overview={overview}
              groupBy={groupBy}
              labelOf={labelOf}
              accountOf={accountOf}
              name={name}
            />
          )}
        </div>
      ) : null}
    </div>
  );
}

function LedgerDetail({
  overview,
  groupBy,
  labelOf,
  accountOf,
  name,
}: {
  readonly overview: FleetUsageOverview;
  readonly groupBy: FleetUsageGroupBy;
  readonly labelOf: (key: string | null) => string;
  readonly accountOf: (accountId: string) => AccountPresentation;
  readonly name: string;
}) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const { totals, planValues } = overview;
  if (totals.turns === 0) {
    return <p className="text-sm text-muted-foreground">{gt`No turns recorded in this period.`}</p>;
  }
  const unattributed = costOf(totals, null) !== undefined;
  const plans = planValues !== undefined && planValues.accounts.length > 0 ? planValues : null;
  const byAccount = groupBy === "account";
  const planOf = new Map(plans?.accounts.map((plan) => [plan.accountId, plan]));
  const nameOf = (key: string | null): ReactNode => {
    if (key !== null && byAccount) return <GroupName {...accountOf(key)} />;
    if (key !== null && groupBy === "provider" && isProviderDriverKind(key)) {
      return <GroupName label={labelOf(key)} driver={key} />;
    }
    return <span className="block truncate">{labelOf(key)}</span>;
  };
  const lines: LedgerLine[] = [
    ...overview.rows.map((row) => ({
      id: JSON.stringify(row.key),
      name: nameOf(row.key),
      turns: row.turns,
      summary: row,
      subscription: costOf(row, "subscription_equiv"),
      plan: (byAccount && row.key !== null ? planOf.get(row.key) : undefined) ?? null,
    })),
    ...(overview.rest === null
      ? []
      : [
          {
            id: REST_LINE,
            name: (
              <Dim>{gt`${{ count: formatCount(overview.rest.groups, locale) }} more groups`}</Dim>
            ),
            turns: overview.rest.turns,
            summary: overview.rest,
            subscription: costOf(overview.rest, "subscription_equiv"),
            plan: null,
          },
        ]),
  ];
  const groupHeading = GROUP_OPTIONS.find((option) => option.value === groupBy)?.label;
  const days = Math.max(1, Math.round((overview.untilMs - overview.sinceMs) / DAY_MS));
  const floors =
    totals.costs.some((cost) => cost.partial) ||
    (plans?.accounts.some((plan) => plan.partial) ?? false);
  return (
    <>
      {totals.incompleteUsageTurns > 0 || floors ? (
        <p className="flex items-start gap-2 text-sm text-muted-foreground">
          <InfoIcon className="mt-1 size-3.5 shrink-0" aria-hidden />
          <span className="flex flex-wrap gap-x-2">
            {totals.incompleteUsageTurns > 0 ? (
              <span>
                {gt`${{ count: formatCount(totals.incompleteUsageTurns, locale) }} turns have incomplete token counts.`}
              </span>
            ) : null}
            {floors ? <span>{gt`≥ means at least.`}</span> : null}
          </span>
        </p>
      ) : null}
      <LedgerTable
        label={name}
        lines={lines}
        heading={groupHeading ? m(groupHeading) : gt`Group`}
        groupBy={groupBy}
        usage
        unattributed={unattributed}
        plan={byAccount && plans !== null}
        total={byAccount ? (plans?.total ?? null) : null}
      />
      {plans !== null && !byAccount ? (
        <PlanValueDisclosure plans={plans} accountOf={accountOf} />
      ) : null}
      {plans !== null ? (
        <p className="flex items-center justify-end gap-2 text-xs text-muted-foreground">
          <BrailleMeter value={50} cells={2} mark={50} color="var(--foreground)" />
          {gt`1× is the ${{ days: formatCount(days, locale) }}-day plan price. Meters stop at 2×.`}
        </p>
      ) : null}
    </>
  );
}

/**
 * Plan value stays by account when the ledger groups by something else, so no plan price is
 * attributed to a model, project or provider.
 */
function PlanValueDisclosure({
  plans,
  accountOf,
}: {
  readonly plans: NonNullable<FleetUsageOverview["planValues"]>;
  readonly accountOf: (accountId: string) => AccountPresentation;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const detailId = useId();
  return (
    <section aria-label={gt`Plan value`} className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-chrome text-chrome tabular-nums">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={detailId}
          onClick={() => setOpen((value) => !value)}
          className="me-auto inline-flex items-center gap-1.5 rounded-sm py-1 pe-1.5 text-start font-sans text-sm font-medium @max-lg:basis-full"
        >
          <ChevronRightIcon
            className={cn("size-4 shrink-0 text-muted-foreground", open && "rotate-90")}
            aria-hidden
          />
          {gt`Plan value by account`}
        </button>
        {/* Open, the table's own All plans row carries the total. */}
        {plans.total === null || open ? null : (
          <>
            <span className="text-xs text-muted-foreground">{gt`All plans`}</span>
            <PlanMultiple plan={plans.total} />
          </>
        )}
      </div>
      {open ? (
        <div id={detailId}>
          <LedgerTable
            label={gt`Plan value by account`}
            lines={plans.accounts.map((plan) => ({
              id: plan.accountId,
              name: <GroupName {...accountOf(plan.accountId)} />,
              turns: plan.turns,
              summary: null,
              subscription: { costMicros: plan.valueMicros, partial: plan.partial },
              plan,
            }))}
            heading={gt`Account`}
            groupBy="plans"
            usage={false}
            unattributed={false}
            plan
            total={plans.total}
          />
        </div>
      ) : null}
    </section>
  );
}

function LedgerUsageEnvironment({
  environmentId,
  name,
  defaultOpen,
  period,
  groupBy,
}: {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly defaultOpen: boolean;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}) {
  const gt = useGT();
  const m = useMessages();
  const bucket = LEDGER_USAGE_BUCKET[period];
  const query = useEnvironmentQuery(
    ledgerUsageOverview({ environmentId, input: { period, groupBy, bucket } }),
    m,
  );
  const projects = useProjects();
  const threads = useThreadShells(groupBy === "thread");
  const providers = useEnvironmentProviders().get(environmentId) ?? [];
  const machine = useEnvironmentMachines().get(environmentId) ?? "server";
  const overview = query.data;

  const accountOf = (key: string): AccountPresentation => {
    const instanceId = isAccountId(key) ? accountInstanceId(key) : null;
    const provider = providers.find((entry) => entry.instanceId === instanceId);
    return {
      label: provider?.displayName ?? key,
      driver: provider?.driver ?? null,
      accentColor: provider?.accentColor,
    };
  };
  const labelOf = (key: string | null): string => {
    if (key === null) return gt`Not recorded`;
    switch (groupBy) {
      case "machine":
        return key === overview?.localMachine ? gt`This machine` : key;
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
        return accountOf(key).label;
      case "provider":
        return (isProviderDriverKind(key) ? providerClients.get(key)?.label : undefined) ?? key;
      case "model":
        return key;
    }
  };
  return (
    <LedgerUsageView
      overview={overview}
      error={overview === null ? query.error : null}
      groupBy={groupBy}
      bucket={bucket}
      name={name}
      machine={machine}
      defaultOpen={defaultOpen}
      labelOf={labelOf}
      accountOf={accountOf}
    />
  );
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
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const groupLabel = GROUP_OPTIONS.find((option) => option.value === groupBy)?.label;
  const periodLabel = PERIOD_OPTIONS.find((option) => option.value === period)?.label;
  return (
    <section data-ledger="" className="flex flex-col gap-3" aria-labelledby="usage-ledger-heading">
      <div className="flex flex-wrap items-center gap-2">
        <h2 id="usage-ledger-heading" className="me-auto text-base font-semibold text-foreground">
          <T context="usage section for the per-turn usage ledger">Ledger</T>
        </h2>
        <ToggleGroup
          className="hidden sm:flex"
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
          value={period}
          onValueChange={(next) => {
            const value = PERIOD_OPTIONS.find((option) => option.value === next)?.value;
            if (value !== undefined) setPeriod(value);
          }}
        >
          <SelectTrigger
            aria-label={gt`Ledger period`}
            size="compact"
            className="w-auto min-w-0 sm:hidden"
          >
            <SelectValue>{periodLabel && m(periodLabel)}</SelectValue>
          </SelectTrigger>
          <SelectPopup align="end" alignItemWithTrigger={false}>
            {PERIOD_OPTIONS.map((option) => (
              <SelectItem key={option.value} value={option.value}>
                {m(option.label)}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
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
      {environments.map((environment) => {
        const local = environment.environmentId === primaryEnvironmentId;
        return (
          <LedgerUsageEnvironmentGate
            key={environment.environmentId}
            environmentId={environment.environmentId}
            name={local ? gt`This machine` : environment.label}
            defaultOpen={local || environments.length === 1}
            period={period}
            groupBy={groupBy}
          />
        );
      })}
    </section>
  );
}

function LedgerUsageEnvironmentGate(props: {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly defaultOpen: boolean;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}) {
  const canRead = useEnvironmentScope(props.environmentId, AuthOrchestrationReadScope);
  if (!canRead) return null;
  return <LedgerUsageEnvironment {...props} />;
}
