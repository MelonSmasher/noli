import {
  ProviderDriverKind,
  ProviderInstanceId,
  type ResolvedKeybindingsConfig,
  type ServerProvider,
} from "@noli/contracts";
import { useState } from "react";
import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { deriveProviderInstanceEntries } from "../../providerInstances";
import { ProviderModelPicker } from "./ProviderModelPicker";

const instanceId = ProviderInstanceId.make("codex");

function Picker({ keybindings = [] }: { keybindings?: ResolvedKeybindingsConfig }) {
  const [model, setModel] = useState("original");
  return (
    <>
      <output aria-label="Selected model">{model}</output>
      <ProviderModelPicker
        environmentId={null}
        activeInstanceId={instanceId}
        model={model}
        lockedProvider={null}
        instanceEntries={deriveProviderInstanceEntries([
          {
            instanceId,
            driver: ProviderDriverKind.make("codex"),
            enabled: true,
            installed: true,
            version: null,
            status: "ready",
            auth: { status: "authenticated" },
            checkedAt: "2026-01-01T00:00:00.000Z",
            models: [],
            slashCommands: [],
            skills: [],
          },
        ])}
        keybindings={keybindings}
        modelOptionsByInstance={
          new Map([
            [
              instanceId,
              [
                { slug: "original", name: "Original model" },
                { slug: "target", name: "Target model" },
              ],
            ],
          ])
        }
        triggerAriaLabel="Choose model"
        onInstanceModelChange={(_, selected) => setModel(selected)}
      />
    </>
  );
}

it("keeps composition keys out of model selection and dismissal", async () => {
  await using screen = await render(<Picker />);
  await page.getByRole("button", { name: "Choose model" }).click();
  const search = page.getByPlaceholder("Search models...");
  await search.fill("Target");
  await expect.element(page.getByRole("option", { name: /Target model/ })).toBeVisible();

  for (const nativeEvent of [{ isComposing: true }, { keyCode: 229 }]) {
    for (const key of ["Enter", "Escape"]) {
      const event = new KeyboardEvent("keydown", {
        key,
        ...nativeEvent,
        bubbles: true,
        cancelable: true,
      });
      await act(() => search.element().dispatchEvent(event));
      expect(event.defaultPrevented).toBe(false);
      await expect.element(search).toBeVisible();
      await expect
        .element(screen.getByRole("status", { name: "Selected model" }))
        .toHaveTextContent("original");
    }
  }

  await userEvent.keyboard("{Enter}");
  await expect.element(search).not.toBeInTheDocument();
  await expect
    .element(screen.getByRole("status", { name: "Selected model" }))
    .toHaveTextContent("target");
  await page.getByRole("button", { name: "Choose model" }).click();
  await expect.element(search).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await expect.element(search).not.toBeInTheDocument();
});

const snapshot = (driver: string, id: string, displayName: string): ServerProvider => ({
  instanceId: ProviderInstanceId.make(id),
  driver: ProviderDriverKind.make(driver),
  displayName,
  enabled: true,
  installed: true,
  version: null,
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [{ slug: "default", name: "Default model", isCustom: false, capabilities: {} }],
  slashCommands: [],
  skills: [],
});

const routedEntries = deriveProviderInstanceEntries([
  snapshot("claudeAgent", "claudeAgent", "Any Claude account"),
  snapshot("claudeAgent", "account-00000000-0000-4000-8000-00000000000a", "Claude work"),
  snapshot("claudeAgent", "account-00000000-0000-4000-8000-00000000000b", "Claude home"),
  snapshot("codex", "codex", "Any Codex account"),
  snapshot("codex", "account-00000000-0000-4000-8000-00000000000c", "Codex work"),
  snapshot("codex", "account-00000000-0000-4000-8000-00000000000d", "Codex home"),
]);
const bothModels = [
  { slug: "sonnet", name: "Sonnet" },
  { slug: "haiku", name: "Haiku" },
];
// The home account lacks the current model, so pinning it falls back to its default.
const routedModelOptions = new Map(
  routedEntries.map((entry) => [
    entry.instanceId,
    entry.displayName === "Claude home"
      ? [{ slug: "haiku", name: "Haiku", isDefault: true }]
      : bothModels,
  ]),
);

function RoutedPicker({ runAccountInstanceId }: { runAccountInstanceId?: ProviderInstanceId }) {
  const [selection, setSelection] = useState({
    instanceId: ProviderInstanceId.make("claudeAgent"),
    model: "sonnet",
  });
  return (
    <>
      <output aria-label="Selected instance">{`${selection.instanceId} ${selection.model}`}</output>
      <ProviderModelPicker
        environmentId={null}
        activeInstanceId={selection.instanceId}
        model={selection.model}
        lockedProvider={null}
        {...(runAccountInstanceId ? { runAccountInstanceId } : {})}
        instanceEntries={routedEntries}
        keybindings={[]}
        modelOptionsByInstance={routedModelOptions}
        triggerAriaLabel="Choose model"
        onInstanceModelChange={(instanceId, model) => setSelection({ instanceId, model })}
      />
    </>
  );
}

it("offers each provider once and pins an account from the footer", async () => {
  await using screen = await render(<RoutedPicker />);
  const selected = screen.getByRole("status", { name: "Selected instance" });
  await page.getByRole("button", { name: "Choose model" }).click();
  await expect.element(page.getByRole("button", { name: "Claude", exact: true })).toBeVisible();
  await expect.element(page.getByRole("button", { name: "Codex", exact: true })).toBeVisible();
  for (const account of ["Claude work", "Claude home", "Codex work", "Codex home"]) {
    await expect.element(page.getByRole("button", { name: account })).not.toBeInTheDocument();
  }

  await page.getByRole("combobox", { name: "Account", exact: true }).click();
  await page.getByRole("option", { name: "Claude work" }).click();
  await expect
    .element(selected)
    .toHaveTextContent("account-00000000-0000-4000-8000-00000000000a sonnet");

  await page.getByRole("button", { name: "Choose model" }).click();
  await expect.element(page.getByRole("button", { name: "Claude work" })).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Claude", exact: true }))
    .not.toBeInTheDocument();
  await page.getByRole("combobox", { name: "Account", exact: true }).click();
  await page.getByRole("option", { name: "Claude home" }).click();
  await expect
    .element(selected)
    .toHaveTextContent("account-00000000-0000-4000-8000-00000000000b haiku");

  await page.getByRole("button", { name: "Choose model" }).click();
  await page.getByRole("combobox", { name: "Account", exact: true }).click();
  await page.getByRole("option", { name: "Automatic" }).click();
  await expect.element(selected).toHaveTextContent("claudeAgent haiku");

  await page.getByRole("button", { name: "Choose model" }).click();
  await expect.element(page.getByRole("button", { name: "Claude work" })).not.toBeInTheDocument();
  await page.getByRole("option", { name: /Sonnet/ }).click();
  await expect.element(selected).toHaveTextContent("claudeAgent sonnet");
});

it("shows the latest automatic account as a badge on the model picker", async () => {
  await using screen = await render(
    <RoutedPicker
      runAccountInstanceId={ProviderInstanceId.make("account-00000000-0000-4000-8000-00000000000a")}
    />,
  );
  const trigger = screen.getByRole("button", {
    name: "Choose model, The latest turn ran on Claude work",
  });
  await expect.element(trigger.getByText("CW", { exact: true })).toBeVisible();
  await expect.element(trigger.getByText("Sonnet", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("Claude work", { exact: true })).not.toBeInTheDocument();
});
