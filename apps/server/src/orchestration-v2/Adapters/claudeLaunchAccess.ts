import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import {
  type ClaudeLaunchAccess,
  withClaudeLaunchAccess,
} from "../../provider/Drivers/ClaudeHome.ts";

export class ClaudeSignInUnreadableError extends Schema.TaggedError<ClaudeSignInUnreadableError>()(
  "ClaudeSignInUnreadableError",
  { cause: Schema.optional(Schema.Defect()) },
) {
  override get message(): string {
    return "Claude could not read this account's sign-in from this machine's vault. Send the message again; if it keeps failing, sign in to the account again in Settings → Providers.";
  }
}

export type ReadClaudeLaunchAccess = Effect.Effect<
  ClaudeLaunchAccess | undefined,
  ClaudeSignInUnreadableError
>;

/** The environment with the account's sign-in; an unreadable sign-in leaves it out. */
export const withReadableClaudeLaunchAccess = (
  readLaunchAccess: ReadClaudeLaunchAccess,
  environment: NodeJS.ProcessEnv,
) =>
  readLaunchAccess.pipe(
    Effect.orElseSucceed(() => undefined),
    Effect.map((access) => withClaudeLaunchAccess(environment, access)),
  );

/**
 * The live process keeps the token it started with; a session holding an older one than the
 * vault's is replaced at the next turn and resumes natively.
 */
export const claudeCredentialChanged = (
  live: Effect.Effect<{
    readonly stopping: boolean;
    readonly launchRevision: string | undefined;
  } | null>,
  readLaunchAccess: ReadClaudeLaunchAccess,
) =>
  live.pipe(
    Effect.flatMap((context) =>
      context === null || context.stopping
        ? Effect.succeed(false)
        : readLaunchAccess.pipe(
            Effect.option,
            Effect.map(
              (current) =>
                Option.isSome(current) && current.value?.revision !== context.launchRevision,
            ),
          ),
    ),
  );
