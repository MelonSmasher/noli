import { useAtomValue } from "@effect/atom-react";
import {
  AuthSettingsWriteScope,
  DOCKER_STATS_LANES_MAX,
  type DockerDiskUse,
  type DockerEngineStatus,
  type DockerResourceScope,
  type DockerSummary,
  type EnvironmentId,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { useRelativeTimeState } from "../../hooks/useRelativeTimeState";
import { formatBytes } from "../../lib/formatBytes";
import { dockerEnvironment } from "../../state/docker";
import { useServerConfigs } from "../../state/entities";
import { formatEnvironmentQueryError, useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { BrailleColumns } from "../motion/BrailleMeter";
import { Button } from "../ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { DOCKER_ALL_LANES, DockerStackMap } from "../docker/DockerStackMap";
import { DockerLiveLine, DockerStatsContext, useVisibleDockerLanes } from "../docker/DockerStats";
import {
  DockerSurfaceContext,
  useDocumentVisible,
  useDockerSurfaceValue,
} from "../docker/dockerSurface";
import { DockerAccessSettings } from "./DockerAccessSettings";
import { DockerCleanupSettings } from "./DockerCleanupSettings";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsPageContainer } from "./settingsLayout";
import type { ResolvedSettingsScope } from "./settingsScope";

/** Dot columns in the disk bar. */
const DISK_BAR_COLUMNS = 96;

/**
 * The page follows one machine: a named one, or the only one the scope covers. At project scope
 * it shows that project's resources.
 */
function dockerTarget(
  scope: ResolvedSettingsScope,
): { readonly environmentId: EnvironmentId; readonly scope: DockerResourceScope } | null {
  const only = scope.environmentIds.length === 1 ? scope.environmentIds[0]! : null;
  switch (scope.kind) {
    case "all":
      return only === null ? null : { environmentId: only, scope: { kind: "all" } };
    case "environment":
      return { environmentId: scope.environmentId, scope: { kind: "all" } };
    case "checkout":
      return {
        environmentId: scope.environmentId,
        scope: { kind: "project", projectId: scope.checkout.id },
      };
    case "project": {
      const environmentId = scope.environmentId ?? only;
      const member = scope.members.find((entry) => entry.environmentId === environmentId);
      return environmentId === null || member === undefined
        ? null
        : { environmentId, scope: { kind: "project", projectId: member.id } };
    }
    default:
      return null;
  }
}

function engineLabel(engine: DockerEngineStatus): string | null {
  if (engine.status !== "connected") return null;
  const product = {
    linux: "Docker Engine",
    desktop: "Docker Desktop",
    colima: "Colima",
    orbstack: "OrbStack",
    unknown: "Docker",
  }[engine.engine.product];
  return `${product} ${engine.engine.serverVersion}`;
}

function DiskBar({ diskUse }: { readonly diskUse: DockerDiskUse }) {
  const gt = useGT();
  const segments = [
    { label: gt`Threads`, bytes: diskUse.threadBytes, ink: "var(--foreground)" },
    { label: gt`Projects`, bytes: diskUse.projectBytes, ink: "var(--info)" },
    { label: gt`Yours`, bytes: diskUse.userBytes, ink: "var(--instrument-dim)" },
    { label: gt`Build cache`, bytes: diskUse.buildCacheBytes, ink: "var(--muted-foreground)" },
  ].filter((segment) => segment.bytes > 0);
  const total = segments.reduce((sum, segment) => sum + segment.bytes, 0);
  const columns = segments.map((segment) =>
    Math.max(1, Math.round((segment.bytes / Math.max(total, 1)) * DISK_BAR_COLUMNS)),
  );
  const fills = segments.flatMap((segment, index) => [
    ...(index > 0 ? [null] : []),
    ...Array.from({ length: columns[index]! }, () => segment.ink),
  ]);
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      {fills.length > 0 ? <BrailleColumns fills={fills} className="h-4 w-auto max-w-full" /> : null}
      <dl className="flex flex-wrap gap-x-5 gap-y-1">
        {segments.map((segment) => (
          <div key={segment.label} className="flex items-baseline gap-1.5">
            <dt className="text-xs text-foreground/85">{segment.label}</dt>
            <dd className="font-chrome text-xs tabular-nums text-muted-foreground">
              {formatBytes(segment.bytes)}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function CountedAt({ countedAt }: { readonly countedAt: DateTime.Utc }) {
  const relative = useRelativeTimeState(DateTime.formatIso(countedAt));
  const when = relative.status === "relative" ? relative.label : "";
  return (
    <span className="font-chrome text-xs text-muted-foreground">
      <T>
        Disk counted <Var>{when}</Var>
      </T>
    </span>
  );
}

function EngineSelect({
  environmentId,
  summary,
  onChanged,
}: {
  readonly environmentId: EnvironmentId;
  readonly summary: DockerSummary;
  readonly onChanged: () => void;
}) {
  const gt = useGT();
  const setting = useAtomValue(
    serverEnvironment.settingsValueAtom(environmentId),
    (settings) => settings?.dockerEngine ?? "",
  );
  const canWrite = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const save = useAtomCommand(serverEnvironment.updateSettings);
  const sockets = summary.candidates.map((candidate) => candidate.socketPath);
  if (sockets.length < 2 && setting === "") return null;
  const options = setting === "" || sockets.includes(setting) ? sockets : [...sockets, setting];
  // The setting's empty value is "find automatically"; the select needs a value of its own.
  const AUTOMATIC = "automatic";
  return (
    <Select
      value={setting === "" ? AUTOMATIC : setting}
      disabled={!canWrite}
      onValueChange={async (next) => {
        const value = next === AUTOMATIC ? "" : next;
        if (value === null || value === setting) return;
        const result = await save({ environmentId, input: { patch: { dockerEngine: value } } });
        if (result._tag === "Success") onChanged();
      }}
    >
      <SelectTrigger size="sm" aria-label={gt`Docker engine`}>
        <SelectValue>{setting === "" ? gt`Find automatically` : setting}</SelectValue>
      </SelectTrigger>
      <SelectPopup align="end" alignItemWithTrigger={false}>
        <SelectItem value={AUTOMATIC}>
          <T>Find automatically</T>
        </SelectItem>
        {options.map((socketPath) => (
          <SelectItem key={socketPath} value={socketPath}>
            <span className="font-chrome">{socketPath}</span>
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
  );
}

function DockerReadout({
  environmentId,
  engine,
  summary,
  summaryError,
  onSummary,
  onEngineChanged,
}: {
  readonly environmentId: EnvironmentId;
  readonly engine: DockerEngineStatus | null;
  readonly summary: DockerSummary | null;
  readonly summaryError: string | null;
  readonly onSummary: (summary: DockerSummary) => void;
  readonly onEngineChanged: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const refresh = useAtomCommand(dockerEnvironment.refreshDiskUse, { reportFailure: false });
  const [refreshing, setRefreshing] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const label = engine === null ? null : engineLabel(engine);
  const diskUse = summary?.diskUse ?? null;

  const handleRefresh = async () => {
    setRefreshing(true);
    setRefreshError(null);
    const result = await refresh({ environmentId, input: {} });
    setRefreshing(false);
    if (result._tag === "Success") onSummary(result.value);
    else setRefreshError(formatEnvironmentQueryError(result.cause, m));
  };

  return (
    <section
      id="docker-engine"
      aria-label={gt`Docker engine`}
      className="flex flex-col gap-3 rounded-sm border border-border bg-card px-4 py-3"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <span className="text-sm font-medium text-foreground">
          {label ?? (engine?.status === "none" ? gt`No Docker engine found` : gt`Docker engine`)}
        </span>
        {engine === null ? (
          <span className="font-chrome text-xs text-muted-foreground">
            <T>connecting</T>
          </span>
        ) : engine.status === "connected" ? (
          <span className="font-chrome text-xs text-(--instrument-lit-ink)">
            <T>connected</T>
          </span>
        ) : engine.status === "unavailable" ? (
          <span className="font-chrome text-xs text-warning-foreground">
            <T>not answering</T>
          </span>
        ) : null}
        {engine !== null && engine.status !== "none" ? (
          <span className="min-w-0 truncate font-chrome text-xs text-muted-foreground">
            {engine.endpoint.socketPath}
          </span>
        ) : null}
        <span aria-hidden className="flex-1" />
        {summary !== null ? (
          <EngineSelect
            environmentId={environmentId}
            summary={summary}
            onChanged={onEngineChanged}
          />
        ) : null}
        {diskUse !== null ? (
          <span className="text-2xl font-medium tabular-nums text-foreground">
            {formatBytes(diskUse.totalBytes)}
          </span>
        ) : null}
      </div>
      {engine?.status === "none" ? (
        <p className="text-sm text-muted-foreground">
          <T>
            Noli looks at <code>DOCKER_HOST</code>, the current Docker context, and the sockets that
            Docker, rootless Docker, Docker Desktop, Colima and OrbStack create.
          </T>
        </p>
      ) : null}
      {diskUse !== null ? <DiskBar diskUse={diskUse} /> : null}
      {engine?.status === "connected" ? <DockerLiveLine /> : null}
      <div className="flex flex-wrap items-center justify-end gap-x-4 gap-y-1">
        {refreshError !== null || summaryError !== null ? (
          <span className="me-auto text-xs text-destructive-foreground">
            {refreshError ?? summaryError}
          </span>
        ) : null}
        {diskUse !== null ? (
          <CountedAt countedAt={diskUse.countedAt} />
        ) : (
          <span className="font-chrome text-xs text-muted-foreground">
            <T>Disk use is counted when you refresh</T>
          </span>
        )}
        <Button
          size="xs"
          variant="outline"
          disabled={refreshing || engine?.status !== "connected"}
          onClick={() => void handleRefresh()}
        >
          <T>Refresh</T>
        </Button>
      </div>
    </section>
  );
}

function DockerMachine({
  environmentId,
  scope,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
}) {
  const m = useMessages();
  // Hidden surfaces drop the subscription, and the server stops watching soon after.
  const visible = useDocumentVisible();
  const summaryQuery = useEnvironmentQuery(
    dockerEnvironment.summary({ environmentId, input: {} }),
    m,
  );
  // "N more" asks for every lane again: a fresh snapshot, still within the budget.
  const [allLanes, setAllLanes] = useState(false);
  const resourcesAtom = dockerEnvironment.resources({
    environmentId,
    input: allLanes ? { scope, laneLimit: DOCKER_ALL_LANES } : { scope },
  });
  const resources = useEnvironmentQuery(visible ? resourcesAtom : null, m);
  const [refreshed, setRefreshed] = useState<DockerSummary | null>(null);
  const summary = refreshed ?? summaryQuery.data;
  const surface = useDockerSurfaceValue(environmentId, scope);
  // Stats follow the lanes with something running that are on screen, while the page shows.
  const servesStats =
    useServerConfigs().get(environmentId)?.environment.capabilities.dockerStats === true;
  const visibleLanes = useVisibleDockerLanes();
  const liveLanes = new Set(
    (resources.data?.lanes ?? [])
      .filter((lane) => lane.counts.running > 0 && lane.owner.kind !== "user")
      .map((lane) => lane.id),
  );
  const statsAtom =
    visible && servesStats && resources.data?.engine.status === "connected"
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
  return (
    <DockerSurfaceContext value={surface}>
      <DockerStatsContext value={stats}>
        <DockerReadout
          environmentId={environmentId}
          engine={resources.data?.engine ?? summary?.engine ?? null}
          summary={summary}
          summaryError={summaryQuery.error}
          onSummary={setRefreshed}
          onEngineChanged={() => {
            setRefreshed(null);
            summaryQuery.refresh();
          }}
        />
        <DockerStackMap
          scope={scope}
          state={resources.data}
          error={resources.error}
          resources={resourcesAtom}
          allLanes={allLanes}
          onShowAllLanes={() => setAllLanes(true)}
        />
        <DockerCleanupSettings />
        <DockerAccessSettings
          environmentId={environmentId}
          projectId={scope.kind === "project" ? scope.projectId : null}
        />
      </DockerStatsContext>
    </DockerSurfaceContext>
  );
}

export function DockerSettingsPanel() {
  const { scope } = useSettingsScope();
  const target = dockerTarget(scope);
  const configs = useServerConfigs();
  const serves =
    target !== null && configs.get(target.environmentId)?.environment.capabilities.docker === true;
  return (
    <SettingsPageContainer width="expanded">
      {target === null ? (
        <>
          <p className="text-sm text-muted-foreground">
            <T>Choose one machine to see its Docker engine, resources and agent access.</T>
          </p>
          {/* Deletion rules apply across machines, like worktree cleanup. */}
          {scope.kind === "unavailable" ? null : <DockerCleanupSettings />}
        </>
      ) : !serves ? (
        <p className="text-sm text-muted-foreground">
          <T>This machine’s Noli does not serve Docker. Update it to see its engine here.</T>
        </p>
      ) : (
        <DockerMachine
          key={`${target.environmentId}:${JSON.stringify(target.scope)}`}
          environmentId={target.environmentId}
          scope={target.scope}
        />
      )}
    </SettingsPageContainer>
  );
}
