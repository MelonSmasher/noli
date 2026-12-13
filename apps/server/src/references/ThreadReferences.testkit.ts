import { ThreadReferenceError } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import { ThreadReferences } from "./ThreadReferences.ts";

const unavailable = Effect.fail(new ThreadReferenceError({ reason: "unavailable" }));

/** For toolkit tests that never read a reference: every call fails as an unreachable machine. */
export const layerUnavailable = Layer.succeed(
  ThreadReferences,
  ThreadReferences.of({
    prepare: () => unavailable,
    delegate: () => unavailable,
    activate: () => unavailable,
    revoke: () => unavailable,
    status: () => unavailable,
    read: () => unavailable,
    handleScoped: () => Effect.die("ThreadReferences.testkit answers no other machine"),
  }),
);
