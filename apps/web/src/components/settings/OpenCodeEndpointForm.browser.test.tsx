import { RegistryContext } from "@effect/atom-react";
import type * as ProviderClientsModule from "@noli/client-runtime/provider-clients";
import {
  type AccountRecord,
  AccountId,
  AccountsRpcError,
  accountInstanceId,
  AuthAccessWriteScope,
  AuthProvidersManageScope,
  type AuthSessionState,
  EnvironmentId,
  ProviderDriverKind,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Redacted from "effect/Redacted";
import { AsyncResult, Atom } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  session: null as unknown,
  add: vi.fn(),
  update: vi.fn(),
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- OpenCode is out of the shipped registry until it is qualified; the add flow is only reachable through an injected one.
vi.mock(import("@noli/client-runtime/provider-clients"), async (original) => {
  const actual = await original();
  // vi.mock factories run before the module's imports.
  const { makeProviderClientRegistry } = await import("@noli/provider-core/client");
  const { ProviderDriverKind } = await import("@noli/contracts");
  const codex = actual.providerClients.get(ProviderDriverKind.make("codex"))!;
  return {
    ...actual,
    providerClients: makeProviderClientRegistry([
      ...actual.providerClients.definitions,
      {
        ...codex,
        driverKind: ProviderDriverKind.make("opencode"),
        label: "OpenCode",
        acpRegistryAgentIds: [],
      },
    ]),
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- a signed-in session with the scopes that add and update accounts, without a server.
vi.mock(import("@noli/client-runtime/state/session"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    createEnvironmentSessionAtoms: ((runtime: never) => ({
      ...actual.createEnvironmentSessionAtoms(runtime),
      sessionStateAtom: () => state.session,
    })) as never,
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records what the account commands send and answers as the server would.
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: { label?: string }) =>
    ({
      "environment-data:accounts:add": state.add,
      "environment-data:accounts:update": state.update,
    })[command.label ?? ""] ?? vi.fn()) as never,
}));

import { appAtomRegistry } from "~/rpc/atomRegistry";
import { AddProviderInstanceDialog } from "./AddProviderInstanceDialog";
import { EndpointAccountSection } from "./OpenCodeEndpointForm";

const environmentId = EnvironmentId.make("environment-1");
const accountId = AccountId.make("6f1e2d3c-4b5a-4987-8a6b-5c4d3e2f1a0b");
const baseUrl = "https://models.example.com/v1";

const endpointAccount: AccountRecord = {
  id: accountId,
  kind: "opencode-api-key",
  label: "OpenCode",
  identity: {},
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
  endpoint: { api: "openaiCompatible", baseUrl, models: ["qwen3-coder", "glm-4.6"] },
};

function setup() {
  const session: AuthSessionState = {
    authenticated: true,
    scopes: [AuthAccessWriteScope, AuthProvidersManageScope],
    auth: {
      policy: "remote-reachable",
      bootstrapMethods: ["one-time-token"],
      sessionMethods: ["bearer-access-token"],
      sessionCookieName: "noli_session",
    },
  };
  state.session = Atom.make(AsyncResult.success(session)).pipe(Atom.keepAlive);
  state.add.mockReset();
  state.update.mockReset();
}

describe("OpenCode custom-endpoint accounts", () => {
  it("adds an endpoint account, showing the endpoint's listing error first", async () => {
    setup();
    state.add.mockResolvedValueOnce(
      AsyncResult.failure(
        Cause.fail(new AccountsRpcError({ reason: "endpoint", detail: "The endpoint said 401." })),
      ),
    );
    const onCreated = vi.fn();
    const onOpenChange = vi.fn();
    await using _screen = await render(
      <RegistryContext.Provider value={appAtomRegistry}>
        <AddProviderInstanceDialog
          open
          environmentId={environmentId}
          environmentLabel="This Mac"
          onOpenChange={onOpenChange}
          onCreated={onCreated}
        />
      </RegistryContext.Provider>,
    );

    // The injected definition has no icon, so its initials join the radio's name.
    await userEvent.click(page.getByRole("radio", { name: /OpenCode$/ }));
    await userEvent.click(page.getByRole("button", { name: "Add a custom endpoint" }));
    await userEvent.fill(page.getByLabelText("Base URL"), baseUrl);
    await userEvent.fill(page.getByLabelText("API key"), "sk-endpoint");
    await userEvent.click(page.getByRole("button", { name: "Add account" }));

    await expect.element(page.getByRole("alert")).toHaveTextContent("The endpoint said 401.");
    const [sent] = state.add.mock.calls[0]!;
    expect(sent).toEqual({
      environmentId,
      input: { kind: "opencode-api-key", apiKey: expect.anything(), baseUrl },
    });
    expect(Redacted.value(sent.input.apiKey)).toBe("sk-endpoint");
    expect(onCreated).not.toHaveBeenCalled();

    state.add.mockResolvedValueOnce(AsyncResult.success(endpointAccount));
    await userEvent.click(page.getByRole("button", { name: "Add account" }));

    await vi.waitFor(() =>
      expect(onCreated).toHaveBeenCalledWith(
        accountInstanceId(accountId),
        ProviderDriverKind.make("opencode"),
      ),
    );
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("shows the endpoint and its model count, and lists the models again on refresh", async () => {
    setup();
    state.update.mockResolvedValueOnce(AsyncResult.success(endpointAccount));
    await using _screen = await render(
      <RegistryContext.Provider value={appAtomRegistry}>
        <EndpointAccountSection
          environmentId={environmentId}
          account={endpointAccount}
          readOnly={false}
        />
      </RegistryContext.Provider>,
    );

    await expect.element(page.getByText("models.example.com, 2 models")).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Refresh models" }));

    expect(state.update).toHaveBeenCalledWith({
      environmentId,
      input: { id: accountId, refreshModels: true },
    });
  });

  it("leaves OpenCode out of the shipped registry while its driver is unqualified", async () => {
    const shipped = await vi.importActual<typeof ProviderClientsModule>(
      "@noli/client-runtime/provider-clients",
    );
    expect(shipped.providerClients.get(ProviderDriverKind.make("opencode"))).toBeUndefined();
  });
});
