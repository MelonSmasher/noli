import { AccountsRpcError, FleetRpcError, WS_METHODS, type WsRpcGroup } from "@noli/contracts";
import * as Effect from "effect/Effect";
import type { RpcGroup } from "effect/rpc";

import * as AccountStore from "./accounts/AccountStore.ts";
import { accountsViewChanges } from "./accounts/accountsView.ts";
import { FleetSecretSync } from "./fleet/FleetSecretSync.ts";
import * as FleetSync from "./fleet/FleetSync.ts";
import * as ForgeAccounts from "./forge/ForgeAccounts.ts";
import * as ManagedTools from "./managedTools/ManagedTools.ts";
import * as Mesh from "./mesh/Mesh.ts";
import * as ServerSettings from "./serverSettings.ts";

// Noli's Mesh, Fleet, Accounts and ManagedTools RPC handlers, which ws.ts spreads into its
// handler object.
export const makeNoliWsHandlers = Effect.gen(function* () {
  const mesh = yield* Mesh.Mesh;
  const fleetSync = yield* FleetSync.FleetSync;
  const accountStore = yield* AccountStore.AccountStore;
  const fleetSecretSync = yield* FleetSecretSync;
  const forgeAccounts = yield* ForgeAccounts.ForgeAccounts;
  const managedTools = yield* ManagedTools.ManagedTools;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  return {
    [WS_METHODS.meshUpdateStatus]: ({ instanceId }) => mesh.updateStatus(instanceId),
    [WS_METHODS.meshRequestUpdate]: ({ instanceId }) => mesh.requestUpdate(instanceId),
    [WS_METHODS.fleetSetGrant]: (input) => fleetSync.setGrant(input),
    [WS_METHODS.fleetResolveConflict]: (input) => fleetSync.resolveConflict(input),
    [WS_METHODS.fleetApproveKey]: ({ transport }) => fleetSync.approveKey(transport),
    [WS_METHODS.fleetSetScope]: (input) =>
      serverSettings.getSettings.pipe(
        Effect.tapError((cause) =>
          Effect.logWarning("Could not read settings for a fleet scope change", { cause }),
        ),
        Effect.mapError(() => new FleetRpcError({ reason: "storage" })),
        Effect.flatMap((shown) => fleetSync.setScope(input, shown)),
      ),
    [WS_METHODS.accountsAdd]: (input) =>
      accountStore.add(input).pipe(
        Effect.catchTags({
          AccountStorePersistError: () => Effect.fail(new AccountsRpcError({ reason: "storage" })),
        }),
      ),
    [WS_METHODS.accountsUpdate]: (input) =>
      accountStore.update(input).pipe(
        Effect.catchTags({
          AccountNotFoundError: () => Effect.fail(new AccountsRpcError({ reason: "not_found" })),
          AccountStorePersistError: () => Effect.fail(new AccountsRpcError({ reason: "storage" })),
        }),
      ),
    [WS_METHODS.accountsRemove]: ({ id }) =>
      forgeAccounts.cancelSignIn(id).pipe(
        Effect.andThen(accountStore.remove(id)),
        Effect.catchTags({
          AccountNotFoundError: () => Effect.fail(new AccountsRpcError({ reason: "not_found" })),
          AccountStorePersistError: () => Effect.fail(new AccountsRpcError({ reason: "storage" })),
        }),
      ),
    [WS_METHODS.accountsSignInStart]: ({ id }) => forgeAccounts.startSignIn(id),
    [WS_METHODS.accountsSignInWait]: ({ id }) => forgeAccounts.waitForSignIn(id),
    [WS_METHODS.accountsSignInCancel]: ({ id }) => forgeAccounts.cancelSignIn(id),
    [WS_METHODS.accountsSignInWithToken]: ({ id, token }) =>
      forgeAccounts.signInWithToken(id, token),
    [WS_METHODS.accountsForgeActing]: (input) => forgeAccounts.acting(input),
    [WS_METHODS.managedToolsState]: () => managedTools.state,
    [WS_METHODS.managedToolsCheck]: ({ tool }) => managedTools.check(tool),
    [WS_METHODS.managedToolsInstall]: (input) => managedTools.install(input),
    [WS_METHODS.managedToolsRollback]: ({ tool }) => managedTools.rollback(tool),
    [WS_METHODS.managedToolsCancel]: ({ tool }) => managedTools.cancel(tool).pipe(Effect.as({})),
    [WS_METHODS.subscribeMeshStatus]: (_input) => mesh.statusChanges,
    [WS_METHODS.subscribeFleet]: (_input) => fleetSync.view,
    [WS_METHODS.accountsList]: (_input) =>
      accountsViewChanges({
        accounts: accountStore.changes,
        fleetStatus: fleetSync.statusChanges,
        secretChanges: fleetSecretSync.changes,
        refreshRight: fleetSecretSync.refreshRight,
      }),
  } satisfies Partial<RpcGroup.HandlersFrom<RpcGroup.Rpcs<typeof WsRpcGroup>>>;
});
