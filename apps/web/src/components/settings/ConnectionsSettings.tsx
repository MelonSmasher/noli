import {
  AuthAccessReadScope,
  AuthAccessWriteScope,
  AuthEnvironmentMaintainScope,
  EnvironmentId,
  resolveEnvironmentMachineKind,
  type DesktopWslState,
} from "@noli/contracts";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  settlePromise,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import { useSearch } from "@tanstack/react-router";
import * as Cause from "effect/Cause";
import { T, useGT, useMessages, Var } from "gt-react";
import { EllipsisIcon } from "lucide-react";
import { useState } from "react";

import { authEnvironment } from "~/state/auth";
import { useEnvironmentQuery } from "~/state/query";
import { readEnvironmentScope, useEnvironmentScope } from "~/state/session";
import { useAtomCommand } from "~/state/use-atom-command";
import { desktopWslAccessStateAtom, refreshDesktopWslState } from "~/state/desktopWslState";
import { useEnvironments, usePrimaryEnvironmentId } from "~/state/environments";
import { environmentCatalog } from "~/connection/catalog";
import { useBroadcastModeEnabled } from "~/hooks/useBroadcastMode";
import { textDirection } from "~/textDirection";
import { isDesktopLocalConnectionTarget } from "~/connection/desktopLocal";
import { EnvironmentMachineIcon } from "../EnvironmentMachineIcon";
import { openUseInAnotherApp } from "../mcp/useInAnotherAppDialogStore";
import { Button } from "../ui/button";
import { Menu, MenuPopup, MenuTrigger } from "../ui/menu";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { Spinner } from "../ui/spinner";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { stackedThreadToast, toastManager } from "../ui/toast";
import { ConnectedClientListRow } from "./AuthorizedClientsSettings";
import {
  applyWslEnableSelection,
  isWslSettingsRowVisible,
  sortDesktopClientSessions,
  toDesktopClientSessionRecord,
} from "./ConnectionsSettings.logic";
import { VersionSkewNotice } from "./ConnectionDiagnosisDetails";
import { EnvironmentIconMenu } from "./EnvironmentIconPicker";
import { EnvironmentRow, EnvironmentTransportLabel } from "./EnvironmentRow";
import { MeshServerUpdateAction } from "./MeshServerUpdate";
import { usePeerLinkHosts } from "~/state/peerLinks";
import { LinkedEnvironmentsSettings } from "./LinkedEnvironmentsSettings";
import { MeshSettings } from "./MeshSettings";
import { settingsScopeEnvironmentLabel } from "./settingsScopeAxis";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";
import { useAccessEnvironment } from "./useAccessEnvironment";

// Colons are invalid in distro names, keeping picker sentinels collision-free.
const BACKEND_VALUE_DEFAULT_WSL = "backend:default-wsl";
const BACKEND_VALUE_WSL_OFF = "backend:wsl-off";

export function ConnectionsSettings({ view }: { readonly view: "environments" | "access" }) {
  return view === "access" ? <AccessSettings /> : <EnvironmentsSettings />;
}

function EnvironmentsSettings() {
  const gt = useGT();
  const setting = useSearchableSetting();
  const { environments } = useEnvironments();
  const peerLinkHosts = usePeerLinkHosts();
  return (
    <SettingsPageContainer>
      <SettingsSection {...setting("connections-environment")}>
        {environments.map((environment) => {
          const label = settingsScopeEnvironmentLabel(environment, environments);
          return (
            <EnvironmentRow
              key={environment.environmentId}
              kind={resolveEnvironmentMachineKind(environment.serverConfig)}
              label={label}
              subtitle={<EnvironmentTransportLabel environment={environment} />}
              dimmed={environment.connection.phase !== "connected"}
              detail={
                environment.entry.sessionOnly === true ||
                environment.connection.versionSkew !== undefined ? (
                  <>
                    {environment.entry.sessionOnly === true ? (
                      <SessionOnlyNotice environmentId={environment.environmentId} />
                    ) : null}
                    {environment.connection.versionSkew !== undefined ? (
                      <VersionSkewNotice
                        skew={environment.connection.versionSkew}
                        serverUpdateAction={
                          <MeshServerUpdateAction target={environment.entry.target} />
                        }
                      />
                    ) : null}
                  </>
                ) : undefined
              }
            >
              {/* The icon is the machine's own setting, so every device that reaches it shows it. */}
              <Menu>
                <MenuTrigger
                  render={
                    <Button
                      type="button"
                      variant="ghost-muted"
                      size="icon-xs"
                      aria-label={gt`More actions for ${{ name: label }}`}
                    />
                  }
                >
                  <EllipsisIcon className="size-3.5" />
                </MenuTrigger>
                <MenuPopup align="end">
                  <EnvironmentIconMenu
                    environmentId={environment.environmentId}
                    serverConfig={environment.serverConfig}
                  />
                </MenuPopup>
              </Menu>
            </EnvironmentRow>
          );
        })}
      </SettingsSection>
      <MeshSettings />
      {peerLinkHosts.map((environment, index) => (
        <LinkedEnvironmentsSettings
          key={environment.environmentId}
          environmentId={environment.environmentId}
          environmentLabel={
            peerLinkHosts.length > 1
              ? settingsScopeEnvironmentLabel(environment, environments)
              : null
          }
          isSearchTarget={index === 0}
        />
      ))}
    </SettingsPageContainer>
  );
}

/** A connection no keyring could save lives until Noli quits; Remember saves it once one exists. */
function SessionOnlyNotice({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const messages = useMessages();
  const remember = useAtomCommand(environmentCatalog.remember, { reportFailure: false });
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const save = async () => {
    setSaving(true);
    setFailure(null);
    const result = await remember(environmentId);
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      setFailure(thrownErrorMessage(squashAtomCommandFailure(result), messages));
    }
    setSaving(false);
  };
  return (
    <div className="grid gap-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <p className="text-muted-foreground">
          <T>
            Not remembered: no keyring is available, so Noli will forget this connection when it
            quits.
          </T>
        </p>
        <Button size="compact" variant="outline" disabled={saving} onClick={() => void save()}>
          <T context="button, saves a connection so it survives a restart">Remember</T>
        </Button>
      </div>
      {failure ? (
        <p role="alert" className="text-destructive">
          {failure}
        </p>
      ) : null}
    </div>
  );
}

function AccessSettings() {
  const gt = useGT();
  // A link that names an environment, such as the MCP wizard's, opens the page on it. The
  // settings layout remounts this page when the link changes.
  const linkedEnvironmentId = useSearch({
    strict: false,
    select: (search) =>
      typeof search.machine === "string" ? EnvironmentId.make(search.machine) : null,
  });
  const [selectedEnvironmentId, setSelectedEnvironmentId] = useState(linkedEnvironmentId);
  const { candidates, environment: accessEnvironment } =
    useAccessEnvironment(selectedEnvironmentId);
  const accessEnvironmentId = accessEnvironment?.environmentId ?? null;
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const picker =
    candidates.length > 1 && accessEnvironmentId !== null ? (
      <div className="flex min-w-0 items-center gap-1.5 px-3 text-sm text-muted-foreground sm:px-4">
        <span className="shrink-0">
          <T>Showing access for</T>
        </span>
        <Select
          value={accessEnvironmentId}
          onValueChange={(next) => {
            if (next !== null) setSelectedEnvironmentId(next);
          }}
        >
          <SelectTrigger size="sm" className="w-auto max-w-72" aria-label={gt`Environment`}>
            <SelectValue>
              {(value: EnvironmentId) => {
                const environment = candidates.find(
                  (candidate) => candidate.environmentId === value,
                );
                if (!environment) return null;
                const label = settingsScopeEnvironmentLabel(environment, candidates);
                return <span dir={textDirection(label)}>{label}</span>;
              }}
            </SelectValue>
          </SelectTrigger>
          <SelectPopup alignItemWithTrigger={false}>
            {candidates.map((environment) => {
              const label = settingsScopeEnvironmentLabel(environment, candidates);
              return (
                <SelectItem
                  hideIndicator
                  key={environment.environmentId}
                  value={environment.environmentId}
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <EnvironmentMachineIcon
                      aria-hidden
                      kind={resolveEnvironmentMachineKind(environment.serverConfig)}
                      className="size-3.5 shrink-0"
                    />
                    <span className="min-w-0 truncate" dir={textDirection(label)}>
                      {label}
                    </span>
                    {environment.connection.phase !== "connected" ? (
                      <span className="shrink-0 text-xs text-muted-foreground">
                        <T>Offline</T>
                      </span>
                    ) : null}
                  </span>
                </SelectItem>
              );
            })}
          </SelectPopup>
        </Select>
      </div>
    ) : null;
  return (
    <SettingsPageContainer>
      {picker}
      {accessEnvironmentId !== null ? (
        <ClientSessions key={accessEnvironmentId} environmentId={accessEnvironmentId} />
      ) : null}
      {accessEnvironmentId !== null && accessEnvironmentId === primaryEnvironmentId ? (
        <WslSettings />
      ) : null}
    </SettingsPageContainer>
  );
}

function ClientSessions({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const messages = useMessages();
  const canRead = useEnvironmentScope(environmentId, AuthAccessReadScope);
  const canWrite = useEnvironmentScope(environmentId, AuthAccessWriteScope);
  const broadcasting = useBroadcastModeEnabled();
  const access = useEnvironmentQuery(
    canRead ? authEnvironment.accessChanges({ environmentId, input: null }) : null,
    messages,
  );
  const revokeClient = useAtomCommand(authEnvironment.revokeClient, { reportFailure: false });
  const revokeOtherClients = useAtomCommand(authEnvironment.revokeOtherClients, {
    reportFailure: false,
  });
  const [revoking, setRevoking] = useState<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const sessions =
    access.data?.type === "snapshot"
      ? sortDesktopClientSessions(
          access.data.payload.clientSessions.map(toDesktopClientSessionRecord),
        )
      : [];
  const revoke = async (client?: (typeof sessions)[number]) => {
    if (!readEnvironmentScope(environmentId, AuthAccessWriteScope)) return;
    setRevoking(client?.sessionId ?? "others");
    setFailure(null);
    const result = client
      ? await revokeClient({ environmentId, input: { sessionId: client.sessionId } })
      : await revokeOtherClients({ environmentId, input: null });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      setFailure(
        thrownErrorMessage(squashAtomCommandFailure(result), messages) ??
          gt`Failed to revoke client access.`,
      );
    }
    setRevoking(null);
  };
  return (
    <SettingsSection title={gt`Authorized clients`}>
      {canRead ? (
        <>
          <div className="flex flex-wrap gap-2 px-3 py-2 sm:px-4">
            <Button size="sm" variant="outline" onClick={() => openUseInAnotherApp(environmentId)}>
              <T>Use in another app (MCP)</T>
            </Button>
            {canWrite && sessions.some((session) => !session.current) ? (
              <Button
                size="sm"
                variant="destructive-outline"
                disabled={revoking !== null}
                onClick={() => void revoke()}
              >
                <T>Revoke other clients</T>
              </Button>
            ) : null}
          </div>
          {(failure ?? access.error) ? (
            <p role="alert" className="px-3 text-sm text-destructive">
              {failure ?? access.error}
            </p>
          ) : null}
          {access.isPending && access.data === null ? <Spinner className="m-3" /> : null}
          {sessions.map((session) => (
            <ConnectedClientListRow
              key={session.sessionId}
              clientSession={session}
              canRevoke={canWrite && !broadcasting && revoking === null}
              revokingClientSessionId={revoking}
              onRevokeSession={() => void revoke(session)}
            />
          ))}
        </>
      ) : (
        <p className="px-3 py-2 text-sm text-muted-foreground">
          <T>This session cannot view access.</T>
        </p>
      )}
    </SettingsSection>
  );
}

function WslSettings() {
  const gt = useGT();
  const m = useMessages();
  const searchableSetting = useSearchableSetting();
  const desktopBridge = window.desktopBridge;
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const canManageLocalBackend = useEnvironmentScope(
    primaryEnvironmentId,
    AuthEnvironmentMaintainScope,
  );
  const [isUpdatingWslBackend, setIsUpdatingWslBackend] = useState(false);
  const [desktopWslMutationError, setDesktopWslMutationError] = useState<string | null>(null);
  type PendingWslChange =
    | { readonly kind: "disable"; readonly wasWslOnly: boolean }
    | { readonly kind: "distro"; readonly nextDistro: string | null }
    | { readonly kind: "enable"; readonly nextDistro: string | null }
    | { readonly kind: "wsl-only"; readonly nextValue: boolean };
  const [pendingWslChange, setPendingWslChange] = useState<PendingWslChange | null>(null);
  const isWslConfirmDialogOpen = pendingWslChange !== null;
  const desktopWsl = useEnvironmentQuery(
    canManageLocalBackend && desktopBridge ? desktopWslAccessStateAtom : null,
    m,
  );
  const desktopWslState = desktopWsl.data;
  const desktopWslError = desktopWslMutationError ?? desktopWsl.error;
  const isLoadingWslState = desktopWsl.isPending && desktopWsl.data === null;
  const applyWslSettingChange = async (apply: () => Promise<DesktopWslState>) => {
    if (
      !desktopBridge ||
      primaryEnvironmentId === null ||
      !readEnvironmentScope(primaryEnvironmentId, AuthEnvironmentMaintainScope)
    )
      return;
    setIsUpdatingWslBackend(true);
    setDesktopWslMutationError(null);
    const settled = await settlePromise(async () => {
      await apply();
      refreshDesktopWslState();
    });
    if (settled._tag === "Failure") {
      const error = Cause.squash(settled.cause);
      const message =
        error instanceof Error
          ? (thrownErrorMessage(error, m) ?? error.message)
          : gt`Failed to update WSL backend.`;
      setDesktopWslMutationError(message);
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: gt`Could not change WSL backend`,
          description: message,
        }),
      );
      refreshDesktopWslState();
    }
    setIsUpdatingWslBackend(false);
  };

  const loadWslState = () => {
    setDesktopWslMutationError(null);
    refreshDesktopWslState();
  };

  const hasWslRegistrationToLose = environments.some((environment) =>
    isDesktopLocalConnectionTarget(environment.entry.target),
  );

  const handleSelectWslMode = (value: string) => {
    if (!desktopBridge || !desktopWslState) return;
    const defaultDistroName =
      desktopWslState.distros.find((distro) => distro.isDefault)?.name ?? null;
    if (value === BACKEND_VALUE_WSL_OFF) {
      // Unavailable WSL can remain wslOnly while disabled; switching to Windows must clear both.
      if (!desktopWslState.enabled && !desktopWslState.wslOnly) return;
      const wasWslOnly = desktopWslState.wslOnly;
      if (hasWslRegistrationToLose || wasWslOnly) {
        setPendingWslChange({ kind: "disable", wasWslOnly });
        return;
      }
      void applyWslSettingChange(() => desktopBridge.setWslBackendEnabled(false));
      return;
    }
    const nextDistro = value === BACKEND_VALUE_DEFAULT_WSL ? null : value;
    const resolvedNext = nextDistro ?? defaultDistroName;
    if (!desktopWslState.enabled) {
      setPendingWslChange({ kind: "enable", nextDistro });
      return;
    }
    const resolvedCurrent = desktopWslState.distro ?? defaultDistroName;
    if (resolvedCurrent === resolvedNext) return;
    if (hasWslRegistrationToLose || desktopWslState.wslOnly) {
      setPendingWslChange({ kind: "distro", nextDistro });
      return;
    }
    void applyWslSettingChange(() => desktopBridge.setWslDistro(nextDistro));
  };

  const handleConfirmEnableWsl = (mode: "both" | "wsl-only") => {
    if (!desktopBridge || !pendingWslChange || pendingWslChange.kind !== "enable") return;
    const nextDistro = pendingWslChange.nextDistro;
    setPendingWslChange(null);
    const persistedDistro = desktopWslState?.distro ?? null;
    void applyWslSettingChange(() =>
      applyWslEnableSelection({
        bridge: desktopBridge,
        mode,
        nextDistro,
        persistedDistro,
      }),
    );
  };

  const handleToggleWslOnly = (enabled: boolean) => {
    if (!desktopBridge || !desktopWslState || desktopWslState.wslOnly === enabled) return;
    setPendingWslChange({ kind: "wsl-only", nextValue: enabled });
  };

  const handleConfirmWslChange = () => {
    if (!desktopBridge || !pendingWslChange) return;
    const change = pendingWslChange;
    if (change.kind === "enable") return;
    setPendingWslChange(null);
    if (change.kind === "disable") {
      void applyWslSettingChange(async () => {
        const next = await desktopBridge.setWslBackendEnabled(false);
        if (change.wasWslOnly) {
          return await desktopBridge.setWslOnly(false);
        }
        return next;
      });
      return;
    }
    if (change.kind === "distro") {
      void applyWslSettingChange(() => desktopBridge.setWslDistro(change.nextDistro));
      return;
    }
    void applyWslSettingChange(() => desktopBridge.setWslOnly(change.nextValue));
  };

  const renderWslRow = () => {
    if (!desktopWslState) {
      if (
        isWslSettingsRowVisible({ state: null, error: desktopWslError }) &&
        canManageLocalBackend
      ) {
        return (
          <SettingsRow
            {...searchableSetting("wsl-backend")}
            description={gt`Couldn't load the WSL backend state.`}
            status={<span className="block text-destructive">{desktopWslError}</span>}
            control={
              <Button
                size="sm"
                variant="outline"
                onClick={loadWslState}
                disabled={isLoadingWslState}
              >
                {isLoadingWslState ? gt`Retrying…` : gt`Retry`}
              </Button>
            }
          />
        );
      }
      return null;
    }
    if (!isWslSettingsRowVisible({ state: desktopWslState, error: desktopWslError })) {
      return null;
    }
    if (!desktopWslState.available) {
      return (
        <SettingsRow
          {...searchableSetting("wsl-backend")}
          description={gt`WSL is unavailable, so Windows is running instead. Turn WSL off to clear this preference.`}
          status={
            desktopWslError ? (
              <span className="block text-destructive">{desktopWslError}</span>
            ) : null
          }
          control={
            <Button
              size="sm"
              variant="outline"
              disabled={isUpdatingWslBackend}
              onClick={() => handleSelectWslMode(BACKEND_VALUE_WSL_OFF)}
            >
              <T>Switch to Windows</T>
            </Button>
          }
        />
      );
    }
    const defaultDistroName =
      desktopWslState.distros.find((distro) => distro.isDefault)?.name ?? null;
    const selectValue = !desktopWslState.enabled
      ? BACKEND_VALUE_WSL_OFF
      : (desktopWslState.distro ?? defaultDistroName ?? BACKEND_VALUE_DEFAULT_WSL);
    const selectLabel =
      selectValue === BACKEND_VALUE_WSL_OFF
        ? gt({ context: "WSL backend is off" })`Off`
        : selectValue === BACKEND_VALUE_DEFAULT_WSL
          ? gt`Default distro`
          : selectValue;
    return (
      <>
        <SettingsRow
          {...searchableSetting("wsl-backend")}
          description={gt`Run the selected WSL distro alongside Windows. Projects remain on their current filesystem.`}
          status={
            desktopWslError ? (
              <span className="block text-destructive">{desktopWslError}</span>
            ) : desktopWslState.preflightError ? (
              <span className="block text-destructive">
                <T>
                  WSL backend couldn't start: <Var>{desktopWslState.preflightError}</Var>
                </T>
              </span>
            ) : null
          }
          control={
            <Select
              value={selectValue}
              onValueChange={(value) => {
                if (typeof value !== "string") return;
                handleSelectWslMode(value);
              }}
            >
              <SelectTrigger
                size="sm"
                className="w-full sm:w-56"
                aria-label={gt`WSL backend`}
                disabled={isUpdatingWslBackend}
              >
                <SelectValue>{selectLabel}</SelectValue>
              </SelectTrigger>
              <SelectPopup align="end" alignItemWithTrigger={false}>
                <SelectItem hideIndicator value={BACKEND_VALUE_WSL_OFF}>
                  {gt({ context: "WSL backend is off" })`Off`}
                </SelectItem>
                {desktopWslState.distros.length === 0 ? (
                  <SelectItem hideIndicator value={BACKEND_VALUE_DEFAULT_WSL}>
                    <T>Default distro</T>
                  </SelectItem>
                ) : (
                  desktopWslState.distros.map((distro) => (
                    <SelectItem hideIndicator key={distro.name} value={distro.name}>
                      {distro.name}
                      {distro.isDefault ? ` ${gt`(default)`}` : ""}
                    </SelectItem>
                  ))
                )}
              </SelectPopup>
            </Select>
          }
        />
        {desktopWslState.enabled ? (
          <SettingsRow
            title={gt`WSL only`}
            description={gt`Run only the WSL backend. Noli restarts when this changes.`}
            className="bg-muted/20 pl-7 sm:pl-8"
            control={
              <Switch
                checked={desktopWslState.wslOnly}
                disabled={isUpdatingWslBackend}
                onCheckedChange={(checked) => handleToggleWslOnly(checked)}
                aria-label={gt`Run WSL only`}
              />
            }
          />
        ) : null}
      </>
    );
  };
  return (
    <>
      {renderWslRow()}
      <AlertDialog
        open={isWslConfirmDialogOpen && canManageLocalBackend}
        onOpenChange={(open) => {
          if (isUpdatingWslBackend) return;
          if (!open) setPendingWslChange(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {pendingWslChange?.kind === "disable"
                ? pendingWslChange.wasWslOnly
                  ? gt`Turn off WSL and switch back to Windows?`
                  : gt`Disable WSL backend?`
                : pendingWslChange?.kind === "distro"
                  ? gt`Switch WSL distro?`
                  : pendingWslChange?.kind === "enable"
                    ? gt`Start the WSL backend`
                    : pendingWslChange?.nextValue
                      ? gt`Run only the WSL backend?`
                      : gt`Re-enable the Windows backend?`}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {pendingWslChange?.kind === "disable"
                ? pendingWslChange.wasWslOnly
                  ? gt`Noli will restart on the Windows backend. Threads and projects opened against WSL stay safe inside the distro and become available again when you re-enable WSL.`
                  : gt`The WSL backend will stop. Threads and projects opened against WSL stay safe inside the distro, but they'll be unavailable in Noli until you re-enable WSL.`
                : pendingWslChange?.kind === "distro"
                  ? gt`Noli will restart the WSL backend on the new distro. Sessions still running on the current distro will be interrupted.`
                  : pendingWslChange?.kind === "enable"
                    ? gt`Run the WSL backend alongside the Windows one, or stop the Windows backend and use only WSL? You can change this later from Settings.`
                    : pendingWslChange?.nextValue
                      ? gt`Noli will restart and start only the WSL backend. Your Windows-side projects won't be accessible until you turn this off again.`
                      : gt`Noli will restart and bring the Windows backend back up alongside WSL.`}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose
              disabled={isUpdatingWslBackend}
              render={<Button variant="outline" disabled={isUpdatingWslBackend} />}
            >
              <T>Cancel</T>
            </AlertDialogClose>
            {pendingWslChange?.kind === "enable" ? (
              <>
                <Button
                  variant="outline"
                  onClick={() => handleConfirmEnableWsl("wsl-only")}
                  disabled={isUpdatingWslBackend || !canManageLocalBackend}
                >
                  {isUpdatingWslBackend ? (
                    <>
                      <Spinner size="sm" />
                      <T>Applying…</T>
                    </>
                  ) : (
                    gt`Use only WSL`
                  )}
                </Button>
                <Button
                  variant="default"
                  onClick={() => handleConfirmEnableWsl("both")}
                  disabled={isUpdatingWslBackend || !canManageLocalBackend}
                >
                  {isUpdatingWslBackend ? (
                    <>
                      <Spinner size="sm" />
                      <T>Applying…</T>
                    </>
                  ) : (
                    gt`Run both backends`
                  )}
                </Button>
              </>
            ) : (
              <Button
                variant={
                  pendingWslChange?.kind === "disable" ||
                  (pendingWslChange?.kind === "wsl-only" && pendingWslChange.nextValue)
                    ? "destructive"
                    : "default"
                }
                onClick={handleConfirmWslChange}
                disabled={isUpdatingWslBackend || !canManageLocalBackend}
              >
                {isUpdatingWslBackend ? (
                  <>
                    <Spinner size="sm" />
                    <T>Applying…</T>
                  </>
                ) : pendingWslChange?.kind === "disable" ? (
                  pendingWslChange.wasWslOnly ? (
                    gt`Switch to Windows`
                  ) : (
                    gt`Disable WSL`
                  )
                ) : pendingWslChange?.kind === "distro" ? (
                  gt`Switch distro`
                ) : pendingWslChange?.nextValue ? (
                  gt`Restart and enable`
                ) : (
                  gt`Restart and disable`
                )}
              </Button>
            )}
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}
