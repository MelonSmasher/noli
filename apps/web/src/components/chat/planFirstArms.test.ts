import { ProviderInstanceId } from "@noli/contracts";
import { createModelSelection } from "@noli/shared/model";
import { expect, it } from "vite-plus/test";

import { canSendPlanFirst } from "./planFirstArms";

it("drops an armed plan when an Antigravity thread's Codex planner is reset, including before settings sync", () => {
  const thread = ProviderInstanceId.make("antigravity");
  const planner = createModelSelection(ProviderInstanceId.make("codex"), "gpt-6.1-terra");

  expect(canSendPlanFirst(thread, planner, null, [])).toBe(true);
  expect(canSendPlanFirst(thread, planner, { selection: null }, [])).toBe(false);
  expect(canSendPlanFirst(thread, null, null, [])).toBe(false);
});
