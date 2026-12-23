import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, ManagedToolKey } from "@noli/contracts";
import { Atom } from "effect/reactivity";
import { useMessages } from "gt-react";

import { environmentAtomList } from "../state/environmentAtomList";
import { useEnvironmentQuery } from "../state/query";
import { serverEnvironment } from "../state/server";
import { managedToolGroups } from "./managedTools.logic";

/** One machine's managed-tools state; the subscription ends once nothing reads it. */
export const managedToolsStateAtom = (environmentId: EnvironmentId, includeSourceControl = false) =>
  serverEnvironment.managedToolsState({
    environmentId,
    input: includeSourceControl ? { includeSourceControl: true } : {},
  });

// Each family drops its subscription once nothing shows it (`idleTtlMs: 0`).
export const managedToolsStatesAtom = environmentAtomList(
  "web-managed-tools-states",
  (environmentId) =>
    Atom.make((get) =>
      get(
        managedToolsStateAtom(
          environmentId,
          get(serverEnvironment.configValueAtom(environmentId))?.environment?.capabilities
            .managedSourceControl === true,
        ),
      ),
    ),
);
// Install, rollback and cancel all need `environment:maintain`.
export const managedToolsMaintainAtom = environmentAtomList(
  "web-managed-tools-maintain",
  serverEnvironment.installManagedTool.permissionAtom,
);
/**
 * One machine's row for one managed tool, as Settings → About → Tools shows it: its release, the
 * offer this machine published, and a running or failed install. `row` is null while the state
 * loads and where the tool is not supported.
 */
export function useManagedTool(environmentId: EnvironmentId, tool: ManagedToolKey | null) {
  const messages = useMessages();
  const query = useEnvironmentQuery(
    tool === null ? null : managedToolsStateAtom(environmentId),
    messages,
  );
  // Install and cancel need `environment:maintain`.
  const canMaintain = useAtomValue(
    serverEnvironment.installManagedTool.permissionAtom(environmentId),
  );
  const status = query.data?.tools.find((candidate) => candidate.tool === tool) ?? null;
  const row =
    status === null
      ? null
      : (managedToolGroups(
          [
            {
              environmentId,
              label: "",
              state: { automaticChecks: false, tools: [status] },
              canMaintain,
            },
          ],
          messages,
        )[0]?.rows[0] ?? null);
  return { status, row, error: query.error, refresh: query.refresh };
}
