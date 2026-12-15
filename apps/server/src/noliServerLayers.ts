import * as Layer from "effect/Layer";

import * as AccountRefresher from "./accounts/AccountRefresher.ts";
import * as AccountSignIn from "./accounts/AccountSignIn.ts";
import * as AccountStore from "./accounts/AccountStore.ts";
import * as ServerSecretStore from "./auth/ServerSecretStore.ts";
import * as FleetAccounts from "./fleet/FleetAccounts.ts";
import * as FleetDatabase from "./fleet/FleetDatabase.ts";
import * as FleetHttp from "./fleet/http.ts";
import * as FleetIdentity from "./fleet/FleetIdentity.ts";
import * as FleetJournal from "./fleet/FleetJournal.ts";
import * as FleetMembers from "./fleet/FleetMembers.ts";
import * as FleetPolicy from "./fleet/FleetPolicy.ts";
import * as FleetSecrets from "./fleet/FleetSecrets.ts";
import * as FleetSecretSync from "./fleet/FleetSecretSync.ts";
import * as FleetSync from "./fleet/FleetSync.ts";
import * as FleetUsageReadings from "./fleet/FleetUsageReadings.ts";
import * as HarnessCredentialMaterializer from "./fleet/harnessCredentialMaterializer.ts";
import * as ForgeAccounts from "./forge/ForgeAccounts.ts";
import * as ForgeGitCredentials from "./forge/ForgeGitCredentials.ts";
import * as ForgeProfiles from "./forge/ForgeProfiles.ts";
import * as ManagedTools from "./managedTools/ManagedTools.ts";
import * as OrchestratorMcpService from "./mcp/OrchestratorMcpService.ts";
import * as MeshHttp from "./mesh/http.ts";
import * as Mesh from "./mesh/Mesh.ts";
import * as MeshControl from "./mesh/MeshControl.ts";
import * as MeshForward from "./mesh/MeshForward.ts";
import * as MeshHelper from "./mesh/MeshHelper.ts";
import * as MeshIngress from "./mesh/MeshIngress.ts";
import * as MeshPaths from "./mesh/MeshPaths.ts";
import * as MeshPresence from "./mesh/MeshPresence.ts";
import * as MeshSessions from "./mesh/MeshSessions.ts";
import * as MeshSsh from "./mesh/MeshSsh.ts";
import * as ProjectStore from "./orchestration-v2/ProjectStore.ts";
import * as ProviderAdapterRegistry from "./orchestration-v2/ProviderAdapterRegistry.ts";
import * as AgentInstructions from "./provider/AgentInstructions.ts";
import * as CodexTokenSharingRetirement from "./provider/CodexTokenSharingRetirement.ts";
import * as ProviderHostLive from "./provider/ProviderHostLive.ts";
import * as AccountResolver from "./routing/AccountResolver.ts";
import * as Prices from "./routing/prices.ts";
import * as ReferenceStore from "./references/ReferenceStore.ts";
import * as ThreadReferenceHost from "./references/ThreadReferenceHost.ts";
import * as ThreadReferences from "./references/ThreadReferences.ts";
import * as UserService from "./service/UserService.ts";
import * as Skills from "./skills/Skills.ts";
import * as HeadlessUpdate from "./update/HeadlessUpdate.ts";
import * as FleetUsage from "./usageLedger/FleetUsage.ts";
import * as LedgerUsage from "./usageLedger/LedgerUsage.ts";
import * as ThreadStats from "./threadStats/ThreadStats.ts";
import * as UsageLedger from "./usageLedger/UsageLedger.ts";
import * as UsageSettlement from "./usageLedger/UsageSettlement.ts";

// Noli's layers, which server.ts provides from single hook lines. Layers memoize by reference,
// so each constant here is the one instance every hook shares, and each hook keeps its place
// in server.ts's provide order.

// The fleet journal keeps its own SQLite file; settings show its replicated values.
export const layerFleetPolicy = FleetPolicy.layer.pipe(
  Layer.provideMerge(FleetJournal.layer),
  Layer.provideMerge(FleetDatabase.layer),
  Layer.provideMerge(FleetSecrets.layer),
  Layer.provideMerge(FleetIdentity.layer),
  Layer.provide(ServerSecretStore.layer),
);

// The local policy store alone, for CLI commands that read or write settings: fleet.sqlite and
// this machine's identity, with no replication, peers or sealing keys.
export const layerFleetPolicyStore = FleetPolicy.layer.pipe(
  Layer.provideMerge(FleetJournal.layer),
  Layer.provideMerge(FleetDatabase.layer),
  Layer.provideMerge(FleetIdentity.layer),
  Layer.provide(ServerSecretStore.layer),
);

// Account records share the journal and its membership; the account store lays them over its file.
// Their credentials travel sealed beside them, for the replica worker and the account store alike,
// and ledger rows of machines that share usage beside both.
const layerFleetAccounts = FleetUsageReadings.layer.pipe(
  Layer.provideMerge(FleetSecretSync.layer),
  Layer.provideMerge(FleetMembers.layer),
  Layer.provideMerge(FleetUsage.layer),
  Layer.provideMerge(FleetAccounts.layer),
  Layer.provideMerge(layerFleetPolicy),
  Layer.provide(ServerSecretStore.layer),
);

// One helper per home: its control socket, and the ingress it hands paired controllers to,
// which records what it sees of them.
export const layerMeshTransport = Layer.mergeAll(MeshControl.layer, MeshIngress.layer).pipe(
  Layer.provideMerge(MeshPresence.layer),
  Layer.provideMerge(MeshPaths.layer),
);

// Above the auth layer in every pipe: a controller's session is issued by the same session store.
// Peer links reach paired servers through the same forward ports.
const layerMesh = Mesh.layer.pipe(
  Layer.provideMerge(MeshSsh.layer),
  Layer.provideMerge(MeshSessions.layer),
  Layer.provideMerge(MeshForward.layer),
  Layer.provideMerge(layerMeshTransport),
);

// Text generation picks its account through the router.
export const provideRouting = Layer.provide(AccountResolver.layer);

// One settlement lane: the worker delivers what the thread statistics read as provisional.
const layerUsageSettlement = UsageSettlement.layer.pipe(
  Layer.provide(UsageLedger.layer),
  Layer.provide(Prices.layer),
);

/**
 * The settlement lane's worker. It reads the event log's position, so the server provides it the
 * orchestration's own event sink (`RuntimeLayer.layerEventSink`, memoized to the same instance).
 */
export const layerUsageSettlementWorker = UsageSettlement.layerWorker.pipe(
  Layer.provide(layerUsageSettlement),
);

export const layerServices = Layer.mergeAll(
  ManagedTools.layer,
  AccountSignIn.layer,
  CodexTokenSharingRetirement.layer,
  // Writes renewed sign-ins through the provider host, so the account's generation follows and
  // the fleet gets the renewal.
  AccountRefresher.layer.pipe(Layer.provide(ProviderHostLive.layer)),
  ForgeAccounts.layer,
  HarnessCredentialMaterializer.layer.pipe(Layer.provide(ProviderHostLive.layer)),
  AgentInstructions.layer,
  Skills.layer,
  // Prices read the benchmark snapshot the routing leaves keep fresh.
  UsageLedger.layerWorker.pipe(Layer.provide(UsageLedger.layer), Layer.provide(Prices.layer)),
  ThreadStats.layer.pipe(Layer.provide(layerUsageSettlement), Layer.provide(Prices.layer)),
  LedgerUsage.layer,
);

// Between the server environment and auth.
export const provideFleetAndMesh = <A, E, R>(self: Layer.Layer<A, E, R>) =>
  self.pipe(
    // The replica route asks for the worker per request, and builds it over these accounts, so
    // both live in the server's context.
    Layer.provideMerge(FleetSync.layer.pipe(Layer.provideMerge(layerFleetAccounts))),
    Layer.provideMerge(layerMesh),
  );

// Between the asset layers and the server secret store, given the server's settings and
// persistence layers.
export const provideAccountsAndForge = <SOut, SE, SIn>(
  settingsAndPersistence: Layer.Layer<SOut, SE, SIn>,
) => {
  // Above forge reach and the drivers, which bind through it, and built before them, so the
  // project lookup is in place when the binder reads it. The server's own git calls get the
  // bound accounts' credential helpers.
  const layerForgeGitCredentials = ForgeGitCredentials.layerServerGitCredentials.pipe(
    Layer.provideMerge(ForgeProfiles.layer),
    Layer.provideMerge(ForgeProfiles.layerProjectLookup.pipe(Layer.provide(ProjectStore.layer))),
    Layer.provide(settingsAndPersistence),
  );
  return <A, E, R>(self: Layer.Layer<A, E, R>) =>
    self.pipe(
      // Accounts project to provider instances and terminals, and remove their vault entries.
      Layer.provideMerge(AccountStore.layer.pipe(Layer.provide(layerFleetAccounts))),
      Layer.provideMerge(layerForgeGitCredentials),
    );
};

// Last in the core dependencies. The managed-tool store and its shared state: drivers,
// terminals, source control and the managed-tools service all lease from the one store.
export const provideManagedToolStore = Layer.provideMerge(ManagedTools.layerShared);

// A paired controller's `/api/mesh/update`, which starts the update it asks for.
export const layerHeadlessUpdate = HeadlessUpdate.layer().pipe(Layer.provide(UserService.layer));

export const layerRoutes = Layer.mergeAll(MeshHttp.layerRoutes, FleetHttp.layer);

// Live thread references, provided with the routes, where threads and `/mcp`'s reads exist. The
// grants live in the fleet database; other machines reach them through the helper's context socket.
export const layerThreadReferences = ThreadReferences.layerWithIngress.pipe(
  Layer.provide(ReferenceStore.layer),
  Layer.provide(
    ThreadReferenceHost.layer.pipe(
      Layer.provide(OrchestratorMcpService.layer),
      Layer.provide(ProviderAdapterRegistry.layerFromProviderInstanceRegistry),
    ),
  ),
);

export const layerMeshHelper = MeshHelper.layer.pipe(Layer.provide(MeshPaths.layer));
