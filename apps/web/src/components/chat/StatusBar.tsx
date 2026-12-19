import type { ThreadCostAmount, ThreadStatsDisplay } from "@noli/client-runtime/state/thread-stats";
import type { EnvironmentId, ScopedThreadRef } from "@noli/contracts";
import { formatLocale, formatUsd } from "@noli/shared/usageFormat";
import { part, plural, useGT } from "gt-react";
import { use } from "react";
import { ChevronUpIcon, FootprintsIcon } from "lucide-react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { useFormattingLocale } from "~/i18n/I18nProvider";
import { formatContextWindowTokens } from "~/lib/contextWindow";
import { tickTextContent } from "~/lib/tickTextContent";
import { cn } from "~/lib/utils";
import { useEnvironmentIdentities, useEnvironmentMachines } from "~/state/environments";
import { useThreadStats } from "~/state/threadStats";
import { WaitingIcon } from "../brand/WaitingIcon";
import { EnvironmentMachineIcon } from "../EnvironmentMachineIcon";
import { BrailleMeter } from "../motion/BrailleMeter";
import { IdlePair } from "../motion/BrailleGlyph";
import { BrailleSpinner } from "../motion/BrailleSpinner";
import { HiddenThreadContext } from "./backgroundThread";
import { EffortBrain } from "../motion/EffortBrain";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { resolveEffortGlyph } from "./runEffort";
import { ProviderInstanceIcon } from "./ProviderInstanceIcon";
import { formatStatusBarClock, type StatusBarModel } from "./StatusBar.logic";
import { StatusBarHostMetrics, useHostMetricsTier } from "./StatusBarHostMetrics";
import { StatusBarTrace } from "./StatusBarTrace";

/** Context meter width in braille cells: 32 columns, about 3% a column. */
const CONTEXT_METER_CELLS = 16;

function Separator() {
  return (
    <span aria-hidden className="shrink-0 text-muted-foreground/40 select-none">
      ›
    </span>
  );
}

function ActivitySegment(props: {
  readonly activity: StatusBarModel["activity"];
  readonly workStartedAt: string | null;
  readonly environmentId: EnvironmentId;
  readonly threadRef: ScopedThreadRef | null;
  readonly offscreen: boolean;
}) {
  const gt = useGT();
  const label =
    props.activity === "working"
      ? gt({ context: "thread status" })`Working`
      : props.activity === "waiting"
        ? gt({ context: "thread status" })`Waiting`
        : gt({ context: "thread status" })`Idle`;
  const startedAt = props.workStartedAt;
  // A thread kept mounted behind another view, or squeezed out by a maximized panel, holds its
  // clock still; showing it again rewrites the time from the turn's start.
  const hidden = use(HiddenThreadContext);
  return (
    <SharedTooltipTrigger
      label={label}
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={label}
          data-status-bar-activity={props.activity}
          className="relative flex h-full shrink-0 items-center gap-1.5 px-2.5 whitespace-nowrap text-primary outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
        />
      }
    >
      {props.activity === "working" ? (
        <BrailleSpinner running aria-hidden className="size-4" />
      ) : props.activity === "waiting" ? (
        <WaitingIcon aria-hidden className="size-3.5 text-muted-foreground" />
      ) : (
        <IdlePair
          dotRadius={BRAILLE_CELL.radius}
          className="size-4 shrink-0 text-(--instrument-dim)"
        />
      )}
      {startedAt !== null ? (
        <span
          role="timer"
          data-status-bar-clock
          className="text-foreground/80"
          ref={tickTextContent(
            (nowMs) => formatStatusBarClock(startedAt, props.environmentId, nowMs),
            !hidden && !props.offscreen,
          )}
        />
      ) : null}
      {startedAt !== null && props.threadRef !== null ? (
        <StatusBarTrace threadRef={props.threadRef} live={!hidden && !props.offscreen} />
      ) : null}
    </SharedTooltipTrigger>
  );
}

function EffortSegment({ effort }: { readonly effort: NonNullable<StatusBarModel["effort"]> }) {
  const gt = useGT();
  const glyph = resolveEffortGlyph(effort.descriptor, effort.current);
  const tooltip = effort.auto
    ? gt`Effort: ${{ level: effort.label }}, chosen by Auto`
    : gt`Effort: ${{ level: effort.label }}`;
  return (
    <SharedTooltipTrigger
      label={tooltip}
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={tooltip}
          className="relative flex h-full shrink-0 items-center gap-1.5 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
        />
      }
    >
      {glyph && glyph.special === null ? (
        <EffortBrain rank={glyph.rank} size={14} />
      ) : (
        <span>{effort.label}</span>
      )}
    </SharedTooltipTrigger>
  );
}

function ModelSegment({ model }: { readonly model: NonNullable<StatusBarModel["model"]> }) {
  const gt = useGT();
  const tooltip =
    model.prewalk === "plan"
      ? gt`Planning on ${{ model: model.label }}`
      : model.fallback
        ? gt`Model: ${{ model: model.label }}, moved here by fallback`
        : gt`Model: ${{ model: model.label }}`;
  const account = model.showAccount ? (model.entry?.displayName ?? null) : null;
  return (
    <SharedTooltipTrigger
      label={
        account === null ? (
          tooltip
        ) : (
          <span className="flex flex-col">
            <span>{tooltip}</span>
            <span className="text-muted-foreground">{account}</span>
          </span>
        )
      }
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={account === null ? tooltip : gt`${{ label: tooltip }} (${{ account }})`}
          data-status-bar-model
          className={cn(
            "relative flex h-full min-w-0 shrink items-center gap-1.5 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5",
            model.prewalk === "plan" && "text-primary",
          )}
        />
      }
    >
      {model.prewalk === "plan" ? <FootprintsIcon aria-hidden className="size-3.5" /> : null}
      {model.entry ? (
        <ProviderInstanceIcon
          driverKind={model.entry.driverKind}
          displayName={model.entry.displayName}
          accentColor={model.entry.accentColor}
          acpRegistryAgentId={model.entry.acpRegistryAgentId}
          acpRegistryIconUrl={model.entry.acpRegistryIconUrl}
          showBadge={model.showAccount}
          className="size-3.5"
          iconClassName="size-3.5"
          indicatorBackground="var(--background)"
          badgeClassName="right-[-0.25rem] bottom-[-0.25rem] h-2.5 min-w-2.5 px-0.5 text-5xs"
        />
      ) : null}
      <span className="min-w-0 truncate">{model.label}</span>
    </SharedTooltipTrigger>
  );
}

function ContextMeter({ context }: { readonly context: NonNullable<StatusBarModel["context"]> }) {
  const locale = useFormattingLocale();
  return (
    <>
      {context.percent !== null ? (
        <span>{(context.percent / 100).toLocaleString(locale, { style: "percent" })}</span>
      ) : null}
      {context.percent !== null ? (
        <BrailleMeter
          value={context.percent}
          cells={CONTEXT_METER_CELLS}
          tone={context.tone}
          mark={context.thresholdPercent}
          className="@max-[30rem]:hidden"
        />
      ) : null}
      <span className="min-w-0 truncate">
        {formatContextWindowTokens(context.usedTokens, locale)}
        {context.maxTokens !== null
          ? ` / ${formatContextWindowTokens(context.maxTokens, locale)}`
          : null}
      </span>
    </>
  );
}

/** The machine the thread runs on, by the name the user gave its environment. */
function MachineSegment({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const label =
    useEnvironmentIdentities().find((environment) => environment.environmentId === environmentId)
      ?.label ?? null;
  const machine = useEnvironmentMachines().get(environmentId);
  if (label === null || machine === undefined) return null;
  const tooltip = gt`Runs on ${{ machine: label }}`;
  return (
    <>
      <Separator />
      <SharedTooltipTrigger
        label={tooltip}
        render={
          <span
            role="group"
            tabIndex={0}
            aria-label={tooltip}
            data-status-bar-machine
            className="relative flex h-full min-w-0 shrink items-center gap-1.5 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
          />
        }
      >
        <EnvironmentMachineIcon aria-hidden kind={machine} className="size-3.5 shrink-0" />
        <span className="min-w-0 truncate @max-[30rem]:hidden">{label}</span>
      </SharedTooltipTrigger>
    </>
  );
}

function ContextSegment(props: {
  readonly context: NonNullable<StatusBarModel["context"]>;
  readonly onCompact: (() => void) | null;
  readonly compactDisabled: boolean;
}) {
  const gt = useGT();
  const locale = useFormattingLocale();
  const { context } = props;
  const used = context.usedTokens.toLocaleString(locale);
  const tooltip =
    context.maxTokens !== null && context.percent !== null
      ? gt`Context: ${{ percent: (context.percent / 100).toLocaleString(locale, { style: "percent" }) }} used, ${{ used }} of ${{ max: context.maxTokens.toLocaleString(locale) }} tokens`
      : gt`Context: ${{ used }} tokens used`;
  const className = cn(
    "relative flex h-full max-w-80 min-w-0 flex-auto items-center gap-2 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:gap-1.5 @max-[40rem]:px-1.5",
    context.tone === "error"
      ? "text-error-foreground"
      : context.tone === "warning"
        ? "text-warning-foreground"
        : null,
  );
  if (props.onCompact === null) {
    return (
      <SharedTooltipTrigger
        label={tooltip}
        render={
          <span
            role="group"
            tabIndex={0}
            aria-label={tooltip}
            data-status-bar-context
            className={className}
          />
        }
      >
        <ContextMeter context={context} />
      </SharedTooltipTrigger>
    );
  }
  const onCompact = props.onCompact;
  return (
    <Menu>
      <SharedTooltipTrigger
        label={tooltip}
        render={
          <MenuTrigger
            render={
              <button
                type="button"
                aria-label={tooltip}
                data-status-bar-context
                className={cn(
                  className,
                  "cursor-pointer hover:bg-accent data-popup-open:bg-accent",
                )}
              />
            }
          />
        }
      >
        <ContextMeter context={context} />
        <ChevronUpIcon aria-hidden className="size-3 shrink-0 text-muted-foreground" />
      </SharedTooltipTrigger>
      <MenuPopup side="top" align="start" width="content">
        <MenuItem disabled={props.compactDisabled} onClick={onCompact}>
          <span className="flex flex-col">
            <span>{gt({ context: "context window action" })`Compact`}</span>
            <span className="text-xs text-muted-foreground">
              {gt`Summarize the conversation to free context`}
            </span>
          </span>
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** `lowerBound`: the amount reads "at least", so it rounds down, never past the true cost. */
function formatCost(
  micros: number | null,
  locale: string | undefined,
  lowerBound = false,
): string | null {
  if (micros === null) return null;
  const usd = micros / 1_000_000;
  // Cents would round most single turns to $0.00, which reads as free.
  if (usd > 0 && usd < 0.01) return costFormatter(locale, "subCent", lowerBound).format(usd);
  return lowerBound ? costFormatter(locale, "cents", true).format(usd) : formatUsd(usd, locale);
}

const costFormatters = new Map<string, Intl.NumberFormat>();

function costFormatter(
  locale: string | undefined,
  precision: "subCent" | "cents",
  lowerBound: boolean,
): Intl.NumberFormat {
  // The same locale as `formatUsd`, so every amount in one tooltip reads alike.
  const resolved = formatLocale(locale);
  const key = `${resolved}:${precision}:${lowerBound}`;
  let formatter = costFormatters.get(key);
  if (formatter === undefined) {
    formatter = new Intl.NumberFormat(resolved, {
      style: "currency",
      currency: "USD",
      ...(precision === "subCent"
        ? { maximumSignificantDigits: 2 }
        : { minimumFractionDigits: 2, maximumFractionDigits: 2 }),
      ...(lowerBound ? { roundingMode: "floor" as const } : {}),
    });
    costFormatters.set(key, formatter);
  }
  return formatter;
}

/** The latest response's output rate, beside the turn clock and trace it describes. */
function ThroughputSegment({ tokensPerSecond }: { readonly tokensPerSecond: number }) {
  const gt = useGT();
  const locale = useFormattingLocale();
  // A slow response would round to "0 tok/s": one decimal below ten, two significant digits
  // below a tenth.
  const rate = tokensPerSecond.toLocaleString(
    locale,
    tokensPerSecond < 0.1
      ? { maximumSignificantDigits: 2 }
      : { maximumFractionDigits: tokensPerSecond < 10 ? 1 : 0 },
  );
  const tooltip = gt`Output: ${{ rate }} tokens per second, observed over the model's latest measured response. Time spent running tools or waiting on you is not counted.`;
  return (
    <SharedTooltipTrigger
      label={tooltip}
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={tooltip}
          data-status-bar-throughput
          className="relative flex h-full shrink-0 items-center gap-1 pr-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:hidden"
        />
      }
    >
      <span className="text-foreground/80">{rate}</span>
      <span>{gt({ context: "unit: output tokens per second" })`tok/s`}</span>
    </SharedTooltipTrigger>
  );
}

/** The thread's running cost at the end of the bar, beside the machine it ran on. */
function CostSegment({ cost }: { readonly cost: NonNullable<ThreadStatsDisplay["cost"]> }) {
  const gt = useGT();
  const locale = useFormattingLocale();
  // Rounded down only when known work is missing; a total cut off at its history start is exact
  // for that period, so it rounds like its breakdown.
  const total = formatCost(cost.total.micros, locale, cost.workPartial);
  const amountOf = (amount: ThreadCostAmount) => {
    // Rounded like the total when that is a lower bound, so no line reads above it.
    const value = formatCost(amount.micros, locale, amount.partial || cost.workPartial);
    return value === null ? gt`unpriced` : amount.partial ? gt`≥${{ amount: value }}` : value;
  };
  const provisional = formatCost(cost.provisionalMicros, locale, cost.workPartial);
  const count = cost.unaccountedTurns;
  const late = cost.lateUsageTurns;
  const historyFrom =
    cost.historyFromMs === null
      ? null
      : new Date(cost.historyFromMs).toLocaleDateString(formatLocale(locale), {
          dateStyle: "medium",
        });
  const summary =
    total !== null
      ? cost.workPartial
        ? gt`This thread's cost: at least ${{ amount: total }}, estimated at API prices`
        : historyFrom !== null
          ? gt`This thread's cost since ${{ date: historyFrom }}: ${{ amount: total }}, estimated at API prices`
          : gt`This thread's cost: ${{ amount: total }}, estimated at API prices`
      : count > 0
        ? gt`This thread's cost is not known: its turns could not be counted.`
        : gt`This thread's cost is not known: its usage or its model's price was not reported.`;
  const breakdown = [
    cost.apiEstimate && gt`Paid per token (API): ${{ amount: amountOf(cost.apiEstimate) }}`,
    cost.subscriptionValue &&
      gt`Value of subscription use: ${{ amount: amountOf(cost.subscriptionValue) }}`,
    cost.unclassified && gt`Account not known: ${{ amount: amountOf(cost.unclassified) }}`,
  ].filter((line) => typeof line === "string");
  const notes = [
    cost.settling &&
      (provisional === null
        ? gt`Some turns are still settling, and the cost may change`
        : gt`${{ amount: provisional }} is from turns still settling, and may change`),
    total !== null &&
      cost.pricePartial &&
      gt`Some work is unpriced or partly counted, so the true cost may be higher`,
    count > 0 &&
      gt`${plural(
        { count },
        {
          one: part`${{ count }} turn could not be counted`,
          other: part`${{ count }} turns could not be counted`,
        },
      )}`,
    late > 0 &&
      gt`${plural(
        { count: late },
        {
          one: part`${{ count: late }} turn reported different usage after it settled; its cost stays as settled`,
          other: part`${{ count: late }} turns reported different usage after they settled; their cost stays as settled`,
        },
      )}`,
    historyFrom !== null &&
      (total === null
        ? gt`Counts turns since ${{ date: historyFrom }}; earlier turns are not included`
        : gt`Counts turns since ${{ date: historyFrom }}; any earlier turns are not included, so the true cost may be higher`),
  ].filter((line) => typeof line === "string");
  return (
    <SharedTooltipTrigger
      label={
        <span className="flex flex-col">
          <span>{summary}</span>
          {breakdown.map((line) => (
            <span key={line}>{line}</span>
          ))}
          {notes.map((line) => (
            <span key={line} className="text-muted-foreground">
              {line}
            </span>
          ))}
        </span>
      }
      render={
        <span
          role="group"
          tabIndex={0}
          aria-label={[summary, ...breakdown, ...notes].join("\n")}
          data-status-bar-cost
          className="relative ml-auto flex h-full shrink-0 items-center px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5 @max-[30rem]:hidden"
        />
      }
    >
      {/* A total still settling is an estimate, so it dims (after a delay) until it settles. */}
      <span className="text-foreground/80" data-cost-settling={cost.settling ? "" : undefined}>
        {total ?? gt({ context: "cost not known" })`$?`}
      </span>
      {/* A lower bound: some work is unpriced. */}
      {total !== null && cost.total.partial ? <span aria-hidden>+</span> : null}
    </SharedTooltipTrigger>
  );
}

/** The open thread's status along the bottom of the chat: activity, turn clock, effort, model, context, rate, cost and machine load. */
export function StatusBar(props: {
  readonly model: StatusBarModel;
  readonly environmentId: EnvironmentId;
  /** The open thread, for the output trace; null for a draft. */
  readonly threadRef?: ScopedThreadRef | null;
  readonly onCompact: (() => void) | null;
  readonly compactDisabled: boolean;
  /** The chat column is collapsed behind a maximized right panel. */
  readonly offscreen: boolean;
}) {
  const gt = useGT();
  const { model } = props;
  const hidden = use(HiddenThreadContext);
  const stats = useThreadStats(
    props.environmentId,
    props.threadRef?.threadId ?? null,
    !hidden && !props.offscreen,
  );
  const [hostMetricsTier, measureFooter] = useHostMetricsTier();
  return (
    <footer
      ref={measureFooter}
      aria-label={gt`Thread status bar`}
      data-status-bar
      className="@container box-content flex h-7 shrink-0 items-center pr-safe pb-safe pl-safe overflow-hidden border-t border-border/60 bg-background font-chrome text-xs font-medium text-muted-foreground tabular-nums"
    >
      <ActivitySegment
        activity={model.activity}
        workStartedAt={model.workStartedAt}
        environmentId={props.environmentId}
        threadRef={props.threadRef ?? null}
        offscreen={props.offscreen}
      />
      {stats.tokensPerSecond === null ? null : (
        <ThroughputSegment tokensPerSecond={stats.tokensPerSecond} />
      )}
      {model.effort ? (
        <>
          <Separator />
          <EffortSegment effort={model.effort} />
        </>
      ) : null}
      {model.model ? (
        <>
          <Separator />
          <ModelSegment model={model.model} />
        </>
      ) : null}
      {model.context ? (
        <>
          <Separator />
          <ContextSegment
            context={model.context}
            onCompact={props.onCompact}
            compactDisabled={props.compactDisabled}
          />
        </>
      ) : null}
      {stats.cost === null ? null : <CostSegment cost={stats.cost} />}
      <StatusBarHostMetrics
        environmentId={props.environmentId}
        tier={hostMetricsTier}
        offscreen={props.offscreen}
      />
      <MachineSegment environmentId={props.environmentId} />
    </footer>
  );
}
