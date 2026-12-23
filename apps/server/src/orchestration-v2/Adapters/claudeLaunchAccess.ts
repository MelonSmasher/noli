import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";

import {
  type ClaudeLaunchAccess,
  withClaudeLaunchAccess,
} from "../../provider/Drivers/ClaudeHome.ts";
import type { ClaudeAgentSdkQuerySession } from "./ClaudeAdapterSupport.ts";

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

interface ClaudeLiveProcess {
  readonly stopping: boolean;
  readonly query: Pick<ClaudeAgentSdkQuerySession, "updateEnvironment">;
  signInRevision: string | undefined;
  signInPushedAt: DateTime.Utc | undefined;
  /** A turn that began after a push got a reply, so this CLI takes them. */
  signInPushProven: boolean;
  signInRefusals: number;
  /** When the last turn that failed its sign-in had begun. */
  signInFailedFrom: DateTime.Utc | undefined;
}

/**
 * Keeps the live process on the vault's token. A renewal revokes the old token, so a process that
 * cannot take the new one is replaced at the next turn, which ends the background work it runs.
 * A CLI that ignored one push ignores the next, so `cli` is shared by the account's sessions.
 */
export const makeClaudeLiveSignIn = (
  live: Effect.Effect<ClaudeLiveProcess | null>,
  readLaunchAccess: ReadClaudeLaunchAccess,
  cli: { pushes: "untried" | "taken" | "ignored" },
) => {
  const one = Semaphore.makeUnsafe(1);
  const giveUpOnPush = (process: ClaudeLiveProcess) =>
    Effect.suspend(() => {
      // One that took a push elsewhere takes them; then only this process is on a wrong token.
      if (cli.pushes !== "taken") cli.pushes = "ignored";
      process.signInRevision = undefined;
      return Effect.logWarning("orchestration-v2.claude-sign-in-push-ignored");
    });
  return {
    /** Pushes the vault's token to the process first; true when that still leaves it on an old one. */
    outdated: Effect.gen(function* () {
      const process = yield* live;
      if (process === null || process.stopping) return false;
      const stored = yield* Effect.option(readLaunchAccess);
      if (Option.isNone(stored) || stored.value?.revision === process.signInRevision) return false;
      const { updateEnvironment } = process.query;
      if (
        cli.pushes === "ignored" ||
        updateEnvironment === undefined ||
        stored.value === undefined ||
        process.signInRevision === undefined
      )
        return true;
      const pushed = yield* updateEnvironment(stored.value.environment).pipe(
        Effect.as(true),
        Effect.catch((cause) =>
          Effect.logWarning("orchestration-v2.claude-sign-in-push-failed", { cause }).pipe(
            Effect.as(false),
          ),
        ),
      );
      if (!pushed) return true;
      process.signInRevision = stored.value.revision;
      process.signInPushedAt = yield* DateTime.now;
      yield* Effect.logInfo("orchestration-v2.claude-sign-in-pushed");
      return false;
    }).pipe(one.withPermits(1)),
    /**
     * A turn that began after a push ran on the pushed token, or failed on the old one if the CLI
     * ignored the push.
     */
    turnEnded: Effect.fnUntraced(function* (turn: {
      readonly beganAt: DateTime.Utc;
      /** The model replied, which a local command or an empty wake never asks it to. */
      readonly answered: boolean;
      readonly refused: boolean;
    }) {
      const process = yield* live;
      if (process === null) return;
      if (turn.refused) process.signInFailedFrom = turn.beganAt;
      const pushedAt = process.signInPushedAt;
      if (pushedAt === undefined || DateTime.isLessThanOrEqualTo(turn.beganAt, pushedAt)) return;
      if (turn.answered) {
        process.signInPushProven = true;
        cli.pushes = "taken";
        process.signInRefusals = 0;
      }
      if (!turn.refused || process.signInPushProven) return;
      process.signInRefusals += 1;
      // The renewed token it was given in between failed as well, so it takes none.
      if (process.signInRefusals > 1) yield* giveUpOnPush(process);
    }),
    /** Whether the last turn that failed its sign-in began before the push, and so on the old one. */
    renewedInPlace: Effect.map(
      live,
      (process) =>
        process?.signInPushedAt !== undefined &&
        process.signInFailedFrom !== undefined &&
        DateTime.isGreaterThanOrEqualTo(process.signInPushedAt, process.signInFailedFrom),
    ),
    /**
     * Asked once no newer token turned up, which means the vault's is the current one and the
     * process never took it. True when that is what happened; the process is then outdated.
     */
    ignored: Effect.gen(function* () {
      const process = yield* live;
      if (process === null || process.signInRefusals === 0) return false;
      yield* giveUpOnPush(process);
      return true;
    }),
  };
};
