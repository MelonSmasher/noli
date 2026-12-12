import { useAtomValue } from "@effect/atom-react";
import {
  type AccountRecord,
  type EnvironmentId,
  isManagedDriverAllowed,
  type ManagedToolKey,
  type ProviderInstanceId,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useState } from "react";

import { useLocalStorage } from "../hooks/useLocalStorage";
import { fleet } from "../mesh/fleet";
import { meshStatusAtomFor } from "../mesh/state";
import { welcomeAgentState } from "../onboarding/welcomePage.logic";
import { accounts } from "../state/accounts";
import { useEnvironmentQuery } from "../state/query";
import { serverEnvironment } from "../state/server";
import { useEnvironments } from "../state/environments";
import { managedToolsStateAtom } from "../updates/useManagedTool";
import { AccountsStep } from "./AccountsStep";
import { ClientsStep } from "./ClientsStep";
import { FirstRunNote } from "./FirstRunLayout";
import {
  clientRows,
  harnessesToAdd,
  meshStep,
  NO_FIRST_RUN_CHOICES,
  waitingFleetAccounts,
} from "./firstRunSteps.logic";
import { firstRunChoicesKey, StoredFirstRunChoices } from "./firstRunState";
import { MeshStep } from "./MeshStep";

const NO_ACCOUNTS: ReadonlyArray<AccountRecord> = [];

/**
 * The first run's steps above the Welcome page's agents: this machine on Noli Mesh, the clients
 * it runs, and an account for each harness it has none of. Each step is derived from server
 * state; only skipping Mesh and the tool choices are kept, per client.
 */
export function FirstRunSteps({
  environmentId,
  isPrimary,
  setupInstanceId,
  onImportSourceEnabled,
}: {
  readonly environmentId: EnvironmentId;
  readonly isPrimary: boolean;
  readonly setupInstanceId: ProviderInstanceId | undefined;
  // The project scan reads only agents that are on; a new Claude or Codex account can find more.
  readonly onImportSourceEnabled: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const serverConfig = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const providers = useAtomValue(serverEnvironment.providersValueAtom(environmentId));
  const meshStatus = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(isPrimary ? environmentId : null)),
    () => null,
  );
  const fleetView = AsyncResult.getOrElse(
    useAtomValue(fleet.view({ environmentId, input: {} })),
    () => null,
  );
  const accountList =
    AsyncResult.getOrElse(useAtomValue(accounts.list({ environmentId, input: {} })), () => null)
      ?.accounts ?? NO_ACCOUNTS;
  const { environments } = useEnvironments();
  const managedTools =
    environments.find((environment) => environment.environmentId === environmentId)?.serverConfig
      ?.environment.capabilities.managedTools === true;
  const tools = useEnvironmentQuery(
    managedTools ? managedToolsStateAtom(environmentId) : null,
    messages,
  ).data;
  const [stored, store] = useLocalStorage(
    firstRunChoicesKey(environmentId),
    null,
    StoredFirstRunChoices,
  );
  const choices = stored ?? NO_FIRST_RUN_CHOICES;
  const [addedHere, setAddedHere] = useState<ReadonlySet<string>>(() => new Set());

  const mesh = meshStep(meshStatus, isPrimary, choices);
  const clients = clientRows(tools ?? null, accountList, choices);
  const toAdd = harnessesToAdd(providers, (driver) =>
    isManagedDriverAllowed(serverConfig?.managedPolicy, driver),
  );
  const waiting = waitingFleetAccounts(
    accountList,
    (fleetView?.status.group ?? null) !== null,
    addedHere,
  );
  const antigravityStarting = (providers ?? []).some(
    (provider) =>
      provider.driver === "antigravity" &&
      welcomeAgentState(provider, serverConfig?.settings) === "checking",
  );

  const setToolSelected = (tool: ManagedToolKey, selected: boolean) =>
    store({ ...choices, tools: { ...choices.tools, [tool]: selected } });

  const showsSteps =
    mesh !== null ||
    clients.length > 0 ||
    toAdd.length > 0 ||
    waiting.length > 0 ||
    antigravityStarting;

  return (
    // Stays mounted while empty, so an account add that is still waiting keeps its page.
    <div className={showsSteps ? "mb-10 border-t border-border/60" : undefined}>
      {mesh !== null && meshStatus !== null ? (
        <MeshStep
          status={meshStatus}
          phase={mesh.phase}
          skipped={mesh.skipped}
          onSkippedChange={(meshSkipped) => store({ ...choices, meshSkipped })}
        />
      ) : null}
      {clients.length > 0 ? (
        <ClientsStep
          environmentId={environmentId}
          rows={clients}
          onSelectedChange={setToolSelected}
        />
      ) : null}
      <AccountsStep
        environmentId={environmentId}
        toAdd={toAdd}
        waiting={waiting}
        setupDriver={setupInstanceId}
        addedHere={addedHere}
        onAccountAdded={(account) => setAddedHere((current) => new Set(current).add(account.id))}
        onImportSourceEnabled={onImportSourceEnabled}
      />
      {antigravityStarting ? (
        <div className="py-2">
          <FirstRunNote>
            {gt`Starting Antigravity for the first time takes about a minute.`}
          </FirstRunNote>
        </div>
      ) : null}
    </div>
  );
}
