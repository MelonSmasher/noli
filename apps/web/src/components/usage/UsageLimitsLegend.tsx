import {
  GaugeIcon,
  RotateCwIcon,
  TicketIcon,
  TrendingDownIcon,
  TrendingUpIcon,
} from "lucide-react";
import { T } from "gt-react";
import type { ReactNode } from "react";

import { useClientSettings } from "../../hooks/useSettings";
import { BrailleColumns, BrailleMeter } from "../motion/BrailleMeter";

function Key({ swatch, children }: { readonly swatch: ReactNode; readonly children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-2">
      {swatch}
      {children}
    </span>
  );
}

/** The key above the pools: what lit, unlit, the tee, the pace arrows and the clock stand for. */
export function UsageLimitsLegend() {
  const showUsed = useClientSettings((settings) => settings.usageLimitsShowUsed);
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 font-chrome text-xs text-muted-foreground">
      <span className="inline-flex items-center gap-2 text-chrome text-(--instrument-lit-ink)">
        <span aria-hidden className="size-1.5 rounded-full bg-(--instrument-lit)" />
        <T>Live limits</T>
      </span>
      <span className="flex flex-wrap items-center gap-x-6 gap-y-1.5">
        <Key swatch={<BrailleMeter value={100} cells={2} className="h-3.5 w-auto" />}>
          {showUsed ? (
            <T context="consumed usage, meter key">Used</T>
          ) : (
            <T context="remaining usage, meter key">Left</T>
          )}
        </Key>
        <Key swatch={<BrailleMeter value={0} cells={2} className="h-3.5 w-auto" />}>
          {showUsed ? <T context="remaining usage, meter key">Left</T> : <T>Refills at reset</T>}
        </Key>
        <Key
          swatch={
            <BrailleColumns fills={[null]} mark={0} markShape="tee" className="h-3.5 w-auto" />
          }
        >
          <T>Even pace</T>
        </Key>
        <Key swatch={<TrendingUpIcon aria-hidden className="size-3.5" />}>
          <T>Ahead of pace</T>
        </Key>
        <Key swatch={<GaugeIcon aria-hidden className="size-3.5" />}>
          <T>On pace</T>
        </Key>
        <Key swatch={<TrendingDownIcon aria-hidden className="size-3.5" />}>
          <T>Under pace</T>
        </Key>
        <Key swatch={<RotateCwIcon aria-hidden className="size-3.5" />}>
          <T>Time to reset</T>
        </Key>
        <Key swatch={<TicketIcon aria-hidden className="size-3.5" />}>
          <T>Reset credits</T>
        </Key>
      </span>
    </div>
  );
}
