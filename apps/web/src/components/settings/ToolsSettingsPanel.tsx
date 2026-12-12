import {
  AuthSettingsWriteScope,
  isMachineLocalMcpServer,
  isManagedSettingPath,
  mcpServerMissingSecrets,
  type EnvironmentId,
  type McpGatewayServer,
  type McpServerConfig,
} from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import { Link } from "@tanstack/react-router";
import { T, useGT, useMessages } from "gt-react";
import { BuildingIcon, EllipsisIcon, PlusIcon } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";

import { cn } from "../../lib/utils";
import { useManagedPolicy } from "../../state/managedPolicy";
import { formatEnvironmentQueryError, useEnvironmentQuery } from "../../state/query";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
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
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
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
  type McpServerGroup,
  type McpServerNote,
  type McpServerNoteTone,
} from "./toolsSettings.logic";

const TOOLS_GRID_ACTIONS =
  "@min-[42rem]/tools-table:grid @min-[42rem]/tools-table:grid-cols-[13rem_minmax(0,1fr)_max-content_max-content]";
const TOOLS_GRID_READONLY =
  "@min-[42rem]/tools-table:grid @min-[42rem]/tools-table:grid-cols-[13rem_minmax(0,1fr)_max-content]";
const SUBGRID_ROW =
  "@min-[42rem]/tools-table:col-span-full @min-[42rem]/tools-table:grid-cols-subgrid @min-[42rem]/tools-table:gap-x-4";

/**
 * Settings → Tools: the environment's own MCP servers, which every agent there gets, the sign-ins
 * Noli holds for them, and the servers agents load from their own configs, ready to add.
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
  const { scope } = useSettingsScope();
  const settings = useAtomValue(serverEnvironment.settingsValueAtom(environmentId));
  // Changing servers and reading other agents' configs both need the providers permission.
  const canManage = useAtomValue(
    serverEnvironment.mcpGatewaySignInStart.permissionAtom(environmentId),
  );
  const configs = settings?.mcpServers ?? {};
  const names = new Set(Object.keys(configs));
  // A server just added at an address signs in as soon as its row shows it offers one.
  const [signInNext, setSignInNext] = useState<string | null>(null);
  const servers = useMcpServerDialog({
    environmentId,
    names,
    onAdded: (name, config) => {
      if (config.transport.type === "http") setSignInNext(name);
    },
  });
  const canWriteSettings = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const projectScoped = scope.kind === "project" || scope.kind === "checkout";
  // Servers are environment-wide, like the other settings a project scope can't change.
  const canEdit = canManage && canWriteSettings && settings !== null && !projectScoped;
  const editDisabledReason = !canManage
    ? undefined
    : !canWriteSettings
      ? gt`This connection lacks permission to change settings on the selected environment.`
      : projectScoped
        ? gt`MCP servers apply to the whole environment. Select All projects to change them.`
        : undefined;
  const policy = useManagedPolicy(environmentId);
  // A locked server keeps its sign-in too: removing it would sign out, then fail to save.
  const managed = policy && gt`Managed by ${{ organization: policy.organization }}.`;
  const lockedReason = (name: string) =>
    isManagedSettingPath(policy, `mcpServers.${name}`) ? managed : undefined;
  const addLockedReason = policy?.lockedSettings.includes("mcpServers") ? managed : undefined;
  // Replication is per machine: only this machine's own settings say what they share.
  const isPrimary = usePrimaryEnvironmentId() === environmentId;
  const fleetView = useFleetView(isPrimary ? environmentId : null);
  const inFleet = fleetView !== null && fleetView.status.group !== null;

  return (
    <SettingsPageContainer>
      <SettingsSection id="agent-instructions" title={gt`Instructions`}>
        <AgentInstructionsSettings />
      </SettingsSection>
      <SettingsSection
        id="mcp-servers"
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
      >
        <McpServerRows
          environmentId={environmentId}
          configs={configs}
          canManage={canManage}
          inFleet={inFleet}
          canEdit={canEdit}
          editDisabledReason={editDisabledReason}
          lockedReason={lockedReason}
          onEdit={servers.edit}
          signInNext={signInNext}
          onSignInNextHandled={() => setSignInNext(null)}
        />
      </SettingsSection>
      {servers.dialog}
    </SettingsPageContainer>
  );
}

function McpServerRows({
  environmentId,
  configs,
  canManage,
  inFleet,
  canEdit,
  editDisabledReason,
  lockedReason,
  onEdit,
  signInNext,
  onSignInNextHandled,
}: {
  readonly environmentId: EnvironmentId;
  readonly configs: Readonly<Record<string, McpServerConfig>>;
  readonly canManage: boolean;
  /** This machine replicates its settings, so a server kept off the journal says so. */
  readonly inFleet: boolean;
  readonly canEdit: boolean;
  readonly editDisabledReason: string | undefined;
  /** Why an administrator's policy keeps this server as it is, if it does. */
  readonly lockedReason: (name: string) => string | undefined;
  readonly onEdit: (name: string, config: McpServerConfig) => void;
  readonly signInNext: string | null;
  readonly onSignInNextHandled: () => void;
}) {
  const query = useEnvironmentQuery(
    serverEnvironment.mcpGatewayServers({ environmentId, input: {} }),
    useMessages(),
  );
  const notice =
    editDisabledReason === undefined ? null : (
      <p className="px-4 py-2 text-xs text-muted-foreground first:rounded-t-xl">
        {editDisabledReason}
      </p>
    );
  if (query.data === null) {
    return (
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
      </>
    );
  }
  if (query.data.servers.length === 0) {
    return (
      <>
        {notice}
        <SettingsRow
          title={<T>No MCP servers</T>}
          description={
            canManage ? (
              <T>Add one here, or from the servers your agents use below.</T>
            ) : (
              <T>No MCP servers configured on this environment.</T>
            )
          }
        />
      </>
    );
  }

  const offImpact = gatewayOffImpact(query.data.enabled, query.data.servers);
  const { groups, showGroupHeaders } = groupMcpServers(query.data.servers);
  const gridCols = canManage ? TOOLS_GRID_ACTIONS : TOOLS_GRID_READONLY;
  const hasTopBanner = offImpact !== null || editDisabledReason !== undefined;

  return (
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
                server={server}
                config={configOf(configs, server.name)}
                canManage={canManage}
                inFleet={inFleet}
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
    </>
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

function McpGatewayServerRow({
  environmentId,
  server,
  config,
  canManage,
  inFleet,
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
  readonly server: McpGatewayServer;
  readonly config: McpServerConfig | undefined;
  readonly canManage: boolean;
  readonly inFleet: boolean;
  /** Changing the server also needs settings:write, and the environment selected. */
  readonly canEdit: boolean;
  readonly isRefreshing: boolean;
  readonly divided: boolean;
  readonly topRoundedOnNarrow: boolean;
  /** Its settings are locked: no Edit or Remove, since Remove signs out before saving. */
  readonly lockedReason: string | undefined;
  readonly editDisabledReason: string | undefined;
  readonly onEdit: (name: string, config: McpServerConfig) => void;
  /** It was just added: start its sign-in if it offers one. */
  readonly signInNext: boolean;
  readonly onSignInNextHandled: () => void;
  readonly onRecheck: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const start = useAtomCommand(serverEnvironment.mcpGatewaySignInStart, { reportFailure: false });
  const complete = useAtomCommand(serverEnvironment.mcpGatewaySignInComplete, {
    reportFailure: false,
  });
  const signOut = useAtomCommand(serverEnvironment.mcpGatewaySignOut, { reportFailure: false });
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const [signingOut, setSigningOut] = useState(false);
  const [removing, setRemoving] = useState<"confirm" | "busy" | null>(null);
  const input = { server: server.name };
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
  const remove = async () => {
    setRemoving("busy");
    // The sign-in goes first: a removed server's grant would outlive it, unreachable. Any HTTP
    // server, since another client may have signed it in after this list was read.
    const signedOut =
      config?.transport.type === "http" ? await signOut({ environmentId, input }) : undefined;
    const result =
      signedOut?._tag === "Failure"
        ? signedOut
        : await save({
            environmentId,
            input: { patch: { mcpServers: { [server.name]: null } } },
          });
    setRemoving(null);
    toastManager.add(
      result._tag === "Failure"
        ? {
            type: "error",
            title: gt`Couldn't remove ${{ server: server.name }}`,
            description: formatEnvironmentQueryError(result.cause, m),
          }
        : { type: "success", title: gt`Removed ${{ server: server.name }}` },
    );
  };

  const group = classifyMcpServerGroup(server);
  const offersSignIn = server.signIn === "signed-out" && server.unavailable === undefined;
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- the sign-in a save asked for starts once the environment reports the new server's status
  useEffect(() => {
    if (!signInNext) return;
    onSignInNextHandled();
    if (offersSignIn && canManage) void begin();
  }, [signInNext, offersSignIn, canManage, begin, onSignInNextHandled]);

  const note = mcpServerNote(server, config);
  const missingSecrets = config === undefined ? [] : mcpServerMissingSecrets(config);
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
        <Menu>
          <EditControl lockedReason={lockedReason} disabledReason={editDisabledReason}>
            <MenuTrigger
              render={
                <Button
                  size="icon-sm"
                  variant="ghost"
                  disabled={!canEdit}
                  aria-label={gt`More for ${{ server: server.name }}`}
                />
              }
            >
              <EllipsisIcon aria-hidden />
            </MenuTrigger>
          </EditControl>
          <MenuPopup align="end">
            <MenuItem onClick={() => onEdit(server.name, config)}>
              <T>Edit</T>
            </MenuItem>
            <MenuItem variant="destructive" onClick={() => setRemoving("confirm")}>
              <T>Remove</T>
            </MenuItem>
          </MenuPopup>
        </Menu>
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
              detail={gt`It names an address on a private network, so your other machines don't get it.`}
            />
          ) : null}
          {note === null ? null : (
            <span className="inline-flex shrink-0 @min-[42rem]/tools-table:hidden">
              <McpServerNoteBadge note={note} />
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

        {note === null ? null : (
          <div className="hidden min-w-0 @min-[42rem]/tools-table:block">
            <McpServerNoteBadge note={note} />
          </div>
        )}

        {canManage ? (
          <div className="col-start-2 row-span-2 row-start-1 flex items-center justify-end @min-[42rem]/tools-table:col-start-4 @min-[42rem]/tools-table:row-span-1">
            {actions}
          </div>
        ) : null}
      </div>
      {dialog}
      <AlertDialog
        open={removing !== null}
        onOpenChange={(open) => {
          if (!open && removing !== "busy") setRemoving(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>{gt`Remove ${{ server: server.name }}?`}</AlertDialogTitle>
            <AlertDialogDescription>
              {server.signIn === "signed-in" ? (
                <T>Agents stop getting it from Noli, and Noli signs out of it.</T>
              ) : (
                <T>Agents stop getting it from Noli.</T>
              )}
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

function McpServerNoteBadge({ note }: { readonly note: McpServerNote }) {
  const gt = useGT();
  const { label, detail } = mcpServerNoteCopy(note, gt);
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
        detail: gt`Uses the headers set here. Every agent gets it.`,
      };
    case "no-sign-in":
      return {
        label: gt({ context: "MCP server needs no OAuth sign-in" })`No sign-in`,
        detail: gt`Needs no sign-in. Every agent gets it.`,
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
