import {
  dockerResourceName,
  type DockerSchematicModule,
} from "@noli/client-runtime/docker/stack-map";
import type { DockerContainerState, DockerResource } from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { part, plural, T, useGT } from "gt-react";
import { ClockIcon, ContainerIcon, FolderOpenIcon, HardDriveIcon, PinIcon } from "lucide-react";
import { useState, type CSSProperties, type ReactNode } from "react";

import { BRAILLE_CELL } from "@noli/shared/brand/braille";
import { useNowMinute } from "../../hooks/useNowMinute";
import { formatBytes } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { DockerResourceMenu } from "./DockerActions";
import { useDockerSurface } from "./dockerSurface";
import { DockerVolumeFilesDialog } from "./DockerVolumeFilesDialog";

type Gt = ReturnType<typeof useGT>;

// Rails are rules of dots spaced like a braille cell's, not braille glyphs.
const PITCH_X = BRAILLE_CELL.columns[1] - BRAILLE_CELL.columns[0];
const PITCH_Y = BRAILLE_CELL.rows[1] - BRAILLE_CELL.rows[0];
const dots = (token: string) =>
  `radial-gradient(circle, var(${token}) ${BRAILLE_CELL.radius}px, transparent ${BRAILLE_CELL.radius + 0.35}px)`;
const rule = (token: string, axis: "x" | "y"): CSSProperties => ({
  backgroundImage: dots(token),
  backgroundSize: axis === "x" ? `${PITCH_X}px 100%` : `100% ${PITCH_Y}px`,
  backgroundRepeat: axis === "x" ? "repeat-x" : "repeat-y",
  backgroundPosition: "0 0",
});
const RULE_STYLES = {
  x: { lit: rule("--instrument-lit", "x"), unlit: rule("--instrument-unlit", "x") },
  y: { lit: rule("--instrument-lit", "y"), unlit: rule("--instrument-unlit", "y") },
};

/** A dotted rule: lit only while something on it runs. */
export function DottedRule({
  lit,
  axis = "x",
  className,
}: {
  readonly lit: boolean;
  readonly axis?: "x" | "y";
  readonly className?: string;
}) {
  return (
    <span
      aria-hidden
      className={cn("block shrink-0", axis === "x" ? "h-1" : "w-1", className)}
      style={RULE_STYLES[axis][lit ? "lit" : "unlit"]}
    />
  );
}

export function Mono({ children, className }: { children: ReactNode; className?: string }) {
  return <span className={cn("font-chrome text-2xs", className)}>{children}</span>;
}

export function dockerStateLabel(state: DockerContainerState, gt: Gt): string {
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

/** `127.0.0.1:5433->5432/tcp` reads as `:5433`, the port on this machine. */
export function dockerHostPort(port: string): string {
  const host = port.split("->")[0] ?? port;
  const colon = host.lastIndexOf(":");
  return colon === -1 ? host : `:${host.slice(colon + 1)}`;
}

/** A published port, drawn as a jack: filled while its container runs. */
export function DockerJack({ port, live }: { readonly port: string; readonly live: boolean }) {
  return (
    <span className="flex items-center gap-1">
      <span
        aria-hidden
        className={cn(
          "inline-block size-2 rounded-full border",
          live
            ? "border-(--instrument-lit) bg-(--instrument-lit)"
            : "border-(--instrument-unlit) bg-transparent",
        )}
      />
      <Mono className={live ? "text-(--instrument-lit-ink)" : "text-muted-foreground"}>
        {dockerHostPort(port)}
      </Mono>
    </span>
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

/** Kept is plain: a pin and a word, never lit, never the warning surface. */
function Kept() {
  return (
    <span className="flex shrink-0 items-center gap-0.5 text-muted-foreground">
      <PinIcon aria-hidden className="size-3" />
      <Mono>
        <T>kept</T>
      </Mono>
    </span>
  );
}

/** A volume plugged in beneath its module, or on its own when nothing drawn mounts it. */
export function DockerCartridge({
  name,
  resource,
}: {
  readonly name: string;
  readonly resource: DockerResource | null;
}) {
  const gt = useGT();
  const { browse, operate } = useDockerSurface();
  const [browsing, setBrowsing] = useState(false);
  const pending = resource?.removeAfter;
  const owned = resource !== null && resource.owner.kind !== "user";
  return (
    <div
      className={cn(
        "group/cartridge flex min-w-0 items-center gap-1.5 rounded-sm border border-dashed px-1.5 py-0.5",
        pending === undefined ? "border-border" : "border-warning/60 bg-warning/8",
      )}
    >
      <HardDriveIcon aria-hidden className="size-3 shrink-0 text-muted-foreground" />
      <Mono className="min-w-0 truncate text-foreground/85 group-focus-within/cartridge:break-all group-focus-within/cartridge:whitespace-normal">
        {name}
      </Mono>
      {resource?.sizeBytes !== undefined ? (
        <Mono className="shrink-0 text-muted-foreground">{formatBytes(resource.sizeBytes)}</Mono>
      ) : null}
      {resource?.keep ? <Kept /> : null}
      {pending !== undefined ? <DockerPendingRemoval removeAfter={pending} /> : null}
      <span aria-hidden className="flex-1" />
      {browse && owned ? (
        <Button
          size="icon-xs"
          variant="ghost"
          className="-my-1 shrink-0"
          aria-label={gt`Browse files in ${{ name }}`}
          onClick={() => setBrowsing(true)}
        >
          <FolderOpenIcon className="size-3" />
        </Button>
      ) : null}
      {browsing && resource !== null ? (
        <DockerVolumeFilesDialog volume={resource} onOpenChange={setBrowsing} />
      ) : null}
      {operate && owned ? <DockerResourceMenu resource={resource} /> : null}
    </div>
  );
}

/**
 * A container on its rail: name, state beside its light, image, ports as jacks, live meters when
 * it runs and stats are on, volumes beneath.
 */
export function DockerModuleCard({
  module,
  layout,
  meters = null,
}: {
  readonly module: DockerSchematicModule;
  readonly layout: "map" | "panel";
  readonly meters?: ReactNode;
}) {
  const gt = useGT();
  const { container } = module;
  const live = container.state === "running";
  const name = dockerResourceName(container);
  return (
    <div className={cn("flex min-w-0 flex-col", layout === "map" ? "w-64" : "w-full")}>
      {layout === "map" ? <DottedRule lit={live} axis="y" className="mx-auto h-3" /> : null}
      <div
        className={cn(
          "group/module rounded-xl border border-t-2 bg-card px-2.5 pt-1.5 pb-2",
          live
            ? "border-border border-t-(--instrument-lit)"
            : "border-border/70 border-t-(--instrument-unlit)",
        )}
      >
        <div className="flex min-w-0 items-center justify-between gap-2">
          <span className="min-w-0 truncate text-sm font-medium text-foreground group-focus-within/module:break-all group-focus-within/module:whitespace-normal">
            {name}
          </span>
          <span className="flex shrink-0 items-center gap-1">
            <DockerStateText state={container.state} />
            <DockerResourceMenu resource={container} />
          </span>
        </div>
        {container.image !== undefined ? (
          <Mono className="block truncate text-muted-foreground">{container.image}</Mono>
        ) : null}
        {module.alsoOn.length > 0 ? (
          <Mono className="block truncate text-muted-foreground">
            {gt`also on ${{ networks: module.alsoOn.join(", ") }}`}
          </Mono>
        ) : null}
        {container.ports !== undefined && container.ports.length > 0 ? (
          <div className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1">
            {container.ports.map((port) => (
              <DockerJack key={port} port={port} live={live} />
            ))}
          </div>
        ) : null}
        {live ? meters : null}
      </div>
      {module.volumes.length > 0 ? (
        <>
          <DottedRule
            lit={false}
            axis="y"
            className={layout === "map" ? "mx-auto h-2" : "ms-3 h-1.5"}
          />
          <div className={cn("flex flex-col gap-1", layout === "panel" && "ms-3")}>
            {module.volumes.map((volume) => (
              <DockerCartridge key={volume.name} name={volume.name} resource={volume.resource} />
            ))}
          </div>
        </>
      ) : null}
    </div>
  );
}

/** A container of a lane with nothing running: a bead on a dim rail, its actions one press away. */
export function DockerBead({ container }: { readonly container: DockerResource }) {
  return (
    <DockerResourceMenu
      resource={container}
      trigger={
        <>
          <ContainerIcon aria-hidden className="size-3 text-muted-foreground" />
          <span className="max-w-40 truncate text-xs text-foreground/80 group-focus-visible/bead:max-w-none">
            {dockerResourceName(container)}
          </span>
          <DockerStateText state={container.state} />
        </>
      }
    />
  );
}

/** "+3": containers a lane holds beyond what it draws. */
export function DockerMoreCount({
  count,
  onExpand,
  busy,
}: {
  readonly count: number;
  readonly onExpand: (() => void) | null;
  readonly busy: boolean;
}) {
  const gt = useGT();
  if (count === 0) return null;
  const label = `+${count}`;
  return onExpand === null ? (
    <Mono className="shrink-0 text-muted-foreground">{label}</Mono>
  ) : (
    <Button
      size="xs"
      variant="ghost-muted"
      disabled={busy}
      aria-label={gt`${plural({ count }, { one: part`Show ${{ count }} more container`, other: part`Show ${{ count }} more containers` })}`}
      onClick={onExpand}
    >
      {label}
    </Button>
  );
}

/** A network's name heading its rail, marked shared when it isn't the lane's own. */
export function RailHeading({
  name,
  shared,
  lit,
  short = false,
}: {
  readonly name: string;
  readonly shared: boolean;
  readonly lit: boolean;
  readonly short?: boolean;
}) {
  const gt = useGT();
  return (
    <>
      <h4
        className={cn(
          "min-w-0 shrink truncate font-chrome text-2xs font-normal",
          lit ? "text-foreground/80" : "text-muted-foreground",
        )}
      >
        {name === "" ? gt`no network` : name}
      </h4>
      {shared ? <Mono className="shrink-0 text-muted-foreground">{gt`shared`}</Mono> : null}
      <DottedRule lit={lit} className={short ? "w-6" : "min-w-8 flex-1"} />
    </>
  );
}
