import * as Schema from "effect/Schema";

import { TrimmedNonEmptyString } from "./baseSchemas.ts";

export const PROFILE_CLI_TOOLS = ["origin", "cafe", "gt"] as const;
export type ProfileCliTool = (typeof PROFILE_CLI_TOOLS)[number];
export const isProfileCliTool = (tool: string): tool is ProfileCliTool =>
  PROFILE_CLI_TOOLS.some((key) => key === tool);

/** Binaries the server installs and updates itself (port plan §5.4). */
export const ManagedToolKey = Schema.Literals([
  "claude-code",
  "codex",
  "antigravity",
  "gh",
  "glab",
  "opencode",
  ...PROFILE_CLI_TOOLS,
]);
export type ManagedToolKey = typeof ManagedToolKey.Type;

export function sourceControlTool(kind: string, client: "fj" | "gt") {
  switch (kind) {
    case "github":
      return "gh";
    case "gitlab":
      return "glab";
    case "cursor-origin":
      return "origin";
    case "gitcafe":
      return "cafe";
    case "forgejo":
      return client === "gt" ? "gt" : null;
    default:
      return null;
  }
}

const Version = TrimmedNonEmptyString.check(Schema.isMaxLength(64));
/** Noli's offer hash: 32 lowercase hex characters. */
export const ManagedToolOfferId = Schema.String.check(Schema.isPattern(/^[0-9a-f]{32}$/u));
const Timestamp = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0));

/** One exact release a click installs; a different release is a different id. */
export const ManagedToolOffer = Schema.Struct({ id: ManagedToolOfferId, version: Version });
export type ManagedToolOffer = typeof ManagedToolOffer.Type;

export const ManagedToolInstalledRelease = Schema.Struct({
  version: Version,
  /** The publisher: `npm`, `github`, `gitlab` or `google`. */
  source: Schema.String.check(Schema.isMaxLength(32)),
});
export type ManagedToolInstalledRelease = typeof ManagedToolInstalledRelease.Type;

export const ManagedToolInstallPhase = Schema.Literals([
  "preparing",
  "downloading",
  "installing",
  "verifying",
  /** Waiting for sessions that run the tool to finish before it is swapped. */
  "waiting",
  "activating",
]);
export type ManagedToolInstallPhase = typeof ManagedToolInstallPhase.Type;

export const ManagedToolOperation = Schema.Struct({
  id: Schema.String.check(Schema.isMaxLength(64)),
  kind: Schema.Literals(["install", "rollback"]),
  /** The offer an install was admitted for. */
  offerId: Schema.NullOr(ManagedToolOfferId),
  state: Schema.Literals(["running", "succeeded", "failed", "stale", "cancelled"]),
  phase: Schema.NullOr(ManagedToolInstallPhase),
  /** The release that became active, once it did. */
  version: Schema.NullOr(Version),
  message: Schema.NullOr(Schema.String.check(Schema.isMaxLength(512))),
  startedAt: Timestamp,
  finishedAt: Schema.NullOr(Timestamp),
});
export type ManagedToolOperation = typeof ManagedToolOperation.Type;

export const ManagedToolStatus = Schema.Struct({
  tool: ManagedToolKey,
  label: Schema.String.check(Schema.isMaxLength(64)),
  /** False on systems the fork does not ship for. */
  supported: Schema.Boolean,
  /** `damaged`: the active release's files changed; the offer then repairs it. */
  installation: Schema.Literals(["missing", "ready", "damaged"]),
  active: Schema.NullOr(ManagedToolInstalledRelease),
  /** The one rollback point. */
  previous: Schema.NullOr(ManagedToolInstalledRelease),
  offer: Schema.NullOr(ManagedToolOffer),
  checking: Schema.Boolean,
  checkedAt: Schema.NullOr(Timestamp),
  checkError: Schema.NullOr(Schema.String.check(Schema.isMaxLength(512))),
  operation: Schema.NullOr(ManagedToolOperation),
});
export type ManagedToolStatus = typeof ManagedToolStatus.Type;

export const ManagedToolsState = Schema.Struct({
  /** Off by the `managedToolChecks` setting: no scheduled check reaches the network. */
  automaticChecks: Schema.Boolean,
  tools: Schema.Array(ManagedToolStatus),
});
export type ManagedToolsState = typeof ManagedToolsState.Type;

export const ManagedToolsCheckInput = Schema.Struct({ tool: Schema.optionalKey(ManagedToolKey) });
export type ManagedToolsCheckInput = typeof ManagedToolsCheckInput.Type;

export const ManagedToolsInstallInput = Schema.Struct({
  tool: ManagedToolKey,
  offerId: ManagedToolOfferId,
  /** A repeated id is answered with the operation it already started. */
  operationId: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(64))),
});
export type ManagedToolsInstallInput = typeof ManagedToolsInstallInput.Type;

export const ManagedToolsToolInput = Schema.Struct({ tool: ManagedToolKey });
export type ManagedToolsToolInput = typeof ManagedToolsToolInput.Type;

export class ManagedToolsError extends Schema.TaggedError<ManagedToolsError>()(
  "ManagedToolsError",
  {
    tool: ManagedToolKey,
    code: Schema.Literals([
      /** The offer id is not the one published now. */
      "offer_stale",
      /** An install or rollback of this tool is already running. */
      "busy",
      "unsupported",
      "no_rollback",
    ]),
  },
) {
  override get message(): string {
    switch (this.code) {
      case "offer_stale":
        return `The ${this.tool} update offer is no longer current. Check for updates and try again.`;
      case "busy":
        return `An update of ${this.tool} is already running.`;
      case "unsupported":
        return `${this.tool} is not available on this system.`;
      case "no_rollback":
        return `There is no earlier ${this.tool} release to roll back to.`;
    }
  }
}
