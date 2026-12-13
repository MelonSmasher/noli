import type { EnvironmentId, ManagedToolStatus } from "@noli/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";
import type { EnvironmentPresentation } from "../state/environments";
import type { ManagedToolsMachine, ManagedToolUpdateTarget } from "./managedTools.logic";
import { ManagedToolsSettingsView } from "./ManagedToolsSettingsSection";

const LAPTOP = "laptop" as EnvironmentId;
const BOX = "box" as EnvironmentId;
const OFFER = "a".repeat(32);

const environment = (environmentId: EnvironmentId, label: string) =>
  ({
    environmentId,
    label,
    displayUrl: null,
    pinned: false,
    serverConfig: null,
    connection: { phase: "connected", error: null, traceId: null },
  }) as unknown as EnvironmentPresentation;

const gh: ManagedToolStatus = {
  tool: "gh",
  label: "GitHub CLI",
  supported: true,
  installation: "ready",
  active: { version: "2.100.0", source: "github" },
  previous: null,
  offer: { id: OFFER, version: "2.107.0" },
  checking: false,
  checkedAt: null,
  checkError: null,
  operation: null,
};

const machine = (
  environmentId: EnvironmentId,
  label: string,
  canMaintain: boolean,
): ManagedToolsMachine => ({
  environmentId,
  label,
  canMaintain,
  state: { automaticChecks: false, tools: [gh] },
});

describe("ManagedToolsSettingsView", () => {
  it("picks a paired machine and installs on that machine", async () => {
    const onSelectMachine = vi.fn();
    const onInstall = vi.fn((_target: ManagedToolUpdateTarget) => Promise.resolve());
    const view = (selectedMachine: string | undefined, canMaintain: boolean) => (
      <ManagedToolsSettingsView
        machines={
          selectedMachine === undefined
            ? [machine(LAPTOP, "Laptop (this machine)", true), machine(BOX, "Box", canMaintain)]
            : [machine(BOX, "Box", canMaintain)]
        }
        environments={[environment(LAPTOP, "Laptop"), environment(BOX, "Box")]}
        selectedMachine={selectedMachine}
        onSelectMachine={onSelectMachine}
        writableIds={canMaintain ? [BOX] : []}
        onCheck={() => Promise.resolve()}
        onSetAutomatic={() => Promise.resolve()}
        onInstall={onInstall}
        onRollback={() => Promise.resolve()}
        onCancel={() => Promise.resolve()}
      />
    );
    await using screen = await render(view(undefined, true));

    await userEvent.click(
      screen.getByRole("button", { name: "Environment scope: All environments" }),
    );
    await userEvent.click(page.getByRole("menuitemradio", { name: /^Box/ }));
    expect(onSelectMachine).toHaveBeenCalledWith({ machine: BOX });

    await screen.rerender(view(BOX, true));
    await expect
      .element(screen.getByRole("button", { name: "Environment scope: Box" }))
      .toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Update", exact: true }));
    expect(onInstall).toHaveBeenCalledWith({ environmentId: BOX, tool: "gh", offerId: OFFER });

    // A chat-only session sees why it cannot, not only a disabled button.
    await screen.rerender(view(BOX, false));
    await expect
      .element(screen.getByRole("button", { name: "Update", exact: true }))
      .toBeDisabled();
    await expect
      .element(screen.getByText("This connection cannot install or update tools on Box."))
      .toBeVisible();
    await expect
      .element(screen.getByText("This connection cannot change this setting."))
      .toBeVisible();
  });
});
