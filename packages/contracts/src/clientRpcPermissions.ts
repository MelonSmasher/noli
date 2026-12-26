import * as Schema from "effect/Schema";
import { GitPreparePullRequestThreadInput, GitRunStackedActionInput } from "./git.ts";
import {
  AuthAccessReadScope,
  AuthAccessWriteScope,
  AuthEnvironmentMaintainScope,
  AuthOrchestrationOperateScope,
  AuthOrchestrationReadScope,
  AuthPreviewOperateScope,
  AuthProvidersManageScope,
  AuthSettingsWriteScope,
  AuthSourceControlWriteScope,
  AuthTerminalOperateScope,
  type AuthEnvironmentScope,
} from "./auth.ts";
import { ORCHESTRATION_V2_WS_METHODS } from "./orchestrationV2.ts";
import { WS_METHODS } from "./rpc.ts";

/** Incremental client enforcement; the server still authorizes every request. */
export const CLIENT_GUARDED_RPC_SCOPES = {
  [WS_METHODS.providerAuthRemoveMethod]: AuthProvidersManageScope,
  // An MCP sign-in stores a credential for the agent, as an account sign-in does.
  [WS_METHODS.providerMcpSignInStart]: AuthProvidersManageScope,
  [WS_METHODS.mcpGatewaySignInStart]: AuthProvidersManageScope,
  [WS_METHODS.mcpGatewaySignInComplete]: AuthProvidersManageScope,
  [WS_METHODS.mcpGatewaySignOut]: AuthProvidersManageScope,
  [WS_METHODS.providerMcpSignInComplete]: AuthProvidersManageScope,
  [WS_METHODS.previewClose]: AuthPreviewOperateScope,
  // Stopping a server signals its processes, as closing a terminal does.
  [WS_METHODS.previewStopLocalServer]: AuthTerminalOperateScope,
  [WS_METHODS.serverRunStorageCleanup]: AuthSettingsWriteScope,
  // Restarts the server, as an update does.
  [WS_METHODS.serverReclaimDatabaseSpace]: AuthEnvironmentMaintainScope,
  // Mesh is managed by whoever may manage access; the server it dials decides on its own grant.
  [WS_METHODS.meshUpdateStatus]: AuthAccessWriteScope,
  [WS_METHODS.meshRequestUpdate]: AuthAccessWriteScope,
  [WS_METHODS.subscribeMeshStatus]: AuthAccessWriteScope,
  // What this machine saw of its paired devices stays with the people at this machine.
  [WS_METHODS.subscribeMeshPresence]: AuthAccessWriteScope,
  // A live reference lets one thread's agent read another thread: the bar of running a thread.
  [WS_METHODS.threadReferencesPrepare]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadReferencesDelegate]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadReferencesActivate]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadReferencesRevoke]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadReferencesStatus]: AuthOrchestrationReadScope,
  // Mesh sessions never hold access:write, so grants and keys change only at this machine.
  [WS_METHODS.fleetSetGrant]: AuthAccessWriteScope,
  [WS_METHODS.fleetApproveKey]: AuthAccessWriteScope,
  [WS_METHODS.fleetResolveConflict]: AuthAccessWriteScope,
  [WS_METHODS.fleetSetScope]: AuthSettingsWriteScope,
  [WS_METHODS.fleetSetTargets]: AuthSettingsWriteScope,
  [WS_METHODS.fleetSetClientSettings]: AuthSettingsWriteScope,
  [WS_METHODS.subscribeFleet]: AuthAccessReadScope,
  // Accounts are a provider's credentials: a full-control controller can already run any
  // command on this machine from its terminal, so withholding them would protect nothing.
  [WS_METHODS.accountsAdd]: AuthProvidersManageScope,
  [WS_METHODS.accountsUpdate]: AuthProvidersManageScope,
  [WS_METHODS.accountsRemove]: AuthProvidersManageScope,
  [WS_METHODS.accountsSignInStart]: AuthProvidersManageScope,
  [WS_METHODS.accountsSignInWait]: AuthProvidersManageScope,
  [WS_METHODS.accountsSignInCancel]: AuthProvidersManageScope,
  [WS_METHODS.accountsSignInWithToken]: AuthProvidersManageScope,
  // Provider status already shows the signed-in identity to whoever may read orchestration.
  [WS_METHODS.accountsList]: AuthOrchestrationReadScope,
  // Replacing a binary the server runs is maintenance, as a server update is.
  [WS_METHODS.managedToolsInstall]: AuthEnvironmentMaintainScope,
  [WS_METHODS.managedToolsRollback]: AuthEnvironmentMaintainScope,
  [WS_METHODS.managedToolsCancel]: AuthEnvironmentMaintainScope,
  // A skill runs as the user inside every harness, as a provider's own tooling does.
  [WS_METHODS.skillsInstall]: AuthProvidersManageScope,
  [WS_METHODS.skillsRemove]: AuthProvidersManageScope,
  [WS_METHODS.skillsState]: AuthOrchestrationReadScope,
  [WS_METHODS.skillsDetail]: AuthOrchestrationReadScope,
  [WS_METHODS.skillsFile]: AuthOrchestrationReadScope,
  [WS_METHODS.serverCheckOtlpEndpoint]: AuthSettingsWriteScope,
  [WS_METHODS.serverCheckSecretSource]: AuthSettingsWriteScope,
  // The agent's commands can read the stored key, as they can read what a sent message names.
  [WS_METHODS.secretsStorePasted]: AuthOrchestrationOperateScope,
  // Listing models spends the stored API key, so only those who can choose a model may.
  [WS_METHODS.serverListTextGeneratorModels]: AuthSettingsWriteScope,
  [WS_METHODS.serverRefreshProviders]: AuthOrchestrationReadScope,
  [WS_METHODS.pullRequestsRunAction]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsUpdate]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsComment]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsUpdateComment]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsSubmitReview]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsReplyToThread]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsSetThreadResolution]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsSetReaction]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsSetFilesViewed]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsRequestReviewers]: AuthSourceControlWriteScope,
  [WS_METHODS.pullRequestsSetLabels]: AuthSourceControlWriteScope,
  [WS_METHODS.issuesCreate]: AuthSourceControlWriteScope,
  [WS_METHODS.issuesComment]: AuthSourceControlWriteScope,
  [WS_METHODS.issuesUpdate]: AuthSourceControlWriteScope,
  [WS_METHODS.issuesSetState]: AuthSourceControlWriteScope,
  [WS_METHODS.issuesReact]: AuthSourceControlWriteScope,
  // A tracker credential and a project's binding are settings, saved under the same grant.
  [WS_METHODS.issueTrackersConnect]: AuthSettingsWriteScope,
  [WS_METHODS.issueTrackersBindProject]: AuthSettingsWriteScope,
  // Writing a guide runs a model on this environment's providers, which reading one does not.
  [WS_METHODS.pullRequestsGenerateReviewGuide]: AuthOrchestrationOperateScope,
  [WS_METHODS.projectsCreateFromThread]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadsMoveWorkspace]: AuthOrchestrationOperateScope,
  [WS_METHODS.sourceControlCloneRepository]: AuthSourceControlWriteScope,
  [WS_METHODS.sourceControlPublishRepository]: AuthSourceControlWriteScope,
  [WS_METHODS.sourceControlStar]: AuthSourceControlWriteScope,
  [WS_METHODS.projectCloneStart]: AuthSourceControlWriteScope,
  [WS_METHODS.projectCloneCancel]: AuthSourceControlWriteScope,
  [WS_METHODS.projectCloneRetry]: AuthSourceControlWriteScope,
  [WS_METHODS.vcsPull]: AuthSourceControlWriteScope,
  [WS_METHODS.gitRunStackedAction]: AuthSourceControlWriteScope,
  [WS_METHODS.gitPreparePullRequestThread]: AuthSourceControlWriteScope,
  [WS_METHODS.vcsCreateWorktree]: AuthSourceControlWriteScope,
  [WS_METHODS.vcsRemoveWorktree]: AuthSourceControlWriteScope,
  [WS_METHODS.workspaceAddTaskFolderRepository]: AuthSourceControlWriteScope,
  // The server runs an approved layout command: approving one is running code there, as a terminal does.
  [WS_METHODS.workspaceApproveLayoutCommands]: AuthTerminalOperateScope,
  [WS_METHODS.vcsCreateRef]: AuthSourceControlWriteScope,
  [WS_METHODS.vcsSwitchRef]: AuthSourceControlWriteScope,
  [WS_METHODS.vcsInit]: AuthSourceControlWriteScope,

  // Starts an agent session on this environment that can read its logs and database.
  [WS_METHODS.serverPrepareTriage]: AuthOrchestrationOperateScope,
  [WS_METHODS.scheduledTasksUpsert]: AuthOrchestrationOperateScope,
  [WS_METHODS.scheduledTasksSetEnabled]: AuthOrchestrationOperateScope,
  [WS_METHODS.scheduledTasksDelete]: AuthOrchestrationOperateScope,
  [WS_METHODS.scheduledTasksRunNow]: AuthOrchestrationOperateScope,
  [WS_METHODS.scheduledTasksRotateWebhookToken]: AuthOrchestrationOperateScope,
  [ORCHESTRATION_V2_WS_METHODS.stopWorkflow]: AuthOrchestrationOperateScope,
  // An answer, a resume and a cancel each decide what a run's agents do next.
  [WS_METHODS.workflowsAnswer]: AuthOrchestrationOperateScope,
  [WS_METHODS.workflowsResume]: AuthOrchestrationOperateScope,
  [WS_METHODS.workflowsCancel]: AuthOrchestrationOperateScope,
  // The server runs this file: saving it is running code there, as a terminal does.
  [WS_METHODS.workflowsSaveDefinition]: AuthTerminalOperateScope,
  [WS_METHODS.workflowsDeleteDefinition]: AuthTerminalOperateScope,
  // Force stop kills agent processes, as Stop on a terminal does.
  [ORCHESTRATION_V2_WS_METHODS.forceStopThread]: AuthOrchestrationOperateScope,
  [WS_METHODS.peerLinksLink]: AuthAccessWriteScope,
  [WS_METHODS.peerLinksUnlink]: AuthAccessWriteScope,
  // A link lets every agent here reach the other environment: Settings' bar.
  [WS_METHODS.peerLinksAnswerRequest]: AuthAccessWriteScope,
  // Moving a thread ends its work here and starts it on the linked environment.
  [WS_METHODS.threadHandoffStart]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadHandoffCancel]: AuthOrchestrationOperateScope,
  [WS_METHODS.threadHandoffAdopt]: AuthOrchestrationOperateScope,
  // Send stores and sends a report from a thread's turn: the bar of running that thread.
  // Docker reads: what is on this machine's engine, as a thread's own state is.
  [WS_METHODS.dockerList]: AuthOrchestrationReadScope,
  [WS_METHODS.dockerRefreshDiskUse]: AuthOrchestrationReadScope,
  [WS_METHODS.subscribeDockerResources]: AuthOrchestrationReadScope,
  [WS_METHODS.subscribeDockerStats]: AuthOrchestrationReadScope,
  // Like answering a secret request: a held Docker call runs as a terminal could.
  [WS_METHODS.dockerAnswerApproval]: AuthTerminalOperateScope,
  // Moving, pinning and revoking decide what agents may do with a root-equivalent socket.
  [WS_METHODS.dockerPreviewAdopt]: AuthOrchestrationReadScope,
  [WS_METHODS.dockerAdopt]: AuthTerminalOperateScope,
  [WS_METHODS.dockerRelease]: AuthTerminalOperateScope,
  [WS_METHODS.dockerSetKeep]: AuthTerminalOperateScope,
  [WS_METHODS.dockerPreviewRevoke]: AuthOrchestrationReadScope,
  [WS_METHODS.dockerRevokeAccess]: AuthTerminalOperateScope,
  // Stopping and removing what agents made, as a terminal could.
  [WS_METHODS.dockerStop]: AuthTerminalOperateScope,
  [WS_METHODS.dockerStart]: AuthTerminalOperateScope,
  [WS_METHODS.dockerRestart]: AuthTerminalOperateScope,
  [WS_METHODS.dockerRemove]: AuthTerminalOperateScope,
  [WS_METHODS.dockerStopLane]: AuthTerminalOperateScope,
  [WS_METHODS.dockerStartLane]: AuthTerminalOperateScope,
  [WS_METHODS.dockerScheduleRemoval]: AuthTerminalOperateScope,
  [WS_METHODS.dockerPreviewThreadDeletion]: AuthOrchestrationReadScope,
  [WS_METHODS.dockerPreviewProjectRemoval]: AuthOrchestrationReadScope,
  // A plan token is the cleanup's authority, so previewing needs the scope applying does.
  [WS_METHODS.dockerPreviewCleanup]: AuthSettingsWriteScope,
  [WS_METHODS.dockerApplyCleanup]: AuthSettingsWriteScope,
  // Logs and volumes can hold secrets; a terminal could read them, or run the same command, anyway.
  [WS_METHODS.subscribeDockerLogs]: AuthTerminalOperateScope,
  [WS_METHODS.dockerListVolumeFiles]: AuthTerminalOperateScope,
  [WS_METHODS.dockerReadVolumeFile]: AuthTerminalOperateScope,
  [WS_METHODS.dockerCloseVolumeFiles]: AuthTerminalOperateScope,
} as const;
export type ClientGuardedRpcTag = keyof typeof CLIENT_GUARDED_RPC_SCOPES;

const decodePrepareThread = Schema.decodeUnknownSync(GitPreparePullRequestThreadInput);
const decodeStackedAction = Schema.decodeUnknownSync(GitRunStackedActionInput);

const dockerAnswer = (input: unknown): unknown =>
  typeof input === "object" && input !== null && "answer" in input ? input.answer : undefined;

const namesPairedServer = (input: unknown): boolean =>
  typeof input === "object" &&
  input !== null &&
  "instanceId" in input &&
  input.instanceId !== undefined;

const linkAnswerType = (input: unknown): unknown =>
  typeof input === "object" &&
  input !== null &&
  "answer" in input &&
  typeof input.answer === "object" &&
  input.answer !== null &&
  "type" in input.answer
    ? input.answer.type
    : undefined;

export function clientRpcRequiredScopes(
  method: string,
  input: unknown,
): readonly AuthEnvironmentScope[] {
  if (method === WS_METHODS.gitPreparePullRequestThread && input !== undefined) {
    const payload = decodePrepareThread(input);
    if (payload.mode === "worktree" && payload.threadId !== undefined)
      return [AuthSourceControlWriteScope, AuthOrchestrationOperateScope];
  }
  if (method === WS_METHODS.gitRunStackedAction && input !== undefined) {
    const payload = decodeStackedAction(input);
    if (
      payload.threadId !== undefined &&
      (payload.action === "create_pr" || payload.action === "commit_push_pr")
    )
      return [AuthSourceControlWriteScope, AuthOrchestrationReadScope];
  }
  if (method === WS_METHODS.peerLinksAnswerRequest) {
    const type = linkAnswerType(input);
    // Declining tells the agent no, as a message or Stop does: the bar of running the thread.
    if (type === "decline") return [AuthOrchestrationOperateScope];
    // Full control, which chat only lacks. The server also takes the target from the connection.
    if (type === "link-controller") return [AuthOrchestrationOperateScope, AuthSettingsWriteScope];
  }
  // Always for this project widens the project's Docker policy.
  if (method === WS_METHODS.dockerAnswerApproval && dockerAnswer(input) === "allowProject") {
    return [AuthTerminalOperateScope, AuthAccessWriteScope];
  }
  // Checking a secret source resolves a caller-named reference and applies it to providers.
  if (method === WS_METHODS.serverCheckSecretSource) {
    return [AuthSettingsWriteScope, AuthProvidersManageScope];
  }
  // Without a paired server to pass it on to, this server restarts itself: maintenance, as an
  // update asked for over Mesh is.
  if (
    (method === WS_METHODS.meshRequestUpdate || method === WS_METHODS.meshUpdateStatus) &&
    input !== undefined &&
    !namesPairedServer(input)
  ) {
    return [AuthEnvironmentMaintainScope];
  }
  return Object.hasOwn(CLIENT_GUARDED_RPC_SCOPES, method)
    ? [CLIENT_GUARDED_RPC_SCOPES[method as ClientGuardedRpcTag]]
    : [];
}
