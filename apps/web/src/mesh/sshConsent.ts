import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";

/**
 * Runs `open`. The first time it fails for want of Noli's lines in `~/.ssh/config`
 * (`needsConsent`), asks the user; on yes, `addLines` and runs `open` again. The server keeps
 * the lines, so it asks again only when something moved or changed them. `declined` when the user said no.
 */
export async function withSshConsent<A, E>(
  open: Effect.Effect<A, E>,
  consent: {
    readonly needsConsent: (error: unknown) => boolean;
    readonly ask: () => Promise<boolean>;
    readonly addLines: Effect.Effect<unknown, E>;
  },
): Promise<Exit.Exit<A, E> | "declined"> {
  const first = await Effect.runPromiseExit(open);
  if (Exit.isSuccess(first) || !consent.needsConsent(Cause.squash(first.cause))) return first;
  if (!(await consent.ask())) return "declined";
  return Effect.runPromiseExit(consent.addLines.pipe(Effect.andThen(open)));
}
