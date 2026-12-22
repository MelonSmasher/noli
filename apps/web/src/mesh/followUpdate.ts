import { type MeshUpdateStatus, meshUpdateRunning } from "@noli/contracts";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";

// Often enough to follow each step of an update, rarely enough to cost nothing while it downloads.
const POLL_MS = 3_000;
const MAX_POLL_MS = 30_000;
// A server that is starting may refuse once before its grants are read.
const REFUSALS_BEFORE_ENDING = 3;
// Past the server's own limit for a first start that upgrades a large database.
const SILENCE_LIMIT_MS = 20 * 60 * 1000;

interface Following {
  readonly last: MeshUpdateStatus;
  readonly misses: number;
  readonly refusals: number;
  readonly silentMs: number;
}
type Page = readonly [ReadonlyArray<MeshUpdateStatus>, Option.Option<Following | null>];

const heard = (status: MeshUpdateStatus): Page => [
  [status],
  meshUpdateRunning(status)
    ? Option.some({ last: status, misses: 0, refusals: 0, silentMs: 0 })
    : Option.none(),
];

/**
 * A server's update status: asked once, then followed until its update ends. `known` is the
 * answer an update was accepted with, so following does not depend on a first ask that the
 * restart may already prevent. A restart is part of the update, so an unanswered ask is tried
 * again, ever more slowly; a server that keeps refusing, or stays silent, ends it with the error.
 */
export const followUpdate = <E>(options: {
  readonly ask: Effect.Effect<MeshUpdateStatus, E>;
  readonly known: MeshUpdateStatus | null;
  /** Resolves at once in a visible window, and otherwise when it is shown again. */
  readonly whenVisible: Effect.Effect<void>;
  readonly refused: (error: E) => boolean;
}): Stream.Stream<MeshUpdateStatus, E> =>
  Stream.paginate<Following | null, MeshUpdateStatus, E>(null, (following) => {
    if (following === null) {
      return options.known === null
        ? options.ask.pipe(Effect.map(heard))
        : Effect.succeed(heard(options.known));
    }
    const wait = Math.min(POLL_MS * 2 ** following.misses, MAX_POLL_MS);
    return Effect.sleep(Duration.millis(wait)).pipe(
      Effect.andThen(options.whenVisible),
      Effect.andThen(options.ask),
      Effect.map(heard),
      Effect.catch((error) => {
        const refusals = options.refused(error) ? following.refusals + 1 : 0;
        const silentMs = following.silentMs + wait;
        if (refusals >= REFUSALS_BEFORE_ENDING || silentMs >= SILENCE_LIMIT_MS) {
          return Effect.fail(error);
        }
        const { last, misses } = following;
        const next: Following = { last, misses: misses + 1, refusals, silentMs };
        return Effect.succeed<Page>([[], Option.some(next)]);
      }),
    );
  });
