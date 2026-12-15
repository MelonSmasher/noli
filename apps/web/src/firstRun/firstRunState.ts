import type { EnvironmentId } from "@noli/contracts";
import * as Schema from "effect/Schema";

/** A machine's first-run choices, kept per client like the Welcome page's project choices. */
export const StoredFirstRunChoices = Schema.NullOr(
  Schema.Struct({
    resumeAccounts: Schema.optionalKey(Schema.Boolean),
    forgeClient: Schema.optionalKey(Schema.Literals(["fj", "gt"])),
    providers: Schema.optionalKey(Schema.Array(Schema.String)),
    meshSkipped: Schema.Boolean,
    // Keyed by managed tool; a tool with no entry keeps its default.
    tools: Schema.Record(Schema.String, Schema.Boolean),
  }),
);

export const firstRunChoicesKey = (environmentId: EnvironmentId) =>
  `noli:first-run-choices:${environmentId}`;
