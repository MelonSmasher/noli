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
  /** Every sign-in variable the process was given; none can be taken away again. */
  signInVariables: ReadonlySet<string>;
  signInPushedAt: DateTime.Utc | undefined;
  /** A turn that began after a push got a reply, so this CLI takes them. */
  signInPushProven: boolean;
  signInRefusals: number;
  /** When the last turn that failed its sign-in had begun. */
  signInFailedFrom: DateTime.Utc | undefined;
  /** The limit of the account it left, if its reset is known, and when it left. */
  leftLimit: { readonly untilMs: number; readonly leftAt: DateTime.Utc } | undefined;
}

const resetsWithLeftLimit = (
  { leftLimit }: ClaudeLiveProcess,
  resetAt: string | undefined,
): boolean =>
  leftLimit !== undefined &&
  resetAt !== undefined &&
  Math.abs(Date.parse(resetAt) - leftLimit.untilMs) < 60_000;

/** Only a replayed wake can have sent its requests before the process left. */
const sentBeforeLeaving = (
  { leftLimit }: ClaudeLiveProcess,
  sentAt: DateTime.Utc | undefined,
): boolean =>
  leftLimit !== undefined &&
  sentAt !== undefined &&
  DateTime.isLessThanOrEqualTo(sentAt, leftLimit.leftAt);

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
  const push = (process: ClaudeLiveProcess, access: ClaudeLaunchAccess) =>
    process.query.updateEnvironment === undefined
      ? Effect.succeed(false)
      : process.query.updateEnvironment(access.environment).pipe(
          Effect.andThen(DateTime.now),
          Effect.map((now) => {
            process.signInRevision = access.revision;
            process.signInVariables = new Set([
              ...process.signInVariables,
              ...Object.keys(access.environment),
            ]);
            process.signInPushedAt = now;
            return true;
          }),
          Effect.catch((cause) =>
            Effect.logWarning("orchestration-v2.claude-sign-in-push-failed", { cause }).pipe(
              Effect.as(false),
            ),
          ),
        );
  return {
    /** Pushes the vault's token to the process first; true when that still leaves it on an old one. */
    outdated: Effect.gen(function* () {
      const process = yield* live;
      if (process === null || process.stopping) return false;
      const stored = yield* Effect.option(readLaunchAccess);
      if (Option.isNone(stored) || stored.value?.revision === process.signInRevision) return false;
      if (
        cli.pushes === "ignored" ||
        stored.value === undefined ||
        process.signInRevision === undefined
      )
        return true;
      if (!(yield* push(process, stored.value))) return true;
      yield* Effect.logInfo("orchestration-v2.claude-sign-in-pushed");
      return false;
    }).pipe(one.withPermits(1)),
    /**
     * Puts the process on another account's sign-in; `commit` runs before anything can compare it
     * with the old account's. False when the process stays where it is.
     */
    switchTo: Effect.fnUntraced(function* (input: {
      readonly readLaunchAccess: ReadClaudeLaunchAccess;
      readonly leftLimitUntilMs: number | undefined;
      readonly commit: Effect.Effect<void>;
    }) {
      const process = yield* live;
      if (process === null || process.stopping || cli.pushes === "ignored") return false;
      // Launched without a sign-in from the vault, or on one it ignored.
      if (process.signInRevision === undefined) return false;
      const next = Option.getOrUndefined(yield* Effect.option(input.readLaunchAccess));
      if (next === undefined) return false;
      // A variable only the old account has would go on describing the new one.
      if ([...process.signInVariables].some((name) => !(name in next.environment))) return false;
      if (!(yield* push(process, next))) return false;
      process.signInRefusals = 0;
      process.leftLimit =
        input.leftLimitUntilMs === undefined
          ? undefined
          : { untilMs: input.leftLimitUntilMs, leftAt: yield* DateTime.now };
      yield* input.commit;
      yield* Effect.logInfo("orchestration-v2.claude-account-switched-in-process");
      return true;
    }, one.withPermits(1)),
    /**
     * What it means that a turn without a reply met a limit that resets with the one of the account
     * the process left: a wake's request had gone out before the push, or no push was ever taken.
     */
    metLeftLimit: Effect.fnUntraced(function* (turn: {
      readonly resetAt: string | undefined;
      readonly wakeSentAt: DateTime.Utc | undefined;
    }) {
      const process = yield* live;
      if (process === null || !resetsWithLeftLimit(process, turn.resetAt)) return undefined;
      if (sentBeforeLeaving(process, turn.wakeSentAt)) return "sent_before" as const;
      if (process.signInPushProven) return undefined;
      yield* giveUpOnPush(process);
      return "push_ignored" as const;
    }),
    /** Whether a limit that resets then may be the left account's, so not worth a notice. */
    isLeftLimit: (limit: {
      readonly resetAt: string | null;
      readonly wakeSentAt: DateTime.Utc | undefined;
    }) =>
      Effect.map(
        live,
        (process) =>
          process !== null &&
          resetsWithLeftLimit(process, limit.resetAt ?? undefined) &&
          (!process.signInPushProven || sentBeforeLeaving(process, limit.wakeSentAt)),
      ),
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
      if (pushedAt === undefined || DateTime.isLessThan(turn.beganAt, pushedAt)) return;
      if (turn.answered) {
        process.signInPushProven = true;
        cli.pushes = "taken";
        process.signInRefusals = 0;
      }
      if (!turn.refused || process.signInPushProven) return;
      // In the same millisecond, the push may have come just after a request that failed.
      if (DateTime.isLessThanOrEqualTo(turn.beganAt, pushedAt)) return;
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
