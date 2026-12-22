import {
  AUTO_EFFORT_CHOICE_ID,
  DEFAULT_SERVER_SETTINGS,
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerConfig,
} from "@noli/contracts";
import { describe, expect, it } from "@effect/vitest";
import { Atom, AtomRegistry } from "effect/reactivity";

import { autoEffortProvidersAtom } from "./autoEffortProviders.ts";

const environmentId = EnvironmentId.make("environment-auto-effort");

const provider = (driver: string): ServerConfig["providers"][number] => ({
  instanceId: ProviderInstanceId.make(driver),
  driver: ProviderDriverKind.make(driver),
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-04-10T00:00:00.000Z",
  models: [
    {
      slug: "model",
      name: "Model",
      isCustom: false,
      capabilities: {
        optionDescriptors: [
          {
            id: "effort",
            label: "Effort",
            type: "select",
            currentValue: AUTO_EFFORT_CHOICE_ID,
            options: [
              { id: AUTO_EFFORT_CHOICE_ID, label: "Auto" },
              { id: "high", label: "High", isDefault: true },
            ],
          },
        ],
      },
    },
  ],
  slashCommands: [],
  skills: [],
});

const effortOptionIds = (entry: ServerConfig["providers"][number] | undefined) => {
  const descriptor = entry?.models[0]?.capabilities?.optionDescriptors?.[0];
  return descriptor?.type === "select"
    ? { options: descriptor.options.map((option) => option.id), current: descriptor.currentValue }
    : undefined;
};

describe("autoEffortProvidersAtom", () => {
  it("offers Auto only for harnesses with auto effort on, keeping unchanged identities", () => {
    const codex = provider("codex");
    const claude = provider("claudeAgent");
    const providers = Atom.make<ServerConfig["providers"] | null>([codex, claude]);
    const settings = Atom.make<ServerConfig["settings"] | null>({
      ...DEFAULT_SERVER_SETTINGS,
      accountRouting: {
        ...DEFAULT_SERVER_SETTINGS.accountRouting,
        autoEffort: {
          ...DEFAULT_SERVER_SETTINGS.accountRouting.autoEffort,
          enabled: { [ProviderDriverKind.make("codex")]: true },
        },
      },
    });
    const family = autoEffortProvidersAtom(
      () => providers,
      () => settings,
    );
    const registry = AtomRegistry.make();

    const shown = registry.get(family(environmentId));
    expect(shown?.[0]).toBe(codex);
    expect(effortOptionIds(shown?.[1])).toEqual({ options: ["high"], current: undefined });
    expect(registry.get(family(environmentId))).toBe(shown);
  });

  it("drops Auto from the models a folder replaces the machine's with", () => {
    const { models, ...machine } = provider("opencode");
    const folder = { cwd: "/project", checkedAt: machine.checkedAt, slashCommands: [], skills: [] };
    const entry = { ...machine, models: [], workspaceSnapshots: [{ ...folder, models }, folder] };
    const providers = Atom.make<ServerConfig["providers"] | null>([entry]);
    const settings = Atom.make<ServerConfig["settings"] | null>(DEFAULT_SERVER_SETTINGS);
    const family = autoEffortProvidersAtom(
      () => providers,
      () => settings,
    );

    const snapshots = AtomRegistry.make().get(family(environmentId))?.[0]?.workspaceSnapshots;
    expect(effortOptionIds({ ...entry, models: snapshots?.[0]?.models ?? [] })).toEqual({
      options: ["high"],
      current: undefined,
    });
    expect(snapshots?.[1]).toBe(folder);
  });

  it("returns the providers as they are when none offers Auto", () => {
    const plain = { ...provider("codex"), models: [] };
    const providers = Atom.make<ServerConfig["providers"] | null>([plain]);
    const settings = Atom.make<ServerConfig["settings"] | null>(null);
    const registry = AtomRegistry.make();

    const family = autoEffortProvidersAtom(
      () => providers,
      () => settings,
    );
    expect(registry.get(family(environmentId))).toBe(registry.get(providers));
  });
});
