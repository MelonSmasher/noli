import { scopeProjectRef } from "@noli/client-runtime/environment";
import {
  dockerLaneSchematic,
  dockerResourceName,
  type DockerSchematicModule,
} from "@noli/client-runtime/docker/stack-map";
import {
  dockerContainerStats,
  type DockerContainerStats,
  type DockerLaneStats,
} from "@noli/client-runtime/docker/stats";
import { dockerHostPortOf } from "@noli/client-runtime/docker/thread-block";
import {
  dockerResourceKey,
  dockerResourcesInput,
  type DockerResourcesState,
} from "@noli/client-runtime/state/docker";
import {
  DOCKER_LIST_PAGE_MAX,
  DOCKER_STATS_LANES_MAX,
  type DockerAdoptInput,
  type DockerDiskUse,
  type DockerEndpointSource,
  type DockerEngineStatus,
  dockerLaneId,
  type DockerLane,
  type DockerResource,
  type DockerResourceCounts,
  type DockerResourceScope,
  type DockerSummary,
  type EnvironmentId,
  type ProjectId,
  type ScopedThreadRef,
  type ThreadId,
} from "@noli/contracts";
import { Link, useNavigate } from "@tanstack/react-router";
import * as DateTime from "effect/DateTime";
import { AsyncResult } from "effect/reactivity";
import { part, plural, T, useGT, useMessages, Var } from "gt-react";
import {
  BrushCleaningIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ContainerIcon,
  EllipsisIcon,
  FolderOpenIcon,
  HardDriveIcon,
  KeyRoundIcon,
  LayersIcon,
  LockIcon,
  NetworkIcon,
  PinIcon,
  ScrollTextIcon,
} from "lucide-react";
import { memo, use, useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";

import { useRelativeTimeState } from "../../hooks/useRelativeTimeState";
import { formatBytes, formatFixed } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { type DockerSurfaceScope, useRightPanelStore } from "../../rightPanelStore";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { dockerEnvironment } from "../../state/docker";
import { useProject, useQuietThreadShell, useServerConfigs } from "../../state/entities";
import {
  formatEnvironmentQueryError,
  useEnvironmentQuery,
  useEnvironmentQuerySelector,
} from "../../state/query";
import { useAtomCommand } from "../../state/use-atom-command";
import { buildThreadRouteParams } from "../../threadRoutes";
import { BrailleColumns, BrailleMeter } from "../motion/BrailleMeter";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import { DockerLogsDialog, DockerResourceMenu } from "./DockerActions";
import { openDockerCleanup } from "./dockerCleanupDialogStore";
import { useOpenDockerSettings } from "./dockerNavigation";
import { AdoptButton, failureText, RevokeButton, ThreadTitle } from "./DockerOwnership";
import { dockerEngineName, DockerPendingRemoval, DockerStateText, Mono } from "./DockerSchematic";
import {
  DockerStatsContext,
  formatCpuPercent,
  memoryTone,
  useDockerLaneStats,
  useDockerStatsView,
  useVisibleDockerLanes,
} from "./DockerStats";
import {
  DockerSurfaceContext,
  useDocumentVisible,
  useDockerSurface,
  useDockerSurfaceValue,
} from "./dockerSurfaceContext";
import { HiddenThreadContext } from "../chat/backgroundThread";
import { DockerVolumeFilesDialog } from "./DockerVolumeFilesDialog";
import { toastManager } from "../ui/toast";

type Gt = ReturnType<typeof useGT>;
type ResourcesAtom = ReturnType<typeof dockerEnvironment.resources>;

/** Lanes to ask for when "N more" is pressed: everything the subscription allows. */
const DOCKER_ALL_LANES = 200;
const ROW_METER_CELLS = 4;
const LOAD_METER_CELLS = 8;
/** Dot columns in the disk bar. */
const DISK_BAR_COLUMNS = 64;
const NO_READING = "–";

const SCOPES = ["thread", "project", "all"] as const satisfies ReadonlyArray<DockerSurfaceScope>;

function scopeLabel(scope: DockerSurfaceScope, gt: Gt): string {
  switch (scope) {
    case "thread":
      return gt`This thread`;
    case "project":
      return gt`This project`;
    case "all":
      return gt`All projects`;
  }
}

/** "1 container, 2 volumes", leaving out what a lane has none of. */
function countsText(counts: DockerResourceCounts, gt: Gt): string {
  const { containers, volumes, images, networks } = counts;
  return [
    containers === 0
      ? null
      : gt`${plural({ count: containers }, { one: part`${{ count: containers }} container`, other: part`${{ count: containers }} containers` })}`,
    volumes === 0
      ? null
      : gt`${plural({ count: volumes }, { one: part`${{ count: volumes }} volume`, other: part`${{ count: volumes }} volumes` })}`,
    images === 0
      ? null
      : gt`${plural({ count: images }, { one: part`${{ count: images }} image`, other: part`${{ count: images }} images` })}`,
    networks === 0
      ? null
      : gt`${plural({ count: networks }, { one: part`${{ count: networks }} network`, other: part`${{ count: networks }} networks` })}`,
  ]
    .filter((text) => text !== null)
    .join(", ");
}

function endpointSourceLabel(source: DockerEndpointSource, gt: Gt): string {
  switch (source) {
    case "setting":
      return gt`Chosen in Settings`;
    case "env":
      return gt`From DOCKER_HOST`;
    case "context":
      return gt`From the current Docker context`;
    case "known":
      return gt`Found at a known path`;
  }
}

/** Which engine answers: its ID once connected, else the socket tried. */
function engineKey(engine: DockerEngineStatus): string {
  switch (engine.status) {
    case "connected":
      return `id:${engine.engine.id}`;
    case "unavailable":
      return `socket:${engine.endpoint.socketPath}`;
    case "none":
      return "none";
  }
}

function newerDiskUse(summary: DockerSummary | null, than: DockerSummary): boolean {
  if (summary === null || summary.diskUse === null) return false;
  if (than.diskUse === null) return true;
  return (
    DateTime.toEpochMillis(summary.diskUse.countedAt) >=
    DateTime.toEpochMillis(than.diskUse.countedAt)
  );
}

const selectEpoch = (result: AsyncResult.AsyncResult<DockerResourcesState, unknown>) =>
  AsyncResult.getOrElse(result, () => null)?.pagesEpoch ?? 0;
const selectPatched = (result: AsyncResult.AsyncResult<DockerResourcesState, unknown>) =>
  AsyncResult.getOrElse(result, () => null)?.patchedRows ?? null;

interface LoadedContainers {
  readonly epoch: number;
  readonly rows: ReadonlyArray<DockerResource>;
  readonly total: number;
}

/**
 * The containers a lane holds beyond the ones the snapshot sent, paged in on request. Only an
 * expanded lane reads the subscription, so other lanes don't render for its changes.
 */
function useLaneExtras(lane: DockerLane, resources: ResourcesAtom) {
  const gt = useGT();
  const m = useMessages();
  const { environmentId, scope } = useDockerSurface();
  const list = useAtomCommand(dockerEnvironment.list, { reportFailure: false });
  const [pages, setPages] = useState<LoadedContainers | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const followed = pages === null ? null : resources;
  const epoch = useEnvironmentQuerySelector(followed, selectEpoch);
  const patched = useEnvironmentQuerySelector(followed, selectPatched);
  // Pages read before the server said to start over may be stale, so they are dropped.
  const loaded = pages !== null && pages.epoch === epoch ? pages : null;
  const drawn = new Set(lane.rows.filter((row) => row.kind === "container").map((row) => row.id));
  const extras =
    loaded === null
      ? []
      : loaded.rows.flatMap((row) => {
          if (drawn.has(row.id)) return [];
          const next = patched?.get(dockerResourceKey(row));
          if (next === null) return [];
          return [next ?? row];
        });
  const remaining = Math.max(
    0,
    (loaded?.total ?? lane.counts.containers) - drawn.size - extras.length,
  );

  const loadMore = async () => {
    setLoading(true);
    setError(null);
    const pagesEpoch = loaded?.epoch ?? selectEpoch(appAtomRegistry.get(resources));
    const offset = loaded?.rows.length ?? 0;
    const result = await list({
      environmentId,
      input: { scope, lane: lane.id, kind: "container", offset, limit: DOCKER_LIST_PAGE_MAX },
    });
    setLoading(false);
    if (result._tag !== "Success") {
      setError(formatEnvironmentQueryError(result.cause, m) ?? gt`Could not read more.`);
      return;
    }
    setPages({
      epoch: pagesEpoch,
      rows: [...(loaded?.rows ?? []), ...result.value.rows],
      total: result.value.total,
    });
  };

  return {
    extras,
    remaining,
    loading,
    error,
    expanded: loaded !== null,
    loadMore,
    collapse: () => setPages(null),
  };
}

function Reading({
  label,
  value,
  text,
  tone = null,
}: {
  readonly label: string;
  readonly value: number | null;
  readonly text: string;
  readonly tone?: "warning" | "error" | null;
}) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <Mono className="shrink-0 text-muted-foreground">{label}</Mono>
      {value === null ? null : (
        <BrailleMeter value={value} cells={ROW_METER_CELLS} tone={tone} className="h-3 w-auto" />
      )}
      <Mono className="min-w-12 shrink-0 text-end tabular-nums text-foreground/85">{text}</Mono>
    </span>
  );
}

/** CPU fills at one core and may read past 100%; memory against its limit or the machine. */
function ContainerReadings({
  stats,
  active,
}: {
  readonly stats: DockerContainerStats | null;
  /** False while stats are off for this surface: the readings show dashes, never zeros. */
  readonly active: boolean;
}) {
  const gt = useGT();
  const sampled = active && stats !== null;
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-0.5">
      <Reading
        label={gt({ context: "Docker stats label, CPU" })`CPU`}
        value={sampled ? Math.min(100, stats.cpuPercent) : null}
        text={sampled ? formatCpuPercent(stats.cpuPercent) : NO_READING}
      />
      <Reading
        label={gt({ context: "Docker stats label, memory" })`Mem`}
        value={sampled ? stats.memoryPercent : null}
        tone={sampled ? memoryTone(stats.memoryPercent) : null}
        text={sampled ? formatBytes(stats.memoryBytes) : NO_READING}
      />
    </span>
  );
}

function DetailLine({
  icon,
  label,
  children,
}: {
  readonly icon: ReactNode;
  readonly label: string;
  readonly children: ReactNode;
}) {
  return (
    <li className="flex min-h-7 min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
      <span className="flex w-20 shrink-0 items-center gap-1.5 text-xs text-muted-foreground">
        {icon}
        {label}
      </span>
      {children}
    </li>
  );
}

/** A volume a container mounts, or one its owner keeps unmounted: size, fate, Files, actions. */
function VolumeLine({
  name,
  resource,
}: {
  readonly name: string;
  readonly resource: DockerResource | null;
}) {
  const gt = useGT();
  const { browse, operate } = useDockerSurface();
  const [browsing, setBrowsing] = useState(false);
  const owned = resource !== null && resource.owner.kind !== "user";
  return (
    <DetailLine icon={<HardDriveIcon aria-hidden className="size-3.5" />} label={gt`Volume`}>
      <span className="min-w-0 break-all text-sm text-foreground">{name}</span>
      {resource?.sizeBytes !== undefined ? (
        <Mono className="text-muted-foreground">{formatBytes(resource.sizeBytes)}</Mono>
      ) : null}
      {resource?.keep ? (
        <span className="flex items-center gap-1 text-muted-foreground">
          <PinIcon aria-hidden className="size-3" />
          <Mono>
            <T>Kept</T>
          </Mono>
        </span>
      ) : null}
      {resource?.removeAfter !== undefined ? (
        <DockerPendingRemoval removeAfter={resource.removeAfter} />
      ) : null}
      <span aria-hidden className="flex-1" />
      {browse && owned ? (
        <Button size="xs" variant="ghost" onClick={() => setBrowsing(true)}>
          <FolderOpenIcon aria-hidden className="size-3.5" />
          <T>Files</T>
        </Button>
      ) : null}
      {browsing && resource !== null ? (
        <DockerVolumeFilesDialog volume={resource} onOpenChange={setBrowsing} />
      ) : null}
      {operate && owned ? <DockerResourceMenu resource={resource} /> : null}
    </DetailLine>
  );
}

/**
 * One container: name, port, state and its menu; CPU and memory beneath while it runs. It opens in
 * place to its image, networks, ports and volumes.
 */
function ContainerRow({
  module,
  network,
  stats,
  statsActive,
}: {
  readonly module: DockerSchematicModule;
  /** The network the container is drawn on; empty for none. */
  readonly network: string;
  readonly stats: DockerLaneStats | null;
  readonly statsActive: boolean;
}) {
  const gt = useGT();
  const { operate } = useDockerSurface();
  const [open, setOpen] = useState(false);
  const [logsOpen, setLogsOpen] = useState(false);
  const { container } = module;
  const live = container.state === "running";
  const name = dockerResourceName(container);
  const ports = container.ports ?? [];
  const containerStats = dockerContainerStats(stats, container.id);
  const detailsId = `docker-row-${container.id}`;
  const rates =
    statsActive && containerStats !== null
      ? gt`↓ ${{ received: `${formatBytes(containerStats.receivedPerSecond)}/s` }} ↑ ${{ sent: `${formatBytes(containerStats.sentPerSecond)}/s` }}`
      : null;
  return (
    <li className="relative border-t border-border/60 first:border-t-0">
      {live ? (
        <span aria-hidden className="absolute start-0 top-3 h-2.5 w-0.5 bg-(--instrument-lit)" />
      ) : null}
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-0.5 py-1.5 ps-1.5 pe-2">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={detailsId}
          onClick={() => setOpen((value) => !value)}
          className="flex min-h-7 min-w-0 flex-1 basis-32 cursor-pointer items-center gap-1.5 rounded-xs text-start"
        >
          {open ? (
            <ChevronDownIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          ) : (
            <ChevronRightIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
          )}
          <span
            className={cn(
              "min-w-0 truncate text-sm text-foreground",
              open ? "font-semibold" : "font-medium",
            )}
          >
            {name}
          </span>
        </button>
        {ports[0] !== undefined ? (
          <Mono className={live ? "text-(--instrument-lit-ink)" : "text-muted-foreground"}>
            {dockerHostPortOf(ports[0])}
          </Mono>
        ) : null}
        <DockerStateText state={container.state} />
        {live ? (
          <span className="order-5 w-full ps-5 @min-[36rem]/docker:order-4 @min-[36rem]/docker:w-auto @min-[36rem]/docker:ps-0">
            <ContainerReadings stats={containerStats} active={statsActive} />
          </span>
        ) : null}
        <span className="order-4 flex shrink-0 @min-[36rem]/docker:order-5">
          <DockerResourceMenu resource={container} />
        </span>
      </div>
      {open ? (
        <ul id={detailsId} className="flex flex-col pb-2 ps-6 pe-2">
          {container.image !== undefined ? (
            <DetailLine icon={<LayersIcon aria-hidden className="size-3.5" />} label={gt`Image`}>
              <code className="min-w-0 break-all font-chrome text-xs text-foreground">
                {container.image}
              </code>
              <span aria-hidden className="flex-1" />
              {operate ? (
                <Button size="xs" variant="ghost" onClick={() => setLogsOpen(true)}>
                  <ScrollTextIcon aria-hidden className="size-3.5" />
                  <T>Logs</T>
                </Button>
              ) : null}
            </DetailLine>
          ) : null}
          {network !== "" ? (
            <DetailLine icon={<NetworkIcon aria-hidden className="size-3.5" />} label={gt`Network`}>
              <code className="min-w-0 break-all font-chrome text-xs text-foreground">
                {[network, ...module.alsoOn].join(", ")}
              </code>
              {rates !== null ? (
                <Mono className="ms-auto tabular-nums text-muted-foreground">{rates}</Mono>
              ) : null}
            </DetailLine>
          ) : null}
          {ports.length > 0 ? (
            <DetailLine
              icon={<span aria-hidden className="inline-block size-2 rounded-full border" />}
              label={gt`Ports`}
            >
              <code className="min-w-0 break-all font-chrome text-xs text-foreground">
                {ports.join(", ")}
              </code>
            </DetailLine>
          ) : null}
          {module.volumes.map((volume) => (
            <VolumeLine key={volume.name} name={volume.name} resource={volume.resource} />
          ))}
        </ul>
      ) : null}
      {logsOpen ? <DockerLogsDialog container={container} onOpenChange={setLogsOpen} /> : null}
    </li>
  );
}

/** An owner's Stop all or Start all, and its menu: Clean up… and the thread itself. */
function OwnerActions({
  lane,
  name,
  isCurrentThread,
}: {
  readonly lane: DockerLane;
  readonly name: string;
  readonly isCurrentThread: boolean;
}) {
  const gt = useGT();
  const { environmentId, operate, clean } = useDockerSurface();
  const navigate = useNavigate();
  const stopLane = useAtomCommand(dockerEnvironment.stopLane, { reportFailure: false });
  const startLane = useAtomCommand(dockerEnvironment.startLane, { reportFailure: false });
  const [busy, setBusy] = useState(false);
  if (lane.owner.kind === "user") return null;
  const owner =
    lane.owner.kind === "thread"
      ? ({ kind: "thread", threadId: lane.owner.threadId } as const)
      : ({ kind: "project", projectId: lane.owner.projectId } as const);
  const deleted = lane.group === "deleted";
  const stopped = deleted ? 0 : lane.counts.containers - lane.counts.running;
  const act = async (action: "stop" | "start") => {
    setBusy(true);
    const result = await (action === "stop" ? stopLane : startLane)({
      environmentId,
      input: { owner },
    });
    setBusy(false);
    const title =
      action === "stop" ? gt`Could not stop ${{ name }}` : gt`Could not start ${{ name }}`;
    const description = failureText(result, title);
    if (description !== null) toastManager.add({ type: "error", title, description });
  };
  const threadId = lane.owner.kind === "thread" && !deleted ? lane.owner.threadId : null;
  const menu = [
    clean ? (
      <MenuItem
        key="clean"
        onClick={() => openDockerCleanup({ environmentId, scope: owner, preset: "cleanup" })}
      >
        <BrushCleaningIcon />
        <T>Clean up…</T>
      </MenuItem>
    ) : null,
    threadId !== null && !isCurrentThread ? (
      <MenuItem
        key="open"
        onClick={() =>
          void navigate({
            to: "/$environmentId/$threadId",
            params: buildThreadRouteParams({ environmentId, threadId }),
          })
        }
      >
        <ContainerIcon />
        <T>Open thread</T>
      </MenuItem>
    ) : null,
  ].filter((item) => item !== null);
  return (
    <span className="flex shrink-0 items-center gap-0.5">
      {operate && lane.counts.running > 0 ? (
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          aria-label={gt`Stop all of ${{ name }}`}
          onClick={() => void act("stop")}
        >
          <T>Stop all</T>
        </Button>
      ) : null}
      {operate && lane.counts.running === 0 && stopped > 0 ? (
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          aria-label={gt`Start all of ${{ name }}`}
          onClick={() => void act("start")}
        >
          <T>Start all</T>
        </Button>
      ) : null}
      {menu.length > 0 ? (
        <Menu>
          <MenuTrigger
            aria-label={gt`Actions for ${{ name }}`}
            render={<Button size="icon-xs" variant="ghost" />}
          >
            <EllipsisIcon className="size-3.5" />
          </MenuTrigger>
          <MenuPopup align="end">{menu}</MenuPopup>
        </Menu>
      ) : null}
    </span>
  );
}

/** What a thread's deletion leaves behind: what was kept moves to the project. */
function FateLine({
  lane,
  projectTitle,
}: {
  readonly lane: DockerLane;
  readonly projectTitle: string | undefined;
}) {
  const gt = useGT();
  const owner = lane.owner;
  if (owner.kind !== "thread" || lane.group === "deleted") return null;
  const kept = lane.rows.filter(
    (row) => row.keep && row.owner.kind === "thread" && row.owner.threadId === owner.threadId,
  ).length;
  if (kept === 0) return null;
  return (
    <p className="flex w-full flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs">
      <span className="flex items-center gap-1 font-chrome text-muted-foreground">
        <PinIcon aria-hidden className="size-3" />
        <T>On thread deletion</T>
      </span>
      <span className="text-foreground/85">
        {projectTitle === undefined
          ? gt`${plural({ count: kept }, { one: part`${{ count: kept }} kept resource moves to its project.`, other: part`${{ count: kept }} kept resources move to its project.` })}`
          : gt`${plural({ count: kept }, { one: part`${{ count: kept }} kept resource moves to ${{ project: projectTitle }}.`, other: part`${{ count: kept }} kept resources move to ${{ project: projectTitle }}.` })}`}
      </span>
    </p>
  );
}

/** A thread's, deleted thread's or project's resources: the owner above, its containers below. */
const OwnedLane = memo(function OwnedLane({
  lane,
  resources,
  currentThreadId,
}: {
  readonly lane: DockerLane;
  readonly resources: ResourcesAtom;
  readonly currentThreadId: ThreadId;
}) {
  const gt = useGT();
  const { environmentId } = useDockerSurface();
  const threadId = lane.owner.kind === "thread" ? lane.owner.threadId : null;
  const shell = useQuietThreadShell(threadId === null ? null : { environmentId, threadId });
  const projectTitle = useProject(
    lane.owner.kind === "user" ? null : scopeProjectRef(environmentId, lane.owner.projectId),
  )?.title;
  const extras = useLaneExtras(lane, resources);
  const { observe } = use(DockerStatsContext);
  const stats = useDockerLaneStats(lane.id);
  const focused = useRef(false);
  const drawn = lane.rows.filter((row) => row.kind === "container");
  const schematic = dockerLaneSchematic(
    lane,
    extras.expanded ? [...drawn, ...extras.extras] : undefined,
  );
  const live = lane.counts.running > 0;
  const deleted = lane.group === "deleted";
  const isCurrentThread = threadId === currentThreadId;
  const headingId = `docker-lane-heading-${lane.id}`;
  const name =
    lane.owner.kind === "thread"
      ? (shell?.title ?? (deleted ? gt`Deleted thread` : gt`Thread`))
      : (projectTitle ?? gt`Project`);
  const observed = live ? observe?.(lane.id) : undefined;
  const ref = (node: HTMLElement | null) => {
    // Widening the scope keeps this thread's own resources in view.
    if (node !== null && isCurrentThread && !focused.current) {
      focused.current = true;
      node.scrollIntoView({ block: "nearest" });
    }
    return observed?.(node);
  };
  const meta = [
    live
      ? null
      : deleted
        ? gt`deleted, ${{ counts: countsText(lane.counts, gt) }} waiting`
        : lane.owner.kind === "project"
          ? gt`kept in the project`
          : shell?.archivedAt
            ? gt`archived`
            : lane.counts.containers > 0
              ? gt`stopped`
              : null,
    countsText(lane.counts, gt),
    lane.bytes === null ? null : gt`disk ${{ bytes: formatBytes(lane.bytes) }}`,
  ].filter((text) => text !== null && text !== "");
  return (
    <section
      ref={ref}
      id={`docker-lane-${lane.id}`}
      aria-labelledby={headingId}
      className="border-t border-border first:border-t-0"
    >
      <div className="relative flex flex-wrap items-start gap-x-3 gap-y-1.5 bg-background px-3 pt-2.5 pb-2">
        {isCurrentThread ? (
          <span aria-hidden className="absolute inset-y-0 start-0 w-0.5 bg-(--instrument-lit)" />
        ) : null}
        <div className="flex min-w-0 flex-1 basis-40 flex-col gap-0.5">
          {lane.owner.kind === "thread" && projectTitle !== undefined ? (
            <span className="truncate text-xs font-medium text-muted-foreground">
              {projectTitle}
            </span>
          ) : null}
          <h3
            id={headingId}
            className={cn(
              "min-w-0 text-sm font-medium break-words text-foreground",
              deleted && "text-foreground/70 line-through decoration-muted-foreground/50",
            )}
          >
            {threadId !== null && !deleted && !isCurrentThread ? (
              <Link
                to="/$environmentId/$threadId"
                params={buildThreadRouteParams({ environmentId, threadId })}
                className="underline-offset-2 hover:underline"
              >
                {name}
              </Link>
            ) : (
              name
            )}
          </h3>
          <span className="flex flex-wrap gap-x-3 gap-y-0.5">
            {live ? (
              <Mono className="text-(--instrument-lit-ink)">
                {gt`${{ count: lane.counts.running }} running`}
              </Mono>
            ) : null}
            {meta.map((text) => (
              <Mono key={text} className="text-muted-foreground">
                {text}
              </Mono>
            ))}
          </span>
        </div>
        <OwnerActions lane={lane} name={name} isCurrentThread={isCurrentThread} />
        <FateLine lane={lane} projectTitle={projectTitle} />
      </div>
      <ul className="border-t border-border/60">
        {schematic.rails.flatMap((rail) =>
          rail.modules.map((module) => (
            <ContainerRow
              key={module.container.id}
              module={module}
              network={rail.id === "" ? "" : rail.name}
              stats={stats.stats}
              statsActive={stats.active}
            />
          )),
        )}
      </ul>
      {schematic.looseVolumes.length > 0 ? (
        <ul className="flex flex-col border-t border-border/60 px-3 py-1">
          {schematic.looseVolumes.map((volume) => (
            <VolumeLine key={volume.id} name={volume.name} resource={volume} />
          ))}
        </ul>
      ) : null}
      {extras.remaining > 0 || extras.expanded || extras.error !== null ? (
        <div className="flex flex-wrap items-center gap-2 border-t border-border/60 px-3 py-1.5">
          {extras.remaining > 0 ? (
            <Button
              size="xs"
              variant="ghost-muted"
              disabled={extras.loading}
              onClick={() => void extras.loadMore()}
            >
              {gt`${plural({ count: extras.remaining }, { one: part`Show ${{ count: extras.remaining }} more container`, other: part`Show ${{ count: extras.remaining }} more containers` })}`}
            </Button>
          ) : null}
          {extras.expanded ? (
            <Button size="xs" variant="ghost-muted" onClick={extras.collapse}>
              <T>Show fewer</T>
            </Button>
          ) : null}
          {extras.error !== null ? (
            <span role="alert" className="text-xs text-destructive-foreground">
              {extras.error}
            </span>
          ) : null}
        </div>
      ) : null}
    </section>
  );
});

/** Each thread given access to one of yours, with Revoke. */
function AccessLines({ resource }: { readonly resource: DockerResource }) {
  const { environmentId, operate } = useDockerSurface();
  return resource.access?.map((threadId) => (
    <span key={threadId} className="flex min-w-0 items-center gap-1.5 ps-6">
      <KeyRoundIcon aria-hidden className="size-3 shrink-0 text-muted-foreground" />
      <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        <ThreadTitle environmentId={environmentId} threadId={threadId} />
      </span>
      {operate ? (
        <RevokeButton
          environmentId={environmentId}
          threadId={threadId}
          resources={[{ kind: resource.kind, id: resource.id }]}
          label={dockerResourceName(resource)}
        />
      ) : null}
    </span>
  ));
}

/** Yours whose evidence points at one thread: yours until you adopt it. */
function InferredLane({ lane }: { readonly lane: DockerLane }) {
  const gt = useGT();
  const { environmentId, operate } = useDockerSurface();
  const threadId = lane.inferredThreadId;
  // A drawn container's volumes and networks can belong to another lane, shown there.
  const own = lane.rows.filter((row) => dockerLaneId(row.owner, row.inferredThreadId) === lane.id);
  const containers = own.filter((row) => row.kind === "container");
  const stack = containers.find((row) => row.compose !== undefined)?.compose?.project;
  const shown = [
    ...containers,
    ...own.filter((row) => row.kind !== "container" && (row.access?.length ?? 0) > 0),
  ];
  const first = lane.rows[0];
  const headingId = `docker-lane-heading-${lane.id}`;
  if (threadId === undefined) return null;
  const input: DockerAdoptInput | null =
    stack !== undefined
      ? { target: { type: "compose", project: stack }, to: { kind: "thread", threadId } }
      : first === undefined
        ? null
        : {
            target: { type: "resource", kind: first.kind, id: first.id },
            to: { kind: "thread", threadId },
          };
  return (
    <section
      id={`docker-lane-${lane.id}`}
      aria-labelledby={headingId}
      className="border-t border-dashed border-border px-3 py-2.5 first:border-t-0"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <h3 id={headingId} className="min-w-0 flex-1 text-sm font-medium text-foreground/80">
          <T>
            Found in a worktree of{" "}
            <Var>
              <ThreadTitle environmentId={environmentId} threadId={threadId} />
            </Var>
          </T>
        </h3>
        {operate && input !== null ? (
          <AdoptButton
            environmentId={environmentId}
            input={input}
            label={stack !== undefined ? gt`Adopt stack…` : gt`Adopt…`}
          />
        ) : null}
      </div>
      <p className="mt-1 text-xs text-muted-foreground">
        {stack !== undefined ? (
          <T>
            Compose stack{" "}
            <span className="font-chrome text-foreground/80">
              <Var>{stack}</Var>
            </span>{" "}
            has no Noli labels. It stays yours, and no rule touches it, until you adopt it.
          </T>
        ) : (
          <T>
            These have no Noli labels. They stay yours, and no rule touches them, until you adopt
            them.
          </T>
        )}
      </p>
      {shown.length > 0 ? (
        <ul className="mt-1.5 flex flex-col">
          {shown.map((row) => (
            <li key={row.id} className="flex min-w-0 flex-col gap-0.5">
              <span className="flex min-h-7 min-w-0 items-center gap-3">
                <span className="min-w-0 flex-1 truncate text-sm text-foreground/85">
                  {dockerResourceName(row)}
                </span>
                <DockerStateText state={row.state} />
                <DockerResourceMenu resource={row} />
              </span>
              <AccessLines resource={row} />
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

/** Yours: what agents may see, which thread was given access, and Revoke. */
function YoursSection({ lane }: { readonly lane: DockerLane }) {
  const gt = useGT();
  // A drawn container's volumes and networks can belong to another lane, shown and counted there.
  const own = lane.rows.filter((row) => dockerLaneId(row.owner, row.inferredThreadId) === lane.id);
  const running = own.filter((row) => row.kind === "container" && row.state === "running");
  const granted = own.filter(
    (row) => row.access !== undefined && row.access.length > 0 && !running.includes(row),
  );
  const rows = [...running, ...granted];
  const shown = (kind: DockerResource["kind"]) => rows.filter((row) => row.kind === kind).length;
  const rest = countsText(
    {
      ...lane.counts,
      containers: Math.max(0, lane.counts.containers - shown("container")),
      volumes: Math.max(0, lane.counts.volumes - shown("volume")),
      // Images can't be given to a thread and Yours never lists them: counting them is noise.
      images: 0,
      networks: Math.max(0, lane.counts.networks - shown("network")),
    },
    gt,
  );
  return (
    <section aria-labelledby="docker-yours-heading" className="mt-5 border-t border-border pt-3">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 px-3">
        <h3
          id="docker-yours-heading"
          className="flex items-center gap-1.5 text-sm font-medium text-foreground"
        >
          <LockIcon aria-hidden className="size-3.5 text-muted-foreground" />
          <T>Yours</T>
        </h3>
        <p className="text-xs text-muted-foreground">
          <T>Excluded from cleanup and agent totals.</T>
        </p>
      </div>
      <ul className="mt-1.5 flex flex-col px-3">
        {rows.map((row) => (
          <li
            key={row.id}
            className="flex min-w-0 flex-col gap-0.5 border-t border-border/60 py-1.5 first:border-t-0"
          >
            <span className="flex min-w-0 items-center gap-3">
              {row.kind === "volume" ? (
                <HardDriveIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              ) : row.kind === "network" ? (
                <NetworkIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              ) : (
                <ContainerIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              )}
              <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">
                {dockerResourceName(row)}
              </span>
              {row.ports?.[0] !== undefined ? (
                <Mono className="text-muted-foreground">{dockerHostPortOf(row.ports[0])}</Mono>
              ) : null}
              <DockerStateText state={row.state} />
              <DockerResourceMenu resource={row} />
            </span>
            <AccessLines resource={row} />
          </li>
        ))}
        {rest !== "" ? (
          <li className="py-1.5">
            <Mono className="text-muted-foreground">
              {rows.length === 0 ? rest : gt`Not shown: ${{ counts: rest }}`}
            </Mono>
          </li>
        ) : null}
      </ul>
    </section>
  );
}

function CountedAt({ countedAt }: { readonly countedAt: DateTime.Utc }) {
  const relative = useRelativeTimeState(DateTime.formatIso(countedAt));
  const when = relative.status === "relative" ? relative.label : "";
  return (
    <Mono className="text-muted-foreground">
      <T>
        counted <Var>{when}</Var>
      </T>
    </Mono>
  );
}

/** Disk use once counted: the total, its split by owner, and when it was counted. */
function DiskReadout({ diskUse }: { readonly diskUse: DockerDiskUse }) {
  const gt = useGT();
  const segments = [
    { label: gt`Threads`, bytes: diskUse.threadBytes, ink: "var(--instrument-lit)" },
    { label: gt`Projects`, bytes: diskUse.projectBytes, ink: "var(--info)" },
    { label: gt`Yours`, bytes: diskUse.userBytes, ink: "var(--instrument-dim)" },
    { label: gt`Build cache`, bytes: diskUse.buildCacheBytes, ink: "var(--muted-foreground)" },
  ].filter((segment) => segment.bytes > 0);
  const total = segments.reduce((sum, segment) => sum + segment.bytes, 0);
  const fills = segments.flatMap((segment, index) => [
    ...(index > 0 ? [null] : []),
    ...Array.from(
      { length: Math.max(1, Math.round((segment.bytes / Math.max(total, 1)) * DISK_BAR_COLUMNS)) },
      () => segment.ink,
    ),
  ]);
  return (
    <div className="flex min-w-0 flex-col gap-1.5 border-b border-border px-3 py-2.5">
      <span className="flex flex-wrap items-baseline gap-x-3">
        <Mono className="text-muted-foreground">
          <T>Disk</T>
        </Mono>
        <span className="font-chrome text-sm tabular-nums text-foreground">
          {formatBytes(diskUse.totalBytes)}
        </span>
        <CountedAt countedAt={diskUse.countedAt} />
      </span>
      {fills.length > 0 ? (
        <BrailleColumns fills={fills} className="h-3.5 w-auto max-w-full" />
      ) : null}
      <dl className="flex flex-wrap gap-x-4 gap-y-0.5">
        {segments.map((segment) => (
          <div key={segment.label} className="flex items-baseline gap-1.5">
            <dt className="text-xs text-foreground/85">{segment.label}</dt>
            <dd className="font-chrome text-xs tabular-nums text-muted-foreground">
              {formatBytes(segment.bytes)}
            </dd>
          </div>
        ))}
      </dl>
      <p className="text-xs text-muted-foreground">
        <T>Shared image layers count once, so removing one owner's images may free less.</T>
      </p>
    </div>
  );
}

/** Agents' CPU in cores and memory against the machine, for what the scope covers. */
function AgentLoad() {
  const gt = useGT();
  const view = useDockerStatsView();
  if (view !== null && view.running === 0) {
    return (
      <Mono className="text-muted-foreground">
        <T>No agent containers running</T>
      </Mono>
    );
  }
  const sampled = view !== null && view.sampled > 0;
  const cores = sampled ? formatFixed(view.cpuPercent / 100, 2) : NO_READING;
  const memory = sampled ? formatBytes(view.memoryBytes) : NO_READING;
  const cpuShare = sampled && view.cpus > 0 ? view.cpuPercent / view.cpus : 0;
  const memoryShare =
    sampled && view.machineMemoryBytes > 0 ? (view.memoryBytes / view.machineMemoryBytes) * 100 : 0;
  return (
    <div className="flex flex-wrap items-center gap-x-5 gap-y-1">
      <span className="flex items-center gap-1.5">
        <Mono className="text-muted-foreground">{gt`Agent CPU`}</Mono>
        <BrailleMeter value={cpuShare} cells={LOAD_METER_CELLS} className="h-3 w-auto" />
        <Mono className="tabular-nums text-foreground">
          {view === null
            ? cores
            : gt`${{ used: cores }} of ${plural({ count: view.cpus }, { one: part`${{ count: view.cpus }} core`, other: part`${{ count: view.cpus }} cores` })}`}
        </Mono>
      </span>
      <span className="flex items-center gap-1.5">
        <Mono className="text-muted-foreground">{gt`Memory`}</Mono>
        <BrailleMeter
          value={memoryShare}
          cells={LOAD_METER_CELLS}
          tone={memoryTone(memoryShare)}
          className="h-3 w-auto"
        />
        <Mono className="tabular-nums text-foreground">
          {view === null
            ? memory
            : gt`${{ used: memory }} of ${{ total: formatBytes(view.machineMemoryBytes) }}`}
        </Mono>
      </span>
      {view !== null ? (
        <Mono className="ms-auto tabular-nums text-muted-foreground">
          {gt`${{ sampled: view.sampled }} of ${{ running: view.running }} sampled`}
        </Mono>
      ) : null}
    </div>
  );
}

/** The engine in one line, its details on demand; opened by itself when it does not answer. */
function EngineReadout({
  engine,
  summary,
}: {
  readonly engine: DockerEngineStatus | null;
  readonly summary: DockerSummary | null;
}) {
  const gt = useGT();
  const { environmentId } = useDockerSurface();
  const windows = useServerConfigs().get(environmentId)?.environment.platform.os === "windows";
  const openDockerSettings = useOpenDockerSettings();
  const [open, setOpen] = useState(false);
  const healthy = engine === null || engine.status === "connected";
  const expanded = open || !healthy;
  const name = engine === null ? null : dockerEngineName(engine);
  return (
    <section aria-labelledby="docker-engine-heading" className="border-b border-border px-3 py-2.5">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <ContainerIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <h2 id="docker-engine-heading" className="text-sm font-medium text-foreground">
          {name ?? (engine?.status === "none" ? gt`No Docker engine found` : gt`Docker engine`)}
        </h2>
        {engine?.status === "connected" ? (
          <Mono className="text-muted-foreground">{engine.engine.serverVersion}</Mono>
        ) : null}
        <Mono
          className={
            engine === null
              ? "text-muted-foreground"
              : engine.status === "connected"
                ? "text-(--instrument-lit-ink)"
                : "text-warning-foreground"
          }
        >
          {engine === null
            ? gt`connecting`
            : engine.status === "connected"
              ? gt`connected`
              : engine.status === "unavailable"
                ? gt`not answering`
                : null}
        </Mono>
        <span aria-hidden className="flex-1" />
        {healthy ? (
          <Button
            size="xs"
            variant="ghost"
            aria-expanded={open}
            aria-controls="docker-engine-details"
            onClick={() => setOpen((value) => !value)}
          >
            <T>Engine details</T>
            <ChevronDownIcon aria-hidden className={cn("size-3.5", open && "rotate-180")} />
          </Button>
        ) : null}
      </div>
      {engine?.status === "connected" ? (
        <div className="mt-1.5">
          <AgentLoad />
        </div>
      ) : null}
      {expanded ? (
        <div id="docker-engine-details" className="mt-2 flex flex-col gap-1.5 text-xs">
          {engine?.status === "none" ? (
            <p className="text-muted-foreground">
              {windows ? (
                <T>
                  Noli looks at <code>DOCKER_HOST</code>, the current Docker context, and the named
                  pipes that Docker and Docker Desktop create. Start one, or choose a pipe in
                  Settings.
                </T>
              ) : (
                <T>
                  Noli looks at <code>DOCKER_HOST</code>, the current Docker context, and the
                  sockets that Docker, rootless Docker, Docker Desktop, Colima and OrbStack create.
                  Start one, or choose a socket in Settings.
                </T>
              )}
            </p>
          ) : engine?.status === "unavailable" ? (
            <p className="text-muted-foreground">
              <T>
                The engine behind this socket does not answer. Start it, or choose another socket in
                Settings.
              </T>
            </p>
          ) : null}
          {engine !== null && engine.status !== "none" ? (
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-0.5">
              <dt className="text-muted-foreground">
                <T>Socket</T>
              </dt>
              <dd className="font-chrome break-all text-foreground">
                {engine.endpoint.socketPath}
                <span className="ms-2 text-muted-foreground">
                  {endpointSourceLabel(engine.endpoint.source, gt)}
                </span>
              </dd>
              {engine.status === "connected" ? (
                <>
                  <dt className="text-muted-foreground">
                    <T>Host</T>
                  </dt>
                  <dd className="font-chrome break-all text-foreground">
                    {`${engine.engine.name}, ${engine.engine.operatingSystem}, ${engine.engine.architecture}`}
                  </dd>
                  <dt className="text-muted-foreground">
                    <T>API</T>
                  </dt>
                  <dd className="font-chrome text-foreground">{engine.engine.apiVersion}</dd>
                </>
              ) : null}
              {summary !== null && summary.candidates.length > 1 ? (
                <>
                  <dt className="text-muted-foreground">
                    <T>Also found</T>
                  </dt>
                  <dd className="font-chrome break-all text-foreground">
                    {summary.candidates
                      .map((candidate) => candidate.socketPath)
                      .filter((path) => path !== engine.endpoint.socketPath)
                      .join(", ")}
                  </dd>
                </>
              ) : null}
            </dl>
          ) : null}
          <span>
            <Button
              size="xs"
              variant="outline"
              onClick={() => openDockerSettings({ tab: "cleanup", environmentId })}
            >
              <T>Engine settings</T>
            </Button>
          </span>
        </div>
      ) : null}
    </section>
  );
}

function EmptyLedger({
  scope,
  connected,
}: {
  readonly scope: DockerSurfaceScope;
  readonly connected: boolean;
}) {
  return (
    <p className="px-3 py-4 text-sm text-muted-foreground">
      {!connected ? (
        <T>Resources show here once the engine answers.</T>
      ) : scope === "thread" ? (
        <T>This thread has not made anything in Docker yet.</T>
      ) : scope === "project" ? (
        <T>No agent resources in this project.</T>
      ) : (
        <T>No agent resources on this machine.</T>
      )}
    </p>
  );
}

function DockerMachine({
  environmentId,
  scope,
  surfaceScope,
  threadId,
  visible,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly surfaceScope: DockerSurfaceScope;
  readonly threadId: ThreadId;
  readonly visible: boolean;
}) {
  const gt = useGT();
  const m = useMessages();
  // Hidden panels, windows and threads (kept mounted under Settings or Usage) drop the
  // subscriptions; the server stops watching soon after.
  const documentVisible = useDocumentVisible();
  const hiddenThread = use(HiddenThreadContext);
  const live = visible && documentVisible && !hiddenThread;
  const summaryQuery = useEnvironmentQuery(
    live ? dockerEnvironment.summary({ environmentId, input: {} }) : null,
    m,
  );
  const [allLanes, setAllLanes] = useState(false);
  const capabilities = useServerConfigs().get(environmentId)?.environment.capabilities;
  const resourcesAtom = dockerEnvironment.resources({
    environmentId,
    input: dockerResourcesInput(scope, capabilities, allLanes ? DOCKER_ALL_LANES : undefined),
  });
  const resources = useEnvironmentQuery(live ? resourcesAtom : null, m);
  const refreshDiskUse = useAtomCommand(dockerEnvironment.refreshDiskUse, { reportFailure: false });
  const [refreshed, setRefreshed] = useState<DockerSummary | null>(null);
  const [counting, setCounting] = useState(false);
  const [countError, setCountError] = useState<string | null>(null);
  const surface = useDockerSurfaceValue(environmentId, scope);
  // Stats follow the lanes with something running that are on screen, while the panel shows.
  const servesStats = capabilities?.dockerStats === true;
  const visibleLanes = useVisibleDockerLanes();
  const state = resources.data;
  // The summary is read once; the lanes say when the engine or its disk count (Clean up's too)
  // changed, so it is read again rather than show the last engine's numbers.
  const summaryKey =
    state === null
      ? null
      : `${engineKey(state.engine)} ${state.diskCountedAt === null ? "" : DateTime.toEpochMillis(state.diskCountedAt)}`;
  const summaryReadAt = useRef(summaryKey);
  const liveEngineKey = state === null ? null : engineKey(state.engine);
  const summaryEngineKey = summaryQuery.data == null ? null : engineKey(summaryQuery.data.engine);
  // The lanes' engine a read was last asked for, so a summary of another engine is read once.
  const readForEngine = useRef<string | null>(null);
  const readSummary = useEffectEvent(() => {
    readForEngine.current = liveEngineKey;
    summaryQuery.refresh();
  });
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- the summary is a server query; a new engine or disk count from the lanes reads it again
  useEffect(() => {
    if (summaryKey === null) return;
    const previous = summaryReadAt.current;
    summaryReadAt.current = summaryKey;
    if (previous !== null && previous !== summaryKey) readSummary();
    // Answered before the engine was known: read once more for the lanes' engine.
    else if (
      summaryEngineKey !== null &&
      summaryEngineKey !== liveEngineKey &&
      readForEngine.current !== liveEngineKey
    ) {
      readSummary();
    }
  }, [summaryKey, summaryEngineKey, liveEngineKey]);
  const engine = state?.engine ?? summaryQuery.data?.engine ?? null;
  // A count belongs to the engine it was made on; another engine's numbers are not shown.
  const ofEngine = (read: DockerSummary | null) =>
    read !== null && engine !== null && engineKey(read.engine) === engineKey(engine) ? read : null;
  const counted = ofEngine(refreshed);
  const read = ofEngine(summaryQuery.data);
  const summary = counted !== null && !newerDiskUse(read, counted) ? counted : read;
  const connected = engine?.status === "connected";
  const liveLanes = new Set(
    (state?.lanes ?? [])
      .filter((lane) => lane.counts.running > 0 && lane.owner.kind !== "user")
      .map((lane) => lane.id),
  );
  const statsAtom =
    live && servesStats && state?.engine.status === "connected"
      ? dockerEnvironment.stats({
          environmentId,
          input: {
            scope,
            lanes: visibleLanes.lanes
              .filter((laneId) => liveLanes.has(laneId))
              .slice(0, DOCKER_STATS_LANES_MAX),
          },
        })
      : null;
  const stats = { atom: statsAtom, observe: visibleLanes.observe };
  const owned = (state?.lanes ?? []).filter((lane) => lane.group !== "user");
  const yours = (state?.lanes ?? []).find((lane) => lane.group === "user");

  const countDisk = async () => {
    setCounting(true);
    setCountError(null);
    const result = await refreshDiskUse({ environmentId, input: {} });
    setCounting(false);
    if (result._tag === "Success") setRefreshed(result.value);
    else
      setCountError(formatEnvironmentQueryError(result.cause, m) ?? gt`Could not count disk use.`);
  };

  return (
    <DockerSurfaceContext value={surface}>
      <DockerStatsContext value={stats}>
        <EngineReadout engine={engine} summary={summaryQuery.data} />
        {summary?.diskUse ? <DiskReadout diskUse={summary.diskUse} /> : null}
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 px-3 pt-3 pb-2">
          <h2 className="me-auto text-sm font-semibold text-foreground">
            <T>Agent resources</T>
          </h2>
          <Button
            size="xs"
            variant="ghost"
            disabled={!connected || counting}
            onClick={() => void countDisk()}
          >
            <HardDriveIcon aria-hidden className="size-3.5" />
            <T>Check disk use</T>
          </Button>
          {surface.clean ? (
            <Button
              size="xs"
              variant="outline"
              disabled={!connected}
              onClick={() =>
                openDockerCleanup({
                  environmentId,
                  scope,
                  // A thread's own resources are cleaned up by owner; wider scopes start on prune.
                  preset: scope.kind === "thread" ? "cleanup" : "prune",
                })
              }
            >
              <BrushCleaningIcon aria-hidden className="size-3.5" />
              <T>Clean up…</T>
            </Button>
          ) : null}
          {countError !== null || summaryQuery.error !== null ? (
            <p role="alert" className="w-full text-xs text-destructive-foreground">
              {countError ?? summaryQuery.error}
            </p>
          ) : null}
        </div>
        {resources.error !== null ? (
          <p className="px-3 text-sm text-destructive-foreground">{resources.error}</p>
        ) : state === null ? (
          <p className="px-3 text-sm text-muted-foreground">
            <T>Loading…</T>
          </p>
        ) : owned.length === 0 ? (
          <EmptyLedger scope={surfaceScope} connected={connected} />
        ) : (
          <div className="mx-3 overflow-hidden rounded-sm border border-border bg-card">
            {owned.map((lane) =>
              lane.group === "inferred" ? (
                <InferredLane key={lane.id} lane={lane} />
              ) : (
                <OwnedLane
                  key={lane.id}
                  lane={lane}
                  resources={resourcesAtom}
                  currentThreadId={threadId}
                />
              ),
            )}
            {state.moreLanes > 0 ? (
              <div className="border-t border-border px-3 py-1.5">
                {allLanes ? (
                  <Mono className="text-muted-foreground">
                    {gt`${{ count: state.moreLanes }} more owners than one view can hold`}
                  </Mono>
                ) : (
                  <Button size="xs" variant="ghost-muted" onClick={() => setAllLanes(true)}>
                    {gt`${{ count: state.moreLanes }} more owners`}
                  </Button>
                )}
              </div>
            ) : null}
          </div>
        )}
        {yours !== undefined ? <YoursSection lane={yours} /> : null}
      </DockerStatsContext>
    </DockerSurfaceContext>
  );
}

/**
 * The Docker tab of a thread's right panel: its machine's engine, then what agents run there, the
 * thread's own by default, widened to its project or every project. Everything streams only while
 * the tab shows.
 */
export function DockerSurface({
  threadRef,
  scope,
  visible,
}: {
  readonly threadRef: ScopedThreadRef;
  readonly scope: DockerSurfaceScope;
  readonly visible: boolean;
}) {
  const gt = useGT();
  const { environmentId, threadId } = threadRef;
  const environment = useServerConfigs().get(environmentId)?.environment;
  const serves = environment?.capabilities.docker === true;
  const projectId: ProjectId | null = useQuietThreadShell(threadRef)?.projectId ?? null;
  const resourceScope: DockerResourceScope | null =
    scope === "all"
      ? { kind: "all" }
      : scope === "project"
        ? projectId === null
          ? null
          : { kind: "project", projectId }
        : { kind: "thread", threadId };
  return (
    <div className="@container/docker flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-border px-3 py-2">
        <ToggleGroup
          variant="segmented"
          aria-label={gt`Show Docker resources of`}
          value={[scope]}
          onValueChange={(next) => {
            const chosen = SCOPES.find((candidate) => candidate === next[0]);
            if (chosen !== undefined && chosen !== scope) {
              useRightPanelStore.getState().openDocker(threadRef, chosen);
            }
          }}
        >
          {SCOPES.map((value) => (
            <Toggle key={value} value={value}>
              {scopeLabel(value, gt)}
            </Toggle>
          ))}
        </ToggleGroup>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto pb-4">
        {!serves ? (
          <p className="px-3 py-4 text-sm text-muted-foreground">
            <T>This machine's Noli does not serve Docker. Update it to see its engine here.</T>
          </p>
        ) : resourceScope === null ? (
          <p className="px-3 py-4 text-sm text-muted-foreground">
            <T>Loading…</T>
          </p>
        ) : (
          <DockerMachine
            key={JSON.stringify(resourceScope)}
            environmentId={environmentId}
            scope={resourceScope}
            surfaceScope={scope}
            threadId={threadId}
            visible={visible}
          />
        )}
      </div>
    </div>
  );
}
