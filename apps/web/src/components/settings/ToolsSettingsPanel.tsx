import {
  AuthAccessReadScope,
  AuthSettingsWriteScope,
  codexMcpToolApprovalKey,
  fleetSettingProvenance,
  isMachineLocalMcpServer,
  isManagedSettingPath,
  isPrivateNetworkMcpServer,
  mcpServerMissingSecrets,
  type EnvironmentId,
  type McpGatewayServer,
  type McpServerConfig,
  type ProjectId,
  type ServerSettings,
} from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import { NOLI_TOOLS_TITLE, alwaysAllowedCount } from "@noli/client-runtime/state/shared-settings";
import { FoldedSettingsSection } from "./FoldedSettingsSection";
import { scopeThreadRef } from "@noli/client-runtime/environment";
import { writeAgentMcpServerOff } from "@noli/client-runtime/state/server";
import { isAgentMcpServerOff, isNoliMcpServer } from "@noli/shared/agentTools";
import { Link, useNavigate } from "@tanstack/react-router";
import { T, useGT, useMessages } from "gt-react";
import { BuildingIcon, PencilIcon, PlusIcon, Trash2Icon } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";

import { resolveThreadOpenRoute } from "../../lib/sideChatPane";
import { readThreadShell } from "../../state/entities";
import { buildThreadRouteParams } from "../../threadRoutes";
import { cn } from "../../lib/utils";
import { useManagedPolicy } from "../../state/managedPolicy";
import { formatEnvironmentQueryError, useEnvironmentQuery } from "../../state/query";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { mcpFailuresByEnvironmentAtom } from "../../state/presentation";
import { McpSessionSignIn } from "../chat/McpSignInAction";
import { useMcpSignInDialog } from "../chat/McpSignInDialog";
import { ManagedControl } from "../ManagedPolicy";
import { McpServerIcon } from "../McpServerIcon";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Button, InlineButton } from "../ui/button";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { Spinner } from "../ui/spinner";
import { toastManager } from "../ui/toast";
import { AgentInstructionsSettings } from "./AgentInstructionsSettings";
import { FleetScopeMarker, useFleetView } from "./FleetScopeMarker";
import { useMcpServerDialog } from "./McpServerDialog";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import {
  classifyMcpServerGroup,
  configOf,
  gatewayOffImpact,
  groupMcpServers,
  mcpServerNote,
  projectMcpServerConfigs,
  type McpServerGroup,
  type McpServerNote,
  type McpServerNoteTone,
} from "./toolsSettings.logic";

const TOOLS_GRID_ACTIONS =
  "@min-[42rem]/tools-table:grid @min-[42rem]/tools-table:grid-cols-[fit-content(22rem)_minmax(0,1fr)_max-content_max-content]";
const TOOLS_GRID_READONLY =
  "@min-[42rem]/tools-table:grid @min-[42rem]/tools-table:grid-cols-[fit-content(22rem)_minmax(0,1fr)_max-content]";
const SUBGRID_ROW =
  "@min-[42rem]/tools-table:col-span-full @min-[42rem]/tools-table:grid-cols-subgrid @min-[42rem]/tools-table:gap-x-4";

/**
 * Settings → Tools: the environment's own MCP servers, which every agent there gets, the sign-ins
 * Noli holds for them, and the servers agents load from their own configs, ready to add. With a
 * project selected, the servers that project adds come first.
 */
export function ToolsSettingsPanel() {
  const gt = useGT();
  const { environment } = useSettingsScope();
  if (environment === null) {
    return (
      <SettingsPageContainer>
        <SettingsSection id="mcp-servers" title={gt`MCP servers`}>
          {null}
        </SettingsSection>
      </SettingsPageContainer>
    );
  }
  return (
    <ToolsSections key={environment.environmentId} environmentId={environment.environmentId} />
  );
}

function ToolsSections({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const m = useMessages();
  const { scope, groups } = useSettingsScope();
  const navigate = useNavigate();
  const settings = useAtomValue(serverEnvironment.settingsValueAtom(environmentId));
  // Changing servers and reading other agents' configs both need the providers permission.
  const canManage = useAtomValue(
    serverEnvironment.mcpGatewaySignInStart.permissionAtom(environmentId),
  );
  const projectScoped = scope.kind === "project" || scope.kind === "checkout";
  const failures =
    useAtomValue(mcpFailuresByEnvironmentAtom)
      .find((entry) => entry.environmentId === environmentId)
      ?.failures.filter(
        ({ projectId }) =>
          !projectScoped ||
          projectId === null ||
          scope.members.some(
            (member) => member.environmentId === environmentId && member.id === projectId,
          ),
      ) ?? [];
  const rememberedApprovals =
    settings?.codexMcpToolApprovals.filter(
      ({ projectId }) =>
        !projectScoped ||
        scope.members.some(
          (member) => member.environmentId === environmentId && member.id === projectId,
        ),
    ) ?? [];
  const checkouts = new Map<ProjectId, { label: string; workspaceRoot: string }>();
  if (failures.length || rememberedApprovals.length) {
    for (const group of groups) {
      const local = group.memberProjects.filter((member) => member.environmentId === environmentId);
      for (const { id, workspaceRoot } of local) {
        checkouts.set(id, {
          label: local.length > 1 ? workspaceRoot : group.displayName,
          workspaceRoot,
        });
      }
    }
  }
  const configs = settings?.mcpServers ?? {};
  const names = new Set(Object.keys(configs));
  const canReadFleet = useEnvironmentScope(environmentId, AuthAccessReadScope);
  const fleetView = useFleetView(canReadFleet ? environmentId : null);
  const inFleet = fleetView !== null && fleetView.status.group !== null;
  const provenance =
    fleetView === null
      ? null
      : fleetSettingProvenance(fleetView, "mcpServers", { managed: false, changed: false });
  // A machine with its own list, or one the fleet's list skips, edits only its own.
  const sharesList = inFleet && provenance !== "override" && provenance !== "not-applied";
  // A server just added at an address signs in as soon as its row shows it offers one.
  const [signInNext, setSignInNext] = useState<string | null>(null);
  const servers = useMcpServerDialog({
    environmentId,
    names,
    inFleet,
    mayShare: fleetView === null || inFleet,
    onAdded: (name, config) => {
      if (config.transport.type === "http") setSignInNext(name);
    },
  });
  const canWriteSettings = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings);
  // The selected project on this environment: one entry, or one per checkout it has here.
  const projects = projectScoped
    ? scope.members.filter((member) => member.environmentId === environmentId)
    : [];
  const canChange = canManage && canWriteSettings && settings !== null;
  // The environment's servers are environment-wide, like the other settings a project can't change.
  const canEdit = canChange && !projectScoped;
  const writeDisabledReason =
    canManage && !canWriteSettings
      ? gt`This connection lacks permission to change settings on the selected environment.`
      : undefined;
  const editDisabledReason =
    writeDisabledReason ??
    (canManage && projectScoped
      ? gt`These servers apply to the whole environment. Select All projects to change them.`
      : undefined);
  const policy = useManagedPolicy(environmentId);
  // A locked server keeps its sign-in too: removing it would sign out, then fail to save.
  const managed = policy && gt`Managed by ${{ organization: policy.organization }}.`;
  const lockedReason = (name: string) =>
    isManagedSettingPath(policy, `mcpServers.${name}`) ? managed : undefined;
  const addLockedReason = policy?.lockedSettings.includes("mcpServers") ? managed : undefined;
  const isPrimary = usePrimaryEnvironmentId() === environmentId;

  return (
    <SettingsPageContainer>
      <SettingsSection id="agent-instructions" title={gt`Instructions`}>
        <AgentInstructionsSettings />
      </SettingsSection>
      {canManage && settings && failures.length > 0 ? (
        <SettingsSection id="mcp-failures" title={gt`Needs attention`}>
          {failures.map(
            ({ name, instanceId, provider, signIn, canDisable, definedBy, projectId }) => {
              const checkout = projectId ? checkouts.get(projectId) : undefined;
              const projectTransport = projectId
                ? settings.projectSettingsOverrides[projectId]?.mcpServers?.[name]?.transport
                : undefined;
              const config = definedBy === "settings" ? configOf(configs, name) : undefined;
              const source = config
                ? {
                    transport: config.transport,
                    shared: sharesList && !isMachineLocalMcpServer(config),
                  }
                : definedBy === "project" && projectId && projectTransport
                  ? {
                      projectId,
                      projectLabel: checkout?.workspaceRoot ?? projectId,
                      transport: projectTransport,
                    }
                  : definedBy === "agent" && canDisable && !isNoliMcpServer(settings, name)
                    ? ("agent" as const)
                    : null;
              const path =
                definedBy === "agent"
                  ? "disabledAgentMcpServers"
                  : definedBy === "project"
                    ? `projectSettingsOverrides.${projectId}.mcpServers.${name}`
                    : `mcpServers.${name}`;
              const locked = isManagedSettingPath(policy, path) ? managed : undefined;
              return (
                <SettingsRow
                  key={JSON.stringify([instanceId, name, definedBy, projectId])}
                  title={
                    <span className="flex min-w-0 flex-wrap items-center gap-x-2">
                      <span className="flex min-w-0 items-center gap-2">
                        <span aria-hidden className="size-2 shrink-0 rounded-full bg-warning" />
                        <span className="min-w-0 break-all">{name}</span>
                      </span>
                      {projectId ? (
                        <span className="min-w-0 break-all text-xs text-muted-foreground">
                          {checkout?.label ?? projectId}
                        </span>
                      ) : null}
                    </span>
                  }
                  description={
                    signIn ? (
                      <span className="flex flex-wrap gap-x-2">
                        {gt`${{ provider }} needs a sign-in`}
                        <InlineButton
                          onClick={() => {
                            const ref = scopeThreadRef(environmentId, signIn.threadId);
                            void navigate({
                              to: "/$environmentId/$threadId",
                              params: buildThreadRouteParams(
                                resolveThreadOpenRoute(ref, readThreadShell(ref), false),
                              ),
                            });
                          }}
                        >{gt`Open thread`}</InlineButton>
                      </span>
                    ) : (
                      gt`Failed to start in ${{ provider }}`
                    )
                  }
                  control={
                    <div className="flex items-center gap-3">
                      <McpSessionSignIn
                        environmentId={environmentId}
                        server={name}
                        target={signIn}
                      />
                      {source ? (
                        <EditControl
                          lockedReason={locked}
                          disabledReason={
                            definedBy === "project" && canWriteSettings
                              ? undefined
                              : editDisabledReason
                          }
                        >
                          <RemoveMcpServer
                            environmentId={environmentId}
                            name={name}
                            source={source}
                            disabled={
                              locked !== undefined ||
                              (definedBy === "project" ? !canWriteSettings : !canEdit)
                            }
                          />
                        </EditControl>
                      ) : null}
                    </div>
                  }
                />
              );
            },
          )}
        </SettingsSection>
      ) : null}
      {projects.map((project) => {
        const own = projectMcpServerConfigs(settings, project.id);
        if (settings === null || Object.keys(own).length === 0) return null;
        return (
          <McpServerRows
            key={project.id}
            environmentId={environmentId}
            project={project}
            configs={own}
            canManage={canManage}
            canEdit={canChange}
            editDisabledReason={writeDisabledReason}
            lockedReason={lockedReason}
            sectionId={`project-mcp-servers-${project.id}`}
            title={gt`This project's servers`}
            description={
              <>
                <T>Only agents working in this project get these.</T>
                {projects.length > 1 ? (
                  <span className="block truncate font-mono text-xs">{project.workspaceRoot}</span>
                ) : null}
              </>
            }
          />
        );
      })}
      <McpServerRows
        environmentId={environmentId}
        configs={configs}
        canManage={canManage}
        inFleet={inFleet}
        sharesList={sharesList}
        canEdit={canEdit}
        editDisabledReason={editDisabledReason}
        lockedReason={lockedReason}
        onEdit={servers.edit}
        signInNext={signInNext}
        onSignInNextHandled={() => setSignInNext(null)}
        sectionId="mcp-servers"
        title={gt`MCP servers`}
        headerAction={
          <span className="flex items-center gap-2">
            {isPrimary && !projectScoped ? <FleetScopeMarker settingKeys={["mcpServers"]} /> : null}
            {canManage ? (
              <EditControl lockedReason={addLockedReason} disabledReason={editDisabledReason}>
                <Button size="sm" variant="outline" disabled={!canEdit} onClick={servers.add}>
                  <PlusIcon aria-hidden />
                  <T>Add server</T>
                </Button>
              </EditControl>
            ) : null}
          </span>
        }
      />
      {canManage && settings !== null ? (
        <TurnedOffAgentServers
          environmentId={environmentId}
          settings={settings}
          canSwitch={canEdit}
          editDisabledReason={editDisabledReason}
        />
      ) : null}
      {rememberedApprovals.length > 0 ? (
        <FoldedSettingsSection
          id="remembered-tool-approvals"
          title={m(NOLI_TOOLS_TITLE)}
          summary={m(alwaysAllowedCount(rememberedApprovals.length))}
        >
          {rememberedApprovals.map((approval) => {
            const checkout = checkouts.get(approval.projectId)?.label ?? approval.projectId;
            const provider =
              settings?.providerInstances[approval.instanceId]?.displayName ??
              (approval.instanceId === "codex" ? "Codex" : approval.instanceId);
            const detail = [checkout, provider].join(" · ");
            return (
              <SettingsRow
                key={codexMcpToolApprovalKey(approval)}
                title={approval.tool}
                description={detail}
                control={
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={!canWriteSettings}
                    aria-label={`${gt`Revoke approval for ${{ tool: approval.tool }}`} · ${detail}`}
                    onClick={() =>
                      void updateSettings({
                        environmentId,
                        input: { patch: { revokeCodexMcpToolApprovals: [approval] } },
                      })
                    }
                  >
                    <T>Revoke</T>
                  </Button>
                }
              />
            );
          })}
          <div className="flex justify-end px-3 py-2 sm:px-4">
            <Button
              variant="ghost"
              size="sm"
              disabled={!canWriteSettings}
              onClick={() =>
                void updateSettings({
                  environmentId,
                  input: { patch: { revokeCodexMcpToolApprovals: rememberedApprovals } },
                })
              }
            >
              <T>Reset all</T>
            </Button>
          </div>
        </FoldedSettingsSection>
      ) : null}
      {servers.dialog}
    </SettingsPageContainer>
  );
}

function McpServerRows({
  environmentId,
  project,
  configs,
  canManage,
  inFleet = false,
  sharesList = false,
  canEdit,
  editDisabledReason,
  lockedReason,
  onEdit,
  signInNext = null,
  onSignInNextHandled,
  sectionId,
  title,
  description,
  headerAction,
}: {
  readonly environmentId: EnvironmentId;
  /** Set for one project's own servers; the environment's otherwise. */
  readonly project?: { id: ProjectId; workspaceRoot: string };
  readonly configs: Readonly<Record<string, McpServerConfig>>;
  readonly canManage: boolean;
  /** This machine replicates its settings, so a server kept off the journal says so. */
  readonly inFleet?: boolean;
  /** Its changes to the list reach other machines. */
  readonly sharesList?: boolean;
  readonly canEdit: boolean;
  readonly editDisabledReason: string | undefined;
  /** Why an administrator's policy keeps this server as it is, if it does. */
  readonly lockedReason: (name: string) => string | undefined;
  /** Absent where servers can't be edited, as for a project's own. */
  readonly onEdit?: (name: string, config: McpServerConfig) => void;
  readonly signInNext?: string | null;
  readonly onSignInNextHandled?: () => void;
  readonly sectionId: string;
  readonly title: string;
  readonly description?: ReactNode;
  readonly headerAction?: ReactNode;
}) {
  const projectId = project?.id;
  const query = useEnvironmentQuery(
    serverEnvironment.mcpGatewayServers({
      environmentId,
      input: projectId === undefined ? {} : { projectId },
    }),
    useMessages(),
  );
  if (projectId !== undefined && query.data !== null) {
    // An older server ignores the project and lists the environment's servers, shown below anyway.
    if (query.data.projectId !== projectId || query.data.servers.length === 0) return null;
  }
  const section = (rows: ReactNode) => (
    <SettingsSection
      id={sectionId}
      title={title}
      description={description}
      headerAction={headerAction}
    >
      {rows}
    </SettingsSection>
  );
  const notice =
    editDisabledReason === undefined ? null : (
      <p className="px-4 py-2 text-xs text-muted-foreground first:rounded-t-xl">
        {editDisabledReason}
      </p>
    );
  if (query.data === null) {
    return section(
      <>
        {notice}
        {query.error === null ? (
          <SettingsRow
            title={
              <span className="inline-flex items-center gap-2">
                <Spinner size="sm" tone="muted" />
                <T>Checking your MCP servers…</T>
              </span>
            }
            role="status"
            aria-live="polite"
            aria-busy="true"
          />
        ) : (
          <SettingsRow
            title={<T>Couldn't check your MCP servers</T>}
            description={<span role="alert">{query.error}</span>}
            control={
              <Button variant="outline" size="sm" onClick={() => query.refresh()}>
                <T>Try again</T>
              </Button>
            }
          />
        )}
      </>,
    );
  }
  if (query.data.servers.length === 0) {
    return section(
      <>
        {notice}
        <SettingsRow
          title={<T>No MCP servers</T>}
          description={
            canManage ? <T>Add one here.</T> : <T>No MCP servers configured on this environment.</T>
          }
        />
      </>,
    );
  }

  const offImpact = gatewayOffImpact(query.data.enabled, query.data.servers);
  const { groups, showGroupHeaders } = groupMcpServers(query.data.servers);
  const gridCols = canManage ? TOOLS_GRID_ACTIONS : TOOLS_GRID_READONLY;
  const hasTopBanner = offImpact !== null || editDisabledReason !== undefined;

  return section(
    <>
      {offImpact !== null ? (
        <McpGatewayOffRow environmentId={environmentId} impact={offImpact} />
      ) : null}
      {notice}
      <div className="@container/tools-table">
        <div className={gridCols}>
          <div
            aria-hidden
            className={cn(
              "hidden border-b border-border/50 px-4 py-2 text-xs font-normal text-muted-foreground/75 @min-[42rem]/tools-table:grid @min-[42rem]/tools-table:items-center",
              !hasTopBanner && "rounded-t-xl",
              SUBGRID_ROW,
            )}
          >
            <span>
              <T context="table column heading for MCP server name">Server</T>
            </span>
            <span>
              <T context="table column heading for MCP server URL or command">Address or command</T>
            </span>
            <span />
            {canManage ? <span /> : null}
          </div>
          {groups.flatMap(({ group, servers }, groupIndex) => [
            ...(showGroupHeaders
              ? [
                  <h3
                    key={`group:${group}`}
                    className={cn(
                      "px-4 pt-2.5 pb-1 text-xs font-medium text-muted-foreground @min-[42rem]/tools-table:col-span-full",
                      groupIndex > 0 && "border-t border-border/50",
                    )}
                  >
                    <ServerGroupLabel group={group} />
                  </h3>,
                ]
              : []),
            ...servers.map((server, rowIndex) => (
              <McpGatewayServerRow
                key={`server:${server.name}`}
                environmentId={environmentId}
                project={project}
                server={server}
                config={configOf(configs, server.name)}
                canManage={canManage}
                inFleet={inFleet}
                sharesList={sharesList}
                canEdit={canEdit}
                isRefreshing={query.isPending}
                divided={rowIndex > 0 || (!showGroupHeaders && groupIndex > 0)}
                topRoundedOnNarrow={
                  !hasTopBanner && !showGroupHeaders && groupIndex === 0 && rowIndex === 0
                }
                lockedReason={lockedReason(server.name)}
                editDisabledReason={editDisabledReason}
                onEdit={onEdit}
                signInNext={signInNext === server.name}
                onSignInNextHandled={onSignInNextHandled}
                onRecheck={() => query.refresh()}
              />
            )),
          ])}
        </div>
      </div>
    </>,
  );
}

function McpGatewayOffRow({
  environmentId,
  impact,
}: {
  readonly environmentId: EnvironmentId;
  readonly impact: "sign-in-and-use" | "sign-in" | "use";
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-2.5 first:rounded-t-xl">
      <p className="min-w-0 text-xs text-muted-foreground">
        {impact === "sign-in" ? (
          <T>The MCP gateway is off, so you can't sign in here.</T>
        ) : impact === "use" ? (
          <T>The MCP gateway is off, so agents don't use these sign-ins.</T>
        ) : (
          <T>The MCP gateway is off. Turn it on in Labs to use sign-ins here.</T>
        )}
      </p>
      <Button
        variant="outline"
        size="sm"
        render={
          <Link to="/settings/labs" search={{ machine: environmentId }} hash="mcp-gateway-beta" />
        }
      >
        <T>Open Labs</T>
      </Button>
    </div>
  );
}

function ServerGroupLabel({ group }: { readonly group: McpServerGroup }) {
  switch (group) {
    case "signed-in":
      return <T context="MCP server group heading">Signed in</T>;
    case "needs-sign-in":
      return <T context="MCP server group heading">Needs sign-in</T>;
    case "other":
      return <T context="MCP server group heading">Other servers</T>;
  }
}

function RemoveMcpServer({
  environmentId,
  name,
  source,
  disabled,
  compact,
}: {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly source:
    | "agent"
    | {
        readonly transport: McpServerConfig["transport"];
        readonly projectId?: ProjectId;
        readonly projectLabel?: string;
        /** Removing it here removes it from the machines that share the list. */
        readonly shared?: boolean;
      };
  readonly disabled: boolean;
  readonly compact?: boolean;
}) {
  const gt = useGT();
  const m = useMessages();
  const signOut = useAtomCommand(serverEnvironment.mcpGatewaySignOut, { reportFailure: false });
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const [removing, setRemoving] = useState<"confirm" | "busy" | null>(null);
  const removeServer = async () => {
    if (source === "agent") {
      return save({
        environmentId,
        input: { patch: { setAgentMcpServerOff: { name, off: true } } },
      });
    }
    if (source.transport.type === "http") {
      const result = await signOut({
        environmentId,
        input: { server: name, removingFrom: source.projectId ?? null },
      });
      if (result._tag === "Failure") return result;
    }
    const patch = source.projectId
      ? { removeProjectMcpServer: { projectId: source.projectId, name } }
      : { mcpServers: { [name]: null } };
    return save({ environmentId, input: { patch } });
  };
  const remove = async () => {
    setRemoving("busy");
    const result = await removeServer();
    setRemoving(null);
    toastManager.add(
      result._tag === "Failure"
        ? {
            type: "error",
            title: gt`Couldn't remove ${{ server: name }}`,
            description: formatEnvironmentQueryError(result.cause, m),
          }
        : { type: "success", title: gt`Removed ${{ server: name }}` },
    );
  };

  return (
    <>
      <Button
        variant={compact ? "ghost" : "outline"}
        size={compact ? "icon-sm" : "sm"}
        disabled={disabled}
        aria-label={gt`Remove ${{ server: name }} from Noli`}
        onClick={() => setRemoving("confirm")}
      >
        <Trash2Icon aria-hidden />
        {compact ? null : <T>Remove</T>}
      </Button>
      <AlertDialog
        open={removing !== null}
        onOpenChange={(open) => {
          if (!open && removing !== "busy") setRemoving(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>{gt`Remove ${{ server: name }}?`}</AlertDialogTitle>
            <AlertDialogDescription>
              {source !== "agent" && source.projectLabel ? (
                <span className="block break-all">{source.projectLabel}</span>
              ) : null}
              {source === "agent" ? (
                <T>
                  Agents in Noli will stop loading this server. The original config stays in place.
                  You can turn it back on under Turned off servers.
                </T>
              ) : source.transport.type === "http" ? (
                <T>Noli signs out unless another configuration uses this sign-in.</T>
              ) : (
                <T>Agents stop getting it from Noli.</T>
              )}
              {source !== "agent" && source.shared ? (
                <>
                  {" "}
                  <T>Your other machines that share this list lose it too.</T>
                </>
              ) : null}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose
              disabled={removing === "busy"}
              render={<Button variant="outline" disabled={removing === "busy"} />}
            >
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              variant="destructive"
              disabled={removing === "busy"}
              onClick={() => void remove()}
            >
              {removing === "busy" && <Spinner size="sm" />}
              <T>Remove</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}

function McpGatewayServerRow({
  environmentId,
  project,
  server,
  config,
  canManage,
  inFleet,
  sharesList,
  canEdit,
  isRefreshing,
  divided,
  topRoundedOnNarrow,
  lockedReason,
  editDisabledReason,
  onEdit,
  signInNext,
  onSignInNextHandled,
  onRecheck,
}: {
  readonly environmentId: EnvironmentId;
  /** The project whose own server this is; one of the environment's otherwise. */
  readonly project: { id: ProjectId; workspaceRoot: string } | undefined;
  readonly server: McpGatewayServer;
  readonly config: McpServerConfig | undefined;
  readonly canManage: boolean;
  readonly inFleet: boolean;
  readonly sharesList: boolean;
  readonly canEdit: boolean;
  readonly isRefreshing: boolean;
  readonly divided: boolean;
  readonly topRoundedOnNarrow: boolean;
  /** Its settings are locked: no Edit or Remove, since Remove signs out before saving. */
  readonly lockedReason: string | undefined;
  readonly editDisabledReason: string | undefined;
  readonly onEdit: ((name: string, config: McpServerConfig) => void) | undefined;
  /** It was just added: start its sign-in if it offers one. */
  readonly signInNext: boolean;
  readonly onSignInNextHandled: (() => void) | undefined;
  readonly onRecheck: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const start = useAtomCommand(serverEnvironment.mcpGatewaySignInStart, { reportFailure: false });
  const complete = useAtomCommand(serverEnvironment.mcpGatewaySignInComplete, {
    reportFailure: false,
  });
  const signOut = useAtomCommand(serverEnvironment.mcpGatewaySignOut, { reportFailure: false });
  const save = useAtomCommand(serverEnvironment.updateSettings);
  const [signingOut, setSigningOut] = useState(false);
  const projectId = project?.id;
  const input = { server: server.name, ...(projectId === undefined ? {} : { projectId }) };
  const { begin, dialog } = useMcpSignInDialog({
    server: server.name,
    start: async () => {
      const result = await start({ environmentId, input });
      return result._tag === "Failure"
        ? { ok: false, message: formatEnvironmentQueryError(result.cause, m) }
        : { ok: true, value: result.value.authorizationUrl };
    },
    complete: async (callbackUrl) => {
      const result = await complete({ environmentId, input: { ...input, callbackUrl } });
      return result._tag === "Failure"
        ? { ok: false, message: formatEnvironmentQueryError(result.cause, m) }
        : { ok: true, value: result.value };
    },
  });
  const leave = async () => {
    setSigningOut(true);
    const result = await signOut({ environmentId, input });
    setSigningOut(false);
    toastManager.add(
      result._tag === "Failure"
        ? {
            type: "error",
            title: gt`Couldn't sign out of ${{ server: server.name }}`,
            description: formatEnvironmentQueryError(result.cause, m),
          }
        : { type: "success", title: gt`Signed out of ${{ server: server.name }}` },
    );
  };
  const group = classifyMcpServerGroup(server);
  const offersSignIn = server.signIn === "signed-out" && server.unavailable === undefined;
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- the sign-in a save asked for starts once the environment reports the new server's status
  useEffect(() => {
    if (!signInNext) return;
    onSignInNextHandled?.();
    if (offersSignIn && canManage) void begin();
  }, [signInNext, offersSignIn, canManage, begin, onSignInNextHandled]);

  const note = mcpServerNote(server, config);
  const missingSecrets = config === undefined ? [] : mcpServerMissingSecrets(config);
  const noteBadge =
    note === null ? null : <McpServerNoteBadge note={note} project={projectId !== undefined} />;
  const turnedOff = server.unavailable === "turned-off";

  const signInControl =
    server.signIn === "signed-in" ? (
      <Button
        variant="outline"
        size="sm"
        disabled={signingOut}
        aria-busy={signingOut}
        aria-label={gt`Sign out of ${{ server: server.name }}`}
        onClick={() => void leave()}
      >
        {signingOut ? <T>Signing out…</T> : <T>Sign out</T>}
      </Button>
    ) : group === "needs-sign-in" ? (
      <Button
        variant={offersSignIn ? "default" : "outline"}
        size="sm"
        disabled={!offersSignIn}
        aria-label={gt`Sign in to ${{ server: server.name }}`}
        onClick={() => void begin()}
      >
        <T>Sign in</T>
      </Button>
    ) : note?.kind === "unreachable" ? (
      <Button
        variant="outline"
        size="sm"
        disabled={isRefreshing}
        aria-busy={isRefreshing}
        aria-label={gt`Check ${{ server: server.name }} again`}
        onClick={onRecheck}
      >
        {isRefreshing ? <T>Checking…</T> : <T>Check again</T>}
      </Button>
    ) : null;

  const actions = !canManage ? null : (
    <div className="flex items-center justify-end gap-1.5">
      {signInControl}
      {config === undefined ? (
        <span aria-hidden className="inline-block size-8 shrink-0 sm:size-7" />
      ) : (
        <EditControl lockedReason={lockedReason} disabledReason={editDisabledReason}>
          {onEdit && config.enabled === false && (
            <Button
              size="sm"
              variant="outline"
              disabled={!canEdit}
              aria-label={gt`Turn ${{ server: server.name }} back on for agents in Noli`}
              onClick={() =>
                void save({
                  environmentId,
                  input: { patch: { mcpServers: { [server.name]: { ...config, enabled: true } } } },
                })
              }
            >
              <T context="lets agents load an MCP server again">Turn on</T>
            </Button>
          )}
          {onEdit && (
            <Button
              size="icon-sm"
              variant="ghost"
              disabled={!canEdit}
              aria-label={gt`Edit ${{ server: server.name }}`}
              onClick={() => onEdit(server.name, config)}
            >
              <PencilIcon aria-hidden />
            </Button>
          )}
          <RemoveMcpServer
            environmentId={environmentId}
            name={server.name}
            source={{
              transport: config.transport,
              shared: sharesList && !isMachineLocalMcpServer(config),
              ...(project === undefined
                ? {}
                : { projectId: project.id, projectLabel: project.workspaceRoot }),
            }}
            disabled={!canEdit || lockedReason !== undefined}
            compact
          />
        </EditControl>
      )}
    </div>
  );

  return (
    <>
      <div
        className={cn(
          "grid min-h-10.5 items-center gap-y-0.5 px-4 py-2 transition-colors last:rounded-b-xl hover:bg-muted/25 @min-[42rem]/tools-table:py-1.5",
          canManage ? "grid-cols-[minmax(0,1fr)_auto] gap-x-3" : "grid-cols-1",
          SUBGRID_ROW,
          divided && "border-t border-border/50",
          topRoundedOnNarrow && "@max-[42rem]/tools-table:rounded-t-xl",
        )}
      >
        <div className="flex min-w-0 items-center gap-2">
          <McpServerTitle
            name={server.name}
            icon={server.icon}
            command={config?.transport.type === "stdio"}
            dimmed={turnedOff}
          />
          {lockedReason === undefined ? null : (
            <SharedTooltipTrigger
              render={
                <span
                  tabIndex={0}
                  role="img"
                  aria-label={lockedReason}
                  className="inline-flex shrink-0 cursor-default items-center rounded-xs text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                />
              }
              label={lockedReason}
            >
              <BuildingIcon aria-hidden className="size-3.5" />
            </SharedTooltipTrigger>
          )}
          {missingSecrets.length > 0 ? (
            <McpServerFlag
              tone="warning"
              label={gt({ context: "MCP server lacks a secret on this machine" })`Needs a secret`}
              detail={gt`Shared from another machine without its secret. Agents here don't get it until you edit it and enter ${{ names: missingSecrets.join(", ") }} on this machine.`}
            />
          ) : null}
          {inFleet && config !== undefined && isMachineLocalMcpServer(config) ? (
            <McpServerFlag
              tone="muted"
              label={gt`This machine only`}
              detail={
                isPrivateNetworkMcpServer(config)
                  ? gt`It names an address on a private network, so your other machines don't get it.`
                  : gt`Your other machines don't get it.`
              }
            />
          ) : null}
          {noteBadge === null ? null : (
            <span className="inline-flex shrink-0 @min-[42rem]/tools-table:hidden">
              {noteBadge}
            </span>
          )}
        </div>

        <div
          className={cn(
            "col-start-1 row-start-2 min-w-0 @min-[42rem]/tools-table:col-start-2 @min-[42rem]/tools-table:row-start-1",
            note === null && "@min-[42rem]/tools-table:col-span-2",
          )}
        >
          <ServerAddressText summary={server.summary} />
        </div>

        {noteBadge === null ? null : (
          <div className="hidden min-w-0 @min-[42rem]/tools-table:block">{noteBadge}</div>
        )}

        {canManage ? (
          <div className="col-start-2 row-span-2 row-start-1 flex items-center justify-end @min-[42rem]/tools-table:col-start-4 @min-[42rem]/tools-table:row-span-1">
            {actions}
          </div>
        ) : null}
      </div>
      {dialog}
    </>
  );
}

/** A short flag beside a server's name, with its reason on hover or focus. */
function McpServerFlag({
  tone,
  label,
  detail,
}: {
  readonly tone: McpServerNoteTone;
  readonly label: string;
  readonly detail: string;
}) {
  return (
    <SharedTooltipTrigger
      render={
        <span
          tabIndex={0}
          className="inline-flex shrink-0 cursor-default items-center gap-1.5 rounded-xs text-xs leading-5 text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        />
      }
      label={detail}
    >
      <span aria-hidden className={cn("size-2 shrink-0 rounded-full", NOTE_DOT_CLASSNAME[tone])} />
      <span className="truncate">{label}</span>
    </SharedTooltipTrigger>
  );
}

const NOTE_DOT_CLASSNAME: Readonly<Record<McpServerNoteTone, string>> = {
  ready: "bg-muted-foreground/45",
  muted: "bg-muted-foreground/30",
  warning: "bg-warning",
  error: "bg-destructive",
};

function McpServerNoteBadge({
  note,
  project,
}: {
  readonly note: McpServerNote;
  /** One of a project's own servers, which only that project's agents get. */
  readonly project: boolean;
}) {
  const gt = useGT();
  const { label, detail } = mcpServerNoteCopy(note, project, gt);
  return (
    <SharedTooltipTrigger
      render={
        <span
          tabIndex={0}
          className="inline-flex max-w-full cursor-default items-center gap-1.5 rounded-xs text-xs leading-5 text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        />
      }
      label={detail}
    >
      <span
        aria-hidden
        className={cn("size-2 shrink-0 rounded-full", NOTE_DOT_CLASSNAME[note.tone])}
      />
      <span className="truncate">{label}</span>
    </SharedTooltipTrigger>
  );
}

function mcpServerNoteCopy(
  note: McpServerNote,
  project: boolean,
  gt: ReturnType<typeof useGT>,
): {
  readonly label: string;
  readonly detail: string;
} {
  switch (note.kind) {
    case "signed-in-turned-off":
      return {
        label: gt({ context: "MCP server status" })`Turned off`,
        detail: gt`Turned off in settings. Noli still holds its sign-in.`,
      };
    case "signed-in-local":
      return {
        label: gt({ context: "MCP server runs locally as a command" })`Local`,
        detail: gt`Runs on this machine. Noli still holds its sign-in.`,
      };
    case "signed-in-insecure":
      return {
        label: gt({ context: "MCP server uses unencrypted HTTP" })`Plain HTTP`,
        detail: gt`Plain HTTP to another machine; Noli won't send it a sign-in. Noli still holds its sign-in.`,
      };
    case "unreachable":
      return {
        label: gt({ context: "MCP server did not answer" })`Unreachable`,
        detail: gt`Couldn't reach it to check for a sign-in.`,
      };
    case "headers":
      return {
        label: gt({ context: "MCP server authenticates via custom HTTP headers" })`Uses headers`,
        detail: project
          ? gt`Uses the headers set here. Every agent in this project gets it.`
          : gt`Uses the headers set here. Every agent gets it.`,
      };
    case "no-sign-in":
      return {
        label: gt({ context: "MCP server needs no OAuth sign-in" })`No sign-in`,
        detail: project
          ? gt`Needs no sign-in. Every agent in this project gets it.`
          : gt`Needs no sign-in. Every agent gets it.`,
      };
    case "local":
      return {
        label: gt({ context: "MCP server runs locally as a command" })`Local`,
        detail: gt`Runs on this machine; agents start it themselves.`,
      };
    case "insecure":
      return {
        label: gt({ context: "MCP server uses unencrypted HTTP" })`Plain HTTP`,
        detail: gt`Plain HTTP to another machine; Noli won't send it a sign-in.`,
      };
    case "turned-off":
      return {
        label: gt({ context: "MCP server status" })`Turned off`,
        detail: gt`Turned off in settings.`,
      };
  }
}

function ServerAddressText({ summary }: { readonly summary: string }) {
  return (
    <SharedTooltipTrigger
      render={<span className="block truncate font-mono text-xs leading-5 text-muted-foreground" />}
      label={summary}
      align="start"
      variant="code"
    >
      {summary}
    </SharedTooltipTrigger>
  );
}

/** Wraps an unavailable edit control so hover and keyboard focus still explain why it is off. */
function EditControl({
  lockedReason,
  disabledReason,
  children,
}: {
  readonly lockedReason: string | undefined;
  readonly disabledReason: string | undefined;
  readonly children: ReactNode;
}) {
  if (lockedReason !== undefined) {
    return <ManagedControl reason={lockedReason}>{children}</ManagedControl>;
  }
  if (disabledReason === undefined) return children;
  return (
    <SharedTooltipTrigger
      render={
        <span
          tabIndex={0}
          role="group"
          aria-disabled="true"
          aria-label={disabledReason}
          className="inline-flex rounded-md outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        />
      }
      label={disabledReason}
    >
      <span inert className="inline-flex">
        {children}
      </span>
    </SharedTooltipTrigger>
  );
}

/** The agents' own servers that Noli's agent sessions skip, so each can be turned back on. */
function TurnedOffAgentServers({
  environmentId,
  settings,
  canSwitch,
  editDisabledReason,
}: {
  readonly environmentId: EnvironmentId;
  readonly settings: ServerSettings;
  readonly canSwitch: boolean;
  readonly editDisabledReason: string | undefined;
}) {
  const gt = useGT();
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings);
  const perServerUpdates = useAtomValue(
    serverEnvironment.configValueAtom(environmentId),
    (config) => config?.environment.capabilities.agentMcpServerUpdates === true,
  );
  const serversOff = settings.disabledAgentMcpServers;
  const names = serversOff.filter((name) => isAgentMcpServerOff(settings, name));
  if (names.length === 0) return null;
  const turnOn = (name: string) => {
    if (perServerUpdates) {
      void updateSettings({
        environmentId,
        input: { patch: { setAgentMcpServerOff: { name, off: false } } },
      });
      return;
    }
    void writeAgentMcpServerOff(
      environmentId,
      serversOff,
      { server: name, off: false },
      (disabledAgentMcpServers) =>
        updateSettings({ environmentId, input: { patch: { disabledAgentMcpServers } } }),
    );
  };
  return (
    <SettingsSection id="turned-off-mcp-servers" title={gt`Turned off servers`}>
      {names.map((name) => (
        <SettingsRow
          key={name}
          title={<McpServerTitle name={name} icon={undefined} command={false} dimmed />}
          description={gt`Comes from an agent's own config.`}
          control={
            <EditControl lockedReason={undefined} disabledReason={editDisabledReason}>
              <Button
                size="sm"
                variant="outline"
                aria-label={gt`Turn ${{ server: name }} back on for agents in Noli`}
                disabled={!canSwitch}
                onClick={() => turnOn(name)}
              >
                <T context="lets agents load an MCP server again">Turn on</T>
              </Button>
            </EditControl>
          }
        />
      ))}
    </SettingsSection>
  );
}

/** A server's name with its icon: the one it advertises or its site's, else what kind it is. */
function McpServerTitle({
  name,
  icon,
  command,
  dimmed = false,
}: {
  readonly name: string;
  readonly icon: string | undefined;
  readonly command: boolean;
  readonly dimmed?: boolean;
}) {
  return (
    <span className="flex min-w-0 items-center gap-2">
      <McpServerIcon
        icon={icon}
        command={command}
        className={cn("size-4", dimmed && "opacity-55")}
      />
      <SharedTooltipTrigger
        render={
          <span
            className={cn(
              "min-w-0 truncate text-sm leading-5 font-medium",
              dimmed ? "text-muted-foreground" : "text-foreground",
            )}
          />
        }
        label={name}
        align="start"
      >
        {name}
      </SharedTooltipTrigger>
    </span>
  );
}
