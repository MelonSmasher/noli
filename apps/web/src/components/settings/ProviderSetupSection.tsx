import { thrownErrorMessage } from "@noli/client-runtime/errors";

import {
  isAtomCommandInterrupted,
  settlePromise,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@noli/client-runtime/state/runtime";
import {
  ANTIGRAVITY_AUTH_METHODS,
  type AntigravityAuthMethod,
  type EnvironmentId,
  type ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { T, useGT, useMessages } from "gt-react";
import { useRef, useState } from "react";

import { randomUUID } from "../../lib/utils";
import { useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { managedToolForDriver, managedToolProgressLabel } from "../../updates/managedTools.logic";
import { useManagedTool } from "../../updates/useManagedTool";
import { Button } from "../ui/button";
import { SettingsRow } from "./settingsLayout";
import { ProviderAuthenticationSection } from "./ProviderAuthenticationSection";
import { textDirection } from "~/textDirection";

interface ProviderSetupSectionProps {
  readonly environmentId: EnvironmentId;
  readonly environmentLabel: string;
  readonly instanceId: ProviderInstanceId;
  readonly provider: ServerProvider | undefined;
  readonly authMethod?: AntigravityAuthMethod | undefined;
  readonly enabled: boolean;
  readonly readOnly: boolean;
  readonly onEnable: () => void;
  // The name the user sees, such as "Antigravity" or "Claude Code".
  readonly displayName: string;
}

export function readAntigravityAuthMethod(config: unknown): AntigravityAuthMethod {
  const value =
    config !== null && typeof config === "object" && "authMethod" in config
      ? config.authMethod
      : undefined;
  return (
    ANTIGRAVITY_AUTH_METHODS.find((method) => method.value === value)?.value ?? "oauth-personal"
  );
}

/** Install and sign-in for a provider that reports it can install itself, as Antigravity does. */
export function ProviderSetupSection(props: ProviderSetupSectionProps) {
  const gt = useGT();
  const name = props.displayName;
  return (
    <section
      aria-label={gt`${{ name }} setup`}
      className="@container/setup divide-y divide-border/50 text-xs [&_[data-slot=settings-row]]:rounded-none"
    >
      <SettingsRow
        className="@max-lg/setup:[&>div:first-child]:flex @max-lg/setup:[&>div:first-child]:items-stretch @max-lg/setup:[&>div:first-child]:gap-3"
        title={gt`Environment`}
        description={gt`Device that runs this provider.`}
        control={
          <div className="flex min-w-0 flex-col gap-2 sm:items-end">
            <span
              className="text-muted-foreground [overflow-wrap:anywhere]"
              dir={textDirection(props.environmentLabel)}
            >
              {props.environmentLabel}
            </span>
            {!props.enabled && !props.readOnly ? (
              <Button size="sm" variant="outline" onClick={props.onEnable}>
                {gt`Enable ${{ name }}`}
              </Button>
            ) : null}
          </div>
        }
      />
      {props.readOnly ? (
        <SettingsRow title={gt`Setup unavailable`} description={gt`Provider setup is read-only.`} />
      ) : props.provider?.setup === undefined ? (
        <SettingsRow
          title={gt`Update required`}
          description={gt`Update this environment to manage ${{ name }}.`}
        />
      ) : (
        <ProviderSetupActions
          key={`${props.environmentId}:${props.instanceId}`}
          environmentId={props.environmentId}
          environmentLabel={props.environmentLabel}
          instanceId={props.instanceId}
          provider={props.provider}
          name={name}
        />
      )}
    </section>
  );
}

function ProviderSetupActions({
  environmentId,
  environmentLabel,
  instanceId,
  provider,
  name,
}: Pick<ProviderSetupSectionProps, "environmentId" | "environmentLabel" | "instanceId"> & {
  readonly provider: ServerProvider;
  readonly name: string;
}) {
  const m = useMessages();
  const gt = useGT();
  const target = { environmentId, input: { instanceId } };
  const authQuery = useEnvironmentQuery(serverEnvironment.providerAuthState(target), m);
  const tool = managedToolForDriver(provider.driver);
  const managed = useManagedTool(environmentId, tool);
  const auth = authQuery.data;
  const row = managed.row;
  const commandOptions = { reportFailure: false, reportDefect: false };
  const install = useAtomCommand(serverEnvironment.installManagedTool, commandOptions);
  const cancel = useAtomCommand(serverEnvironment.cancelManagedTool, commandOptions);
  const [pendingLabel, setPendingLabel] = useState<string | null>(null);
  const pendingRef = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const authActive =
    auth?.phase === "starting" || auth?.phase === "waiting" || auth?.phase === "verifying";
  const queryError = authQuery.error ?? managed.error;
  const actionsDisabled = pendingLabel !== null || queryError !== null || row?.canMaintain !== true;
  const installed = row?.status.active ?? null;
  const offer = row?.status.offer ?? null;
  const installationStatusMessage = row?.running
    ? managedToolProgressLabel(row.running, m)
    : managed.status?.supported === false
      ? gt`${{ name }} is not available on this system.`
      : row === null
        ? gt`Checking ${{ name }}.`
        : installed === null
          ? gt`Not installed.`
          : row.status.installation === "damaged"
            ? gt`Version ${{ version: installed.version }} is damaged`
            : gt`Version ${{ version: installed.version }}`;

  async function runCommand<A, E>(
    label: string,
    request: () => Promise<AtomCommandResult<A, E>>,
  ): Promise<boolean> {
    if (pendingRef.current) return false;
    pendingRef.current = true;
    setPendingLabel(label);
    setError(null);
    const settled = await settlePromise(request);
    pendingRef.current = false;
    setPendingLabel(null);
    if (settled._tag === "Failure") {
      setError(gt`Provider setup failed. Try again.`);
      return false;
    }
    const result = settled.value;
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) {
        const failure = squashAtomCommandFailure(result);
        setError(
          failure instanceof Error
            ? (thrownErrorMessage(failure, m) ?? failure.message)
            : gt`Provider setup failed.`,
        );
      }
      return false;
    }
    return true;
  }

  return (
    <div className="divide-y divide-border/50">
      {/* Keep the live region first so sibling divider rules do not add a divider after the last visible
       * row. */}
      <p className="sr-only" role="status">
        {pendingLabel ? `${pendingLabel}.` : null}
      </p>
      {tool !== null ? (
        <SettingsRow
          title={gt`Runtime`}
          className="@max-lg/setup:[&>div:first-child]:flex @max-lg/setup:[&>div:first-child]:items-stretch @max-lg/setup:[&>div:first-child]:gap-3"
          description={gt`Install and manage ${{ name }}.`}
          control={
            <div className="flex w-full min-w-0 flex-col gap-2 @min-[32rem]/settings-row:w-56 @min-[32rem]/settings-row:text-right">
              <p role="status" className="min-h-4 text-muted-foreground tabular-nums">
                {installationStatusMessage}
              </p>
              {row?.failure ? (
                <p className="text-muted-foreground [overflow-wrap:anywhere]">{row.failure}</p>
              ) : null}
              {row?.status.checkError ? (
                <p className="text-muted-foreground [overflow-wrap:anywhere]">
                  {row.status.checkError}
                </p>
              ) : null}
              <div className="grid min-h-7">
                {row?.running ? (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={actionsDisabled}
                    onClick={() =>
                      void runCommand(gt`Cancelling installation`, () =>
                        cancel({ environmentId, input: { tool } }),
                      )
                    }
                  >
                    <T>Cancel installation</T>
                  </Button>
                ) : offer !== null && row?.action ? (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={actionsDisabled || authActive}
                    // The offer this machine published; another machine's id would be refused.
                    onClick={() =>
                      void runCommand(gt`Starting installation`, () =>
                        install({
                          environmentId,
                          input: { tool, offerId: offer.id, operationId: randomUUID() },
                        }),
                      )
                    }
                  >
                    {row.action === "update"
                      ? gt`Update ${{ name }}`
                      : row.action === "repair"
                        ? gt`Reinstall ${{ name }}`
                        : gt`Install ${{ name }}`}
                  </Button>
                ) : null}
              </div>
            </div>
          }
        />
      ) : null}

      <ProviderAuthenticationSection
        environmentId={environmentId}
        environmentLabel={environmentLabel}
        instanceId={instanceId}
        provider={provider}
        readOnly={false}
      />

      {error || queryError ? (
        <div className="grid gap-2 px-3 py-3 sm:px-4">
          <p role="alert" className="text-destructive [overflow-wrap:anywhere]">
            {error ?? queryError}
          </p>
          {queryError ? (
            <Button
              size="sm"
              variant="outline"
              className="w-fit"
              onClick={() => {
                authQuery.refresh();
                managed.refresh();
              }}
            >
              <T>Retry setup status</T>
            </Button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
