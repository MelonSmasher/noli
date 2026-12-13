import { EnvironmentId, type FleetView, type MeshStatus } from "@noli/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult, Atom } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  view: null as unknown,
  allowed: null as unknown,
  setTargets: vi.fn(),
  mesh: null as unknown,
}));

const allowed = () => (state.allowed ??= Atom.make(true));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the fleet view each case starts from, and both permissions granted, without a server.
vi.mock(import("~/mesh/fleet"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    fleetViewAtomFor: (() => state.view) as never,
    fleet: {
      ...actual.fleet,
      setScope: { ...actual.fleet.setScope, permissionAtom: (() => allowed()) as never },
      setTargets: { ...actual.fleet.setTargets, permissionAtom: (() => allowed()) as never },
    },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's own server is the one the marker asks.
vi.mock(import("~/state/environments"), async (original) => ({
  ...(await original()),
  usePrimaryEnvironmentId: (() => "environment-1") as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's Mesh status says which paired machines answered.
vi.mock(import("~/mesh/state"), async (original) => ({
  ...(await original()),
  meshStatusAtomFor: (() => state.mesh) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- no controller dials in during these cases.
vi.mock(import("~/mesh/presence"), async (original) => ({
  ...(await original()),
  useMeshPresence: (() => null) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records the target list a checkbox sends instead of sending it.
vi.mock(import("~/state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: { label?: string }) =>
    command.label === "environment-data:fleet:set-targets" ? state.setTargets : vi.fn()) as never,
}));

import { FleetScopeMarker } from "./FleetScopeMarker";

const SETTING = "branchNamePrefix";
const THIS_MACHINE = "author-a";
const STUDIO = "author-b";

const meshStatus = (studioOnline: boolean): MeshStatus => ({
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "this-machine",
  name: "this-machine",
  peers: [
    {
      peerId: "p-studio",
      instanceId: "studio",
      name: "Studio Mac",
      online: studioOnline,
      paired: true,
    },
  ],
  servers: [{ instanceId: "studio", peerId: "p-studio", name: "Studio Mac" }],
  controllers: [],
  pairings: [],
});

function setup(view: Partial<FleetView>, studioOnline = true) {
  const full: FleetView = {
    status: {
      group: "fleet-1",
      recovering: false,
      peers: [
        {
          transport: "server.studio",
          direction: "server",
          name: "Studio Mac",
          author: STUDIO,
          problem: null,
          lastExchangeMs: 1,
        },
      ],
    },
    grants: [],
    conflicts: [],
    machineSettings: [],
    author: THIS_MACHINE,
    targets: [],
    overrides: [],
    fleetSettings: [SETTING],
    capabilities: { targets: true, client: false },
    ...view,
  };
  state.view = Atom.make(AsyncResult.success(full)).pipe(Atom.keepAlive);
  state.mesh = Atom.make(AsyncResult.success(meshStatus(studioOnline))).pipe(Atom.keepAlive);
  state.setTargets.mockReset();
}

const mount = () => render(<FleetScopeMarker settingKeys={[SETTING]} />);

describe("FleetScopeMarker", () => {
  it("names where this machine's value comes from", async () => {
    setup({});
    {
      await using _screen = await mount();
      await expect.element(page.getByRole("button", { name: "Fleet value" })).toBeVisible();
    }

    setup({ machineSettings: [SETTING] });
    {
      await using _screen = await mount();
      await userEvent.click(page.getByRole("button", { name: "Overridden here" }));
      await expect.element(page.getByRole("menuitem", { name: "Use fleet value" })).toBeVisible();
    }

    setup({ targets: [{ setting: SETTING, except: [THIS_MACHINE] }] });
    {
      await using _screen = await mount();
      await expect
        .element(page.getByRole("button", { name: "Not applied on this machine" }))
        .toBeVisible();
    }
  });

  it("skips a machine at once and brings it back when the fleet refuses", async () => {
    setup({ overrides: [{ setting: SETTING, machines: [STUDIO] }] });
    const refusal = Promise.withResolvers<unknown>();
    const refuse = () => refusal.resolve(AsyncResult.failure(Cause.fail(new Error("refused"))));
    state.setTargets.mockReturnValue(refusal.promise);
    await using _screen = await mount();
    await userEvent.click(page.getByRole("button", { name: "Fleet value" }));
    await userEvent.click(page.getByRole("menuitem", { name: /Machines…/ }));

    const studio = page.getByRole("checkbox", { name: "Studio Mac" });
    await expect.element(studio).toBeChecked();
    await expect.element(page.getByRole("checkbox", { name: "This machine" })).toBeChecked();
    await expect.element(page.getByText("Keeps its own value")).toBeVisible();

    await userEvent.click(studio);
    expect(state.setTargets).toHaveBeenCalledWith({
      environmentId: EnvironmentId.make("environment-1"),
      input: { setting: SETTING, except: [STUDIO] },
    });
    await expect.element(studio).not.toBeChecked();

    refuse();
    await expect.element(studio).toBeChecked();
  });

  it("keeps the machine list closed until every paired machine can share it", async () => {
    setup({ capabilities: { targets: false, client: false } });
    await using _screen = await mount();
    await userEvent.click(page.getByRole("button", { name: "Fleet value" }));
    const machines = page.getByRole("menuitem", { name: /Machines…/ });
    await expect
      .element(page.getByText("A paired machine needs updating before this can be shared."))
      .toBeVisible();
    await expect.element(machines).toHaveAttribute("aria-disabled", "true");
  });

  it("marks each machine online, or when it last synced", async () => {
    setup({}, true);
    {
      await using _screen = await mount();
      await userEvent.click(page.getByRole("button", { name: "Fleet value" }));
      await userEvent.click(page.getByRole("menuitem", { name: /Machines…/ }));
      await expect.element(page.getByRole("checkbox", { name: "Studio Mac" })).toBeVisible();
      expect(page.getByRole("img", { name: "Online" }).elements()).toHaveLength(2);
      expect(page.getByText(/Synced/).elements()).toHaveLength(0);
    }

    setup({}, false);
    {
      await using _screen = await mount();
      await userEvent.click(page.getByRole("button", { name: "Fleet value" }));
      await userEvent.click(page.getByRole("menuitem", { name: /Machines…/ }));
      await expect.element(page.getByRole("img", { name: "Not connected now" })).toBeVisible();
      await expect.element(page.getByText(/Synced/)).toBeVisible();
    }
  });
});
