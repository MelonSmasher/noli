import {
  AuthEnvironmentMaintainScope,
  type EnvironmentId,
  type ManagedToolKey,
} from "@noli/contracts";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  type AtomCommandResult,
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import { T, useGT, useMessages } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { Button } from "../components/ui/button";
import { Checkbox } from "../components/ui/checkbox";
import { m } from "../i18n/messages";
import { randomUUID } from "../lib/utils";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { serverEnvironment } from "../state/server";
import { useEnvironmentScope } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";
import { waitForQuerySettled } from "../state/waitForQuerySettled";
import { managedToolProgressLabel } from "../updates/managedTools.logic";
import { managedToolsStateAtom } from "../updates/useManagedTool";
import { FirstRunBand, FirstRunNote, FirstRunRow } from "./FirstRunLayout";
import {
  awaitsReleaseCheck,
  clientsToInstall,
  type FirstRunClientRow,
  releaseCheckAnswered,
} from "./firstRunSteps.logic";

const QUIET = { reportFailure: false, reportDefect: false } as const;

/**
 * The clients this machine runs agents and forges with. Install starts one install per selected
 * tool at once; the server probes every agent of a tool once its install finishes, so nothing
 * here asks for a refresh. A tool whose release check has not answered yet is checked first and
 * installs once the check finds its release.
 */
export function ClientsStep({
  environmentId,
  rows,
  onSelectedChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly rows: ReadonlyArray<FirstRunClientRow>;
  readonly onSelectedChange: (tool: ManagedToolKey, selected: boolean) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const installTool = useAtomCommand(serverEnvironment.installManagedTool, QUIET);
  const checkTools = useAtomCommand(serverEnvironment.checkManagedTools, QUIET);
  const canMaintain = useEnvironmentScope(environmentId, AuthEnvironmentMaintainScope);
  const [pending, setPending] = useState<ReadonlyMap<ManagedToolKey, "checking" | "installing">>(
    () => new Map(),
  );
  const [errors, setErrors] = useState<ReadonlyMap<ManagedToolKey, string>>(() => new Map());
  const controllersRef = useRef(new Set<AbortController>());
  const toInstall = clientsToInstall(rows).filter((row) => !pending.has(row.tool));

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- ends the waits on the managed-tools state when the page unmounts
  useEffect(() => {
    const controllers = controllersRef.current;
    return () => {
      for (const controller of controllers) controller.abort();
    };
  }, []);

  const setError = (tool: ManagedToolKey, message: string | null) =>
    setErrors((current) => {
      const next = new Map(current);
      if (message === null) next.delete(tool);
      else next.set(tool, message);
      return next;
    });
  const setPendingTool = (tool: ManagedToolKey, step: "checking" | "installing" | null) =>
    setPending((current) => {
      const next = new Map(current);
      if (step === null) next.delete(tool);
      else next.set(tool, step);
      return next;
    });
  const noRelease = (row: FirstRunClientRow) =>
    gt`No release of ${{ agent: row.label }} is available. Check for updates in Settings → About → Tools.`;
  // Null once the command went through or was interrupted.
  const failureMessage = (result: AtomCommandResult<unknown, unknown>) => {
    if (result._tag === "Success" || isAtomCommandInterrupted(result)) return null;
    const cause = squashAtomCommandFailure(result);
    return cause instanceof Error
      ? (thrownErrorMessage(cause, m) ?? cause.message)
      : gt`Could not install.`;
  };

  /**
   * Asks the server to check the tool, unless a check is running, and waits on the managed-tools
   * state until that check answers. Resolves with the release it found, or null once the row
   * shows why there is none or the page closed.
   */
  const findRelease = async (row: FirstRunClientRow) => {
    setPendingTool(row.tool, "checking");
    if (!row.checking) {
      const result = await checkTools({ environmentId, input: { tool: row.tool } });
      if (result._tag !== "Success") {
        setPendingTool(row.tool, null);
        setError(row.tool, failureMessage(result));
        return null;
      }
    }
    const controller = new AbortController();
    controllersRef.current.add(controller);
    const status = await waitForQuerySettled({
      registry: appAtomRegistry,
      atom: managedToolsStateAtom(environmentId),
      settle: (state) => {
        if (state === null) return undefined;
        const current = state.tools.find((entry) => entry.tool === row.tool);
        return releaseCheckAnswered(current, row.checkedAt) ? (current ?? null) : undefined;
      },
      signal: controller.signal,
    });
    controllersRef.current.delete(controller);
    if (controller.signal.aborted) return null;
    const offerId = status?.offer?.id ?? null;
    if (offerId === null) {
      setPendingTool(row.tool, null);
      setError(row.tool, status?.checkError ?? noRelease(row));
    }
    return offerId;
  };

  const install = async (row: FirstRunClientRow) => {
    setError(row.tool, null);
    let offerId = row.offerId;
    if (offerId === null) {
      if (!awaitsReleaseCheck(row)) {
        setError(row.tool, row.checkError ?? noRelease(row));
        return;
      }
      offerId = await findRelease(row);
      if (offerId === null) return;
    }
    setPendingTool(row.tool, "installing");
    const result = await installTool({
      environmentId,
      input: { tool: row.tool, offerId, operationId: randomUUID() },
    });
    setPendingTool(row.tool, null);
    setError(row.tool, failureMessage(result));
  };

  const detailOf = (row: FirstRunClientRow) => {
    const error = errors.get(row.tool);
    if (error !== undefined) return <span className="text-destructive">{error}</span>;
    if (row.running !== null) return managedToolProgressLabel(row.running, messages);
    const step = pending.get(row.tool);
    if (step === "checking") return gt`Checking for updates…`;
    if (step === "installing") return gt`Installing…`;
    if (row.version !== null) return gt`Installed · ${{ version: row.version }}`;
    if (row.failed !== null) {
      return (
        <span className="text-destructive">
          {row.failed.message ?? gt`The install did not finish. Check for updates and try again.`}
        </span>
      );
    }
    return row.selected ? gt`Not installed` : gt`Skipped`;
  };

  return (
    <FirstRunBand title={gt`Tools`}>
      {rows.map((row) => (
        <FirstRunRow
          key={row.tool}
          icon={
            <Checkbox
              aria-label={gt`Install ${{ tool: row.label }}`}
              checked={row.selected || row.version !== null}
              disabled={row.version !== null || row.running !== null}
              onCheckedChange={(checked) => onSelectedChange(row.tool, checked === true)}
            />
          }
          title={row.label}
          detail={
            <>
              {detailOf(row)}
              {row.tool === "antigravity" && row.selected && row.version === null ? (
                <span className="block">
                  {gt`Starting Antigravity for the first time takes about a minute.`}
                </span>
              ) : null}
            </>
          }
        />
      ))}
      {canMaintain ? null : (
        <FirstRunNote>{gt`This connection cannot install tools.`}</FirstRunNote>
      )}
      <div className="flex justify-end pt-2">
        <Button
          size="sm"
          variant="outline"
          disabled={!canMaintain || toInstall.length === 0}
          onClick={() => {
            for (const row of toInstall) void install(row);
          }}
        >
          <T>Install selected</T>
        </Button>
      </div>
    </FirstRunBand>
  );
}
