import { useAtomValue } from "@effect/atom-react";
import { dockerResourceKey, type DockerResourcesState } from "@noli/client-runtime/state/docker";
import {
  AuthSettingsWriteScope,
  DOCKER_LIST_PAGE_MAX,
  dockerLaneId,
  type DockerDiskUse,
  type DockerEngineStatus,
  type DockerLane,
  type DockerResource,
  type DockerResourceKind,
  type DockerResourceScope,
  type DockerSummary,
  type EnvironmentId,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { part, plural, T, useGT, useMessages, Var } from "gt-react";
import { ClockIcon, ContainerIcon, HardDriveIcon, LayersIcon, NetworkIcon } from "lucide-react";
import { useState, useSyncExternalStore } from "react";

import { useNowMinute } from "../../hooks/useNowMinute";
import { useRelativeTimeState } from "../../hooks/useRelativeTimeState";
import { getDocumentActivity, subscribeDocumentActivity } from "../../lib/documentActivity";
import { formatBytes } from "../../lib/formatBytes";
import { useOwnerWindow } from "../../lib/ownerWindow";
import { cn } from "../../lib/utils";
import { dockerEnvironment } from "../../state/docker";
import { useServerConfigs } from "../../state/entities";
import { formatEnvironmentQueryError, useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { BrailleColumns } from "../motion/BrailleMeter";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { DockerAccessSettings } from "./DockerAccessSettings";
import { DockerCleanupActions } from "./DockerCleanupDialog";
import { DockerCleanupSettings } from "./DockerCleanupSettings";
import { DockerAccessHeld, DockerResourceActions } from "./DockerOwnershipActions";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsPageContainer, SettingsSection } from "./settingsLayout";
import type { ResolvedSettingsScope } from "./settingsScope";

/** Dot columns in the disk bar. */
const DISK_BAR_COLUMNS = 96;
const KINDS = ["container", "volume", "network", "image"] as const;
const KIND_ICONS = {
  container: ContainerIcon,
  volume: HardDriveIcon,
  network: NetworkIcon,
  image: LayersIcon,
} as const;
const KIND_COUNTS = {
  container: "containers",
  volume: "volumes",
  network: "networks",
  image: "images",
} as const;

/** The page follows one named machine; at project scope it shows that project's resources. */
function dockerTarget(
  scope: ResolvedSettingsScope,
): { readonly environmentId: EnvironmentId; readonly scope: DockerResourceScope } | null {
  switch (scope.kind) {
    case "environment":
      return { environmentId: scope.environmentId, scope: { kind: "all" } };
    case "checkout":
      return {
        environmentId: scope.environmentId,
        scope: { kind: "project", projectId: scope.checkout.id },
      };
    case "project": {
      const member = scope.members.find((entry) => entry.environmentId === scope.environmentId);
      return scope.environmentId === null || member === undefined
        ? null
        : { environmentId: scope.environmentId, scope: { kind: "project", projectId: member.id } };
    }
    default:
      return null;
  }
}

function useDocumentVisible() {
  const view = useOwnerWindow();
  return useSyncExternalStore(
    (listener) => subscribeDocumentActivity(listener, view),
    () => getDocumentActivity(view).visible,
    () => true,
  );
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

function ownerLabel(lane: DockerLane, gt: ReturnType<typeof useGT>): string {
  switch (lane.owner.kind) {
    case "thread":
      return gt`Thread`;
    case "project":
      return gt`Project`;
    case "user":
      return gt`Yours`;
  }
}

function resourceDetail(resource: DockerResource, gt: ReturnType<typeof useGT>): string {
  const size = resource.sizeBytes === undefined ? [] : [formatBytes(resource.sizeBytes)];
  switch (resource.kind) {
    case "container":
      return [resource.image ?? "", ...(resource.ports ?? []), ...size].filter(Boolean).join(" · ");
    case "image":
      return [resource.id.replace(/^sha256:/, "").slice(0, 12), ...size].join(" · ");
    case "volume":
      return [...(resource.compose ? [resource.compose.project] : []), ...size].join(" · ");
    case "network":
      return resource.id.slice(0, 12) || gt`network`;
  }
}

const DAY_MS = 24 * 60 * 60 * 1000;

/** A deleted thread's resource waiting out its rule's delay; Keep moves it to the project. */
function PendingRemoval({ removeAfter }: { readonly removeAfter: DateTime.Utc }) {
  const gt = useGT();
  const now = Date.parse(useNowMinute());
  const days = Math.ceil((DateTime.toEpochMillis(removeAfter) - now) / DAY_MS);
  return (
    <Badge size="sm" variant="warning" title={DateTime.formatIso(removeAfter)}>
      <ClockIcon aria-hidden className="size-3" />
      {days <= 0
        ? gt`Removing`
        : gt`Removed in ${plural({ count: days }, { one: part`${{ count: days }} day`, other: part`${{ count: days }} days` })}`}
    </Badge>
  );
}

function ResourceRow({
  environmentId,
  scope,
  resource,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly resource: DockerResource;
}) {
  const gt = useGT();
  const Icon = KIND_ICONS[resource.kind];
  const running = resource.state === "running";
  return (
    <li className="flex min-w-0 items-center gap-2.5 px-3 py-1.5 sm:px-4">
      <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate font-chrome text-xs text-foreground">
          {resource.name === "" ? resource.id.replace(/^sha256:/, "").slice(0, 12) : resource.name}
        </span>
        <span className="truncate font-chrome text-2xs text-muted-foreground">
          {resourceDetail(resource, gt)}
        </span>
      </span>
      {resource.state !== undefined ? (
        <span
          className={cn(
            "shrink-0 font-chrome text-xs",
            running ? "text-(--instrument-lit-ink)" : "text-muted-foreground",
          )}
        >
          {resource.state}
        </span>
      ) : null}
      {resource.attribution === "inferred" ? (
        <Badge size="sm" variant="secondary">
          {gt`Inferred`}
        </Badge>
      ) : null}
      {resource.access !== undefined ? (
        <Badge size="sm" variant="outline">
          {gt`Access: ${{ count: resource.access.length }}`}
        </Badge>
      ) : null}
      {resource.keep ? <Badge size="sm" variant="outline">{gt`Kept`}</Badge> : null}
      {resource.removeAfter !== undefined ? (
        <PendingRemoval removeAfter={resource.removeAfter} />
      ) : null}
      <Badge size="sm" variant="outline">
        {resource.owner.kind === "user"
          ? gt`Yours`
          : resource.owner.kind === "thread"
            ? gt`Thread`
            : gt`Project`}
      </Badge>
      <DockerResourceActions
        environmentId={environmentId}
        resource={resource}
        projectId={scope.kind === "project" ? scope.projectId : null}
      />
    </li>
  );
}

interface LoadedPages {
  readonly epoch: number;
  readonly rows: ReadonlyArray<DockerResource>;
  readonly total: number;
}

function KindGroup({
  environmentId,
  scope,
  lane,
  kind,
  state,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly lane: DockerLane;
  readonly kind: DockerResourceKind;
  readonly state: DockerResourcesState;
}) {
  const gt = useGT();
  const m = useMessages();
  const list = useAtomCommand(dockerEnvironment.list, { reportFailure: false });
  const [pages, setPages] = useState<LoadedPages | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const count = lane.counts[KIND_COUNTS[kind]];
  if (count === 0) return null;
  // Pages read before the server said to start over are dropped; their rows may be stale.
  const loaded = pages !== null && pages.epoch === state.pagesEpoch ? pages : null;
  const rows =
    loaded === null
      ? lane.rows.filter((row) => row.kind === kind && dockerLaneId(row.owner) === lane.id)
      : loaded.rows.flatMap((row) => {
          const key = dockerResourceKey(row);
          const patched = state.patchedRows.get(key);
          if (patched === null) return [];
          return [patched ?? row];
        });
  const remaining = (loaded?.total ?? count) - (loaded?.rows.length ?? 0);

  const loadMore = async () => {
    setLoading(true);
    setError(null);
    const offset = loaded?.rows.length ?? 0;
    const epoch = state.pagesEpoch;
    const result = await list({
      environmentId,
      input: { scope, lane: lane.id, kind, offset, limit: DOCKER_LIST_PAGE_MAX },
    });
    setLoading(false);
    if (result._tag !== "Success") {
      setError(formatEnvironmentQueryError(result.cause, m));
      return;
    }
    setPages({
      epoch,
      rows: [...(loaded?.rows ?? []), ...result.value.rows],
      total: result.value.total,
    });
  };

  const title = {
    container: gt`Containers`,
    volume: gt`Volumes`,
    network: gt`Networks`,
    image: gt`Images`,
  }[kind];
  return (
    <div className="border-t border-border first:border-t-0">
      <div className="flex items-center gap-2 px-3 pt-2.5 pb-1 sm:px-4">
        <h4 className="text-xs font-medium text-muted-foreground">{title}</h4>
        <span className="font-chrome text-xs tabular-nums text-muted-foreground">{count}</span>
        {kind === "container" && lane.counts.running > 0 ? (
          <span className="font-chrome text-xs text-(--instrument-lit-ink)">
            <T>
              <Var>{lane.counts.running}</Var> running
            </T>
          </span>
        ) : null}
      </div>
      {rows.length > 0 ? (
        <ul className="pb-1">
          {rows.map((row) => (
            <ResourceRow
              key={dockerResourceKey(row)}
              environmentId={environmentId}
              scope={scope}
              resource={row}
            />
          ))}
        </ul>
      ) : null}
      {remaining > 0 ? (
        <div className="flex items-center gap-3 px-3 pb-2.5 sm:px-4">
          <Button size="xs" variant="ghost" disabled={loading} onClick={() => void loadMore()}>
            {loaded === null && rows.length === 0
              ? gt`Show ${{ count }}`
              : gt`Show ${{ count: Math.min(remaining, DOCKER_LIST_PAGE_MAX) }} more`}
          </Button>
          {error !== null ? (
            <span className="text-xs text-destructive-foreground">{error}</span>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function DockerResources({
  environmentId,
  scope,
  state,
  error,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly state: DockerResourcesState | null;
  readonly error: string | null;
}) {
  const gt = useGT();
  return (
    <SettingsSection
      id="docker-resources"
      title={gt`Resources`}
      description={gt`What is on this engine, by owner. Adopt gives something of yours to a thread or project; Keep holds a thread's resource when the thread is deleted.`}
      headerAction={
        <DockerCleanupActions
          environmentId={environmentId}
          scope={scope}
          connected={state?.engine.status === "connected"}
        />
      }
    >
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
            : gt`The list returns when the engine answers.`}
        </p>
      ) : (
        <div className="flex flex-col gap-4">
          {state.lanes.map((lane) => (
            <section
              key={lane.id}
              aria-label={ownerLabel(lane, gt)}
              className="rounded-sm border border-border bg-card"
            >
              <h3 className="border-b border-border px-3 py-2 text-sm font-medium text-foreground sm:px-4">
                {ownerLabel(lane, gt)}
                {lane.bytes !== null ? (
                  <span className="ms-2 font-chrome text-xs text-muted-foreground">
                    {formatBytes(lane.bytes)}
                  </span>
                ) : null}
              </h3>
              {KINDS.map((kind) => (
                <KindGroup
                  key={kind}
                  environmentId={environmentId}
                  scope={scope}
                  lane={lane}
                  kind={kind}
                  state={state}
                />
              ))}
            </section>
          ))}
          {state.moreLanes > 0 ? (
            <p className="px-3 font-chrome text-xs text-muted-foreground sm:px-4">
              <T>
                <Var>{state.moreLanes}</Var> more
              </T>
            </p>
          ) : null}
        </div>
      )}
    </SettingsSection>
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
  const resources = useEnvironmentQuery(
    visible ? dockerEnvironment.resources({ environmentId, input: { scope } }) : null,
    m,
  );
  const [refreshed, setRefreshed] = useState<DockerSummary | null>(null);
  const summary = refreshed ?? summaryQuery.data;
  return (
    <>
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
      <DockerResources
        environmentId={environmentId}
        scope={scope}
        state={resources.data}
        error={resources.error}
      />
      <DockerAccessHeld environmentId={environmentId} />
      <DockerCleanupSettings />
      <DockerAccessSettings
        environmentId={environmentId}
        projectId={scope.kind === "project" ? scope.projectId : null}
      />
    </>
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
