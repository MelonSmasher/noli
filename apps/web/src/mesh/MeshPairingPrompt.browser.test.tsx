import { RegistryContext, useAtomValue } from "@effect/atom-react";
import {
  EnvironmentId,
  type MeshCommand,
  MeshError,
  type MeshPairing,
  type MeshStatus,
} from "@noli/contracts";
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
  shown: null as unknown,
  decisions: null as unknown,
  canApprove: true,
  subscribedFor: [] as Array<string | null>,
  commands: [] as Array<unknown>,
  failure: null as string | null,
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- this machine's Mesh helper, without a helper process.
vi.mock(import("./state"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    meshStatusAtomFor: ((environmentId: string | null) => {
      state.subscribedFor.push(environmentId);
      if (environmentId === null) return Atom.make(AsyncResult.initial());
      state.shown ??= actual.keepingExpiredPairings(state.status as never);
      return state.shown;
    }) as never,
    meshIncomingDecisionsAtomFor: ((environmentId: string | null) => {
      if (environmentId === null) return actual.meshIncomingDecisionsAtomFor(null);
      state.shown ??= actual.keepingExpiredPairings(state.status as never);
      state.decisions ??= actual.incomingDecisions(state.shown as never);
      return state.decisions;
    }) as never,
  };
});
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
import { meshStatusAtomFor } from "./state";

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
  state.shown = null;
  state.decisions = null;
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

it("says a request expired, after the helper forgets it, until dismissed", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await mount(registry);
  await expect.element(dialog().getByText(/Open until /)).toBeInTheDocument();

  const update = (pairings: ReadonlyArray<MeshPairing>) =>
    act(() => registry.set(statusAtom(), AsyncResult.success(meshStatus(pairings))));
  await update([incoming({ state: "expired", code: "" })]);
  await update([]);
  // The helper restarts: its status is unavailable for a moment.
  await act(() =>
    registry.set(
      statusAtom(),
      AsyncResult.success({ ...meshStatus([], false), available: false, enabled: false }),
    ),
  );
  await update([]);
  await expect
    .element(dialog().getByText("This request expired. Pair again from the other machine."))
    .toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Dismiss" }));
  await expect.element(dialog()).not.toBeInTheDocument();
  await update([]);
  await expect.element(dialog()).not.toBeInTheDocument();
});

const LATER = 4_102_445_000_000;
const LATEST = 4_102_445_200_000;

it("shows no expired request it never saw, nor one a newer request replaced", async () => {
  const old = incoming({ state: "expired", code: "" });
  const registry = setup(meshStatus([old]));
  await using _screen = await mount(registry);
  await expect.element(dialog()).not.toBeInTheDocument();

  const update = (pairings: ReadonlyArray<MeshPairing>) =>
    act(() => registry.set(statusAtom(), AsyncResult.success(meshStatus(pairings))));
  const expired = incoming({
    requestId: "request-new",
    expiresMs: LATER,
    state: "expired",
    code: "",
  });
  await update([old, incoming({ requestId: "request-new", expiresMs: LATER })]);
  await update([old, expired]);
  await expect.element(dialog().getByText(/This request expired/)).toBeVisible();
  // The helper still reports the expired request while the newer one runs and completes.
  await update([old, expired, incoming({ requestId: "request-newest", expiresMs: LATEST })]);
  await update([
    old,
    expired,
    incoming({ requestId: "request-newest", expiresMs: LATEST, state: "complete", code: "" }),
  ]);
  await expect.element(dialog()).not.toBeInTheDocument();
});

it("drops an expired notice when a newer request completes within one update", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await mount(registry);
  await act(() =>
    registry.set(
      statusAtom(),
      AsyncResult.success(
        meshStatus([
          incoming({ state: "expired", code: "" }),
          incoming({ requestId: "request-new", expiresMs: LATER, state: "complete", code: "" }),
        ]),
      ),
    ),
  );
  await expect.element(dialog()).not.toBeInTheDocument();
});

it("does not call a request that left without expiring expired", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await mount(registry);
  await expect.element(dialog()).toBeVisible();
  // A request that completed or was rejected while this client was away.
  await act(() => registry.set(statusAtom(), AsyncResult.success(meshStatus([]))));
  await expect.element(dialog()).not.toBeInTheDocument();
});

/** The Settings rows, reading the same kept status as the popup. */
function ShownRows() {
  const status = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(EnvironmentId.make("primary"))),
    () => null,
  );
  return status === null ? null : (
    <MeshPairingRequests status={status} action={() => null} canReview buttonSize="sm" row={Row} />
  );
}

it("opens no expired popup for a request approved anywhere; its row says it expired", async () => {
  const registry = setup(meshStatus([incoming()]));
  await using _screen = await render(
    <RegistryContext.Provider value={registry}>
      <MeshPairingPromptHost />
      <ShownRows />
    </RegistryContext.Provider>,
  );
  await expect.element(dialog()).toBeVisible();
  // Approved in another client, or here with the answer lost: only the status says so.
  const update = (pairings: ReadonlyArray<MeshPairing>) =>
    act(() => registry.set(statusAtom(), AsyncResult.success(meshStatus(pairings))));
  await update([incoming({ state: "approved" })]);
  await update([incoming({ state: "expired", code: "" })]);
  await update([]);
  const notice = page.getByText("This request expired. Pair again from the other machine.");
  await expect.element(dialog()).not.toBeInTheDocument();
  await expect.element(notice).toBeVisible();

  await userEvent.click(page.getByRole("button", { name: "Dismiss" }));
  await expect.element(notice).not.toBeInTheDocument();
});

it("asks about a live request before saying another one expired", async () => {
  const laptop = incoming({
    requestId: "request-laptop",
    peerId: "peer-laptop",
    name: "laptop",
    expiresMs: LATER,
  });
  // Seen under way first, so the expired one is shown.
  const registry = setup(meshStatus([incoming(), laptop]));
  await using _screen = await mount(registry);
  await act(() =>
    registry.set(
      statusAtom(),
      AsyncResult.success(meshStatus([incoming({ state: "expired", code: "" }), laptop])),
    ),
  );
  await expect.element(dialog().getByText("laptop wants to use this machine")).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await expect
    .element(dialog().getByText("This request expired. Pair again from the other machine."))
    .toBeVisible();
});

it("offers Pair on an expired outgoing row only for an online machine that is not paired", async () => {
  const outgoing = incoming({ direction: "outgoing", state: "expired", code: "" });
  const rows = (paired: boolean, online = true): MeshStatus => ({
    ...meshStatus([outgoing]),
    peers: [{ peerId: "peer-box", instanceId: "box", name: "build box", online, paired }],
  });
  const registry = setup(meshStatus([]));
  const renderRows = (status: MeshStatus) =>
    render(
      <RegistryContext.Provider value={registry}>
        <MeshPairingRequests
          status={status}
          action={(label) => <button type="button">{label}</button>}
          canReview
          buttonSize="sm"
          row={Row}
        />
      </RegistryContext.Provider>,
    );
  {
    await using _screen = await renderRows(rows(false));
    await expect.element(page.getByText("This request expired.", { exact: true })).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Pair" })).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Dismiss" })).toBeVisible();
  }
  for (const status of [rows(true), rows(false, false)]) {
    await using _screen = await renderRows(status);
    await expect.element(page.getByRole("button", { name: "Dismiss" })).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Pair" })).not.toBeInTheDocument();
  }
});

it("shows nothing, and does not subscribe, for a session that may not approve", async () => {
  const registry = setup(meshStatus([incoming()]), { canApprove: false });
  await using _screen = await mount(registry);
  await expect.element(dialog()).not.toBeInTheDocument();
  expect(state.subscribedFor.every((environmentId) => environmentId === null)).toBe(true);
});
