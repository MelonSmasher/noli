import {
  AuthEnvironmentMaintainScope,
  type EnvironmentId,
  type ManagedToolKey,
} from "@noli/contracts";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import { T, useGT, useMessages } from "gt-react";
import { useState } from "react";

import { Button } from "../components/ui/button";
import { Checkbox } from "../components/ui/checkbox";
import { m } from "../i18n/messages";
import { randomUUID } from "../lib/utils";
import { serverEnvironment } from "../state/server";
import { useEnvironmentScope } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";
import { managedToolProgressLabel } from "../updates/managedTools.logic";
import { FirstRunBand, FirstRunNote, FirstRunRow } from "./FirstRunLayout";
import { clientsToInstall, type FirstRunClientRow } from "./firstRunSteps.logic";

const QUIET = { reportFailure: false, reportDefect: false } as const;

/**
 * The clients this machine runs agents and forges with. Install starts one install per selected
 * tool at once; the server probes every agent of a tool once its install finishes, so nothing
 * here asks for a refresh.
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
  const canMaintain = useEnvironmentScope(environmentId, AuthEnvironmentMaintainScope);
  const [starting, setStarting] = useState<ReadonlySet<ManagedToolKey>>(() => new Set());
  const [errors, setErrors] = useState<ReadonlyMap<ManagedToolKey, string>>(() => new Map());
  const toInstall = clientsToInstall(rows).filter((row) => !starting.has(row.tool));

  const setError = (tool: ManagedToolKey, message: string | null) =>
    setErrors((current) => {
      const next = new Map(current);
      if (message === null) next.delete(tool);
      else next.set(tool, message);
      return next;
    });
  const setStartingTool = (tool: ManagedToolKey, on: boolean) =>
    setStarting((current) => {
      const next = new Set(current);
      if (on) next.add(tool);
      else next.delete(tool);
      return next;
    });

  const install = async (row: FirstRunClientRow) => {
    setError(row.tool, null);
    if (row.offerId === null) {
      setError(
        row.tool,
        row.checkError ??
          gt`No release of ${{ agent: row.label }} is available. Check for updates in Settings → About → Tools.`,
      );
      return;
    }
    setStartingTool(row.tool, true);
    const result = await installTool({
      environmentId,
      input: { tool: row.tool, offerId: row.offerId, operationId: randomUUID() },
    });
    setStartingTool(row.tool, false);
    if (result._tag === "Success" || isAtomCommandInterrupted(result)) return;
    const cause = squashAtomCommandFailure(result);
    setError(
      row.tool,
      cause instanceof Error
        ? (thrownErrorMessage(cause, m) ?? cause.message)
        : gt`Could not install.`,
    );
  };

  const detailOf = (row: FirstRunClientRow) => {
    const error = errors.get(row.tool);
    if (error !== undefined) return <span className="text-destructive">{error}</span>;
    if (row.running !== null) return managedToolProgressLabel(row.running, messages);
    if (starting.has(row.tool)) return gt`Installing…`;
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
