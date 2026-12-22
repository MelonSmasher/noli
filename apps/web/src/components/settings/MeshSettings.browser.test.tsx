import { type EnvironmentPresentation } from "@noli/client-runtime/connection";
import type { MeshPresence, MeshStatus } from "@noli/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { useId, type ReactNode } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  status: null as unknown,
  presence: null as MeshPresence | null,
  environments: new Map<string, unknown>(),
}));

const idle = () => Atom.make(AsyncResult.initial());

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's Mesh helper, without a helper process.
vi.mock(import("~/mesh/state"), async (original) => ({
  ...(await original()),
  meshStatusAtomFor: (() => state.status) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- what this machine's server saw of its paired devices, and the routes it registered.
vi.mock(import("~/mesh/presence"), async (original) => ({
  ...(await original()),
  useMeshPresence: (() => state.presence) as never,
  useMeshServerEnvironments: (() => state.environments) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- no fleet, and no remote updates offered: only presence is under test.
vi.mock(import("~/mesh/fleet"), async (original) => ({
  ...(await original()),
  fleetViewAtomFor: (() => idle()) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this session may not ask paired servers to update.
vi.mock(import("~/mesh/updates"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    meshRequestUpdate: { ...actual.meshRequestUpdate, permissionAtom: () => Atom.make(false) },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's own server, and a session that manages Mesh.
vi.mock(import("~/state/environments"), async (original) => ({
  ...(await original()),
  usePrimaryEnvironmentId: (() => "primary") as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- grants the session every scope it checks.
vi.mock(import("~/state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: (() => true) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- plain rows, without the settings page's scope and search context.
vi.mock(import("./settingsLayout"), async (original) => ({
  ...(await original()),
  SettingsSection: (({ children }: { children: ReactNode }) => (
    <section>{children}</section>
  )) as never,
  SettingsRow: (({
    title,
    description,
    status,
    control,
  }: {
    title: ReactNode;
    description?: ReactNode;
    status?: ReactNode;
    control?: ReactNode;
  }) => {
    // The title is an icon and a name, so the row is named by its heading.
    const titleId = useId();
    return (
      <div role="group" aria-labelledby={titleId}>
        <h3 id={titleId}>{title}</h3>
        <p>{description}</p>
        {status}
        {control}
      </div>
    );
  }) as never,
}));

import { MeshSettings } from "./MeshSettings";

const BOX = "b".repeat(64);
const RACK = "c".repeat(64);
const STUDIO = "d".repeat(64);
const NEW_SERVER = "e".repeat(64);
const PHONE = "1".repeat(64);
const LAPTOP = "2".repeat(64);
// A fixed past moment: the rows only need it to read as "… ago".
const SEEN_MS = Date.UTC(2026, 0, 1);

const meshStatus = (overrides: Partial<MeshStatus> = {}): MeshStatus => ({
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "this-machine",
  name: "this-machine",
  peers: [
    { peerId: "p-box", instanceId: BOX, name: "Box", online: true, paired: true },
    { peerId: "p-rack", instanceId: RACK, name: "Rack", online: false, paired: true },
    { peerId: "p-studio", instanceId: STUDIO, name: "Studio", online: true, paired: true },
  ],
  servers: [
    { instanceId: BOX, peerId: "p-box", name: "Box" },
    { instanceId: RACK, peerId: "p-rack", name: "Rack" },
    { instanceId: STUDIO, peerId: "p-studio", name: "Studio" },
    { instanceId: NEW_SERVER, peerId: "p-new", name: "New server" },
  ],
  controllers: [
    { controllerId: PHONE, name: "Pixel", createdMs: 1, role: "control_no_ssh" },
    { controllerId: LAPTOP, name: "Laptop", createdMs: 1, role: "control" },
  ],
  pairings: [],
  ...overrides,
});

const environment = (phase: string, machine?: string) =>
  ({
    connection: { phase, error: null, traceId: null },
    serverConfig:
      machine === undefined ? null : { environment: { platform: { machine } }, settings: {} },
  }) as unknown as EnvironmentPresentation;

function setup(status: MeshStatus) {
  state.status = Atom.make(AsyncResult.success(status)).pipe(Atom.keepAlive);
  state.presence = {
    controllers: [
      {
        controllerId: PHONE,
        role: "client_only",
        kind: "mobile",
        app: "Noli 0.2.0",
        connected: false,
        lastSeenMs: SEEN_MS,
      },
      {
        controllerId: LAPTOP,
        role: "unknown",
        kind: "desktop",
        app: "Noli 0.2.0",
        connected: true,
        lastSeenMs: null,
      },
    ],
    servers: [{ instanceId: RACK, reachable: "offline", lastReachedMs: SEEN_MS }],
  };
  state.environments = new Map([
    [BOX, environment("connected", "mac-studio")],
    [RACK, environment("offline")],
    [STUDIO, environment("unsupported")],
  ]);
}

describe("MeshSettings presence", () => {
  it("gives each paired server its state, and an offline one its reason", async () => {
    setup(meshStatus());
    await using _screen = await render(<MeshSettings />);
    await expect.element(page.getByText("Online.", { exact: true })).toBeVisible();
    await expect.element(page.getByRole("img", { name: "Workstation" })).toBeVisible();
    await expect
      .element(page.getByText(/Offline\. It is not answering on the tailnet\. Last answered/))
      .toBeVisible();
    await expect
      .element(page.getByText("Offline. One of the two machines needs an update."))
      .toBeVisible();
    // No discovery pass found it yet: not called offline.
    await expect.element(page.getByText("Not in the latest discovery.")).toBeVisible();
    await expect.element(page.getByText("Offline", { exact: true })).not.toBeInTheDocument();
  });

  it("says this machine's Mesh is off rather than blaming the servers", async () => {
    setup(meshStatus({ state: "disabled", enabled: false }));
    await using _screen = await render(<MeshSettings />);
    const meshOff = page.getByText(/^Offline\. Noli Mesh is off on this machine\./);
    await expect.element(meshOff.first()).toBeVisible();
    // Rack, Studio and the server not yet discovered; Box is connected and stays online.
    expect(meshOff.elements()).toHaveLength(3);
  });

  it("shows a phone as controller only and last seen, a laptop as connected now", async () => {
    setup(meshStatus());
    await using _screen = await render(<MeshSettings />);
    const phone = page.getByRole("group", { name: "Phone Pixel" });
    await expect.element(phone.getByText("Controller only")).toBeVisible();
    await expect.element(phone.getByText(/Last seen/)).toBeVisible();
    await expect.element(phone.getByText("Noli 0.2.0")).toBeVisible();
    const laptop = page.getByRole("group", { name: "Desktop Laptop" });
    await expect.element(laptop.getByText("Connected now")).toBeVisible();
    await expect.element(laptop.getByText("Client", { exact: true })).toBeVisible();
  });
});
