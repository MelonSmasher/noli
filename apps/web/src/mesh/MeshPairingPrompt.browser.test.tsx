import { RegistryContext } from "@effect/atom-react";
import { type MeshCommand, MeshError, type MeshPairing, type MeshStatus } from "@noli/contracts";
import { comparisonEmoji } from "@noli/shared/meshComparison";
import * as Effect from "effect/Effect";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

// The popup sits above the dialog's backdrop only with the app's styles.
import "~/index.css";
import { act, render } from "../../test/render";

const state = vi.hoisted(() => ({
  status: null as unknown,
  canApprove: true,
  subscribedFor: [] as Array<string | null>,
  commands: [] as Array<unknown>,
  failure: null as string | null,
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's Mesh helper, without a helper process.
vi.mock(import("./state"), async (original) => ({
  ...(await original()),
  meshStatusAtomFor: ((environmentId: string | null) => {
    state.subscribedFor.push(environmentId);
    return environmentId === null ? Atom.make(AsyncResult.initial()) : state.status;
  }) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records the Mesh commands the prompt sends.
vi.mock(import("./api"), async (original) => ({
  ...(await original()),
  run: ((command: MeshCommand) => {
    state.commands.push(command);
    return state.failure === null
      ? Effect.void
      : Effect.fail(new MeshError({ reason: "rejected", detail: state.failure }));
  }) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's own server.
vi.mock(import("~/state/environments"), async (original) => ({
  ...(await original()),
  usePrimaryEnvironmentId: (() => "primary") as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- whether this session may approve pairings.
vi.mock(import("~/state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: (() => state.canApprove) as never,
}));

import { MeshPairingPromptHost } from "./MeshPairingPrompt";
import { MeshPairingRequests, type MeshRowProps } from "./MeshPairingRows";

const CODE = "0123-4567-89ab-cdef";

const incoming = (overrides: Partial<MeshPairing> = {}): MeshPairing => ({
  requestId: "request-box",
  peerId: "peer-box",
  instanceId: "box",
  name: "build box",
  direction: "incoming",
  code: CODE,
  state: "pending",
  expiresMs: 4_102_444_800_000,
  error: null,
  ...overrides,
});

const meshStatus = (pairings: ReadonlyArray<MeshPairing>, discovered = true): MeshStatus => ({
  available: true,
  enabled: true,
  state: "online",
  authUrl: null,
  error: null,
  instanceId: "studio-id",
  name: "studio",
  peers: discovered
    ? [{ peerId: "peer-box", instanceId: "box", name: "build box", online: true, paired: false }]
    : [],
  servers: [],
  controllers: [],
  pairings,
});

const statusAtom = () => state.status as Atom.Writable<AsyncResult.AsyncResult<MeshStatus>>;

function setup(status: MeshStatus, { canApprove = true, failure = null as string | null } = {}) {
  state.status = Atom.make(AsyncResult.success(status)).pipe(Atom.keepAlive);
  state.canApprove = canApprove;
  state.failure = failure;
  state.subscribedFor.length = 0;
  state.commands.length = 0;
  return AtomRegistry.make();
}

function Row({ title, description, control, children }: MeshRowProps) {
  return (
    <div>
      <h3>{title}</h3>
      <p>{description}</p>
      {control}
      {children}
    </div>
  );
}

const mount = (registry: AtomRegistry.AtomRegistry, rows?: MeshStatus) =>
  render(
    <RegistryContext.Provider value={registry}>
      <MeshPairingPromptHost />
      {rows === undefined ? null : (
        <MeshPairingRequests
          status={rows}
          action={() => null}
          canReview
          buttonSize="sm"
          row={Row}
        />
      )}
    </RegistryContext.Provider>,
  );

const dialog = () => page.getByRole("dialog");

it("asks about an incoming request with its emoji, and offers sharing first when allowed", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await mount(registry);
  await expect.element(dialog().getByText("build box wants to use this machine")).toBeVisible();
  for (const { name } of comparisonEmoji(CODE) ?? []) {
    await expect.element(dialog().getByText(name, { exact: true }).first()).toBeVisible();
  }
  await expect.element(page.getByRole("radiogroup", { name: "What it may do" })).toBeVisible();
  await expect.element(page.getByRole("radio", { name: "Full control and sharing" })).toBeChecked();
  await expect
    .element(page.getByRole("radio", { name: "Full control", exact: true }))
    .not.toBeChecked();
  await expect.element(page.getByRole("radio", { name: "Chat only" })).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "They match, approve" }));
  expect(state.commands).toEqual([
    { _tag: "approvePairing", requestId: "request-box", role: "control_fleet_sync" },
  ]);
});

it("preselects full control without sharing for a machine it did not discover", async () => {
  const registry = setup(meshStatus([incoming()], false));
  await using _screen = await mount(registry);
  await expect
    .element(page.getByRole("radio", { name: "Full control", exact: true }))
    .toBeChecked();
  await expect
    .element(page.getByRole("radio", { name: "Full control and sharing" }))
    .not.toBeInTheDocument();

  await userEvent.click(page.getByRole("radio", { name: "Chat only" }));
  await userEvent.click(page.getByRole("button", { name: "They match, approve" }));
  expect(state.commands).toEqual([
    { _tag: "approvePairing", requestId: "request-box", role: "control_no_ssh" },
  ]);
});

it("rejects, and keeps the prompt open with the failure when the command fails", async () => {
  const registry = setup(meshStatus([incoming()]), { failure: "The helper is not answering." });
  await using _screen = await mount(registry);
  await userEvent.click(page.getByRole("button", { name: "Reject" }));
  expect(state.commands).toEqual([{ _tag: "rejectPairing", requestId: "request-box" }]);
  await expect
    .element(dialog().getByRole("alert"))
    .toHaveTextContent("The helper is not answering.");
  await expect.element(dialog()).toBeVisible();
});

it("sets a closed request aside until Review brings it back", async () => {
  const status = meshStatus([incoming()]);
  const registry = setup(status);
  await using _screen = await mount(registry, status);
  await expect.element(dialog()).toBeVisible();

  await userEvent.keyboard("{Escape}");
  await expect.element(dialog()).not.toBeInTheDocument();
  expect(state.commands).toEqual([]);

  await userEvent.click(page.getByRole("button", { name: "Review" }));
  await expect.element(dialog()).toBeVisible();
});

it("closes by itself once the request is no longer pending", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await mount(registry);
  await expect.element(dialog()).toBeVisible();

  await act(() =>
    registry.set(statusAtom(), AsyncResult.success(meshStatus([incoming({ state: "approved" })]))),
  );
  await expect.element(dialog()).not.toBeInTheDocument();
});

it("shows nothing, and does not subscribe, for a session that may not approve", async () => {
  const registry = setup(meshStatus([incoming()]), { canApprove: false });
  await using _screen = await mount(registry);
  await expect.element(dialog()).not.toBeInTheDocument();
  expect(state.subscribedFor.every((environmentId) => environmentId === null)).toBe(true);
});
