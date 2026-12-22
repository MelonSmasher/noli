import {
  AUTO_EFFORT_CHOICE_ID,
  DEFAULT_SERVER_SETTINGS,
  ProviderInstanceId,
  type ServerProvider,
  withAutoEffortChoice,
} from "@noli/contracts";
import { expect, it } from "vite-plus/test";

import { withDefaultAutoEffort } from "./autoEffort.ts";

const instanceId = ProviderInstanceId.make("claudeAgent");
const levels = { id: "effort", label: "Effort", type: "select" as const, options: [] };
const models: ServerProvider["models"] = [
  {
    slug: "rated",
    name: "Rated",
    isCustom: false,
    capabilities: { optionDescriptors: [withAutoEffortChoice(levels)] },
  },
  { slug: "plain", name: "Plain", isCustom: false, capabilities: { optionDescriptors: [] } },
];
const providers = [{ instanceId, models }];
const settings = (autoEffortEnabled: boolean, forNewThreads: boolean) => ({
  autoEffortEnabled,
  accountRouting: {
    ...DEFAULT_SERVER_SETTINGS.accountRouting,
    autoEffort: { ...DEFAULT_SERVER_SETTINGS.accountRouting.autoEffort, forNewThreads },
  },
});

it("replaces only the saved level, and only while Auto effort is the default effort", () => {
  const selection = {
    instanceId,
    model: "rated",
    options: [
      { id: "effort", value: "medium" },
      { id: "fastMode", value: true },
    ],
  };
  expect(withDefaultAutoEffort(selection, settings(true, true), providers).options).toEqual([
    { id: "fastMode", value: true },
    { id: "effort", value: AUTO_EFFORT_CHOICE_ID },
  ]);
  expect(withDefaultAutoEffort(selection, settings(false, true), providers)).toBe(selection);
  expect(withDefaultAutoEffort(selection, settings(true, false), providers)).toBe(selection);
  const plain = { ...selection, model: "plain" };
  expect(withDefaultAutoEffort(plain, settings(true, true), providers)).toBe(plain);
});
