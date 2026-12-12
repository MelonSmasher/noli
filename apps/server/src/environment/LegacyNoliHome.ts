import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as CliError from "effect/cli/CliError";

import { inspectLegacyNoliHome, legacyNoliHomeMessage } from "@noli/shared/legacyNoliHome";

export class LegacyNoliHomeError extends Schema.TaggedError<LegacyNoliHomeError>()(
  "LegacyNoliHomeError",
  {
    baseDir: Schema.String,
    marker: Schema.String,
  },
) {
  override get message() {
    return legacyNoliHomeMessage(this.marker);
  }

  override get [CliError.userMessage]() {
    return this.message;
  }
}

/** Fails before anything opens or creates files in a home that Noli 0.1.x wrote. */
export const ensureNotLegacyNoliHome = Effect.fn("LegacyNoliHome.ensureNotLegacyNoliHome")(
  function* (baseDir: string) {
    const marker = yield* inspectLegacyNoliHome(baseDir);
    if (Option.isSome(marker)) {
      return yield* new LegacyNoliHomeError({ baseDir, marker: marker.value });
    }
    return baseDir;
  },
);
