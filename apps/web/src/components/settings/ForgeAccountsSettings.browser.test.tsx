import {
  type AccountRecord,
  AccountId,
  EnvironmentId,
  ProjectId,
  type ServerSettings,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  list: { atom: "accounts-list" },
  view: null as unknown,
  settings: null as unknown as Pick<
    ServerSettings,
    "forgeHostAccounts" | "projectSettingsOverrides" | "useOwnForgeLogin"
  >,
  updateSettings: vi.fn(),
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the section reads the account list and two permissions; a live environment would test the connection, not the rows.
vi.mock(import("@effect/atom-react"), async (original) => ({
  ...(await original()),
  // The account list, then each permission, which this case grants.
  useAtomValue: ((atom: unknown) =>
    atom === state.list ? AsyncResult.success(state.view) : true) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- names the list atom the mocked reader answers.
vi.mock(import("../../state/accounts"), async (original) => {
  const actual = await original();
  return { accounts: { ...actual.accounts, list: (() => state.list) as never } };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- records the settings patch a switch sends instead of sending it.
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: { label?: string }, options?: { label?: string }) =>
    options?.label === "save forge account default" ? state.updateSettings : vi.fn()) as never,
}));
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the settings each case starts from, without a server.
vi.mock(import("../../hooks/useSettings"), async (original) => ({
  ...(await original()),
  useEnvironmentSettings: ((_environmentId: string, select: (settings: unknown) => unknown) =>
    select(state.settings)) as never,
}));

import { ForgeAccountsSettings } from "./ForgeAccountsSettings";

const environmentId = EnvironmentId.make("environment-1");
const projectId = ProjectId.make("project-1");
const WORK = AccountId.make("00000000-0000-4000-8000-000000000001");

const work: AccountRecord = {
  id: WORK,
  kind: "github",
  label: "octo-work",
  identity: { host: "github.com", login: "octo-work" },
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
};

function setup(projectAccounts?: Readonly<Record<string, AccountId>>) {
  state.view = { accounts: [work], renewers: { [WORK]: { kind: "peer", name: "Studio Mac" } } };
  state.settings = {
    forgeHostAccounts: {},
    useOwnForgeLogin: false,
    projectSettingsOverrides:
      projectAccounts === undefined
        ? {}
        : { [projectId]: { defaultAutoPull: true, forgeHostAccounts: projectAccounts } },
  };
  state.updateSettings.mockReset().mockResolvedValue(AsyncResult.success({}));
}

describe("ForgeAccountsSettings", () => {
  it("shows which machine renews a forge account's sign-in", async () => {
    setup();
    await using _screen = await render(<ForgeAccountsSettings environmentId={environmentId} />);
    await expect.element(page.getByText(/Renewed by Studio Mac/)).toBeVisible();
  });

  it("protects an account pinned by another project on an older server", async () => {
    setup({ "github.com": WORK });
    await using _screen = await render(<ForgeAccountsSettings environmentId={environmentId} />);
    await expect.element(page.getByRole("button", { name: "Remove account" })).toBeDisabled();
    await expect.element(page.getByText(/Clear or replace this account/)).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Manage" }));
    await expect.element(page.getByRole("switch", { name: "Share with my fleet" })).toBeDisabled();
  });

  it("saves the project's own account for a host beside its other overrides", async () => {
    setup();
    state.settings = {
      ...state.settings,
      projectSettingsOverrides: { [projectId]: { defaultAutoPull: true } },
    };
    await using _screen = await render(
      <ForgeAccountsSettings environmentId={environmentId} projectId={projectId} />,
    );
    await userEvent.click(
      page.getByRole("switch", { name: "This project's account for github.com" }),
    );
    expect(state.updateSettings).toHaveBeenCalledWith({
      environmentId,
      input: {
        patch: {
          projectSettingsOverrides: {
            [projectId]: { defaultAutoPull: true, forgeHostAccounts: { "github.com": WORK } },
          },
        },
      },
    });
  });

  it("shows the project's saved account as chosen", async () => {
    setup({ "github.com": WORK });
    await using _screen = await render(
      <ForgeAccountsSettings environmentId={environmentId} projectId={projectId} />,
    );
    await expect
      .element(page.getByRole("switch", { name: "This project's account for github.com" }))
      .toBeChecked();
  });
});
