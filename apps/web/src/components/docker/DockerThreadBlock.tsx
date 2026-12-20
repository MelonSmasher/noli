import { dockerContainerStats } from "@noli/client-runtime/docker/stats";
import {
  dockerThreadBlockView,
  type DockerThreadBlockRow,
} from "@noli/client-runtime/docker/thread-block";
import { dockerResourceName } from "@noli/client-runtime/docker/stack-map";
import { dockerResourcesInput } from "@noli/client-runtime/state/docker";
import type { ThreadStructureVisibleTurnItem } from "@noli/client-runtime/state/models";
import {
  dockerLaneId,
  type DockerAccessEntry,
  type DockerLaneId,
  type DockerResource,
  type DockerResourceScope,
  type EnvironmentId,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import { part, plural, T, useGT, useMessages } from "gt-react";
import { LockIcon, ShieldAlertIcon } from "lucide-react";
import { use, useEffect, useEffectEvent, useRef, useState } from "react";

import { formatBytes } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { dockerEnvironment } from "../../state/docker";
import {
  useQuietThreadShell,
  useQuietThreadVisibleTurnItems,
  useServerConfigs,
} from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { HiddenThreadContext } from "../chat/backgroundThread";
import { ThreadDetailsSection } from "../chat/ThreadDetailsSection";
import { Button } from "../ui/button";
import { DockerLaneActions, DockerResourceMenu } from "./DockerActions";
import { openDockerSurface } from "./dockerNavigation";
import { RevokeButton } from "./DockerOwnership";
import {
  DockerStatsContext,
  formatCpuPercent,
  useDockerLaneStats,
  useVisibleDockerLanes,
} from "./DockerStats";
import {
  DockerSurfaceContext,
  useDocumentVisible,
  useDockerSurface,
  useDockerSurfaceValue,
} from "./dockerSurfaceContext";
import { dockerStateLabel } from "./DockerSchematic";
import { DockerVolumeFilesDialog } from "./DockerVolumeFilesDialog";

/** Docker notices are system notices with this ID prefix (see `DockerApprovals.notice`). */
const DOCKER_NOTICE_PREFIX = "turn-item:docker-notice:";
/** Refusals the block shows, newest first. */
const NOTICES_SHOWN = 2;

interface DockerNotice {
  readonly id: string;
  readonly runId: string | null;
  readonly message: string;
}

const NO_NOTICES: ReadonlyArray<DockerNotice> = [];
// Read once per change of the thread's item list, not per render.
const noticesByItems = new WeakMap<
  ReadonlyArray<ThreadStructureVisibleTurnItem>,
  ReadonlyArray<DockerNotice>
>();

/** The thread's latest Docker refusals: they hold no row of their own in the thread. */
function dockerNotices(
  items: ReadonlyArray<ThreadStructureVisibleTurnItem>,
): ReadonlyArray<DockerNotice> {
  const known = noticesByItems.get(items);
  if (known !== undefined) return known;
  const notices: Array<DockerNotice> = [];
  for (let index = items.length - 1; index >= 0 && notices.length < NOTICES_SHOWN; index -= 1) {
    const { item } = items[index]!;
    if (item.type === "system_notice" && item.id.startsWith(DOCKER_NOTICE_PREFIX)) {
      notices.push({ id: item.id, runId: item.runId, message: item.message });
    }
  }
  const found = notices.length === 0 ? NO_NOTICES : notices;
  noticesByItems.set(items, found);
  return found;
}

/** Lit only while it runs; a dead container, or one waiting to be removed, is warned. */
function StateDot({ container }: { readonly container: DockerResource }) {
  const warned = container.state === "dead" || container.removeAfter !== undefined;
  return (
    <span
      aria-hidden
      className={cn(
        "size-1.5 shrink-0 rounded-full",
        container.state === "running"
          ? "bg-(--instrument-lit)"
          : warned
            ? "bg-(--instrument-warn)"
            : "bg-(--instrument-dim)",
      )}
    />
  );
}

/** A named volume beneath its container: name, size, and its files when you may read them. */
function VolumeChip({
  name,
  resource,
}: {
  readonly name: string;
  readonly resource: DockerResource | null;
}) {
  const gt = useGT();
  const { browse } = useDockerSurface();
  const [browsing, setBrowsing] = useState(false);
  const owned = resource !== null && resource.owner.kind !== "user";
  return (
    <div className="ms-3 flex min-w-0 items-center gap-1.5 rounded-xs border border-dashed border-border bg-background px-1.5 py-px font-chrome text-2xs text-muted-foreground">
      <span className="min-w-0 flex-1 truncate text-foreground">{name}</span>
      {resource?.sizeBytes !== undefined ? (
        <span className="shrink-0 tabular-nums">{formatBytes(resource.sizeBytes)}</span>
      ) : null}
      {browse && owned ? (
        <Button
          size="xs"
          variant="ghost"
          className="-my-0.5 -me-1"
          aria-label={gt`Browse files in ${{ name }}`}
          onClick={() => setBrowsing(true)}
        >
          <T>Files</T>
        </Button>
      ) : null}
      {browsing && resource !== null ? (
        <DockerVolumeFilesDialog volume={resource} onOpenChange={setBrowsing} />
      ) : null}
    </div>
  );
}

/** One container: its state, full name, port and menu; then image, network and memory. */
function ContainerRow({
  row,
  laneId,
}: {
  readonly row: DockerThreadBlockRow;
  readonly laneId: DockerLaneId;
}) {
  const gt = useGT();
  const stats = useDockerLaneStats(laneId);
  const { container } = row;
  const name = dockerResourceName(container);
  const sample =
    stats.active && container.state === "running"
      ? dockerContainerStats(stats.stats, container.id)
      : null;
  const below = [container.image, row.network].filter(
    (each) => each !== undefined && each !== null,
  );
  return (
    <li className="flex min-w-0 flex-col gap-0.5 rounded-sm px-2.5 py-1 hover:bg-accent/50">
      <div className="flex min-w-0 items-center gap-1.5">
        <StateDot container={container} />
        <span className="min-w-0 flex-1 truncate font-chrome text-xs font-semibold text-foreground">
          {name}
          <span className="sr-only">, {dockerStateLabel(container.state, gt)}</span>
        </span>
        {row.port !== null ? (
          <span
            className={cn(
              "shrink-0 rounded-xs border px-1 font-chrome text-2xs font-semibold leading-4 tabular-nums",
              container.state === "running"
                ? "border-(--instrument-lit) text-(--instrument-lit-ink)"
                : "border-border text-muted-foreground",
            )}
          >
            {row.port}
            {row.ports > 1 ? ` +${row.ports - 1}` : null}
          </span>
        ) : null}
        <DockerResourceMenu resource={container} />
      </div>
      {below.length > 0 || sample !== null ? (
        <div className="flex min-w-0 items-baseline justify-between gap-2 ps-3 font-chrome text-2xs text-muted-foreground tabular-nums">
          <span className="min-w-0 truncate">{below.join(" · ")}</span>
          {sample !== null ? (
            <span className="shrink-0 text-foreground/80">{formatBytes(sample.memoryBytes)}</span>
          ) : null}
        </div>
      ) : null}
      {row.volumes.map((volume) => (
        <VolumeChip key={volume.name} name={volume.name} resource={volume.resource} />
      ))}
      {row.anonymous.count > 0 ? (
        <span className="ms-3 font-chrome text-2xs text-muted-foreground">
          {row.anonymous.bytes === null
            ? gt`${plural({ count: row.anonymous.count }, { one: part`+ ${{ count: row.anonymous.count }} anonymous volume`, other: part`+ ${{ count: row.anonymous.count }} anonymous volumes` })}`
            : gt`${plural({ count: row.anonymous.count }, { one: part`+ ${{ count: row.anonymous.count }} anonymous volume, ${{ size: formatBytes(row.anonymous.bytes) }}`, other: part`+ ${{ count: row.anonymous.count }} anonymous volumes, ${{ size: formatBytes(row.anonymous.bytes) }}` })}`}
        </span>
      ) : null}
    </li>
  );
}

/** "0.5% cpu · 45.9 MB · 227 MB disk", and how many were sampled when the cap left some out. */
function SummaryLine({
  laneId,
  running,
  diskBytes,
}: {
  readonly laneId: DockerLaneId;
  readonly running: number;
  readonly diskBytes: number | null;
}) {
  const gt = useGT();
  const { active, stats } = useDockerLaneStats(laneId);
  const live = active && stats !== null && running > 0;
  const parts = [
    ...(live
      ? [
          gt({ context: "Docker stats, CPU use" })`${{
            percent: formatCpuPercent(stats.cpuPercent),
          }} cpu`,
          formatBytes(stats.memoryBytes),
        ]
      : []),
    ...(diskBytes === null
      ? []
      : [gt({ context: "Docker disk use" })`${{ size: formatBytes(diskBytes) }} disk`]),
    ...(live && stats.sampled < running
      ? [gt`${{ sampled: stats.sampled }} of ${{ running }} sampled`]
      : []),
  ];
  if (parts.length === 0) return null;
  return (
    <p className="truncate px-2.5 pb-1 font-chrome text-2xs text-muted-foreground tabular-nums">
      {parts.join(" · ")}
    </p>
  );
}

/** Your resources this thread may act on, each with its way back out. */
function SharedList({
  environmentId,
  threadId,
  entries,
  more,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly entries: ReadonlyArray<DockerAccessEntry>;
  readonly more: number;
}) {
  const gt = useGT();
  const { operate } = useDockerSurface();
  if (entries.length === 0) return null;
  return (
    <section
      aria-labelledby="thread-details-docker-shared"
      className="mt-1.5 flex flex-col gap-0.5 border-t border-border/65 pt-1.5"
    >
      <div className="flex min-h-6 items-center justify-between gap-2 px-2.5">
        <h4
          id="thread-details-docker-shared"
          className="font-chrome text-2xs text-muted-foreground"
        >
          <T>Shared with thread</T>
        </h4>
        {operate && entries.length > 1 ? (
          <RevokeButton environmentId={environmentId} threadId={threadId} resources={null} />
        ) : null}
      </div>
      <ul className="flex flex-col">
        {entries.map((entry) => (
          <li
            key={`${entry.kind}:${entry.id}`}
            className="flex min-w-0 items-center gap-2 px-2.5 py-0.5"
          >
            <LockIcon aria-hidden className="size-3 shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1 truncate font-chrome text-xs text-foreground">
              {entry.name}
            </span>
            {entry.replacement ? (
              <span className="shrink-0 font-chrome text-2xs text-muted-foreground">
                {gt`rebuilt`}
              </span>
            ) : null}
            {operate ? (
              <RevokeButton
                environmentId={environmentId}
                threadId={threadId}
                resources={[{ kind: entry.kind, id: entry.id }]}
                label={entry.name}
              />
            ) : null}
          </li>
        ))}
      </ul>
      {more > 0 ? (
        <span className="px-2.5 font-chrome text-2xs text-muted-foreground">
          {gt`and ${{ count: more }} more`}
        </span>
      ) : null}
    </section>
  );
}

function DockerThreadBlockBody({
  environmentId,
  threadId,
  projectId,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly projectId: ProjectId;
}) {
  const gt = useGT();
  const m = useMessages();
  // A thread kept mounted under Settings or Usage is out of sight, like a hidden window.
  const hiddenThread = use(HiddenThreadContext);
  const visible = useDocumentVisible() && !hiddenThread;
  const scope: DockerResourceScope = { kind: "thread", threadId };
  const surface = useDockerSurfaceValue(environmentId, scope);
  const capabilities = useServerConfigs().get(environmentId)?.environment.capabilities;
  const resources = useEnvironmentQuery(
    visible
      ? dockerEnvironment.resources({
          environmentId,
          input: dockerResourcesInput(scope, capabilities),
        })
      : null,
    m,
  );
  const servesStats = capabilities?.dockerStats === true;
  const onScreen = useVisibleDockerLanes();
  const access = useEnvironmentQuery(
    dockerEnvironment.access({ environmentId, input: { threadId } }),
    m,
  );
  // The lanes carry a digest of this thread's access, changed here, elsewhere or by Full access.
  // The last one seen is kept while hidden, so a change made meanwhile still reads the list again.
  const accessDigest = resources.data?.access ?? null;
  const readAt = useRef(accessDigest);
  // The first digest is a change too when the list failed to load, as while Docker was down.
  const readAccess = useEffectEvent((first: boolean) => {
    if (!first || access.error !== null) access.refresh();
  });
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- the access list is a server query; a new digest from the lanes reads it again
  useEffect(() => {
    if (accessDigest === null) return;
    const previous = readAt.current;
    readAt.current = accessDigest;
    if (previous !== accessDigest) readAccess(previous === null);
  }, [accessDigest]);
  const ref = { environmentId, threadId };
  const shell = useQuietThreadShell(ref);
  const notices = dockerNotices(useQuietThreadVisibleTurnItems(ref));
  const laneId = dockerLaneId({ kind: "thread", threadId, projectId });
  const lane = resources.data?.lanes.find((each) => each.id === laneId) ?? null;
  const stats = {
    atom:
      visible &&
      servesStats &&
      lane !== null &&
      lane.counts.running > 0 &&
      onScreen.lanes.length > 0
        ? dockerEnvironment.stats({ environmentId, input: { scope, lanes: [laneId] } })
        : null,
    observe: onScreen.observe,
  };
  const entries = access.data?.entries ?? [];
  // A refusal belongs to the work under way; older ones stay in the thread's history.
  const latestRunId = shell?.latestRun?.runId ?? null;
  const refusals = notices.filter((notice) => notice.runId === latestRunId);
  if (lane === null && entries.length === 0 && refusals.length === 0) return null;
  const view = lane === null ? null : dockerThreadBlockView(lane);
  const name = shell?.title ?? gt`this thread`;
  const running = lane?.counts.running ?? 0;
  const count = running > 0 ? running : (lane?.counts.containers ?? 0);
  return (
    <DockerSurfaceContext value={surface}>
      <DockerStatsContext value={stats}>
        <ThreadDetailsSection
          headingId="thread-details-docker-heading"
          data-thread-docker-panel
          title={gt({ context: "thread details section" })`Docker`}
          badge={
            count > 0 ? (
              <span
                className={cn(
                  "rounded-xs bg-secondary px-1 font-chrome text-2xs font-semibold leading-4 tabular-nums",
                  running > 0 ? "text-(--instrument-lit-ink)" : "text-muted-foreground",
                )}
              >
                <span aria-hidden>{count}</span>
                <span className="sr-only">
                  {running > 0
                    ? gt`${{ count: running }} running`
                    : gt`${plural({ count }, { one: part`${{ count }} container`, other: part`${{ count }} containers` })}`}
                </span>
              </span>
            ) : undefined
          }
          actions={
            lane === null ? null : (
              <DockerLaneActions
                owner={{ kind: "thread", threadId }}
                name={name}
                running={lane.counts.running}
                stopped={lane.counts.containers - lane.counts.running}
                cleanupScope={scope}
              />
            )
          }
        >
          <div
            ref={lane !== null && lane.counts.running > 0 ? onScreen.observe(laneId) : undefined}
            className="flex flex-col"
          >
            {lane !== null ? (
              <SummaryLine laneId={laneId} running={running} diskBytes={lane.bytes} />
            ) : null}
            {view !== null && view.rows.length > 0 ? (
              <ul className="flex flex-col gap-0.5">
                {view.rows.map((row) => (
                  <ContainerRow key={row.container.id} row={row} laneId={laneId} />
                ))}
              </ul>
            ) : null}
            {view !== null && view.looseVolumes.length > 0 ? (
              <div className="mt-1 flex flex-col gap-1 px-2.5">
                {view.looseVolumes.map((volume) => (
                  <VolumeChip key={volume.id} name={volume.name} resource={volume} />
                ))}
              </div>
            ) : null}
            {view !== null && view.hiddenContainers > 0 ? (
              <span className="px-2.5 pt-0.5 font-chrome text-2xs text-muted-foreground">
                {gt`and ${{ count: view.hiddenContainers }} more`}
              </span>
            ) : null}
            {refusals.map((notice) => (
              <div
                key={notice.id}
                className="mx-2.5 mt-1.5 flex items-start gap-2 rounded-sm border border-warning/45 bg-warning/8 px-2 py-1.5"
              >
                <ShieldAlertIcon
                  aria-hidden
                  className="mt-0.5 size-3.5 shrink-0 text-warning-foreground"
                />
                <span className="min-w-0 text-2xs leading-4 text-muted-foreground">
                  {notice.message.charAt(0).toUpperCase() + notice.message.slice(1)}
                </span>
              </div>
            ))}
            <SharedList
              environmentId={environmentId}
              threadId={threadId}
              entries={entries}
              more={access.data?.more ?? 0}
            />
            <div className="mt-1.5 flex min-h-7 items-center justify-between gap-2 border-t border-border/65 ps-2.5 pt-1.5">
              <span className="font-chrome text-2xs text-muted-foreground">
                {lane !== null && lane.counts.images > 0
                  ? gt`${plural({ count: lane.counts.images }, { one: part`${{ count: lane.counts.images }} image`, other: part`${{ count: lane.counts.images }} images` })}`
                  : null}
              </span>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => openDockerSurface({ threadId, environmentId })}
              >
                <T>Open Docker</T>
              </Button>
            </div>
          </div>
        </ThreadDetailsSection>
      </DockerStatsContext>
    </DockerSurfaceContext>
  );
}

/**
 * A thread's Docker block, as a flat list like its sibling rows: each container with its port,
 * image and memory, named volumes beneath, refusals inline, what of yours the thread may act on
 * with Revoke, and Open Docker. Shown only when there is something to show.
 */
export function DockerThreadBlock(props: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly projectId: ProjectId;
}) {
  const serves =
    useServerConfigs().get(props.environmentId)?.environment.capabilities.docker === true;
  if (!serves) return null;
  return <DockerThreadBlockBody key={`${props.environmentId}:${props.threadId}`} {...props} />;
}
