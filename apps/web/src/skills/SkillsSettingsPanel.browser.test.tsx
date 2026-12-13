import { EnvironmentId, type SkillEntry, type SkillsState } from "@noli/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../test/render";
import type { SkillsView } from "./useSkills";

const machine = vi.hoisted(() => {
  let state: SkillsState = { skills: [], operations: [] };
  const listeners = new Set<() => void>();
  return {
    get: () => state,
    set: (next: SkillsState) => {
      state = next;
      for (const listener of listeners) listener();
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    install: vi.fn(),
    upload: vi.fn(),
  };
});

// oxlint-disable-next-line noli/no-mock-soup-in-tests -- stands in for the machine's skills stream and commands; the page's rows and dialogs are what is under test.
vi.mock(import("./useSkills"), async () => {
  // A hoisted mock factory can't read the file's own imports.
  const { useSyncExternalStore } = await import("react");
  return {
    useSkills: (): SkillsView => ({
      state: useSyncExternalStore(machine.subscribe, machine.get),
      error: null,
      refresh: () => {},
      disabledSkills: [],
      canManage: true,
      canWriteSettings: true,
      saveDisabledSkills: async () => ({ ok: true, value: null }),
      install: machine.install,
      remove: async () => ({ ok: false, message: "unused" }),
      readDetail: async (name) => ({
        ok: true,
        value: {
          entry: bundled,
          document: `---\nname: ${name}\nversion: 2\n---\n# Council steps\n`,
          files: [{ path: "SKILL.md", size: 40 }],
        },
      }),
      readFile: async () => ({ ok: false, message: "unused" }),
    }),
  };
});
// oxlint-disable-next-line noli/no-mock-soup-in-tests -- the signed upload route needs a live server; the install only needs its attachment id.
vi.mock(import("./uploadSkillFile"), () => ({ uploadSkillFile: machine.upload }));

import { SkillsSettings } from "./SkillsSettingsPanel";

const environmentId = EnvironmentId.make("environment-skills");
const bundled: SkillEntry = {
  name: "council",
  description: "Ask several models.",
  source: "bundled",
  providers: [],
  enabled: true,
  removable: false,
};

describe("SkillsSettings", () => {
  it("installs an uploaded skill and lists it under Custom, with Delete only for it", async () => {
    machine.set({ skills: [bundled], operations: [] });
    machine.upload.mockResolvedValue({ ok: true, attachmentId: "attachment-1" });
    machine.install.mockImplementation(async (input: { operationId: string }) => {
      const operation = {
        id: input.operationId,
        kind: "install" as const,
        name: "my-skill",
        state: "succeeded" as const,
        message: null,
        startedAt: 1,
        finishedAt: 2,
      };
      machine.set({
        skills: [
          bundled,
          { name: "my-skill", source: "custom", providers: [], enabled: true, removable: true },
        ],
        operations: [operation],
      });
      return { ok: true, value: operation };
    });

    await using _screen = await render(<SkillsSettings environmentId={environmentId} />);
    await expect.element(page.getByText("council")).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Delete…" })).not.toBeInTheDocument();

    await userEvent.click(page.getByRole("button", { name: "Install skill" }));
    await userEvent.upload(
      page.getByLabelText("Skill file"),
      new File(["---\nname: my-skill\n---\n"], "SKILL.md", { type: "text/markdown" }),
    );
    const install = page.getByRole("button", { name: "Install", exact: true });
    await expect.element(install).toBeDisabled();
    await userEvent.click(page.getByRole("checkbox"));
    await userEvent.click(install);

    await expect.element(page.getByText("Installed my-skill")).toBeVisible();
    expect(machine.install).toHaveBeenCalledWith(
      expect.objectContaining({
        source: { _tag: "upload", attachmentId: "attachment-1", fileName: "SKILL.md" },
        trust: true,
      }),
    );
    await expect.element(page.getByRole("switch", { name: "Use my-skill" })).toBeChecked();
    await expect.element(page.getByRole("button", { name: "Delete…" })).toBeVisible();
    expect(page.getByRole("button", { name: "Delete…" }).elements()).toHaveLength(1);
  });

  it("opens View in front of the page with the skill's frontmatter and document", async () => {
    machine.set({ skills: [bundled], operations: [] });
    await using _screen = await render(<SkillsSettings environmentId={environmentId} />);
    await userEvent.click(page.getByRole("button", { name: "View" }));

    const dialog = page.getByRole("dialog");
    await expect.element(dialog.getByRole("heading", { name: "Council steps" })).toBeVisible();
    await expect.element(dialog.getByText("version")).toBeVisible();
    const heading = dialog.getByRole("heading", { name: "Council steps" }).element();
    const box = heading.getBoundingClientRect();
    const topmost = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
    expect(dialog.element().contains(topmost)).toBe(true);
  });
});
