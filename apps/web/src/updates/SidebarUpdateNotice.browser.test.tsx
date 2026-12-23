import type { EnvironmentId } from "@noli/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";
import { UpdateNoticeView } from "./SidebarUpdateNotice";
import type { UpdateNoticeItem } from "./updateNotices.logic";

const BOX = "box" as EnvironmentId;
const claude: UpdateNoticeItem = {
  key: "box:claude-code",
  name: "Claude Code",
  version: "2.2.0",
  machine: null,
  state: "offer",
  detail: null,
  target: { kind: "tool", environmentId: BOX, tool: "claude-code", offerId: "a".repeat(32) },
};
const noli: UpdateNoticeItem = {
  key: "box:noli:peer",
  name: "Noli",
  version: "1.1.0",
  machine: "studio",
  state: "offer",
  detail: null,
  target: { kind: "app", environmentId: BOX, instanceId: "peer", release: "1.1.0" },
};

const mount = (items: ReadonlyArray<UpdateNoticeItem>) => {
  const onUpdate = vi.fn(async () => undefined);
  const onDismiss = vi.fn();
  return {
    onUpdate,
    onDismiss,
    screen: render(
      <div style={{ width: 240 }}>
        <UpdateNoticeView items={items} onUpdate={onUpdate} onDismiss={onDismiss} />
      </div>,
    ),
  };
};

describe("UpdateNoticeView", () => {
  it("installs a single update from the sidebar row itself", async () => {
    const { screen, onUpdate, onDismiss } = mount([claude]);
    await using _screen = await screen;
    await expect.element(page.getByText("Claude Code 2.2.0")).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Update Claude Code" }));
    expect(onUpdate).toHaveBeenCalledExactlyOnceWith(claude);
    await userEvent.click(page.getByRole("button", { name: "Dismiss the Claude Code notice" }));
    expect(onDismiss).toHaveBeenCalledExactlyOnceWith(claude);
  });

  it("lists several updates with a button each, naming the other machine", async () => {
    const { screen, onUpdate } = mount([claude, noli]);
    await using _screen = await screen;
    await userEvent.click(page.getByRole("button", { name: "2 updates available" }));
    await expect.element(page.getByText("studio · Update available")).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Update Noli on studio" }));
    expect(onUpdate).toHaveBeenCalledExactlyOnceWith(noli);
  });

  it("has nothing to press while an update runs", async () => {
    const running = { ...claude, state: "running", detail: "Downloading…", target: null } as const;
    const { screen } = mount([running]);
    await using _screen = await screen;
    await expect.element(page.getByRole("status")).toHaveTextContent("Downloading…");
    // Not even Dismiss: it would hide how the update ends.
    await expect.element(page.getByRole("button")).not.toBeInTheDocument();
  });
});
