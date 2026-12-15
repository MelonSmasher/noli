import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import type { UsageProviderKind } from "@noli/contracts";
import { T, useGT, useLocale, useMessages, Var } from "gt-react";
import { useState } from "react";

import type { DailyTotals, HourlyTotals } from "@noli/shared/usageMerge";
import { formatDayShort, formatHourShort, formatTokens, formatUsd } from "@noli/shared/usageFormat";
import { formatRelativeHourShort } from "@noli/shared/usageFormatCopy";
import { cn } from "~/lib/utils";
import { PROVIDER_ORDER, PROVIDER_PRESENTATION } from "./usageProviders";
import { observeResize } from "~/lib/observeResize";
import { BrailleSparkline, sparklineSlots } from "../motion/BrailleSparkline";

const TICK_COUNT = 4;
/** Dot rows in the plot, four to a braille cell; the dot size follows the plot's measured height. */
const CHART_ROWS = 48;
/** The axis and readout are 12px mono, whose advance is 0.6em; labels are spaced from that width. */
const LABEL_CHAR_PX = 7.2;

/** A mono label's width: CJK and other wide characters take two cells. */
function textWidth(text: string) {
  let cells = 0;
  for (const char of text) cells += char.codePointAt(0)! >= 0x2e80 ? 2 : 1;
  return cells * LABEL_CHAR_PX;
}
const LABEL_GAP_PX = 18;
const CHIP_PADDING_PX = 16;
const DAY_LABEL_STEPS = [1, 2, 3, 5, 7, 10, 14, 15, 30, 45];
const HOUR_LABEL_STEPS = [1, 2, 3, 4, 6, 8, 12];
const NONE_LOADING: ReadonlySet<UsageProviderKind> = new Set();
const LIT = "var(--instrument-lit)";

export type UsageChartMetric = "tokens" | "cost";

interface UsageProviderChartProps {
  readonly providers: readonly UsageProviderKind[];
  readonly loadingProviders?: ReadonlySet<UsageProviderKind>;
  readonly days: readonly string[];
  readonly daily: readonly DailyTotals[];
  readonly hours: readonly string[];
  readonly hourly: readonly HourlyTotals[];
  readonly metric: UsageChartMetric;
  readonly referenceTime: string | undefined;
  readonly resolution: "day" | "hour";
  readonly timeZone: string;
  readonly hour12: boolean;
}

export interface DayColumn {
  readonly bands: readonly {
    readonly provider: UsageProviderKind;
    readonly value: number;
  }[];
  readonly total: number;
}

function valueFor(
  totals: DailyTotals | HourlyTotals | undefined,
  provider: UsageProviderKind,
  metric: UsageChartMetric,
): number {
  const entry = totals?.byProvider.get(provider);
  if (entry === undefined) return 0;
  return metric === "tokens" ? entry.totalTokens : entry.costUsd;
}

function buildPeriodColumns(
  periods: readonly string[],
  byPeriod: ReadonlyMap<string, DailyTotals | HourlyTotals>,
  metric: UsageChartMetric,
): readonly DayColumn[] {
  return periods.map((period) => {
    const entry = byPeriod.get(period);
    const bands = PROVIDER_ORDER.map((provider) => ({
      provider,
      value: valueFor(entry, provider, metric),
    }));
    return { bands, total: bands.reduce((sum, band) => sum + band.value, 0) };
  });
}

function niceScale(
  peak: number,
  count: number,
  minStep: number,
): { max: number; step: number; ticks: readonly number[] } {
  if (peak <= 0) return { max: 0, step: 0, ticks: [0] };

  const rawStep = peak / count;
  const magnitude = 10 ** Math.floor(Math.log10(rawStep));
  const normalized = rawStep / magnitude;
  // Quarter steps only where a quarter is still a whole label (25 tokens, 25 cents).
  const quarter = magnitude >= minStep * 10;
  const step = Math.max(
    (normalized > 5
      ? 10
      : normalized > 2.5 || (normalized > 2 && !quarter)
        ? 5
        : normalized > 2
          ? 2.5
          : normalized > 1
            ? 2
            : 1) * magnitude,
    minStep,
  );

  const max = Math.ceil(peak / step) * step;
  const ticks: number[] = [];
  for (let value = 0; value <= max + step * 1e-6; value += step) ticks.push(value);
  return { max, step, ticks };
}

const PLACEHOLDER_TICKS = Array.from({ length: TICK_COUNT + 1 }, (_, index) => index);

function chartScale(
  columns: readonly DayColumn[],
  loadingProviders: ReadonlySet<UsageProviderKind>,
  minStep: number,
) {
  // Series stack in each period, so the scale reaches the tallest period's total.
  const peak = columns.reduce((max, column) => Math.max(max, column.total), 0);
  return peak === 0 && loadingProviders.size > 0
    ? { max: TICK_COUNT, step: 1, ticks: PLACEHOLDER_TICKS, labeled: false }
    : { ...niceScale(peak, TICK_COUNT, minStep), labeled: true };
}

/** A value's height in the plot as a percent from the top. */
function valueToTop(value: number, max: number) {
  return max === 0 ? 100 : (1 - value / max) * 100;
}

function buildChart(
  periods: readonly string[],
  byPeriod: ReadonlyMap<string, DailyTotals | HourlyTotals>,
  metric: UsageChartMetric,
  providers: readonly UsageProviderKind[],
  loadingProviders: ReadonlySet<UsageProviderKind>,
) {
  const columns = buildPeriodColumns(periods, byPeriod, metric);
  // Labels show whole tokens or whole cents, so finer steps would repeat a label.
  const scale = chartScale(columns, loadingProviders, metric === "tokens" ? 1 : 0.01);
  const series = providers.map((provider) => {
    const slot = PROVIDER_ORDER.indexOf(provider);
    const values = columns.map((column) => column.bands[slot]?.value ?? 0);
    return {
      provider,
      loading: loadingProviders.has(provider),
      total: values.reduce((sum, value) => sum + value, 0),
      values,
    };
  });

  // Largest at the bottom of every stack, the order the summary ranks them in.
  return { columns, scale, series: series.toSorted((a, b) => b.total - a.total) };
}

/** Indexes of the periods that carry a date label: an even step, and the last period. */
function labelIndexes(count: number, slot: number, labelWidth: number, hourly: boolean) {
  if (count === 0 || slot <= 0) return [];
  const spacing = labelWidth + LABEL_GAP_PX;
  const steps = hourly ? HOUR_LABEL_STEPS : DAY_LABEL_STEPS;
  const step = steps.find((candidate) => candidate * slot >= spacing) ?? steps.at(-1)!;
  const indexes: number[] = [];
  for (let index = 0; index < count; index += step) indexes.push(index);
  const last = count - 1;
  if (indexes.at(-1) !== last) {
    if ((last - indexes.at(-1)!) * slot < spacing) indexes.pop();
    indexes.push(last);
  }
  return indexes;
}

function UsageChartReadout({
  label,
  column,
  providers,
  loadingProviders,
  format,
}: {
  readonly label: string;
  readonly column: DayColumn | undefined;
  readonly providers: readonly UsageProviderKind[];
  readonly loadingProviders: ReadonlySet<UsageProviderKind>;
  readonly format: (value: number) => string;
}) {
  const partial = providers.some((provider) => loadingProviders.has(provider));
  return (
    <>
      <span className="flex items-baseline gap-2.5">
        <span className="text-foreground">{label}</span>
        <span
          className={cn(
            "text-chrome font-semibold tabular-nums",
            partial ? "text-muted-foreground" : "text-foreground",
          )}
        >
          {format(column?.total ?? 0)}
        </span>
      </span>
      {providers.length > 1 ? (
        <span className="grid w-full grid-cols-3 gap-x-3 gap-y-1 sm:ms-auto sm:flex sm:w-auto sm:flex-wrap sm:items-center sm:justify-end sm:gap-x-5">
          {providers.map((provider) => {
            const { label: providerLabel, driverKind } = PROVIDER_PRESENTATION[provider];
            return (
              <span
                key={provider}
                className="flex min-w-0 items-center gap-1.5 max-sm:flex-col max-sm:items-start max-sm:gap-0.5"
              >
                <span className="flex min-w-0 max-w-full items-center gap-1.5">
                  <ProviderInstanceIcon
                    driverKind={driverKind}
                    displayName={providerLabel}
                    iconClassName="size-3.5"
                  />
                  <span className="truncate">{providerLabel}</span>
                </span>
                <span
                  className={cn(
                    "text-chrome font-semibold tabular-nums",
                    loadingProviders.has(provider) ? "text-muted-foreground" : "text-foreground",
                  )}
                >
                  {format(column?.bands.find((band) => band.provider === provider)?.value ?? 0)}
                </span>
              </span>
            );
          })}
        </span>
      ) : null}
    </>
  );
}

function UsageChartFigure({
  periods,
  columns,
  series,
  scale,
  hourly,
  loadingProviders,
  format,
  formatAxis,
  formatPeriod,
  formatReadoutPeriod,
}: {
  readonly periods: readonly string[];
  readonly columns: readonly DayColumn[];
  readonly series: ReturnType<typeof buildChart>["series"];
  readonly scale: ReturnType<typeof buildChart>["scale"];
  readonly hourly: boolean;
  readonly loadingProviders: ReadonlySet<UsageProviderKind>;
  readonly format: (value: number) => string;
  readonly formatAxis: (value: number) => string;
  readonly formatPeriod: (period: string) => string;
  readonly formatReadoutPeriod: (period: string) => string;
}) {
  const gt = useGT();
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [hoverIndex, setHoverIndex] = useState<number | null>(null);
  const [focusIndex, setFocusIndex] = useState<number | null>(null);
  const count = periods.length;
  const geometry = sparklineSlots(size.width, size.height, CHART_ROWS, count);

  // The dots are drawn in real pixels so they stay round; resizes redraw them.
  const measurePlot = (node: HTMLDivElement | null) => {
    if (!node) return;
    return observeResize(node, (entries) => {
      const box = entries.at(-1)?.contentRect;
      if (!box) return;
      const next = { width: Math.floor(box.width), height: Math.floor(box.height) };
      setSize((last) => (last.width === next.width && last.height === next.height ? last : next));
    });
  };

  const peak = columns.reduce(
    (best, column, index) => (column.total > best.total ? { index, total: column.total } : best),
    { index: -1, total: 0 },
  );
  const average = count === 0 ? 0 : columns.reduce((sum, column) => sum + column.total, 0) / count;
  const inRange = (index: number | null) =>
    index !== null && index >= 0 && index < count ? index : null;
  // The value axis is as wide as its longest label, so wide currencies never spill left.
  const axisWidth = Math.max(
    40,
    ...(scale.labeled
      ? scale.ticks.map((tick) => Math.ceil(textWidth(tick === 0 ? "0" : formatAxis(tick))))
      : []),
  );
  // At rest the readout shows the average and peak; a period lights only while inspected.
  const activeIndex = inRange(hoverIndex) ?? inRange(focusIndex);
  const activePeriod = activeIndex === null ? undefined : periods[activeIndex];

  const indexAt = (event: React.PointerEvent<HTMLDivElement>) => {
    const bounds = event.currentTarget.getBoundingClientRect();
    if (bounds.width === 0 || count === 0) return null;
    const x = Math.min(bounds.width - 1, Math.max(0, event.clientX - bounds.left));
    return Math.floor((x / bounds.width) * count);
  };
  // A mouse inspects while it hovers. A tap pins its column on release, so a swipe that scrolls
  // the page (the browser cancels it) never selects a day.
  const hover = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.pointerType === "mouse") setHoverIndex(indexAt(event));
  };
  const tap = (event: React.PointerEvent<HTMLDivElement>) => {
    const index = event.pointerType === "mouse" ? null : indexAt(event);
    if (index !== null) setFocusIndex(index);
  };
  const moveFocus = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (count === 0) return;
    const from = activeIndex ?? count - 1;
    const next =
      event.key === "ArrowLeft"
        ? Math.max(0, from - 1)
        : event.key === "ArrowRight"
          ? Math.min(count - 1, from + 1)
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? count - 1
              : null;
    if (next === null) return;
    event.preventDefault();
    setHoverIndex(null);
    setFocusIndex(next);
  };

  const labelWidth = Math.max(0, ...periods.map((period) => textWidth(formatPeriod(period))));
  const chipLabel = activePeriod === undefined ? "" : formatPeriod(activePeriod);
  const chipWidth = textWidth(chipLabel) + CHIP_PADDING_PX;
  const centerOf = (index: number, width: number) =>
    Math.min(
      size.width - width / 2,
      Math.max(width / 2, index * geometry.slot + geometry.slot / 2),
    );
  const chipCenter = activeIndex === null ? null : centerOf(activeIndex, chipWidth);
  const placed = labelIndexes(count, geometry.slot, labelWidth, hourly).flatMap((index) => {
    const period = periods[index];
    if (period === undefined || index === activeIndex) return [];
    const text = formatPeriod(period);
    const width = textWidth(text);
    return [{ index, text, width, center: centerOf(index, width) }];
  });
  // Clamping the ends inward can crowd their neighbours, and the lit chip covers the labels
  // beside it; the last date always keeps its place.
  const clear = (a: { center: number; width: number }, b: { center: number; width: number }) =>
    Math.abs(a.center - b.center) >= (a.width + b.width) / 2 + LABEL_GAP_PX / 2;
  const chip = chipCenter === null ? null : { center: chipCenter, width: chipWidth };
  const labels: typeof placed = [];
  for (const label of placed) {
    if (chip !== null && !clear(label, chip)) continue;
    const previous = labels.at(-1);
    if (previous !== undefined && !clear(previous, label)) {
      if (label.index !== count - 1) continue;
      labels.pop();
    }
    labels.push(label);
  }

  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="flex gap-2.5">
        <div aria-hidden className="relative h-54 shrink-0" style={{ width: axisWidth }}>
          {scale.labeled
            ? scale.ticks.map((tick) => (
                <span
                  key={tick}
                  className="absolute right-0 -translate-y-1/2 font-chrome text-xs text-muted-foreground tabular-nums"
                  style={{ top: `${valueToTop(tick, scale.max)}%` }}
                >
                  {tick === 0 ? "0" : formatAxis(tick)}
                </span>
              ))
            : null}
        </div>

        <div
          ref={measurePlot}
          role="group"
          tabIndex={0}
          aria-label={
            hourly
              ? gt`Hourly totals. Use arrow keys to inspect each hour.`
              : gt`Daily totals. Use arrow keys to inspect each day.`
          }
          className="relative h-54 min-w-0 flex-1 cursor-crosshair outline-none"
          onPointerMove={hover}
          onPointerDown={hover}
          onPointerUp={tap}
          onPointerLeave={() => setHoverIndex(null)}
          onKeyDown={moveFocus}
          onFocus={(event) => {
            // Only a keyboard arrival picks a period; a tap or click picks its own on release.
            if (count === 0 || !event.currentTarget.matches(":focus-visible")) return;
            setFocusIndex((current) => current ?? activeIndex ?? count - 1);
          }}
          onBlur={() => setFocusIndex(null)}
        >
          {scale.ticks.map((tick) => (
            <span
              key={tick}
              aria-hidden
              className={cn(
                "pointer-events-none absolute inset-x-0 border-t",
                tick === 0 ? "border-input" : "border-dashed border-border",
              )}
              style={{ top: `${valueToTop(tick, scale.max)}%` }}
            />
          ))}
          {activeIndex === null || size.width === 0 ? null : (
            <span
              aria-hidden
              className="pointer-events-none absolute inset-y-0"
              style={{
                left: geometry.stackX(activeIndex) - 3,
                width: geometry.stackWidth + 6,
                backgroundColor: `color-mix(in srgb, ${LIT} 10%, transparent)`,
              }}
            >
              <span
                className="absolute inset-x-0 top-0 h-2 border-2 border-b-0"
                style={{ borderColor: LIT }}
              />
              <span
                className="absolute inset-x-0 bottom-0 h-1.5 border-2 border-t-0"
                style={{ borderColor: LIT }}
              />
            </span>
          )}
          <BrailleSparkline
            width={size.width}
            height={size.height}
            rows={CHART_ROWS}
            max={scale.max}
            slots
            unlit={false}
            series={series.map(({ provider, loading, values }) => ({
              key: provider,
              color: PROVIDER_PRESENTATION[provider].color,
              values,
              className: cn("transition-opacity", loading && "opacity-40 delay-150"),
            }))}
          />
        </div>
      </div>

      <div
        aria-hidden
        className="relative h-5.5 font-chrome text-xs text-muted-foreground"
        style={{ marginInlineStart: axisWidth + 10 }}
      >
        {size.width === 0
          ? null
          : labels.map((label) => (
              <span
                key={label.index}
                className="absolute top-0.5 -translate-x-1/2 whitespace-nowrap"
                style={{ left: label.center }}
              >
                {label.text}
              </span>
            ))}
        {chipCenter === null || size.width === 0 ? null : (
          <span
            className="absolute top-0 -translate-x-1/2 rounded-xs px-2 py-0.5 font-semibold whitespace-nowrap"
            style={{
              left: chipCenter,
              backgroundColor: LIT,
              color: "var(--instrument-lit-foreground)",
            }}
          >
            {chipLabel}
          </span>
        )}
      </div>

      <div
        // Announce keyboard and tap steps, not every pixel a mouse crosses.
        aria-live={hoverIndex === null ? "polite" : "off"}
        className="flex min-h-8.5 flex-wrap items-center gap-x-5 gap-y-1 rounded-xs bg-card px-2.5 py-1.5 font-chrome text-xs text-muted-foreground"
        style={activePeriod === undefined ? undefined : { boxShadow: `inset 2px 0 0 ${LIT}` }}
      >
        {activePeriod === undefined ? (
          <>
            <span className="flex items-baseline gap-2">
              {hourly ? <T>Hourly average</T> : <T>Daily average</T>}
              <span className="text-chrome font-semibold text-foreground tabular-nums">
                {format(average)}
              </span>
            </span>
            {peak.index >= 0 && periods[peak.index] !== undefined ? (
              <span className="ms-auto">
                {hourly ? (
                  <T>
                    Peak{" "}
                    <span className="text-chrome font-semibold text-foreground tabular-nums">
                      <Var>{format(peak.total)}</Var>
                    </span>{" "}
                    at <Var>{formatReadoutPeriod(periods[peak.index]!)}</Var>
                  </T>
                ) : (
                  <T>
                    Peak{" "}
                    <span className="text-chrome font-semibold text-foreground tabular-nums">
                      <Var>{format(peak.total)}</Var>
                    </span>{" "}
                    on <Var>{formatReadoutPeriod(periods[peak.index]!)}</Var>
                  </T>
                )}
              </span>
            ) : null}
          </>
        ) : (
          <UsageChartReadout
            label={formatReadoutPeriod(activePeriod)}
            column={activeIndex === null ? undefined : columns[activeIndex]}
            providers={series.map((entry) => entry.provider)}
            loadingProviders={loadingProviders}
            format={format}
          />
        )}
      </div>
    </div>
  );
}

export function UsageProviderChart({
  providers,
  loadingProviders = NONE_LOADING,
  days,
  daily,
  hours,
  hourly,
  metric,
  referenceTime,
  resolution,
  timeZone,
  hour12,
}: UsageProviderChartProps) {
  const gt = useGT();
  const locale = useLocale();
  const m = useMessages();
  const periods = resolution === "hour" ? hours : days;
  const totals: readonly (DailyTotals | HourlyTotals)[] = resolution === "hour" ? hourly : daily;
  const byPeriod = new Map(
    totals.map((entry) => ["hourStart" in entry ? entry.hourStart : entry.day, entry]),
  );
  const { columns, scale, series } = buildChart(
    periods,
    byPeriod,
    metric,
    providers,
    loadingProviders,
  );

  const format = (value: number) =>
    metric === "tokens" ? formatTokens(value, locale) : formatUsd(value, locale);
  // Whole-dollar steps drop the cents, so the axis reads $100 rather than $100.00.
  const axisCents = Number.isInteger(scale.step) ? 0 : 2;
  const axisUsd = new Intl.NumberFormat(locale, {
    style: "currency",
    currency: "USD",
    maximumFractionDigits: axisCents,
    minimumFractionDigits: axisCents,
  });
  // Quarter steps would read 2.50M; the axis drops the trailing zero.
  const formatAxis = (value: number) =>
    metric === "tokens"
      ? formatTokens(value, locale).replace(/([.,]\d*?[1-9])0+(?=\D*$)/, "$1")
      : axisUsd.format(value);
  const formatPeriod = (period: string) =>
    resolution === "hour"
      ? formatHourShort(period, timeZone, hour12, locale)
      : formatDayShort(period, locale);
  const formatReadoutPeriod = (period: string) =>
    resolution === "hour" && referenceTime !== undefined
      ? formatRelativeHourShort(period, referenceTime, timeZone, hour12, m, locale)
      : formatPeriod(period);

  return (
    <div className="flex min-w-0 flex-col">
      <UsageChartFigure
        periods={periods}
        columns={columns}
        series={series}
        scale={scale}
        hourly={resolution === "hour"}
        loadingProviders={loadingProviders}
        format={format}
        formatAxis={formatAxis}
        formatPeriod={formatPeriod}
        formatReadoutPeriod={formatReadoutPeriod}
      />

      {/* The plot and its axes are drawn; this carries the same figures for screen readers.
          sr-only sits on a wrapper: Firefox does not clip a table's caption by the table's own box. */}
      <div className="sr-only">
        <table>
          <caption>
            {resolution === "hour"
              ? metric === "tokens"
                ? gt`Hourly processed tokens by provider`
                : gt`Hourly cost by provider`
              : metric === "tokens"
                ? gt`Daily processed tokens by provider`
                : gt`Daily cost by provider`}
          </caption>
          <thead>
            <tr>
              <th scope="col">{resolution === "hour" ? gt`Hour` : gt`Day`}</th>
              {providers.map((provider) => (
                <th key={provider} scope="col">
                  {PROVIDER_PRESENTATION[provider].label}
                </th>
              ))}
              {providers.length > 1 ? (
                <th scope="col">
                  <T>Total</T>
                </th>
              ) : null}
            </tr>
          </thead>
          <tbody>
            {periods.map((period, index) => {
              const column = columns[index];
              return (
                <tr key={period}>
                  <th scope="row">{formatReadoutPeriod(period)}</th>
                  {providers.map((provider) => (
                    <td key={provider}>
                      {format(column?.bands.find((band) => band.provider === provider)?.value ?? 0)}
                    </td>
                  ))}
                  {providers.length > 1 ? <td>{format(column?.total ?? 0)}</td> : null}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
