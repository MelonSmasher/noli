/** What each harness gives the account refresher; a leaf, so the handlers and the refresher share it. */
import type { AccountId } from "@noli/contracts";
import type * as Duration from "effect/Duration";
import type * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

/** Why a refresh failed: a refused refresh token needs a new sign-in; anything else is retried. */
export class AccountRefreshError extends Schema.TaggedError<AccountRefreshError>()(
  "AccountRefreshError",
  {
    reason: Schema.Literals(["rejected", "transient"]),
    detail: Schema.String,
    cause: Schema.optional(Schema.Defect()),
  },
) {
  override get message(): string {
    return this.detail;
  }
}

export interface HarnessRefresh {
  readonly kind: "claude" | "codex" | "antigravity" | "gitlab";
  /** The vault namespace that holds the account's full record. */
  readonly namespace: string;
  /** Refresh once expiry is closer than this. */
  readonly margin: Duration.Duration;
  /**
   * Epoch ms of the access token's expiry; null never refreshes, as for a record without a
   * refresh token (an access-only copy is renewed by whoever holds the full one).
   */
  readonly expiresAt: (credential: Uint8Array) => number | null;
  /** Runs the vendor client in a private refresh profile; returns the rotated record. */
  readonly refresh: (input: {
    readonly accountId: AccountId;
    readonly credential: Uint8Array;
  }) => Effect.Effect<Uint8Array, AccountRefreshError>;
}
