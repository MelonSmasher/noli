import {
  dockerLaneSchematic,
  type DockerSchematicModule,
} from "@noli/client-runtime/docker/stack-map";
import { dockerContainerStats } from "@noli/client-runtime/docker/stats";
import type { ThreadStructureVisibleTurnItem } from "@noli/client-runtime/state/models";
import {
  dockerLaneId,
  type DockerAccessEntry,
  type DockerResourceScope,
  type EnvironmentId,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import { part, plural, T, useGT, useMessages } from "gt-react";
import {
  ContainerIcon,
  HardDriveIcon,
  HourglassIcon,
  NetworkIcon,
  ShieldAlertIcon,
} from "lucide-react";
import { use } from "react";

import { formatBytes } from "../../lib/formatBytes";
import { dockerEnvironment } from "../../state/docker";
import {
  useQuietThreadShell,
  useQuietThreadVisibleTurnItems,
  useServerConfigs,
} from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { Button } from "../ui/button";
import { HiddenThreadContext } from "../chat/backgroundThread";
import { ThreadDetailsSection } from "../chat/ThreadDetailsSection";
import { DockerLaneActions } from "./DockerActions";
import { RevokeButton } from "./DockerOwnership";
import {
  DockerCartridge,
  DockerModuleCard,
  DockerMoreCount,
  DockerStateText,
  DottedRule,
  Mono,
  RailHeading,
} from "./DockerSchematic";
import { useOpenDockerMap } from "./dockerNavigation";
import {
  DockerModuleStats,
  DockerStatsContext,
  dockerLaneStatsParts,
  useDockerLaneStats,
  useVisibleDockerLanes,
} from "./DockerStats";
import {
  DockerSurfaceContext,
  useDocumentVisible,
  useDockerSurface,
  useDockerSurfaceValue,
} from "./dockerSurface";

/** Docker notices are system notices with this ID prefix (see `DockerApprovals.notice`). */
const DOCKER_NOTICE_PREFIX = "turn-item:docker-notice:";
/** Refusals the block shows, newest first. */
const NOTICES_SHOWN = 2;

interface DockerThreadSignals {
  /** Docker questions waiting for your answer in the thread. */
  readonly waiting: number;
  readonly notices: ReadonlyArray<{
    readonly id: string;
    readonly runId: string | null;
    readonly message: string;
  }>;
}

const NO_SIGNALS: DockerThreadSignals = { waiting: 0, notices: [] };
// Read once per change of the thread's item list, not per render.
const signalsByItems = new WeakMap<
  ReadonlyArray<ThreadStructureVisibleTurnItem>,
  DockerThreadSignals
>();

function dockerThreadSignals(
  items: ReadonlyArray<ThreadStructureVisibleTurnItem>,
): DockerThreadSignals {
  const known = signalsByItems.get(items);
  if (known !== undefined) return known;
  let waiting = 0;
  const notices: Array<DockerThreadSignals["notices"][number]> = [];
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const { item } = items[index]!;
    if (
      item.type === "approval_request" &&
      item.docker !== undefined &&
      item.status === "waiting"
    ) {
      waiting += 1;
    } else if (
      item.type === "system_notice" &&
      item.id.startsWith(DOCKER_NOTICE_PREFIX) &&
      notices.length < NOTICES_SHOWN
    ) {
      notices.push({ id: item.id, runId: item.runId, message: item.message });
    }
  }
  const signals = waiting === 0 && notices.length === 0 ? NO_SIGNALS : { waiting, notices };
  signalsByItems.set(items, signals);
  return signals;
}

const ACCESS_ICONS = {
  container: ContainerIcon,
  volume: HardDriveIcon,
  network: NetworkIcon,
} as const;

/** Every resource of yours the thread has access to, stopped ones and volumes included. */
function AccessList({
  environmentId,
  threadId,
  entries,
  more,
  onRevoked,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly entries: ReadonlyArray<DockerAccessEntry>;
  readonly more: number;
  readonly onRevoked: () => void;
}) {
  const gt = useGT();
  const { operate } = useDockerSurface();
  if (entries.length === 0) return null;
  return (
    <section aria-labelledby="thread-details-docker-access" className="flex flex-col gap-1">
      <div className="flex items-center justify-between gap-2">
        <h4
          id="thread-details-docker-access"
          className="font-chrome text-2xs text-muted-foreground"
        >
          <T>Access to yours</T>
        </h4>
        {operate && entries.length > 1 ? (
          <RevokeButton
            environmentId={environmentId}
            threadId={threadId}
            resources={null}
            onRevoked={onRevoked}
          />
        ) : null}
      </div>
      <ul className="flex flex-col gap-0.5">
        {entries.map((entry) => {
          const Icon = ACCESS_ICONS[entry.kind];
          return (
            <li key={`${entry.kind}:${entry.id}`} className="flex min-w-0 items-center gap-2">
              <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate text-sm text-foreground/85">
                {entry.name}
              </span>
              {entry.replacement ? (
                <Mono className="shrink-0 text-muted-foreground">{gt`rebuilt`}</Mono>
              ) : null}
              <DockerStateText state={entry.state} />
              {operate ? (
                <RevokeButton
                  environmentId={environmentId}
                  threadId={threadId}
                  resources={[{ kind: entry.kind, id: entry.id }]}
                  label={entry.name}
                  onRevoked={onRevoked}
                />
              ) : null}
            </li>
          );
        })}
      </ul>
      {more > 0 ? (
        <Mono className="text-muted-foreground">{gt`and ${{ count: more }} more`}</Mono>
      ) : null}
    </section>
  );
}

/** The lane's sampled totals and what they cover, while stats are on. */
function ThreadLaneTotals({
  laneId,
  running,
}: {
  readonly laneId: string;
  readonly running: number;
}) {
  const gt = useGT();
  const stats = useDockerLaneStats(laneId);
  if (!stats.active) return null;
  return (
    <Mono className="min-w-0 truncate text-muted-foreground">
      {dockerLaneStatsParts(stats.stats, running, gt).join(" · ")}
    </Mono>
  );
}

function ThreadModule({
  module,
  laneId,
}: {
  readonly module: DockerSchematicModule;
  readonly laneId: string;
}) {
  const stats = useDockerLaneStats(laneId);
  return (
    <DockerModuleCard
      module={module}
      layout="panel"
      meters={
        stats.active ? (
          <DockerModuleStats
            stats={dockerContainerStats(stats.stats, module.container.id)}
            layout="panel"
          />
        ) : null
      }
    />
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
  const resources = useEnvironmentQuery(
    visible ? dockerEnvironment.resources({ environmentId, input: { scope } }) : null,
    m,
  );
  const servesStats =
    useServerConfigs().get(environmentId)?.environment.capabilities.dockerStats === true;
  const onScreen = useVisibleDockerLanes();
  const access = useEnvironmentQuery(
    dockerEnvironment.access({ environmentId, input: { threadId } }),
    m,
  );
  const ref = { environmentId, threadId };
  const shell = useQuietThreadShell(ref);
  const signals = dockerThreadSignals(useQuietThreadVisibleTurnItems(ref));
  const openMap = useOpenDockerMap();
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
  const refusals = signals.notices.filter((notice) => notice.runId === latestRunId);
  if (lane === null && entries.length === 0 && signals.waiting === 0 && refusals.length === 0) {
    return null;
  }
  const schematic = lane === null ? null : dockerLaneSchematic(lane);
  const name = shell?.title ?? gt`this thread`;
  return (
    <DockerSurfaceContext value={surface}>
      <DockerStatsContext value={stats}>
        <ThreadDetailsSection
          headingId="thread-details-docker-heading"
          title={gt({ context: "thread details section" })`Docker`}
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
            className="flex flex-col gap-2 px-2.5"
          >
            {lane !== null && lane.counts.running > 0 ? (
              <ThreadLaneTotals laneId={laneId} running={lane.counts.running} />
            ) : null}
            {schematic?.rails.map((rail) => (
              <div key={rail.id} className="flex min-w-0 flex-col">
                <div className="flex min-w-0 items-center gap-2">
                  <RailHeading name={rail.name} shared={rail.shared} lit={rail.lit} />
                </div>
                <div className="relative ms-1.5 flex flex-col gap-1.5 ps-4 pt-1.5">
                  <DottedRule lit={rail.lit} axis="y" className="absolute inset-y-0 start-0" />
                  {rail.modules.map((module) => (
                    <div key={module.container.id} className="relative">
                      <DottedRule
                        lit={module.container.state === "running"}
                        className="absolute top-3 -start-3.5 w-3"
                      />
                      <ThreadModule module={module} laneId={laneId} />
                    </div>
                  ))}
                </div>
              </div>
            ))}
            {schematic !== null && schematic.looseVolumes.length > 0 ? (
              <div className="flex flex-col gap-1">
                {schematic.looseVolumes.map((volume) => (
                  <DockerCartridge key={volume.id} name={volume.name} resource={volume} />
                ))}
              </div>
            ) : null}
            {lane !== null ? (
              <div className="flex min-w-0 items-center gap-2">
                <DockerMoreCount
                  count={schematic?.hiddenContainers ?? 0}
                  busy={false}
                  onExpand={() => openMap(environmentId, projectId)}
                />
                {lane.counts.images > 0 || lane.bytes !== null ? (
                  <Mono className="min-w-0 truncate text-muted-foreground">
                    {[
                      lane.counts.images > 0
                        ? gt`${plural({ count: lane.counts.images }, { one: part`${{ count: lane.counts.images }} image`, other: part`${{ count: lane.counts.images }} images` })}`
                        : null,
                      lane.bytes === null ? null : formatBytes(lane.bytes),
                    ]
                      .filter((part) => part !== null)
                      .join(", ")}
                  </Mono>
                ) : null}
              </div>
            ) : null}
            {signals.waiting > 0 ? (
              <p className="flex items-center gap-2 text-xs text-muted-foreground">
                <HourglassIcon aria-hidden className="size-3.5 shrink-0" />
                <T>A Docker request waits for your answer in the thread.</T>
              </p>
            ) : null}
            {refusals.map((notice) => (
              <div
                key={notice.id}
                className="flex items-start gap-2 rounded-sm border border-warning/45 bg-warning/8 px-2 py-1.5"
              >
                <ShieldAlertIcon
                  aria-hidden
                  className="mt-0.5 size-3.5 shrink-0 text-warning-foreground"
                />
                <span className="min-w-0 text-2xs leading-4 text-muted-foreground">
                  <span className="font-chrome text-foreground">
                    <T>Refused</T>
                  </span>{" "}
                  {notice.message}
                </span>
              </div>
            ))}
            <AccessList
              environmentId={environmentId}
              threadId={threadId}
              entries={entries}
              more={access.data?.more ?? 0}
              onRevoked={access.refresh}
            />
            <div className="flex justify-end">
              <Button size="xs" variant="ghost" onClick={() => openMap(environmentId, projectId)}>
                <T>Open map</T>
              </Button>
            </div>
          </div>
        </ThreadDetailsSection>
      </DockerStatsContext>
    </DockerSurfaceContext>
  );
}

/**
 * A thread's Docker block: its lane of the map turned vertical, refusals inline, what of yours it
 * has access to with Revoke, and Open map. Shown only when there is something to show.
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
