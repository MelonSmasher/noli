import {
  ProviderDriverKind,
  ProviderInstanceId,
  type ResolvedKeybindingsConfig,
  type ServerProvider,
} from "@noli/contracts";
import { useState } from "react";
import { createPortal } from "react-dom";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { OwnerWindowContext } from "../../lib/ownerWindow";
import { act, render } from "../../../test/render";
import { deriveProviderInstanceEntries } from "../../providerInstances";
import { PortalContainerContext } from "../ui/portal-container";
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

it("locks background scroll on the owning pop-out window instead of the main window", async () => {
  const popout = window.open("about:blank", "", "popup,width=640,height=480");
  if (popout === null) throw new Error("expected pop-out window to open");
  using _popout = { [Symbol.dispose]: () => popout.close() };

  await using _screen = await render(
    createPortal(
      <OwnerWindowContext value={popout}>
        <PortalContainerContext value={popout.document.body}>
          <Picker />
        </PortalContainerContext>
      </OwnerWindowContext>,
      popout.document.body,
    ),
  );

  const trigger = popout.document.querySelector<HTMLButtonElement>(
    'button[aria-label="Choose model"]',
  );
  if (trigger === null) throw new Error("expected model picker trigger in pop-out");
  await act(() => trigger.click());
  const pickerContent = await vi.waitFor(() => {
    const node = popout.document.querySelector<HTMLElement>("[data-model-picker-content]");
    expect(node).not.toBeNull();
    return node!;
  });

  const PopoutWheelEvent = (popout as typeof window).WheelEvent;
  const wheel = (target: EventTarget, Wheel: typeof WheelEvent = PopoutWheelEvent) => {
    const event = new Wheel("wheel", { bubbles: true, cancelable: true, deltaY: 120 });
    target.dispatchEvent(event);
    return event.defaultPrevented;
  };

  expect(wheel(popout.document.body)).toBe(true);
  expect(popout.document.body.style.overflow).toBe("hidden");
  expect(wheel(pickerContent)).toBe(false);
  expect(wheel(document.body, WheelEvent)).toBe(false);
  expect(document.body.style.overflow).not.toBe("hidden");

  await act(() => trigger.click());
  await vi.waitFor(() =>
    expect(popout.document.querySelector("[data-model-picker-content]")).toBeNull(),
  );
  expect(wheel(popout.document.body)).toBe(false);
  expect(popout.document.body.style.overflow).toBe("");
});

it("finds each of several selected models by its id, renamed or unavailable", async () => {
  const entries = deriveProviderInstanceEntries([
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
  ]);
  const options = [
    { slug: "mistral-5-nano", name: "My Mistral" },
    { slug: "qwen3-max", name: "Qwen3 Max", isUnavailable: true },
  ];
  await using _screen = await render(
    <ProviderModelPicker
      environmentId={null}
      activeInstanceId={instanceId}
      model="mistral-5-nano"
      selectedModels={["mistral-5-nano", "qwen3-max", "deepseek-v3.2"].map((model) => ({
        instanceId,
        model,
      }))}
      lockedProvider={null}
      instanceEntries={entries}
      keybindings={[]}
      modelOptionsByInstance={new Map([[instanceId, options]])}
      onInstanceModelChange={() => undefined}
    />,
  );
  const names = "My Mistral.*Qwen3 Max \\(Unavailable\\).*DeepSeek V3\\.2";
  await expect.element(page.getByRole("button", { name: new RegExp(names) })).toBeVisible();
});
