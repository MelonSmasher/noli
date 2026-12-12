import {
  type AccountRecord,
  AuthAccessWriteScope,
  accountDriverKind,
  accountInstanceId,
  type EnvironmentId,
  ProviderDriverKind,
  type ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import { T, useGT } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { ProviderInstanceIcon } from "../components/chat/ProviderInstanceIcon";
import { Button } from "../components/ui/button";
import { m } from "../i18n/messages";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { accounts } from "../state/accounts";
import { serverEnvironment } from "../state/server";
import { useEnvironmentScope } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";
import { FirstRunBand, FirstRunNote, FirstRunRow } from "./FirstRunLayout";
import {
  clientSettleBudgetMs,
  FLEET_SIGN_IN_PATIENCE_MS,
  type FirstRunHarness,
  harnessToAddFor,
} from "./firstRunSteps.logic";

type AddState =
  | { readonly status: "adding" }
  | { readonly status: "failed"; readonly message: string };

/** Resolves true once the providers stream lists the instance, false when `signal` ends first. */
function waitForInstance(
  environmentId: EnvironmentId,
  instanceId: ProviderInstanceId,
  signal: AbortSignal,
) {
  const { promise, resolve } = Promise.withResolvers<boolean>();
  let unsubscribe: (() => void) | undefined;
  let done = false;
  const finish = (listed: boolean) => {
    if (done) return;
    done = true;
    unsubscribe?.();
    signal.removeEventListener("abort", onAbort);
    resolve(listed);
  };
  const onAbort = () => finish(false);
  if (signal.aborted) {
    finish(false);
    return promise;
  }
  signal.addEventListener("abort", onAbort);
  unsubscribe = appAtomRegistry.subscribe(
    serverEnvironment.providersValueAtom(environmentId),
    (providers: ReadonlyArray<ServerProvider> | null) => {
      if (providers?.some((provider) => provider.instanceId === instanceId)) finish(true);
    },
    { immediate: true },
  );
  if (done) unsubscribe();
  return promise;
}

/**
 * Accounts for the harnesses this machine has none of. Adding one creates its account; its
 * instance then appears with the agents below, which install the client and run the sign-in.
 * Accounts another machine shared wait for their sealed sign-in instead of a new one.
 */
export function AccountsStep({
  environmentId,
  toAdd,
  waiting,
  setupDriver,
  onAccountAdded,
  onImportSourceEnabled,
  addedHere,
}: {
  readonly environmentId: EnvironmentId;
  readonly toAdd: ReadonlyArray<FirstRunHarness>;
  readonly waiting: ReadonlyArray<AccountRecord>;
  // A harness `/welcome?setup=` asked for, added once on arrival.
  readonly setupDriver: string | undefined;
  readonly onAccountAdded: (account: AccountRecord) => void;
  // The project scan reads only agents that are on; a new Claude or Codex account can find more.
  readonly onImportSourceEnabled: () => void;
  readonly addedHere: ReadonlySet<string>;
}) {
  const gt = useGT();
  const addAccount = useAtomCommand(accounts.add, { reportFailure: false });
  const canAdd = useEnvironmentScope(environmentId, AuthAccessWriteScope);
  const [adding, setAdding] = useState<ReadonlyMap<string, AddState>>(() => new Map());
  const [patienceOver, setPatienceOver] = useState(false);
  const controllersRef = useRef(new Set<AbortController>());

  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- ends the waits on the providers stream when the page unmounts
  useEffect(() => {
    const controllers = controllersRef.current;
    return () => {
      for (const controller of controllers) controller.abort();
    };
  }, []);

  const hasWaiting = waiting.length > 0;
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- time-based: a shared sign-in that has not arrived after two minutes is worth signing in here instead
  useEffect(() => {
    if (!hasWaiting || patienceOver) return;
    const timer = setTimeout(() => setPatienceOver(true), FLEET_SIGN_IN_PATIENCE_MS);
    return () => clearTimeout(timer);
  }, [hasWaiting, patienceOver]);

  const setAddState = (driver: string, state: AddState | null) =>
    setAdding((current) => {
      const next = new Map(current);
      if (state === null) next.delete(driver);
      else next.set(driver, state);
      return next;
    });

  const add = async (harness: FirstRunHarness) => {
    if (adding.get(harness.driver)?.status === "adding") return;
    setAddState(harness.driver, { status: "adding" });
    const result = await addAccount({ environmentId, input: { kind: harness.kind } });
    if (result._tag !== "Success") {
      if (isAtomCommandInterrupted(result)) {
        setAddState(harness.driver, null);
        return;
      }
      const cause = squashAtomCommandFailure(result);
      setAddState(harness.driver, {
        status: "failed",
        message:
          cause instanceof Error
            ? (thrownErrorMessage(cause, m) ?? cause.message)
            : gt`Could not add the account.`,
      });
      return;
    }
    onAccountAdded(result.value);
    const controller = new AbortController();
    controllersRef.current.add(controller);
    const listed = await waitForInstance(
      environmentId,
      accountInstanceId(result.value.id),
      AbortSignal.any([controller.signal, AbortSignal.timeout(clientSettleBudgetMs(harness.tool))]),
    );
    controllersRef.current.delete(controller);
    if (controller.signal.aborted) return;
    if (listed && (harness.driver === "claudeAgent" || harness.driver === "codex")) {
      onImportSourceEnabled();
    }
    setAddState(
      harness.driver,
      listed
        ? null
        : {
            status: "failed",
            message: gt`${{ agent: harness.name }} did not start in time. Check it in Settings → Providers.`,
          },
    );
  };

  const requested = harnessToAddFor(setupDriver, toAdd);
  const requestHandledRef = useRef(false);
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- adds the account a provider setup link asked for, once the provider list shows the harness has none
  useEffect(() => {
    if (requestHandledRef.current || requested === null || !canAdd) return;
    requestHandledRef.current = true;
    void add(requested);
  });

  if (toAdd.length === 0 && waiting.length === 0) return null;

  return (
    <FirstRunBand title={gt`Accounts`}>
      {toAdd.map((harness) => {
        const state = adding.get(harness.driver);
        return (
          <FirstRunRow
            key={harness.driver}
            icon={
              <ProviderInstanceIcon
                driverKind={ProviderDriverKind.make(harness.driver)}
                displayName={harness.name}
                iconClassName="size-[18px]"
              />
            }
            title={harness.name}
            detail={
              state?.status === "failed" ? (
                <span className="text-destructive">{state.message}</span>
              ) : state?.status === "adding" ? (
                <>
                  {gt`Adding the account…`}
                  {harness.driver === "antigravity" ? (
                    <span className="block">
                      {gt`Starting Antigravity for the first time takes about a minute.`}
                    </span>
                  ) : null}
                </>
              ) : (
                gt`No account yet`
              )
            }
            trailing={
              <Button
                size="xs"
                variant="outline"
                aria-label={gt`Add ${{ agent: harness.name }} account`}
                disabled={!canAdd || state?.status === "adding"}
                onClick={() => void add(harness)}
              >
                <T>Add account</T>
              </Button>
            }
          />
        );
      })}
      {waiting.map((account) => {
        const driver = accountDriverKind(account.kind);
        return (
          <FirstRunRow
            key={account.id}
            icon={
              driver === undefined ? null : (
                <ProviderInstanceIcon
                  driverKind={driver}
                  displayName={account.label}
                  iconClassName="size-[18px]"
                />
              )
            }
            title={account.label}
            detail={
              patienceOver
                ? gt`Shared from your fleet. Its sign-in has not arrived yet, so you can sign in here instead.`
                : gt`Shared from your fleet, waiting for its sign-in`
            }
          />
        );
      })}
      {canAdd || toAdd.length === 0 ? null : (
        <FirstRunNote>{gt`This connection cannot add accounts.`}</FirstRunNote>
      )}
      {addedHere.size > 0 ? (
        <FirstRunNote>{gt`Each account you add signs in under Agents below.`}</FirstRunNote>
      ) : null}
    </FirstRunBand>
  );
}
