import {
  ProviderSetupError,
  type ProviderAuthMethod,
  type ProviderInstanceId,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Path from "effect/Path";
import * as Predicate from "effect/Predicate";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as EffectAcpErrors from "effect-acp/errors";

import * as ProviderAuthFlow from "@noli/provider-core/server/providerAuthFlow";
import type * as AcpSessionRuntime from "@noli/provider-acp/server/AcpSessionRuntime";

import type { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import { makeLocalAcpRuntime, resolveLocalAcpSpawn } from "./launch.ts";
import { normalizeLocalAcpAuthMethods } from "./probe.ts";

const isAcpRequestError = Schema.is(EffectAcpErrors.AcpRequestError);

const MAX_ERROR_MESSAGE_LENGTH = 500;
const errorGraphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" });

const appendDetail = (detail: string, reason: string): string => {
  let message = reason.trim();
  if (message.length > MAX_ERROR_MESSAGE_LENGTH) {
    let end = 0;
    for (const { index, segment } of errorGraphemes.segment(message)) {
      if (index + segment.length > MAX_ERROR_MESSAGE_LENGTH) break;
      end = index + segment.length;
    }
    message = `${message.slice(0, end).trimEnd()}…`;
  }
  if (message.length === 0) return detail;
  const trimmed = detail.trimEnd();
  const prefix = trimmed.endsWith(".") ? `${trimmed} ` : `${trimmed}. `;
  return `${prefix}${message}`;
};

const requestError = (cause: unknown) => {
  const unwrapped = Cause.isCause(cause) ? Cause.squash(cause) : cause;
  return isAcpRequestError(unwrapped) ? unwrapped : undefined;
};

// JSON-RPC leaves `data` open. The ACP SDKs put the reason behind a generic message there, as a
// string or as `details`. It stays in the cause and is only read to present the failed state.
const describeFailure = (error: ProviderSetupError): string => {
  const data = requestError(error.cause)?.data;
  const details =
    typeof data === "string"
      ? data
      : Predicate.hasProperty(data, "details") && typeof data.details === "string"
        ? data.details
        : "";
  return error.detail.includes(details.trim()) ? error.detail : appendDetail(error.detail, details);
};

type Runtime = Pick<
  AcpSessionRuntime.AcpSessionRuntime["Service"],
  "initialize" | "authenticate" | "start" | "logout"
>;

/**
 * Plain ACP sign-in: `authenticate` with an agent method, or credentials set as instance
 * environment variables for an env_var method. Terminal and browser logins are not offered.
 */
export const makeLocalAcpAuth = Effect.fn("makeLocalAcpAuth")(function* (options: {
  readonly instanceId: ProviderInstanceId;
  readonly settings: LocalAcpSettings;
  readonly cwd: string;
  readonly environment: NodeJS.ProcessEnv;
  readonly onChanged: (authenticated: boolean) => Effect.Effect<void>;
  readonly makeRuntime?: (
    spawn: AcpSessionRuntime.AcpSpawnInput,
  ) => Effect.Effect<Runtime, ProviderSetupError, Scope.Scope>;
}) {
  const failure = (operation: string, detail: string, cause?: unknown) => {
    const error = requestError(cause);
    return new ProviderSetupError({
      instanceId: options.instanceId,
      operation,
      detail: error ? appendDetail(detail, error.errorMessage) : detail,
      cause,
    });
  };
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const random = yield* SecureRandom.SecureRandom;
  const path = yield* Path.Path;
  const makeRuntime =
    options.makeRuntime ??
    ((spawn: AcpSessionRuntime.AcpSpawnInput) =>
      makeLocalAcpRuntime({
        spawn,
        cwd: options.cwd,
        authenticateOnAuthRequired: false,
        clientCapabilities: {
          auth: { terminal: false },
          fs: { readTextFile: false, writeTextFile: false },
          terminal: false,
        },
        clientInfo: { name: "noli-code-provider-auth", version: "0.0.0" },
      }).pipe(
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
        Effect.provideService(SecureRandom.SecureRandom, random),
        Effect.mapError((cause) =>
          failure("start", "Could not start the selected ACP agent.", cause),
        ),
      ));
  const startRuntime = resolveLocalAcpSpawn(
    options.settings,
    options.cwd,
    options.environment,
  ).pipe(
    Effect.provideService(Path.Path, path),
    Effect.mapError((cause) =>
      failure("start", "Could not prepare the selected ACP agent.", cause),
    ),
    Effect.flatMap(makeRuntime),
  );

  const methods = Effect.scoped(
    Effect.gen(function* () {
      const runtime = yield* startRuntime;
      const initialized = yield* runtime
        .initialize()
        .pipe(
          Effect.mapError((cause) =>
            failure("methods", "Could not discover this agent's sign-in methods.", cause),
          ),
        );
      return normalizeLocalAcpAuthMethods(initialized.authMethods).flatMap(
        (method): ReadonlyArray<ProviderAuthMethod> =>
          method.type === "terminal"
            ? []
            : [
                {
                  id: method.id,
                  name: method.name,
                  description: method.description,
                  type: method.type === "env_var" ? "credentials" : method.type,
                },
              ],
      );
    }),
  ).pipe(
    Effect.timeoutOrElse({
      duration: "30 seconds",
      orElse: () =>
        Effect.fail(failure("methods", "The ACP agent did not advertise sign-in methods in time.")),
    }),
  );

  const authenticate = Effect.fn("LocalAcpAuth.authenticate")(function* (
    methodId: string,
    context: ProviderAuthFlow.ProviderAuthFlowContext,
  ) {
    if (!options.settings.enabled)
      return yield* failure("start", "Enable this provider before signing in.");
    yield* Effect.scoped(
      Effect.gen(function* () {
        const runtime = yield* startRuntime;
        const initialized = yield* runtime
          .initialize()
          .pipe(
            Effect.mapError((cause) =>
              failure("start", "Could not initialize the selected ACP agent.", cause),
            ),
          );
        const method = initialized.authMethods?.find((method) => method.id === methodId);
        if (!method || method.type === "terminal")
          return yield* failure("start", "The agent no longer advertises this sign-in method.");
        if (method.type === undefined || method.type === "agent") {
          if (!runtime.authenticate)
            return yield* failure("start", "This runtime does not support explicit ACP sign-in.");
          yield* runtime
            .authenticate(methodId)
            .pipe(
              Effect.mapError((cause) =>
                failure("start", "The ACP agent could not complete sign-in.", cause),
              ),
            );
        }
        // env_var methods read the instance's environment variables. Never send their ID to authenticate.
        yield* context.verifying;
        yield* runtime
          .start()
          .pipe(
            Effect.mapError((cause) =>
              failure("verify", "The provider could not create a session after sign-in.", cause),
            ),
          );
      }),
    );
    yield* options.onChanged(true);
  });

  const logout = Effect.scoped(
    Effect.gen(function* () {
      const runtime = yield* startRuntime;
      yield* runtime.logout.pipe(
        Effect.mapError((cause) =>
          failure(
            "logout",
            "This ACP agent could not sign out. It may not advertise logout support.",
            cause,
          ),
        ),
      );
    }),
  ).pipe(
    Effect.timeoutOrElse({
      duration: "60 seconds",
      orElse: () =>
        Effect.fail(failure("logout", "The ACP agent did not finish signing out in time.")),
    }),
    Effect.andThen(options.onChanged(false)),
  );

  return yield* ProviderAuthFlow.make({
    instanceId: options.instanceId,
    // ACP omits credential scope; each local instance keeps its own credentials.
    credentialBinding: { owner: "provider", key: `acp:local:${options.instanceId}` },
    methods,
    ...(options.settings.authMethodId ? { defaultMethodId: options.settings.authMethodId } : {}),
    authenticate,
    logout,
    describeFailure,
  });
});
