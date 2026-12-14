import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";

import * as FeatureFlags from "./FeatureFlags.ts";

it.effect("resolves NOLI_FEATURE_FLAGS lists", () =>
  Effect.gen(function* () {
    const cases: ReadonlyArray<
      readonly [string | undefined, Partial<FeatureFlags.FeatureFlagValues>]
    > = [
      [undefined, {}],
      [" tanstack_source , secret_providers=1 ", { tanstackSource: true, secretProviders: true }],
      ["tanstack_source=0,secret_providers=1", { secretProviders: true }],
      ["tanstack_source,typo_flag", { tanstackSource: true }],
      // One bad value turns every flag off rather than failing startup.
      ["tanstack_source,secret_providers=maybe", {}],
    ];
    for (const [list, expected] of cases) {
      assert.deepStrictEqual(yield* FeatureFlags.resolve(list), {
        secretProviders: false,
        tanstackSource: false,
        ...expected,
      });
    }
  }),
);
