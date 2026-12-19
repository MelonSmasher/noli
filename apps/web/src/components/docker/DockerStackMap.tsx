import { scopeProjectRef } from "@noli/client-runtime/environment";
import {
  dockerLaneSchematic,
  dockerResourceName,
  type DockerSchematic,
} from "@noli/client-runtime/docker/stack-map";
import { dockerContainerStats, type DockerLaneStats } from "@noli/client-runtime/docker/stats";
import { dockerResourceKey, type DockerResourcesState } from "@noli/client-runtime/state/docker";
import {
  DOCKER_LIST_PAGE_MAX,
  type DockerAdoptInput,
  type DockerLane,
  type DockerResource,
  type DockerResourceCounts,
  type DockerResourceScope,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { part, plural, T, useGT, useMessages, Var } from "gt-react";
import { ContainerIcon, HardDriveIcon, LockIcon, NetworkIcon } from "lucide-react";
import { Fragment, memo, use, useState } from "react";

import { formatBytes } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { dockerEnvironment } from "../../state/docker";
import { useProject, useQuietThreadShell } from "../../state/entities";
import { formatEnvironmentQueryError, useEnvironmentQuerySelector } from "../../state/query";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { DockerCleanupActions } from "../settings/DockerCleanupDialog";
import { DockerLaneActions } from "./DockerActions";
import { AdoptDialog, RevokeButton, ThreadTitle } from "./DockerOwnership";
import {
  DockerBead,
  DockerCartridge,
  DockerJack,
  DockerModuleCard,
  DockerMoreCount,
  DockerStateText,
  DottedRule,
  Mono,
  RailHeading,
} from "./DockerSchematic";
import {
  DockerModuleStats,
  DockerStatsContext,
  dockerLaneStatsParts,
  useDockerLaneStats,
} from "./DockerStats";
import { useDockerSurface } from "./dockerSurface";

type Gt = ReturnType<typeof useGT>;
type ResourcesAtom = ReturnType<typeof dockerEnvironment.resources>;

/** Lanes to ask for when "N more" is pressed: everything the subscription allows. */
export const DOCKER_ALL_LANES = 200;

/** "1 container, 2 volumes, 1 image", leaving out what a lane has none of. */
export function dockerCountsText(counts: DockerResourceCounts, gt: Gt): string {
  return [
    counts.containers === 0
      ? null
      : gt`${plural({ count: counts.containers }, { one: part`${{ count: counts.containers }} container`, other: part`${{ count: counts.containers }} containers` })}`,
    counts.volumes === 0
      ? null
      : gt`${plural({ count: counts.volumes }, { one: part`${{ count: counts.volumes }} volume`, other: part`${{ count: counts.volumes }} volumes` })}`,
    counts.images === 0
      ? null
      : gt`${plural({ count: counts.images }, { one: part`${{ count: counts.images }} image`, other: part`${{ count: counts.images }} images` })}`,
    counts.networks === 0
      ? null
      : gt`${plural({ count: counts.networks }, { one: part`${{ count: counts.networks }} network`, other: part`${{ count: counts.networks }} networks` })}`,
  ]
    .filter((text) => text !== null)
    .join(", ");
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
 * The containers a lane holds beyond what it draws, paged in when its "+N" is pressed. Only an
 * expanded lane reads the subscription, so other lanes don't render for its changes and nothing
 * here holds it once the page stops reading it.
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
  const shown = drawn.size + extras.length;
  const remaining = Math.max(0, (loaded?.total ?? lane.counts.containers) - shown);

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

function ExtraBeads({ extras }: { readonly extras: ReturnType<typeof useLaneExtras> }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      {extras.extras.map((container) => (
        <DockerBead key={container.id} container={container} />
      ))}
      <DockerMoreCount
        count={extras.remaining}
        busy={extras.loading}
        onExpand={() => void extras.loadMore()}
      />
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
  );
}

/** A lane with something running: rails of modules, volumes beneath, meters while stats are on. */
function FullRails({
  schematic,
  stats,
}: {
  readonly schematic: DockerSchematic;
  /** Undefined while stats are off for the map. */
  readonly stats: DockerLaneStats | null | undefined;
}) {
  return (
    <div className="flex flex-wrap gap-x-6 gap-y-4">
      {schematic.rails.map((rail) => (
        <div
          key={rail.id}
          className={cn("flex min-w-0 flex-col", rail.modules.length > 1 ? "grow-2" : "grow")}
        >
          <div className="flex min-w-0 items-center gap-2">
            <RailHeading name={rail.name} shared={rail.shared} lit={rail.lit} />
          </div>
          <div className="flex flex-wrap gap-3 ps-2">
            {rail.modules.map((module) => (
              <DockerModuleCard
                key={module.container.id}
                module={module}
                layout="map"
                meters={
                  stats === undefined ? null : (
                    <DockerModuleStats
                      stats={dockerContainerStats(stats, module.container.id)}
                      layout="map"
                    />
                  )
                }
              />
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

/** A lane with nothing running: a dim rail per network with its containers as beads. */
function BeadRails({ schematic }: { readonly schematic: DockerSchematic }) {
  return (
    <div className="flex flex-col gap-1.5">
      {schematic.rails.map((rail) => (
        <div key={rail.id} className="flex min-w-0 flex-wrap items-center gap-2">
          <RailHeading name={rail.name} shared={rail.shared} lit={false} short />
          {rail.modules.map((module, index) => (
            <Fragment key={module.container.id}>
              {index > 0 ? <DottedRule lit={false} className="w-6" /> : null}
              <DockerBead container={module.container} />
            </Fragment>
          ))}
          <DottedRule lit={false} className="min-w-6 flex-1" />
        </div>
      ))}
    </div>
  );
}

function LooseVolumes({ volumes }: { readonly volumes: ReadonlyArray<DockerResource> }) {
  if (volumes.length === 0) return null;
  return (
    <div className="flex flex-wrap gap-2">
      {volumes.map((volume) => (
        <div key={volume.id} className="w-96 max-w-full">
          <DockerCartridge name={volume.name} resource={volume} />
        </div>
      ))}
    </div>
  );
}

/** A thread's, deleted thread's or project's lane: header, rails, loose volumes, more. */
function OwnedLane({
  lane,
  resources,
}: {
  readonly lane: DockerLane;
  readonly resources: ResourcesAtom;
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
  const schematic = dockerLaneSchematic(lane);
  const live = lane.counts.running > 0;
  const deleted = lane.group === "deleted";
  const headingId = `docker-lane-heading-${lane.id}`;
  const name =
    lane.owner.kind === "thread"
      ? (shell?.title ?? (deleted ? gt`Deleted thread` : gt`Thread`))
      : (projectTitle ?? gt`Project`);
  const readout = [
    live
      ? gt`${{ count: lane.counts.running }} running`
      : deleted
        ? gt`deleted, ${{ counts: dockerCountsText(lane.counts, gt) }} waiting`
        : lane.owner.kind === "project"
          ? gt`project, kept or left by a rule that was off`
          : shell?.archivedAt
            ? gt`archived`
            : lane.counts.containers > 0
              ? gt`stopped`
              : dockerCountsText(lane.counts, gt),
    ...(live && stats.active ? dockerLaneStatsParts(stats.stats, lane.counts.running, gt) : []),
    lane.bytes === null ? null : gt`disk ${{ bytes: formatBytes(lane.bytes) }}`,
  ]
    .filter((part) => part !== null)
    .join(" · ");
  return (
    <section
      ref={live ? observe?.(lane.id) : undefined}
      id={`docker-lane-${lane.id}`}
      aria-labelledby={headingId}
      className={cn(
        "flex flex-col gap-2 border-s-2 px-3 pt-2.5 pb-3 sm:px-4",
        live ? "border-s-(--instrument-lit)" : "border-s-transparent",
      )}
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
          <h3
            id={headingId}
            className={cn(
              "min-w-0 truncate text-sm font-medium",
              live ? "text-foreground" : "text-foreground/80",
              deleted && "line-through decoration-muted-foreground/50",
            )}
          >
            {name}
          </h3>
          {lane.owner.kind === "thread" && projectTitle !== undefined ? (
            <Mono className="text-muted-foreground">{projectTitle}</Mono>
          ) : null}
          <Mono className={live ? "text-(--instrument-lit-ink)" : "text-muted-foreground"}>
            {readout}
          </Mono>
        </div>
        <span aria-hidden className="min-w-4 flex-1" />
        {lane.owner.kind === "user" ? null : (
          <DockerLaneActions
            owner={
              lane.owner.kind === "thread"
                ? { kind: "thread", threadId: lane.owner.threadId }
                : { kind: "project", projectId: lane.owner.projectId }
            }
            name={name}
            running={lane.counts.running}
            stopped={deleted ? 0 : lane.counts.containers - lane.counts.running}
            cleanupScope={
              lane.owner.kind === "thread"
                ? { kind: "thread", threadId: lane.owner.threadId }
                : { kind: "project", projectId: lane.owner.projectId }
            }
          />
        )}
      </div>
      {live ? (
        <FullRails schematic={schematic} stats={stats.active ? stats.stats : undefined} />
      ) : (
        <BeadRails schematic={schematic} />
      )}
      <LooseVolumes volumes={schematic.looseVolumes} />
      {schematic.hiddenContainers > 0 || extras.expanded ? <ExtraBeads extras={extras} /> : null}
    </section>
  );
}

/** Your resources whose evidence points at one thread: dashed, yours until you adopt them. */
function InferredLane({ lane }: { readonly lane: DockerLane }) {
  const gt = useGT();
  const { environmentId, operate } = useDockerSurface();
  const [adopting, setAdopting] = useState(false);
  const threadId = lane.inferredThreadId;
  const containers = lane.rows.filter((row) => row.kind === "container");
  const stack = containers.find((row) => row.compose !== undefined)?.compose?.project;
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
      className="mx-3 my-2 flex flex-col gap-2 rounded-xl border border-dashed border-border px-3 pt-2.5 pb-3"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <h3 id={headingId} className="min-w-0 truncate text-sm font-medium text-foreground/80">
          <T>
            Found in a worktree of{" "}
            <Var>
              <ThreadTitle environmentId={environmentId} threadId={threadId} />
            </Var>
          </T>
        </h3>
        <span aria-hidden className="min-w-4 flex-1" />
        {operate && input !== null ? (
          <Button size="xs" variant="outline" onClick={() => setAdopting(true)}>
            {stack !== undefined ? gt`Adopt stack into thread` : gt`Adopt into thread`}
          </Button>
        ) : null}
      </div>
      <p className="text-xs text-muted-foreground">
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
      {containers.length > 0 ? (
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {containers.map((container) => (
            <DockerBead key={container.id} container={container} />
          ))}
          <DockerMoreCount
            count={Math.max(0, lane.counts.containers - containers.length)}
            busy={false}
            onExpand={null}
          />
        </div>
      ) : null}
      {input !== null && adopting ? (
        <AdoptDialog
          environmentId={environmentId}
          input={input}
          open
          onOpenChange={(open) => {
            if (!open) setAdopting(false);
          }}
        />
      ) : null}
    </section>
  );
}

/** Threads with access to one of yours, each with Revoke. */
function AccessMarks({ resource }: { readonly resource: DockerResource }) {
  const { environmentId, operate } = useDockerSurface();
  const name = dockerResourceName(resource);
  if (resource.access === undefined || resource.access.length === 0) return null;
  return (
    <>
      {resource.access.map((threadId) => (
        <span key={threadId} className="flex min-w-0 items-center gap-1">
          <Mono className="min-w-0 truncate text-muted-foreground">
            <T>
              access:{" "}
              <Var>
                <ThreadTitle environmentId={environmentId} threadId={threadId} />
              </Var>
            </T>
          </Mono>
          {operate ? (
            <RevokeButton
              environmentId={environmentId}
              threadId={threadId}
              resources={[{ kind: resource.kind, id: resource.id }]}
              label={name}
            />
          ) : null}
        </span>
      ))}
    </>
  );
}

/** Yours, locked: running containers, then a count; agents see no more than this. */
function YoursLane({ lane }: { readonly lane: DockerLane }) {
  const gt = useGT();
  const running = lane.rows.filter((row) => row.kind === "container" && row.state === "running");
  const marked = lane.rows.filter(
    (row) => row.access !== undefined && row.access.length > 0 && !running.includes(row),
  );
  const rest = Math.max(0, lane.counts.containers - running.length);
  const headingId = `docker-lane-heading-${lane.id}`;
  return (
    <section
      id={`docker-lane-${lane.id}`}
      aria-labelledby={headingId}
      className="flex flex-col gap-2 bg-muted/20 px-3 pt-2.5 pb-3 sm:px-4"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <LockIcon aria-hidden className="size-3.5 text-muted-foreground" />
        <h3 id={headingId} className="text-sm font-medium text-muted-foreground">
          <T>Yours</T>
        </h3>
        <Mono className="text-muted-foreground">
          <T>agents see names, images, state and ports, nothing more</T>
        </Mono>
      </div>
      <ul className="flex flex-wrap gap-x-6 gap-y-1.5 ps-5">
        {[...running, ...marked].map((row) => (
          <li key={row.id} className="flex min-w-0 flex-wrap items-center gap-2">
            {row.kind === "volume" ? (
              <HardDriveIcon aria-hidden className="size-3.5 text-muted-foreground" />
            ) : row.kind === "network" ? (
              <NetworkIcon aria-hidden className="size-3.5 text-muted-foreground" />
            ) : (
              <ContainerIcon aria-hidden className="size-3.5 text-muted-foreground" />
            )}
            <span className="max-w-56 truncate text-sm text-muted-foreground">
              {dockerResourceName(row)}
            </span>
            <DockerStateText state={row.state} />
            {row.ports?.map((port) => (
              <DockerJack key={port} port={port} live={false} />
            ))}
            <AccessMarks resource={row} />
          </li>
        ))}
        {rest > 0 ? (
          <li>
            <Mono className="text-muted-foreground">
              {running.length === 0
                ? dockerCountsText(lane.counts, gt)
                : gt`and ${plural({ count: rest }, { one: part`${{ count: rest }} more container`, other: part`${{ count: rest }} more containers` })}`}
            </Mono>
          </li>
        ) : null}
      </ul>
    </section>
  );
}

/** One lane; it renders again only when its own lane changes. */
const DockerLaneView = memo(function DockerLaneView({
  lane,
  resources,
}: {
  readonly lane: DockerLane;
  readonly resources: ResourcesAtom;
}) {
  switch (lane.group) {
    case "user":
      return <YoursLane lane={lane} />;
    case "inferred":
      return <InferredLane lane={lane} />;
    default:
      return <OwnedLane lane={lane} resources={resources} />;
  }
});

function Legend() {
  return (
    <span aria-hidden className="flex flex-wrap items-center gap-3">
      <span className="flex items-center gap-1.5">
        <DottedRule lit className="w-6" />
        <Mono className="text-muted-foreground">
          <T>live network</T>
        </Mono>
      </span>
      <span className="flex items-center gap-1.5">
        <DottedRule lit={false} className="w-6" />
        <Mono className="text-muted-foreground">
          <T>idle</T>
        </Mono>
      </span>
      <span className="flex items-center gap-1.5">
        <span className="inline-block h-3 w-4 rounded-sm border border-dashed border-border" />
        <Mono className="text-muted-foreground">
          <T>volume</T>
        </Mono>
      </span>
    </span>
  );
}

/**
 * The stack map: one lane per owner, in the order the subscription first sent them, each with a
 * rail per network and its containers as modules. No canvas and no animation.
 */
export function DockerStackMap({
  scope,
  state,
  error,
  resources,
  allLanes,
  onShowAllLanes,
}: {
  readonly scope: DockerResourceScope;
  readonly state: DockerResourcesState | null;
  readonly error: string | null;
  readonly resources: ResourcesAtom;
  readonly allLanes: boolean;
  readonly onShowAllLanes: () => void;
}) {
  const gt = useGT();
  const { environmentId } = useDockerSurface();
  return (
    <section
      id="docker-resources"
      aria-labelledby="docker-map-heading"
      className="flex flex-col gap-2.5"
    >
      <div className="flex min-h-7 flex-wrap items-center gap-3 px-3 sm:px-4">
        <h2
          id="docker-map-heading"
          className="font-chrome text-xs font-medium tracking-wide text-muted-foreground"
        >
          <T>Stack map</T>
        </h2>
        <span aria-hidden className="h-px min-w-6 flex-1 bg-border" />
        <Legend />
        <DockerCleanupActions
          environmentId={environmentId}
          scope={scope}
          connected={state?.engine.status === "connected"}
        />
      </div>
      {error !== null ? (
        <p className="px-3 text-sm text-destructive-foreground sm:px-4">{error}</p>
      ) : state === null ? (
        <p className="px-3 text-sm text-muted-foreground sm:px-4">
          <T>Loading…</T>
        </p>
      ) : state.lanes.length === 0 ? (
        <p className="px-3 text-sm text-muted-foreground sm:px-4">
          {state.engine.status === "connected"
            ? gt`Nothing here.`
            : gt`The map returns when the engine answers.`}
        </p>
      ) : (
        <div className="flex flex-col divide-y divide-border/70 overflow-hidden rounded-xl border border-border">
          {state.lanes.map((lane) => (
            <DockerLaneView key={lane.id} lane={lane} resources={resources} />
          ))}
          {state.moreLanes > 0 ? (
            <div className="px-3 py-2 sm:px-4">
              {allLanes ? (
                <Mono className="text-muted-foreground">
                  {gt`${{ count: state.moreLanes }} more lanes than one view can hold`}
                </Mono>
              ) : (
                <Button size="xs" variant="ghost-muted" onClick={onShowAllLanes}>
                  {gt`${{ count: state.moreLanes }} more`}
                </Button>
              )}
            </div>
          ) : null}
        </div>
      )}
    </section>
  );
}
