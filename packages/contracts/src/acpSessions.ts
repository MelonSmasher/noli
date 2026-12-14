import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { NonBlankString, ProjectId, ThreadId, TrimmedNonEmptyString } from "./baseSchemas.ts";
import { ProviderOptionDescriptor } from "./model.ts";
import { ProviderInstanceId } from "./providerInstance.ts";

const AcpUrl = Schema.String.check(Schema.isMaxLength(2_048));
const AcpProbeText = TrimmedNonEmptyString.check(Schema.isMaxLength(256));
const AcpProbeDescription = Schema.NullOr(Schema.String.check(Schema.isMaxLength(1_024)));

export const AcpProbeAuthMethod = Schema.Struct({
  id: AcpProbeText,
  name: AcpProbeText,
  description: AcpProbeDescription,
  type: Schema.Literals(["agent", "env_var", "terminal"]),
  command: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(2_048))),
  envVarNames: Schema.optionalKey(Schema.Array(AcpProbeText).check(Schema.isMaxLength(16))),
  link: Schema.optionalKey(AcpUrl),
});
export type AcpProbeAuthMethod = typeof AcpProbeAuthMethod.Type;

const AcpSessionId = TrimmedNonEmptyString.check(Schema.isMaxLength(1_024));
const AcpSessionPath = NonBlankString.check(Schema.isMaxLength(4_096));

export const AcpSession = Schema.Struct({
  sessionId: AcpSessionId,
  cwd: AcpSessionPath,
  additionalDirectories: Schema.Array(AcpSessionPath).check(Schema.isMaxLength(32)),
  title: Schema.NullOr(Schema.String.check(Schema.isMaxLength(1_024))),
  updatedAt: Schema.NullOr(Schema.String.check(Schema.isMaxLength(128))),
  importedThreadId: Schema.NullOr(ThreadId),
  /** The imported thread still lacks the session's history, so importing again copies it. */
  nativeHistoryPending: Schema.optionalKey(Schema.Boolean),
});
export type AcpSession = typeof AcpSession.Type;

// ACP cursors are opaque; agents may encode the pages they already returned in them.
export const ACP_SESSION_CURSOR_MAX_LENGTH = 65_536;
export const ACP_LEGACY_SESSION_CURSOR_MAX_LENGTH = 2_048;
const AcpSessionCursor = Schema.String.check(Schema.isMaxLength(ACP_SESSION_CURSOR_MAX_LENGTH));

export const AcpListSessionsInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
  cursor: Schema.optionalKey(AcpSessionCursor),
});
export type AcpListSessionsInput = typeof AcpListSessionsInput.Type;

export const AcpListSessionsResult = Schema.Struct({
  sessions: Schema.Array(AcpSession).check(Schema.isMaxLength(256)),
  // Clients built before `longNextCursor` reject a longer `nextCursor`, so it carries those instead.
  nextCursor: Schema.NullOr(
    Schema.String.check(Schema.isMaxLength(ACP_LEGACY_SESSION_CURSOR_MAX_LENGTH)),
  ),
  longNextCursor: Schema.optionalKey(AcpSessionCursor),
  canLoad: Schema.Boolean,
  canResume: Schema.Boolean,
  canDelete: Schema.Boolean,
});
export type AcpListSessionsResult = typeof AcpListSessionsResult.Type;

export const AcpImportSessionInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
  sessionId: AcpSessionId,
  title: Schema.optionalKey(Schema.NullOr(TrimmedNonEmptyString.check(Schema.isMaxLength(1_024)))),
  updatedAt: Schema.optionalKey(
    Schema.NullOr(TrimmedNonEmptyString.check(Schema.isMaxLength(128))),
  ),
});
export type AcpImportSessionInput = typeof AcpImportSessionInput.Type;

export const AcpImportSessionResult = Schema.Struct({
  threadId: ThreadId,
  imported: Schema.Boolean,
});
export type AcpImportSessionResult = typeof AcpImportSessionResult.Type;

export const AcpDeleteSessionInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
  sessionId: AcpSessionId,
});
export type AcpDeleteSessionInput = typeof AcpDeleteSessionInput.Type;

export const AcpDeleteSessionResult = Schema.Struct({ deleted: Schema.Literal(true) });
export type AcpDeleteSessionResult = typeof AcpDeleteSessionResult.Type;

const AcpProviderId = TrimmedNonEmptyString.check(Schema.isMaxLength(256));
const AcpProviderProtocol = TrimmedNonEmptyString.check(Schema.isMaxLength(64));

export const AcpConfigurableProvider = Schema.Struct({
  providerId: AcpProviderId,
  supported: Schema.Array(AcpProviderProtocol).check(Schema.isMaxLength(16)),
  required: Schema.Boolean,
  current: Schema.NullOr(
    Schema.Struct({
      apiType: AcpProviderProtocol,
      baseUrl: AcpUrl,
    }),
  ),
});
export type AcpConfigurableProvider = typeof AcpConfigurableProvider.Type;

export const AcpListProvidersInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
});
export type AcpListProvidersInput = typeof AcpListProvidersInput.Type;

export const AcpListProvidersResult = Schema.Struct({
  providers: Schema.Array(AcpConfigurableProvider).check(Schema.isMaxLength(64)),
});
export type AcpListProvidersResult = typeof AcpListProvidersResult.Type;

export const AcpSetProviderInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
  providerId: AcpProviderId,
  apiType: AcpProviderProtocol,
  baseUrl: AcpUrl,
  // Write-only secrets. Provider list responses intentionally cannot carry headers.
  headers: Schema.optionalKey(
    Schema.Record(
      TrimmedNonEmptyString.check(Schema.isMaxLength(128)),
      Schema.String.check(Schema.isMaxLength(8_192)),
    ),
  ),
});
export type AcpSetProviderInput = typeof AcpSetProviderInput.Type;

export const AcpSetProviderResult = Schema.Struct({ configured: Schema.Literal(true) });
export type AcpSetProviderResult = typeof AcpSetProviderResult.Type;

export const AcpDisableProviderInput = Schema.Struct({
  instanceId: ProviderInstanceId,
  projectId: ProjectId,
  providerId: AcpProviderId,
});
export type AcpDisableProviderInput = typeof AcpDisableProviderInput.Type;

export const AcpDisableProviderResult = Schema.Struct({ disabled: Schema.Literal(true) });
export type AcpDisableProviderResult = typeof AcpDisableProviderResult.Type;

export const AcpLogoutInput = Schema.Struct({
  instanceId: ProviderInstanceId,
});
export type AcpLogoutInput = typeof AcpLogoutInput.Type;

export const AcpLogoutResult = Schema.Struct({
  loggedOut: Schema.Literal(true),
});
export type AcpLogoutResult = typeof AcpLogoutResult.Type;

export const AcpProbeModel = Schema.Struct({
  id: AcpProbeText,
  name: AcpProbeText,
  description: AcpProbeDescription,
  // The reasoning control the agent advertises for this model; null when it has none.
  reasoningEffort: Schema.optionalKey(Schema.NullOr(ProviderOptionDescriptor)),
});
export type AcpProbeModel = typeof AcpProbeModel.Type;

export const AcpProbeResult = Schema.Struct({
  instanceId: ProviderInstanceId,
  // `ready` requires a disposable ACP session/new probe, not passive auth detection.
  ready: Schema.Literal(true),
  agentVersion: Schema.optionalKey(AcpProbeText),
  authMethods: Schema.Array(AcpProbeAuthMethod).check(Schema.isMaxLength(32)),
  models: Schema.Array(AcpProbeModel).check(Schema.isMaxLength(256)),
  currentModelId: Schema.NullOr(AcpProbeText),
  configOptions: Schema.Array(ProviderOptionDescriptor).check(Schema.isMaxLength(16)),
  // configOptions ids that describe only the current model (ACP thought_level / model_config).
  modelOptionIds: Schema.optionalKey(Schema.Array(AcpProbeText).check(Schema.isMaxLength(16))),
  sessionManagement: Schema.Struct({
    canList: Schema.Boolean,
    canLoad: Schema.Boolean,
    canResume: Schema.Boolean,
    canLogout: Schema.Boolean,
    canDelete: Schema.Boolean,
    canConfigureProviders: Schema.Boolean,
  }).pipe(
    Schema.withDecodingDefault(
      Effect.succeed({
        canList: false,
        canLoad: false,
        canResume: false,
        canLogout: false,
        canDelete: false,
        canConfigureProviders: false,
      }),
    ),
  ),
});
export type AcpProbeResult = typeof AcpProbeResult.Type;

export const AcpOperationErrorReason = Schema.Literals([
  "agent_not_configured",
  "authentication_failed",
  "install_failed",
  "instance_not_found",
  "logout_unsupported",
  "logout_failed",
  "probe_failed",
  "project_not_found",
  "runner_unavailable",
  "session_import_failed",
  "session_delete_unsupported",
  "session_delete_failed",
  "session_list_unsupported",
  "session_resume_unsupported",
  "providers_unsupported",
  "providers_list_failed",
  "provider_configuration_failed",
]);
export type AcpOperationErrorReason = typeof AcpOperationErrorReason.Type;

export class AcpOperationError extends Schema.TaggedError<AcpOperationError>()(
  "AcpOperationError",
  {
    reason: AcpOperationErrorReason,
    message: Schema.String,
    authMethods: Schema.optionalKey(Schema.Array(AcpProbeAuthMethod).check(Schema.isMaxLength(32))),
    /** The Noli thread that owns the native session when only its history copy failed. */
    threadId: Schema.optionalKey(ThreadId),
    cause: Schema.optionalKey(Schema.Defect()),
  },
) {}
