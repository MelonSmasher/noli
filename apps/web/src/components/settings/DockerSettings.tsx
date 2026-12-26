import { useAtomValue } from "@effect/atom-react";
import {
  AuthSettingsWriteScope,
  type DockerResourceScope,
  type DockerSummary,
  type EnvironmentId,
} from "@noli/contracts";
import { useNavigate } from "@tanstack/react-router";
import { T, useGT, useMessages } from "gt-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { cn } from "../../lib/utils";
import { dockerEnvironment } from "../../state/docker";
import { useServerConfigs } from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import { dockerEngineName } from "../docker/DockerSchematic";
import { useDocumentVisible } from "../docker/dockerSurfaceContext";
import { DockerAccessSettings } from "./DockerAccessSettings";
import { DockerCleanupSettings } from "./DockerCleanupSettings";
import { DOCKER_SETTINGS_TABS, type DockerSettingsTab } from "./dockerSettingsTabs";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import type { ResolvedSettingsScope } from "./settingsScope";

/** Spaced re-reads of the summary after the engine setting changes, about ten seconds in all. */
const ENGINE_REREAD_DELAYS_MS = [1000, 2000, 3000, 4000];

/**
 * Agent access is one machine's policy: a named machine, or the only one the scope covers. At
 * project scope it is that project's part of it.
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

function EngineSelect({
  environmentId,
  summary,
  onChanged,
}: {
  readonly environmentId: EnvironmentId;
  readonly summary: DockerSummary;
  /** Saved; the engine should move to this socket, or to none. */
  readonly onChanged: (socketPath: string | null) => void;
}) {
  const gt = useGT();
  const setting = useAtomValue(
    serverEnvironment.settingsValueAtom(environmentId),
    (settings) => settings?.dockerEngine ?? "",
  );
  const canWrite = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const save = useAtomCommand(serverEnvironment.updateSettings);
  const sockets = summary.candidates.map((candidate) => candidate.socketPath);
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
        if (result._tag !== "Success") return;
        // Find automatically picks the first candidate, as the server does.
        onChanged(value === "" ? (summary.candidates[0]?.socketPath ?? null) : value);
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

/** One machine's engine: what answers, at which socket, and the socket choice. */
function EngineLine({
  environmentId,
  label,
}: {
  readonly environmentId: EnvironmentId;
  readonly label: string;
}) {
  const gt = useGT();
  const m = useMessages();
  const environment = useServerConfigs().get(environmentId)?.environment;
  const serves = environment?.capabilities.docker === true;
  const visible = useDocumentVisible();
  // Dropped while the page is hidden, so it is read again when the page shows.
  const summary = useEnvironmentQuery(
    visible && serves ? dockerEnvironment.summary({ environmentId, input: {} }) : null,
    m,
  );
  const engine = summary.data?.engine ?? null;
  // A new engine setting applies after the save answers: read again until the engine is the one
  // chosen, a few times over about ten seconds, and only while the page shows.
  const [awaited, setAwaited] = useState<{ readonly socketPath: string | null } | null>(null);
  const reads = useRef(0);
  const arrived =
    awaited !== null &&
    (awaited.socketPath === null
      ? engine?.status === "none"
      : engine !== null &&
        engine.status !== "none" &&
        engine.endpoint.socketPath === awaited.socketPath);
  const readAgain = useEffectEvent(() => summary.refresh());
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- timers re-read a server query until the engine setting has applied
  useEffect(() => {
    if (awaited === null || arrived || !visible) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const next = () => {
      const delay = ENGINE_REREAD_DELAYS_MS[reads.current];
      if (delay === undefined) return setAwaited(null);
      timer = setTimeout(() => {
        reads.current += 1;
        readAgain();
        next();
      }, delay);
    };
    next();
    return () => clearTimeout(timer);
  }, [awaited, arrived, visible]);
  const connected = engine?.status === "connected";
  const state = !serves
    ? environment?.platform.os === "windows"
      ? gt`Noli does not support Docker on Windows yet.`
      : gt`This machine's Noli does not serve Docker. Update it to choose an engine.`
    : summary.error !== null
      ? summary.error
      : engine === null
        ? gt`Connecting…`
        : engine.status === "connected"
          ? gt`${{ engine: `${dockerEngineName(engine) ?? ""} ${engine.engine.serverVersion}` }}, connected`
          : engine.status === "unavailable"
            ? gt`Not answering`
            : gt`No Docker engine found. Noli looks at DOCKER_HOST, the current Docker context, and the sockets Docker, rootless Docker, Docker Desktop, Colima and OrbStack create.`;
  return (
    <SettingsRow
      title={
        <span className="flex min-w-0 items-center gap-2">
          <span
            aria-hidden
            className={cn(
              "size-1.5 shrink-0 rounded-full",
              connected ? "bg-(--instrument-lit)" : "bg-(--instrument-unlit)",
            )}
          />
          <span className="min-w-0 truncate">{label}</span>
        </span>
      }
      description={
        <span className="flex min-w-0 flex-wrap items-baseline gap-x-3 gap-y-0.5">
          <span
            className={cn(
              engine?.status === "unavailable" && "text-warning-foreground",
              summary.error !== null && "text-destructive-foreground",
            )}
          >
            {state}
          </span>
          {engine !== null && engine.status !== "none" ? (
            <span className="min-w-0 truncate font-chrome">{engine.endpoint.socketPath}</span>
          ) : null}
        </span>
      }
      control={
        summary.data === null ? null : (
          <EngineSelect
            environmentId={environmentId}
            summary={summary.data}
            onChanged={(socketPath) => {
              reads.current = 0;
              setAwaited({ socketPath });
              summary.refresh();
            }}
          />
        )
      }
    />
  );
}

function EngineSection() {
  const gt = useGT();
  const { connectedEnvironments } = useSettingsScope();
  if (connectedEnvironments.length === 0) return null;
  return (
    <SettingsSection
      id="docker-engine"
      title={gt`Engine`}
      description={gt`One per machine, for every project on it. What runs on it shows in a thread's Docker tab.`}
    >
      {connectedEnvironments.map((environment) => (
        <EngineLine
          key={environment.environmentId}
          environmentId={environment.environmentId}
          label={environment.label}
        />
      ))}
    </SettingsSection>
  );
}

function DockerSettingsTabs({ tab }: { readonly tab: DockerSettingsTab }) {
  const gt = useGT();
  const navigate = useNavigate();
  const labels: Record<DockerSettingsTab, string> = {
    cleanup: gt`Thread cleanup`,
    access: gt`Agent access`,
  };
  return (
    <nav aria-label={gt`Docker settings`} className="px-3 sm:px-4">
      <ToggleGroup
        variant="segmented"
        value={[tab]}
        onValueChange={(next) => {
          const chosen = DOCKER_SETTINGS_TABS.find((candidate) => candidate === next[0]);
          if (chosen === undefined || chosen === tab) return;
          void navigate({
            to: "/settings/docker",
            search: (previous) => ({ ...previous, tab: chosen }),
            hash: "",
            replace: true,
            resetScroll: false,
          });
        }}
      >
        {DOCKER_SETTINGS_TABS.map((value) => (
          <Toggle key={value} value={value}>
            {labels[value]}
          </Toggle>
        ))}
      </ToggleGroup>
    </nav>
  );
}

function AgentAccessTab() {
  const gt = useGT();
  const { scope } = useSettingsScope();
  const target = dockerTarget(scope);
  const configs = useServerConfigs();
  const environment = target === null ? undefined : configs.get(target.environmentId)?.environment;
  if (target === null) {
    return (
      <p className="px-3 text-sm text-muted-foreground sm:px-4">
        <T>Choose one machine to see what its agents may do with Docker.</T>
      </p>
    );
  }
  if (environment?.capabilities.docker !== true) {
    return (
      <p className="px-3 text-sm text-muted-foreground sm:px-4">
        {environment?.platform.os === "windows" ? (
          gt`Noli does not support Docker on Windows yet.`
        ) : (
          <T>This machine's Noli does not serve Docker. Update it to set agent access.</T>
        )}
      </p>
    );
  }
  return (
    <DockerAccessSettings
      key={`${target.environmentId}:${JSON.stringify(target.scope)}`}
      environmentId={target.environmentId}
      projectId={target.scope.kind === "project" ? target.scope.projectId : null}
    />
  );
}

/**
 * Settings › Agents › Docker: configuration only. Each machine's engine, then what a thread's
 * deletion does to its resources, and what agents may ask for. What runs is in a thread's
 * Docker tab.
 */
export function DockerSettingsPanel({ tab }: { readonly tab: DockerSettingsTab }) {
  const { scope } = useSettingsScope();
  return (
    <SettingsPageContainer>
      {scope.kind === "unavailable" ? null : <EngineSection />}
      <DockerSettingsTabs tab={tab} />
      {tab === "cleanup" ? (
        scope.kind === "unavailable" ? null : (
          <DockerCleanupSettings />
        )
      ) : (
        <AgentAccessTab />
      )}
    </SettingsPageContainer>
  );
}
