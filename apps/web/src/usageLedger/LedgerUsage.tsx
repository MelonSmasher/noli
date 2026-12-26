import { useAtom, useAtomValue } from "@effect/atom-react";
import { threadKey } from "@noli/client-runtime/state/entities";
import {
  type FleetLedger,
  type FleetLedgerGroup,
  mergeLedgers,
} from "@noli/client-runtime/state/fleet-ledger";
import {
  buildProjectGroups,
  groupIconFallbacks,
  type ProjectGroup,
  selectProjectGroupingSettings,
} from "@noli/client-runtime/state/project-grouping";
import { formatConjunctionList } from "@noli/client-runtime/list-format";
import {
  AccountId,
  accountInstanceId,
  type EnvironmentId,
  type EnvironmentMachineKind,
  type FleetUsageBucket,
  type FleetUsageCost,
  type FleetUsageCostKind,
  type FleetUsageGroupBy,
  type FleetUsagePeriod,
  type FleetUsagePlanValue,
  type FleetUsageSummary,
  ProviderDriverKind,
  type ScopedThreadRef,
  ThreadId,
} from "@noli/contracts";
import { formatCount, formatTokens, formatUsd } from "@noli/shared/usageFormat";
import * as Schema from "effect/Schema";
import { msg, part, plural, T, useGT, useLocale, useMessages } from "gt-react";
import { ArrowDownIcon, ChevronRightIcon, InfoIcon } from "lucide-react";
import { type ReactNode, useId, useState } from "react";

import { ProviderInstanceIcon } from "../components/chat/ProviderInstanceIcon";
import { EnvironmentMachineIcon } from "../components/EnvironmentMachineIcon";
import { BrailleMeter } from "../components/motion/BrailleMeter";
import { BrailleSparkline } from "../components/motion/BrailleSparkline";
import { ProjectFavicon } from "../components/ProjectFavicon";
import { providerClients } from "../components/settings/providerDriverMeta";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../components/ui/select";
import { SharedTooltipTrigger } from "../components/ui/shared-tooltip";
import { Skeleton } from "../components/ui/skeleton";
import { Toggle, ToggleGroup } from "../components/ui/toggle-group";
import { UsageModelName, UsageRowName } from "../components/usage/UsageRowName";
import { modelsNamedAlike } from "../components/usage/usageBreakdown";
import { useClientSettings, usePrimarySettings } from "../hooks/useSettings";
import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";
import {
  useEnvironmentMachines,
  useEnvironmentProvidersIgnoringCheckedAt,
  usePrimaryEnvironmentId,
} from "../state/environments";
import { useProjects } from "../state/entities";
import {
  fleetLedgerAnswersAtom,
  LEDGER_USAGE_BUCKET,
  type LedgerThread,
  ledgerThreadsAtom,
  ledgerUsageGroupByAtom,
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
  { value: "project", label: msg("Project") },
  { value: "model", label: msg("Model") },
  { value: "account", label: msg("Account") },
  { value: "provider", label: msg("Provider") },
  { value: "thread", label: msg("Thread") },
  { value: "machine", label: msg("Machine") },
] as const satisfies ReadonlyArray<{ value: FleetUsageGroupBy; label: string }>;

const REST_LINE = "rest";
/** The one group of every project no longer in Noli; the NUL keeps it apart from real keys. */
const REMOVED_PROJECTS = "\0removed";

/** Rows shown before the rest fold away; a fold always hides at least two. */
const LEDGER_VISIBLE_ROWS = 8;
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
        color="var(--instrument-lit)"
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

function AccountName({ label, driver, accentColor }: AccountPresentation) {
  const providerLabel = driver === null ? null : (providerClients.get(driver)?.label ?? driver);
  return (
    <UsageRowName
      icon={
        driver === null ? null : (
          <span
            // The harness is news only where the label is not its own name.
            {...(providerLabel === label
              ? { "aria-hidden": true }
              : { role: "img", "aria-label": providerLabel ?? undefined })}
            className="inline-flex shrink-0"
          >
            <ProviderInstanceIcon
              standsFor="account"
              driverKind={driver}
              displayName={providerLabel ?? label}
              accentColor={accentColor}
              iconClassName="size-3.5"
            />
          </span>
        )
      }
      label={label}
    />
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

const ledgerFolds = (rows: number) => rows > LEDGER_VISIBLE_ROWS + 1;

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
  unfolded,
  onUnfoldedChange,
}: {
  readonly label: string;
  readonly lines: readonly LedgerLine[];
  readonly heading: string;
  readonly groupBy: FleetUsageGroupBy | "plans";
  readonly usage: boolean;
  readonly unattributed: boolean;
  readonly plan: boolean;
  readonly total: (PlanFields & { readonly valueMicros: number | null }) | null;
  readonly unfolded: boolean;
  readonly onUnfoldedChange: (unfolded: boolean) => void;
}) {
  const gt = useGT();
  const locale = useLocale();
  // The server's "N more groups" total can outweigh any one group, so it sits last, after the fold.
  const sorted = lines
    .filter((line) => line.id !== REST_LINE)
    .toSorted((a, b) => b.turns - a.turns);
  const rest = lines.filter((line) => line.id === REST_LINE);
  const folds = ledgerFolds(sorted.length);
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
                  onClick={() => onUnfoldedChange(!unfolded)}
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
  overview: Pick<FleetLedger, "sinceMs" | "untilMs" | "points">,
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
        series={[{ key: "turns", color: "var(--info)", values: turns }]}
      />
    </div>
  );
}

function SummaryStat({
  label,
  className,
  children,
}: {
  readonly label: string;
  readonly className?: string;
  readonly children: ReactNode;
}) {
  return (
    <div data-ledger-stat="" className={cn("flex min-w-0 flex-col gap-1", className)}>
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

interface LedgerMachine {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly kind: EnvironmentMachineKind;
}

/** The machines the totals count: one by its name, several by their icons. */
function CountedMachines({ machines }: { readonly machines: ReadonlyArray<LedgerMachine> }) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const [only] = machines;
  if (only !== undefined && machines.length === 1) {
    return (
      <span className="flex min-w-0 items-center gap-2">
        <EnvironmentMachineIcon kind={only.kind} className="size-4 shrink-0" aria-hidden />
        <span className="truncate">{only.name}</span>
      </span>
    );
  }
  const count = formatCount(machines.length, locale);
  return (
    <>
      <span className="truncate">
        {gt`${plural(
          { n: machines.length },
          { one: part`${{ count }} machine`, other: part`${{ count }} machines` },
        )}`}
      </span>
      <span
        role="img"
        aria-label={formatConjunctionList(
          machines.map((machine) => machine.name),
          locale,
          m,
        )}
        className="flex h-4 flex-wrap items-center gap-2 overflow-hidden text-muted-foreground"
      >
        {machines.map((machine) => (
          <SharedTooltipTrigger
            key={machine.environmentId}
            render={<span className="inline-flex" />}
            label={machine.name}
          >
            <EnvironmentMachineIcon kind={machine.kind} className="size-4 shrink-0" aria-hidden />
          </SharedTooltipTrigger>
        ))}
      </span>
    </>
  );
}

/**
 * The ledger of every counted machine as one: the totals, then one table of what they went to,
 * with plan value joined by account. Unknown costs read "Unknown" and lower bounds "≥", never $0,
 * and a machine left out, or counted from an earlier answer, is named.
 */
export function LedgerUsageView({
  ledger,
  machines,
  missing = [],
  stale = [],
  busy = false,
  groupBy,
  bucket = "day",
  nameOf,
  accountOf,
  unfolded = false,
  onUnfoldedChange = () => {},
}: {
  /** Null until a machine answers. */
  readonly ledger: FleetLedger | null;
  readonly machines: ReadonlyArray<LedgerMachine>;
  /** Names of the machines the totals leave out. */
  readonly missing?: ReadonlyArray<string>;
  /** Names of the machines counted from an earlier answer. */
  readonly stale?: ReadonlyArray<string>;
  /** More machines are still answering, so the figures will grow. */
  readonly busy?: boolean;
  readonly groupBy: FleetUsageGroupBy;
  readonly bucket?: FleetUsageBucket;
  readonly nameOf: (group: FleetLedgerGroup) => ReactNode;
  readonly accountOf: (accountId: string) => AccountPresentation;
  readonly unfolded?: boolean;
  readonly onUnfoldedChange?: (unfolded: boolean) => void;
}) {
  const gt = useGT();
  const locale = useLocale();
  const totals = ledger?.totals ?? null;
  const settling = cn("transition-opacity", busy && ledger !== null && "opacity-40 delay-150");
  return (
    <div
      data-ledger-fleet=""
      aria-busy={busy}
      className="overflow-hidden rounded-xl border border-border"
    >
      <div data-ledger-summary="" className="bg-card px-4 py-3 font-chrome tabular-nums">
        <div
          data-ledger-name=""
          className="flex min-w-0 flex-col gap-1 font-sans text-sm font-medium text-foreground"
        >
          {machines.length > 0 ? (
            <CountedMachines machines={machines} />
          ) : (
            <Skeleton className="h-4 w-24" />
          )}
        </div>
        <div
          data-ledger-trace=""
          className={cn("flex min-w-0 flex-col items-center gap-1", settling)}
        >
          <span className="text-xs text-muted-foreground">{traceLabel(gt, bucket)}</span>
          {ledger !== null ? (
            <LedgerTurnsTrace turns={traceTurns(ledger, bucket)} />
          ) : (
            <Skeleton className="h-7 w-full" />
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
            <SummaryStat key={String(label)} label={String(label)} className={settling}>
              {value ?? <Skeleton className="ms-auto h-4 w-14" />}
            </SummaryStat>
          ))}
        </dl>
      </div>
      <div className={cn("flex flex-col gap-3 px-4 pt-3 pb-3", settling)}>
        {ledger === null ? (
          <Skeleton className="h-24 w-full" />
        ) : (
          <LedgerDetail
            ledger={ledger}
            missing={missing}
            stale={stale}
            groupBy={groupBy}
            nameOf={nameOf}
            accountOf={accountOf}
            unfolded={unfolded}
            onUnfoldedChange={onUnfoldedChange}
          />
        )}
      </div>
    </div>
  );
}

function LedgerDetail({
  ledger,
  missing,
  stale,
  groupBy,
  nameOf,
  accountOf,
  unfolded,
  onUnfoldedChange,
}: {
  readonly ledger: FleetLedger;
  readonly missing: ReadonlyArray<string>;
  readonly stale: ReadonlyArray<string>;
  readonly groupBy: FleetUsageGroupBy;
  readonly nameOf: (group: FleetLedgerGroup) => ReactNode;
  readonly accountOf: (accountId: string) => AccountPresentation;
  readonly unfolded: boolean;
  readonly onUnfoldedChange: (unfolded: boolean) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const { totals, planValues } = ledger;
  const unattributed = costOf(totals, null) !== undefined;
  const plans = planValues !== undefined && planValues.accounts.length > 0 ? planValues : null;
  const byAccount = groupBy === "account";
  const planOf = new Map(plans?.accounts.map((plan) => [plan.accountId, plan]));
  const lines: LedgerLine[] = [
    ...ledger.groups.map((group) => ({
      id: JSON.stringify(group.key),
      name:
        group.key === null ? <UsageRowName icon={null} label={gt`Not recorded`} /> : nameOf(group),
      turns: group.turns,
      summary: group,
      subscription: costOf(group, "subscription_equiv"),
      plan: (byAccount && group.key !== null ? planOf.get(group.key) : undefined) ?? null,
    })),
    ...(ledger.rest === null
      ? []
      : [
          {
            id: REST_LINE,
            name: (
              <UsageRowName
                icon={null}
                label={
                  <Dim>{gt`${{ count: formatCount(ledger.rest.groups, locale) }} more groups`}</Dim>
                }
              />
            ),
            turns: ledger.rest.turns,
            summary: ledger.rest,
            subscription: costOf(ledger.rest, "subscription_equiv"),
            plan: null,
          },
        ]),
  ];
  const groupHeading = GROUP_OPTIONS.find((option) => option.value === groupBy)?.label;
  const days = Math.max(1, Math.round(ledger.periodMs / DAY_MS));
  const floors =
    totals.costs.some((cost) => cost.partial) ||
    (plans?.accounts.some((plan) => plan.partial) ?? false);
  const notes = [
    missing.length > 0
      ? gt`Totals leave out ${{ machines: formatConjunctionList(missing, locale, m) }}.`
      : null,
    stale.length > 0
      ? gt`Showing the last known figures for ${{ machines: formatConjunctionList(stale, locale, m) }}.`
      : null,
    totals.incompleteUsageTurns > 0
      ? gt`${{ count: formatCount(totals.incompleteUsageTurns, locale) }} turns have incomplete token counts.`
      : null,
    floors ? gt`≥ means at least.` : null,
  ].filter((note) => note !== null);
  return (
    <>
      {notes.length > 0 ? (
        <p className="flex items-start gap-2 text-sm text-muted-foreground">
          <InfoIcon className="mt-1 size-3.5 shrink-0" aria-hidden />
          <span className="flex flex-wrap gap-x-2">
            {notes.map((note) => (
              <span key={note}>{note}</span>
            ))}
          </span>
        </p>
      ) : null}
      {totals.turns === 0 ? (
        <p className="text-sm text-muted-foreground">{gt`No turns recorded in this period.`}</p>
      ) : (
        <LedgerTable
          label={gt`Ledger`}
          lines={lines}
          heading={groupHeading ? m(groupHeading) : gt`Group`}
          groupBy={groupBy}
          usage
          unattributed={unattributed}
          plan={byAccount && plans !== null}
          total={byAccount ? (plans?.total ?? null) : null}
          unfolded={unfolded}
          onUnfoldedChange={onUnfoldedChange}
        />
      )}
      {plans !== null && !byAccount ? (
        <PlanValueDisclosure plans={plans} accountOf={accountOf} />
      ) : null}
      {plans !== null ? (
        <p className="flex items-center justify-end gap-2 text-xs text-muted-foreground">
          <BrailleMeter value={50} cells={2} mark={50} color="var(--instrument-lit)" />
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
  readonly plans: NonNullable<FleetLedger["planValues"]>;
  readonly accountOf: (accountId: string) => AccountPresentation;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const [unfolded, setUnfolded] = useState(false);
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
              name: <AccountName {...accountOf(plan.accountId)} />,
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
            unfolded={unfolded}
            onUnfoldedChange={setUnfolded}
          />
        </div>
      ) : null}
    </section>
  );
}

/** Names what the ledger groups by, as the rest of the app shows it. */
function useLedgerNames(groupBy: FleetUsageGroupBy, machines: ReadonlyArray<LedgerMachine>) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const projects = useProjects();
  const groupingSettings = useClientSettings(selectProjectGroupingSettings);
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const providersByEnvironment = useEnvironmentProvidersIgnoringCheckedAt();
  const machineOf = new Map(machines.map((machine) => [machine.environmentId, machine]));
  // The sidebar's own grouping, so a project here is the project there.
  const projectGroups = new Map<string, ProjectGroup>(
    buildProjectGroups(
      {
        projects,
        settings: groupingSettings,
        preferredEnvironmentId: primaryEnvironmentId,
        groupScratchProjects: true,
      },
      m,
    ).flatMap((group) =>
      group.memberProjectRefs.map(
        (ref) => [`${ref.environmentId}\0${ref.projectId}`, group] as const,
      ),
    ),
  );
  const projectGroupOf = (environmentId: EnvironmentId, projectId: string) =>
    projectGroups.get(`${environmentId}\0${projectId}`);

  const accountOf = (key: string): AccountPresentation => {
    const instanceId = isAccountId(key) ? accountInstanceId(key) : null;
    for (const { environmentId } of machines) {
      const provider = providersByEnvironment
        .get(environmentId)
        ?.find((entry) => entry.instanceId === instanceId);
      if (provider !== undefined) {
        return {
          label:
            provider.displayName ?? providerClients.get(provider.driver)?.label ?? provider.driver,
          driver: provider.driver,
          accentColor: provider.accentColor,
        };
      }
    }
    return { label: gt`Removed account`, driver: null };
  };

  /** Which machines a row is from, once there is more than one it could be. */
  const whereabouts = ({ environmentIds }: FleetLedgerGroup): string | null => {
    const [only] = environmentIds;
    if (machines.length < 2 || only === undefined) return null;
    if (environmentIds.length === 1) return machineOf.get(only)?.name ?? null;
    const count = formatCount(environmentIds.length, locale);
    return gt`${plural(
      { n: environmentIds.length },
      { one: part`${{ count }} machine`, other: part`${{ count }} machines` },
    )}`;
  };

  const groupKeyOf = (environmentId: EnvironmentId, key: string | null): string | null => {
    if (groupBy === "machine") return environmentId;
    if (key === null) return null;
    switch (groupBy) {
      case "project":
        return projectGroupOf(environmentId, key)?.key ?? REMOVED_PROJECTS;
      case "thread":
        return threadKey({ environmentId, threadId: ThreadId.make(key) });
      case "model":
      case "account":
      case "provider":
        return key;
    }
  };

  const projectIcon = (group: ProjectGroup | undefined) =>
    group === undefined ? null : (
      <ProjectFavicon
        project={group.representative}
        fallbackProjects={groupIconFallbacks(
          group.members.map((member) => member.project),
          group.representative,
        )}
        monogramTitle={group.label}
      />
    );

  return { accountOf, groupKeyOf, machineOf, projectGroupOf, projectIcon, whereabouts };
}

type LedgerNames = ReturnType<typeof useLedgerNames>;

function LedgerThreadName({
  thread,
  names,
  environmentId,
  detail,
}: {
  readonly thread: LedgerThread | undefined;
  readonly names: LedgerNames;
  readonly environmentId: EnvironmentId;
  readonly detail: string | null;
}) {
  const gt = useGT();
  if (thread === undefined || thread.state === "loading") {
    return <UsageRowName icon={null} label={<Skeleton className="h-4 w-40" />} />;
  }
  if (thread.state === "known") {
    const project =
      thread.projectId === null ? undefined : names.projectGroupOf(environmentId, thread.projectId);
    return (
      <UsageRowName
        icon={
          project === undefined ? null : (
            <span role="img" aria-label={project.label} className="inline-flex">
              {names.projectIcon(project)}
            </span>
          )
        }
        label={thread.title}
        detail={detail}
      />
    );
  }
  return (
    <UsageRowName
      icon={null}
      label={
        <Dim>
          {thread.state === "deleted"
            ? gt`Deleted thread`
            : thread.state === "hidden"
              ? gt`Hidden thread`
              : gt`Older thread`}
        </Dim>
      }
      detail={detail}
    />
  );
}

/** The merged ledger and its row names, once the machines and their grouping are known. */
function FleetLedgerPanel({
  machines,
  period,
  groupBy,
}: {
  /** Every machine asked, the primary first. */
  readonly machines: ReadonlyArray<LedgerMachine>;
  readonly period: FleetUsagePeriod;
  readonly groupBy: FleetUsageGroupBy;
}) {
  const gt = useGT();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const [unfolded, setUnfolded] = useState(false);
  const planPrices = usePrimarySettings((settings) => settings.accountPlanPrices);
  const { answers, waiting, missing, stale } = useAtomValue(
    fleetLedgerAnswersAtom({
      environmentIds: machines.map((machine) => machine.environmentId),
      period,
      groupBy,
    }),
  );
  const names = useLedgerNames(groupBy, machines);
  const ledger = mergeLedgers(answers, names.groupKeyOf, planPrices);
  const groups = ledger?.groups ?? [];
  const refs = groupBy === "thread" ? groups.flatMap(threadRefOf) : [];
  // Read apart, so unfolding keeps the titles already on screen while it asks for the rest.
  const firstThreads = useAtomValue(ledgerThreadsAtom(refs.slice(0, LEDGER_VISIBLE_ROWS)));
  const moreThreads = useAtomValue(
    ledgerThreadsAtom(
      unfolded || !ledgerFolds(groups.length) ? refs.slice(LEDGER_VISIBLE_ROWS) : [],
    ),
  );
  const clashingModels = modelsNamedAlike(
    groupBy === "model" ? groups.flatMap((group) => group.sourceKey ?? []) : [],
  );
  const nameOf = (group: FleetLedgerGroup): ReactNode => {
    const { sourceKey, environmentIds } = group;
    const [environmentId] = environmentIds;
    if (sourceKey === null || environmentId === undefined) return null;
    switch (groupBy) {
      case "project": {
        const project = names.projectGroupOf(environmentId, sourceKey);
        return (
          <UsageRowName
            icon={names.projectIcon(project)}
            label={project?.label ?? <Dim>{gt`Removed projects`}</Dim>}
            detail={names.whereabouts(group)}
          />
        );
      }
      case "thread":
        return (
          <LedgerThreadName
            thread={
              firstThreads.get(threadKey({ environmentId, threadId: ThreadId.make(sourceKey) })) ??
              moreThreads.get(threadKey({ environmentId, threadId: ThreadId.make(sourceKey) }))
            }
            names={names}
            environmentId={environmentId}
            detail={names.whereabouts(group)}
          />
        );
      case "model":
        return (
          <UsageModelName
            model={sourceKey}
            detail={clashingModels.has(sourceKey) ? sourceKey : null}
          />
        );
      case "account":
        return <AccountName {...names.accountOf(sourceKey)} />;
      case "provider": {
        const label =
          (isProviderDriverKind(sourceKey) ? providerClients.get(sourceKey)?.label : undefined) ??
          sourceKey;
        return (
          <AccountName label={label} driver={isProviderDriverKind(sourceKey) ? sourceKey : null} />
        );
      }
      case "machine": {
        const machine = names.machineOf.get(environmentId);
        return machine === undefined ? null : (
          <UsageRowName
            icon={<EnvironmentMachineIcon kind={machine.kind} className="size-3.5" aria-hidden />}
            label={machine.name}
            detail={environmentId === primaryEnvironmentId ? gt`This machine` : null}
          />
        );
      }
    }
  };
  if (ledger === null && waiting.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">{gt`No machine could report its ledger.`}</p>
    );
  }
  const counted = new Set(answers.map((answer) => answer.environmentId));
  return (
    <LedgerUsageView
      ledger={ledger}
      machines={machines.filter((machine) => counted.has(machine.environmentId))}
      missing={missing.flatMap((id) => names.machineOf.get(id)?.name ?? [])}
      stale={stale.flatMap((id) => names.machineOf.get(id)?.name ?? [])}
      busy={waiting.length > 0}
      groupBy={groupBy}
      bucket={LEDGER_USAGE_BUCKET[period]}
      nameOf={nameOf}
      accountOf={names.accountOf}
      unfolded={unfolded}
      onUnfoldedChange={setUnfolded}
    />
  );
}

const threadRefOf = ({ environmentIds, sourceKey }: FleetLedgerGroup): ScopedThreadRef[] => {
  const [environmentId] = environmentIds;
  return environmentId === undefined || sourceKey === null
    ? []
    : [{ environmentId, threadId: ThreadId.make(sourceKey) }];
};

/**
 * The per-turn ledger (who ran each turn, on which account, at what pinned cost) over every shown
 * environment at once. A supplement to the transcript usage above it.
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
  const machineKinds = useEnvironmentMachines();
  const machines = environments
    .toSorted(
      (left, right) =>
        Number(right.environmentId === primaryEnvironmentId) -
        Number(left.environmentId === primaryEnvironmentId),
    )
    .map(({ environmentId, label }) => ({
      environmentId,
      name: label,
      kind: machineKinds.get(environmentId) ?? "server",
    }));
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
      <FleetLedgerPanel key={groupBy} machines={machines} period={period} groupBy={groupBy} />
    </section>
  );
}
