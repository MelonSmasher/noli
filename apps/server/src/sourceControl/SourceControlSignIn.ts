// This fork removed the forge app sign-in; the service keeps only starring.
import type { SourceControlStarredInput } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as SourceControlBuiltInDrivers from "./builtInDrivers.ts";

/** Reads and sets what the server's forge account starred. */
export class SourceControlSignIn extends Context.Service<
  SourceControlSignIn,
  {
    readonly starred: (input: SourceControlStarredInput) => Effect.Effect<boolean>;
    readonly star: (input: SourceControlStarredInput) => Effect.Effect<boolean>;
  }
>()("noli/sourceControl/SourceControlSignIn") {}

const make = Effect.gen(function* () {
  const drivers = yield* SourceControlBuiltInDrivers.SourceControlDrivers;

  return SourceControlSignIn.of({
    starred: Effect.fn("SourceControlSignIn.starred")(function* (input) {
      const isStarred = (yield* drivers.get(input.provider))?.isRepositoryStarred;
      return isStarred === undefined ? false : yield* isStarred(input.host, input.repository);
    }),
    star: Effect.fn("SourceControlSignIn.star")(function* (input) {
      const star = (yield* drivers.get(input.provider))?.starRepository;
      return star === undefined ? false : yield* star(input.host, input.repository);
    }),
  });
});

export const layer = Layer.effect(SourceControlSignIn, make);
