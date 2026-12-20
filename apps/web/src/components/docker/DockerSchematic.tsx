import type { DockerContainerState, DockerEngineStatus } from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { part, plural, useGT } from "gt-react";
import { ClockIcon } from "lucide-react";
import type { ReactNode } from "react";

import { useNowMinute } from "../../hooks/useNowMinute";
import { cn } from "../../lib/utils";

type Gt = ReturnType<typeof useGT>;

export function Mono({ children, className }: { children: ReactNode; className?: string }) {
  return <span className={cn("font-chrome text-2xs", className)}>{children}</span>;
}

/** The product that answers, such as Docker Desktop; null until an engine is connected. */
export function dockerEngineName(engine: DockerEngineStatus): string | null {
  if (engine.status !== "connected") return null;
  return {
    linux: "Docker Engine",
    desktop: "Docker Desktop",
    colima: "Colima",
    orbstack: "OrbStack",
    unknown: "Docker",
  }[engine.engine.product];
}

export function dockerStateLabel(state: DockerContainerState | undefined, gt: Gt): string {
  switch (state) {
    case "running":
      return gt({ context: "Docker container state" })`running`;
    case "paused":
      return gt({ context: "Docker container state" })`paused`;
    case "created":
      return gt({ context: "Docker container state" })`created`;
    case "exited":
      return gt({ context: "Docker container state" })`exited`;
    case "dead":
      return gt({ context: "Docker container state" })`dead`;
    case undefined:
      return gt({ context: "Docker container state" })`unknown`;
  }
}

/** Every state is written beside its light; only running is lit. */
export function DockerStateText({ state }: { readonly state: DockerContainerState | undefined }) {
  const gt = useGT();
  if (state === undefined) return null;
  return (
    <Mono
      className={cn(
        "shrink-0",
        state === "running" ? "text-(--instrument-lit-ink)" : "text-muted-foreground",
      )}
    >
      {dockerStateLabel(state, gt)}
    </Mono>
  );
}

const DAY_MS = 24 * 60 * 60 * 1000;

/** A deleted thread's resource waiting out its rule: warning surface, icon and text. */
export function DockerPendingRemoval({ removeAfter }: { readonly removeAfter: DateTime.Utc }) {
  const gt = useGT();
  const now = Date.parse(useNowMinute());
  const days = Math.ceil((DateTime.toEpochMillis(removeAfter) - now) / DAY_MS);
  return (
    <span className="flex shrink-0 items-center gap-1 text-warning-foreground">
      <ClockIcon aria-hidden className="size-3" />
      <Mono>
        {days <= 0
          ? gt`removing`
          : gt`removes in ${plural({ count: days }, { one: part`${{ count: days }} day`, other: part`${{ count: days }} days` })}`}
      </Mono>
    </span>
  );
}
