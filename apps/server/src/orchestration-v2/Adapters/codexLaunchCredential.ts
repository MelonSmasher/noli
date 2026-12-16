import * as Effect from "effect/Effect";

/**
 * Codex keeps the token it launched with, so a new sign-in or refresh needs a new app-server; the
 * session manager restarts this one at the next idle turn boundary.
 */
export const codexCredentialChangedField = <E>(
  launchCredential: Effect.Effect<string | undefined, E> | undefined,
  launchedCredential: string | undefined,
) =>
  launchCredential === undefined
    ? {}
    : {
        credentialChanged: launchCredential.pipe(
          Effect.map((current) => current !== launchedCredential),
          Effect.catchCause((cause) =>
            Effect.logWarning("Could not read the Codex account's sign-in.", cause).pipe(
              Effect.as(false),
            ),
          ),
        ),
      };
