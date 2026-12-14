import {
  AUTO_MODEL_SELECTION,
  ProviderDriverKind,
  ProviderInstanceId,
  RoutingPolicy,
} from "@noli/contracts";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { roleActionBlocks, roleActionTurnText } from "./roleActions.ts";

const decodePolicy = Schema.decodeSync(RoutingPolicy);
const claudeWork = ProviderInstanceId.make("account-claude-work");
const claudeHome = ProviderInstanceId.make("account-claude-home");
const providers = [
  { instanceId: claudeWork, driver: ProviderDriverKind.make("claudeAgent") },
  { instanceId: claudeHome, driver: ProviderDriverKind.make("claudeAgent") },
];
const main = { instanceId: claudeWork, model: "claude-opus-4-8" };
const council = {
  "council-1": main,
  "council-2": { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.5" },
  "council-3": { instanceId: ProviderInstanceId.make("antigravity"), model: "gemini-3-pro" },
};

describe("roleActionBlocks", () => {
  it("lets review inherit the main model, but not Auto or nothing", () => {
    const review = (roles: object, defaultModelSelection: typeof main | null) =>
      roleActionBlocks({ policy: decodePolicy({ roles }), defaultModelSelection, providers })
        .review;
    expect(review({}, main)).toBeNull();
    expect(review({}, AUTO_MODEL_SELECTION)).toBe("review-unset");
    expect(review({}, null)).toBe("review-unset");
    expect(review({ review: main }, null)).toBeNull();
  });

  it("needs every council seat set, on three providers, with no stand-in for an empty seat", () => {
    const blocks = (roles: object) =>
      roleActionBlocks({ policy: decodePolicy({ roles }), defaultModelSelection: main, providers })
        .council;
    expect(blocks(council)).toBeNull();
    expect(blocks({ "council-2": council["council-2"] })).toBe("council-seat-unset");
    // Two accounts of one harness are one provider.
    expect(
      blocks({ ...council, "council-3": { instanceId: claudeHome, model: "claude-sonnet-5" } }),
    ).toBe("council-seats-share-provider");
  });
});

it("sends the skill token, then the note", () => {
  expect(roleActionTurnText("review")).toBe("$review-loop");
  expect(roleActionTurnText("council", "  focus on the migration \n")).toBe(
    "$council focus on the migration",
  );
});
