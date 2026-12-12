import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";

import {
  admitOffer,
  installOffer,
  makeOffer,
  ManagedToolOfferStaleError,
  offerId,
} from "./offer.ts";

describe("offerId", () => {
  it("hashes length-prefixed fields like Noli's Release::offer", () => {
    // Golden value from Noli's rule: SHA-256 over u64-BE length + bytes, first 16 bytes as hex.
    expect(offerId(["codex", "1.2.3", "sha512-abc"])).toBe("8edb68c3cc871e178e6a969e68bdfe19");
    expect(offerId(["ab", "c"])).not.toBe(offerId(["a", "bc"]));
  });
});

describe("offer admission and recheck", () => {
  const current = makeOffer("codex", "1.2.3", ["sha512-current"]);
  const newer = makeOffer("codex", "1.2.4", ["sha512-newer"]);

  it.effect("refuses a stale offer id with Noli's wording", () =>
    Effect.gen(function* () {
      const stale = yield* Effect.exit(admitOffer("Codex", current, "stale"));
      expect(stale).toStrictEqual(Exit.fail(new ManagedToolOfferStaleError({ tool: "Codex" })));
      expect(new ManagedToolOfferStaleError({ tool: "Codex" }).message).toBe(
        "The Codex update offer is no longer current. Check for updates and try again.",
      );
      const none = yield* Effect.exit(admitOffer("Codex", null, current.id));
      expect(Exit.isFailure(none)).toBe(true);
      expect(yield* admitOffer("Codex", current, current.id)).toBe(current);
    }),
  );

  it.effect(
    "a recheck that finds a different release returns the new offer and installs nothing",
    () =>
      Effect.gen(function* () {
        let installs = 0;
        const install = () => Effect.sync(() => ++installs);
        const changed = yield* installOffer({
          expectedId: current.id,
          check: Effect.succeed({ offer: newer, release: "1.2.4" }),
          install,
        });
        expect(changed).toStrictEqual({ _tag: "Stale", offer: newer });
        const withdrawn = yield* installOffer({
          expectedId: current.id,
          check: Effect.succeed(null),
          install,
        });
        expect(withdrawn).toStrictEqual({ _tag: "Stale", offer: null });
        expect(installs).toBe(0);

        const installed = yield* installOffer({
          expectedId: current.id,
          check: Effect.succeed({ offer: current, release: "1.2.3" }),
          install: (release) => Effect.succeed(`installed ${release}`),
        });
        expect(installed).toStrictEqual({
          _tag: "Installed",
          offer: current,
          installed: "installed 1.2.3",
        });
      }),
  );
});
