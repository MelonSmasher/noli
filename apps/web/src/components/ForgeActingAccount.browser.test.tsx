import { EnvironmentId, ProjectId } from "@noli/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";

const state = vi.hoisted(() => ({
  asked: [] as Array<unknown>,
  acting: null as unknown,
}));

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the line reads only the server's answer for one checkout; a live connection would test the transport, not the wording.
vi.mock(import("../state/accounts"), async (original) => {
  const actual = await original();
  return {
    accounts: {
      ...actual.accounts,
      forgeActing: ((target: unknown) => {
        state.asked.push(target);
        return target;
      }) as never,
    },
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- hands that answer to the component without a connected environment.
vi.mock(import("../state/query"), async (original) => ({
  ...(await original()),
  useEnvironmentQuery: ((query: unknown) => ({
    data: query === null ? null : state.acting,
    error: null,
    isPending: false,
    refresh: vi.fn(),
  })) as never,
}));

import { ForgeActingAccount } from "./ForgeActingAccount";

const environmentId = EnvironmentId.make("environment-1");

describe("ForgeActingAccount", () => {
  it("shows the account the checkout's binding acts as", async () => {
    state.asked = [];
    state.acting = {
      host: "github.com",
      source: "account",
      accountId: "00000000-0000-4000-8000-000000000001",
      login: "octo-work",
    };
    await using _screen = await render(
      <ForgeActingAccount environmentId={environmentId} cwd="/work/repo" provider="github" />,
    );
    await expect.element(page.getByText("Provider API · As octo-work on github.com")).toBeVisible();
    expect(state.asked).toContainEqual({
      environmentId,
      input: { kind: "github", cwd: "/work/repo" },
    });
  });

  it("says when the write would use this machine's own login", async () => {
    state.acting = { host: "gitlab.com", source: "own" };
    await using _screen = await render(
      <ForgeActingAccount environmentId={environmentId} cwd="/work/repo" provider="gitlab" />,
    );
    await expect
      .element(page.getByText("Provider API · As this machine's login on gitlab.com"))
      .toBeVisible();
  });

  it("asks by project and host where a pull request has no checkout", async () => {
    state.asked = [];
    state.acting = { host: "github.com", source: "account", login: "octo-work" };
    const projectId = ProjectId.make("project-1");
    await using _screen = await render(
      <ForgeActingAccount
        environmentId={environmentId}
        cwd={null}
        project={{ projectId, host: "github.com" }}
        provider="github"
      />,
    );
    await expect.element(page.getByText("As octo-work on github.com")).toBeVisible();
    expect(state.asked).toContainEqual({
      environmentId,
      input: { kind: "github", projectId, host: "github.com" },
    });
  });

  it("shows a local profile only for a project on a capable machine", async () => {
    const project = { projectId: ProjectId.make("web"), host: "bitbucket.org" };
    state.asked = [];
    state.acting = { host: project.host, source: "account", profileLabel: "Work" };
    await using screen = await render(
      <ForgeActingAccount
        environmentId={environmentId}
        cwd={null}
        project={project}
        provider="bitbucket"
      />,
    );
    expect(state.asked).toEqual([]);
    await screen.rerender(
      <ForgeActingAccount
        environmentId={environmentId}
        cwd={null}
        project={project}
        provider="bitbucket"
        supportsProfiles
      />,
    );
    await expect.element(page.getByText("Using profile Work on bitbucket.org")).toBeVisible();
    expect(state.asked).toContainEqual({ environmentId, input: { ...project, kind: "bitbucket" } });
  });

  it("shows nothing for a host whose writes use the user's own tools", async () => {
    state.asked = [];
    state.acting = { host: "dev.azure.com", source: "none" };
    await using _screen = await render(
      <ForgeActingAccount environmentId={environmentId} cwd="/work/repo" provider="azure-devops" />,
    );
    await expect.element(page.getByText("No account on dev.azure.com")).not.toBeInTheDocument();
    expect(state.asked).toEqual([]);
  });
});
