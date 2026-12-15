import { useAtomValue } from "@effect/atom-react";
import type { HostMetricsHistory } from "@noli/client-runtime/state/host-metrics";
import type { EnvironmentId } from "@noli/contracts";
import { part, plural, useGT } from "gt-react";
import { CpuIcon, HardDriveIcon, MemoryStickIcon, NetworkIcon } from "lucide-react";
import { use, useState, useSyncExternalStore } from "react";

import { BRAILLE_CELL } from "~/brand/braille";
import {
  HOST_DISK_TRACE_FLOOR_BYTES,
  HOST_GAUGE_CELLS,
  HOST_NETWORK_TRACE_FLOOR_BYTES,
  HOST_TRACE_CELLS,
} from "~/brand/meter";
import { useFormattingLocale } from "~/i18n/I18nProvider";
import { getDocumentActivity, subscribeDocumentActivity } from "~/lib/documentActivity";
import { formatBytes } from "~/lib/formatBytes";
import { useOwnerWindow } from "~/lib/ownerWindow";
import { cn } from "~/lib/utils";
import { useEnvironmentIdentities } from "~/state/environments";
import { useHostMetrics } from "~/state/hostMetrics";
import { environmentHostPressureAtom, environmentPresentations } from "~/state/presentation";
import { BrailleMeter, type MeterTone } from "../motion/BrailleMeter";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { HiddenThreadContext } from "./backgroundThread";
import {
  formatByteRateCompact,
  hostMetricsTier,
  type HostMetricsTier,
  hostMetricsTones,
  hostTraceLevels,
  isHostMetricsShown,
  TRACE_COLUMNS,
} from "./StatusBarHostMetrics.logic";
import { tracePath } from "./StatusBarTrace.logic";

// The last tier measured in each window, so a bar that remounts (a thread switch) opens in its
// first render and keeps the machine's subscription and traces instead of dropping them.
const lastTiers = new WeakMap<Window, HostMetricsTier>();

/**
 * The status bar footer's room for machine load. It measures in the footer's ref callback, so the
 * first commit already knows, and follows resizes with the footer window's own observer.
 */
export function useHostMetricsTier(): readonly [
  HostMetricsTier | null,
  (footer: HTMLElement | null) => (() => void) | undefined,
] {
  const view = useOwnerWindow();
  const [tier, setTier] = useState<HostMetricsTier | null>(() => lastTiers.get(view) ?? null);
  const attach = (footer: HTMLElement | null) => {
    const owner = footer?.ownerDocument.defaultView;
    if (!footer || !owner) return undefined;
    const measure = () => {
      const style = owner.getComputedStyle(footer);
      const width =
        footer.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
      const rem = parseFloat(owner.getComputedStyle(owner.document.documentElement).fontSize);
      const next = hostMetricsTier(width, rem);
      lastTiers.set(owner, next);
      setTier(next);
    };
    measure();
    const observer = new owner.ResizeObserver(measure);
    observer.observe(footer);
    return () => observer.disconnect();
  };
  return [tier, attach];
}

function Separator() {
  return (
    <span aria-hidden className="shrink-0 text-muted-foreground/40 select-none">
      ›
    </span>
  );
}

const TRACE_WIDTH = HOST_TRACE_CELLS * BRAILLE_CELL.width;
const UNLIT_TRACE = tracePath(
  Array.from({ length: TRACE_COLUMNS }, () => BRAILLE_CELL.rows.length),
);

function HostTrace({
  values,
  floorBytes,
}: {
  readonly values: readonly number[];
  readonly floorBytes: number;
}) {
  return (
    <svg
      aria-hidden
      data-status-bar-trace="host"
      viewBox={`0 0 ${TRACE_WIDTH} ${BRAILLE_CELL.height}`}
      width={`${TRACE_WIDTH / BRAILLE_CELL.height}em`}
      height="1em"
      className="shrink-0"
    >
      <path d={UNLIT_TRACE} fill="var(--instrument-unlit)" />
      <path
        d={tracePath(hostTraceLevels(values, floorBytes))}
        fill="var(--instrument-lit)"
        data-lit=""
      />
    </svg>
  );
}

const toneText = (tone: MeterTone) =>
  tone === "error"
    ? "text-error-foreground"
    : tone === "warning"
      ? "text-warning-foreground"
      : null;

function Value({
  children,
  className,
}: {
  readonly children: string;
  readonly className?: string | null;
}) {
  return (
    <span data-status-bar-host-value className={cn("text-foreground/80", className)}>
      {children}
    </span>
  );
}

function useDocumentVisible(view: Window) {
  return useSyncExternalStore(
    (listener) => subscribeDocumentActivity(listener, view),
    () => getDocumentActivity(view).visible,
    () => true,
  );
}

function HostMetricsGroup({
  environmentId,
  history,
  tier,
}: {
  readonly environmentId: EnvironmentId;
  readonly history: HostMetricsHistory;
  readonly tier: Exclude<HostMetricsTier, "off">;
}) {
  const gt = useGT();
  const locale = useFormattingLocale();
  const pressure = useAtomValue(environmentHostPressureAtom, (pressures) =>
    pressures.get(environmentId),
  );
  const machine =
    useEnvironmentIdentities().find((environment) => environment.environmentId === environmentId)
      ?.label ?? null;
  const { cpu, memory, network, disk, cadenceMs } = history.latest;
  const tones = hostMetricsTones(pressure);
  const percent = (share: number) => share.toLocaleString(locale, { style: "percent" });
  const cpuPercent = cpu === null ? null : Math.round(cpu.utilization * 100);
  const memoryPercent =
    memory === null ? null : Math.round((memory.usedBytes / memory.totalBytes) * 100);
  const rate = (bytes: number) => gt`${{ amount: formatBytes(bytes) }}/s`;
  const seconds = Math.max(1, Math.round(cadenceMs / 1000));

  const title = machine === null ? gt`Load on this thread's machine` : gt`Load on ${{ machine }}`;
  const rows = [
    cpu !== null && {
      key: "cpu",
      icon: CpuIcon,
      label: gt({ context: "machine load row label" })`CPU`,
      value: gt`${plural(
        { count: cpu.cores },
        {
          one: part`${{ percent: percent(cpu.utilization) }} of ${{ count: cpu.cores }} core`,
          other: part`${{ percent: percent(cpu.utilization) }} of ${{ count: cpu.cores }} cores`,
        },
      )}`,
    },
    memory !== null && {
      key: "memory",
      icon: MemoryStickIcon,
      label: gt({ context: "machine load row label" })`Memory`,
      value: gt`${{ used: formatBytes(memory.usedBytes) }} of ${{ total: formatBytes(memory.totalBytes) }} used`,
    },
    network !== null && {
      key: "network",
      icon: NetworkIcon,
      label: gt({ context: "machine load row label" })`Network`,
      value: gt`↓ ${{ received: rate(network.receivedBytesPerSecond) }} in, ↑ ${{ sent: rate(network.transmittedBytesPerSecond) }} out`,
    },
    disk !== null && {
      key: "disk",
      icon: HardDriveIcon,
      label: gt({ context: "machine load row label" })`Disk`,
      value: gt`${{ read: rate(disk.readBytesPerSecond) }} read, ${{ written: rate(disk.writtenBytesPerSecond) }} written`,
    },
  ].filter((row) => row !== false);
  const footnote =
    network !== null || disk !== null
      ? gt`${plural(
          { count: seconds },
          {
            one: part`Traces show up to 16 recent samples, newest at the right. Updated every second while shown.`,
            other: part`Traces show up to 16 recent samples, newest at the right. Updated every ${{ count: seconds }} seconds while shown.`,
          },
        )}`
      : gt`${plural(
          { count: seconds },
          {
            one: part`Updated every second while shown.`,
            other: part`Updated every ${{ count: seconds }} seconds while shown.`,
          },
        )}`;
  const ariaLabel = [title, ...rows.map((row) => `${row.label}: ${row.value}`)].join("\n");

  return (
    <>
      <Separator />
      <SharedTooltipTrigger
        label={
          <span className="flex flex-col">
            <span className="font-medium">{title}</span>
            <span className="grid grid-cols-[auto_auto_auto] items-center gap-x-2">
              {rows.map((row) => (
                <span key={row.key} className="contents">
                  <row.icon aria-hidden className="size-3.5 text-muted-foreground" />
                  <span className="text-muted-foreground">{row.label}</span>
                  <span>{row.value}</span>
                </span>
              ))}
            </span>
            <span className="text-muted-foreground">{footnote}</span>
          </span>
        }
        render={
          <span
            role="group"
            tabIndex={0}
            aria-label={ariaLabel}
            data-status-bar-host-metrics=""
            className="relative flex h-full shrink-0 items-center gap-3 px-2.5 whitespace-nowrap outline-none focus-visible:bg-accent forced-colors:focus-visible:outline @max-[40rem]:px-1.5"
          />
        }
      >
        {cpuPercent !== null ? (
          <span className="flex items-center gap-1.5">
            <CpuIcon aria-hidden className="size-3.5 shrink-0" />
            <BrailleMeter value={cpuPercent} cells={HOST_GAUGE_CELLS} tone={tones.cpu} />
            <Value className={toneText(tones.cpu)}>{percent(cpuPercent / 100)}</Value>
          </span>
        ) : null}
        {memoryPercent !== null ? (
          <span className="flex items-center gap-1.5">
            <MemoryStickIcon aria-hidden className="size-3.5 shrink-0" />
            <BrailleMeter value={memoryPercent} cells={HOST_GAUGE_CELLS} tone={tones.memory} />
            <Value className={toneText(tones.memory)}>{percent(memoryPercent / 100)}</Value>
          </span>
        ) : null}
        {tier === "full" && network !== null ? (
          <span className="flex items-center gap-1.5">
            <NetworkIcon aria-hidden className="size-3.5 shrink-0" />
            <HostTrace values={history.network} floorBytes={HOST_NETWORK_TRACE_FLOOR_BYTES} />
            <span aria-hidden>↓</span>
            <Value>{formatByteRateCompact(network.receivedBytesPerSecond, locale)}</Value>
            <span aria-hidden>↑</span>
            <Value>{formatByteRateCompact(network.transmittedBytesPerSecond, locale)}</Value>
          </span>
        ) : null}
        {tier === "full" && disk !== null ? (
          <span className="flex items-center gap-1.5">
            <HardDriveIcon aria-hidden className="size-3.5 shrink-0" />
            <HostTrace values={history.disk} floorBytes={HOST_DISK_TRACE_FLOOR_BYTES} />
            <span aria-hidden>{gt({ context: "disk read, one letter" })`r`}</span>
            <Value>{formatByteRateCompact(disk.readBytesPerSecond, locale)}</Value>
            <span aria-hidden>{gt({ context: "disk written, one letter" })`w`}</span>
            <Value>{formatByteRateCompact(disk.writtenBytesPerSecond, locale)}</Value>
          </span>
        ) : null}
      </SharedTooltipTrigger>
    </>
  );
}

/**
 * CPU, memory, network and disk on the machine the thread runs on, measured by that machine's own
 * server. Subscribed only while it can be seen: wide enough, on screen, in a visible window.
 */
export function StatusBarHostMetrics(props: {
  readonly environmentId: EnvironmentId;
  readonly tier: HostMetricsTier | null;
  /** The chat column is collapsed behind a maximized right panel. */
  readonly offscreen: boolean;
}) {
  const hidden = use(HiddenThreadContext);
  const visible = useDocumentVisible(useOwnerWindow());
  const tier = props.tier;
  const shown = isHostMetricsShown({
    tier,
    hiddenThread: hidden,
    offscreen: props.offscreen,
    documentVisible: visible,
  });
  const history = useHostMetrics(props.environmentId, shown);
  const connected = useAtomValue(
    environmentPresentations.presentationsAtom,
    (presentations) => presentations.get(props.environmentId)?.connection.phase === "connected",
  );
  // A reconnecting query keeps its last sample; hold it back until a newer one arrives.
  const [stale, setStale] = useState<HostMetricsHistory | null>(null);
  if (!connected && history !== null && history !== stale) setStale(history);
  if (!shown || tier === null || tier === "off") return null;
  if (!connected || history === null || history === stale) return null;
  const { cpu, memory, network, disk } = history.latest;
  if (cpu === null && memory === null && network === null && disk === null) return null;
  return <HostMetricsGroup environmentId={props.environmentId} history={history} tier={tier} />;
}
