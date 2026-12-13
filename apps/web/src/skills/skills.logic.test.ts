import type { SkillEntry } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  beginToggle,
  finishToggle,
  nextDisabledSkills,
  packSkillFolder,
  settledToggles,
  skillGroups,
  type SkillToggles,
} from "./skills.logic";

const entry = (name: string, source: SkillEntry["source"], enabled = true): SkillEntry => ({
  name,
  source,
  providers: [],
  enabled,
  removable: source === "custom",
});

const text = (value: string) => new Blob([value]);

async function tarEntries(archive: Blob) {
  const bytes = new Uint8Array(await archive.arrayBuffer());
  const decoder = new TextDecoder();
  const field = (header: Uint8Array, offset: number, length: number) =>
    decoder.decode(header.subarray(offset, offset + length)).replace(/\0.*$/su, "");
  const entries: { path: string; mode: string; body: string }[] = [];
  let offset = 0;
  while (offset + 512 <= bytes.length && bytes[offset] !== 0) {
    const header = bytes.subarray(offset, offset + 512);
    const name = field(header, 0, 100);
    const prefix = field(header, 345, 155);
    const size = Number.parseInt(field(header, 124, 12), 8);
    const body = decoder.decode(bytes.subarray(offset + 512, offset + 512 + size));
    entries.push({ path: prefix ? `${prefix}/${name}` : name, mode: field(header, 100, 8), body });
    offset += 512 + Math.ceil(size / 512) * 512;
  }
  return entries;
}

describe("skillGroups", () => {
  it("lists Bundled, then Custom, then From providers, names sorted, empty groups left out", () => {
    const groups = skillGroups(
      [
        entry("zeta", "custom"),
        entry("review-loop", "bundled"),
        entry("alpha", "custom"),
        entry("council", "bundled"),
      ],
      new Map(),
    );
    expect(groups.map((group) => [group.source, group.rows.map((row) => row.entry.name)])).toEqual([
      ["bundled", ["council", "review-loop"]],
      ["custom", ["alpha", "zeta"]],
    ]);
  });
});

describe("skill switches", () => {
  const rowFor = (toggles: SkillToggles, skill: SkillEntry) =>
    skillGroups([skill], toggles)[0]!.rows[0]!;

  it("shows the change at once and reverts with the reason when the settings update fails", () => {
    const council = entry("council", "bundled", true);
    const sending = beginToggle(new Map(), "council", false);
    expect(rowFor(sending, council)).toMatchObject({ enabled: false, pending: true });

    const failed = finishToggle(sending, "council", false, "Settings could not be saved.");
    expect(rowFor(failed, council)).toMatchObject({
      enabled: true,
      pending: false,
      failure: "Settings could not be saved.",
    });
  });

  it("holds the new value after the save until the skill list shows it", () => {
    const applied = finishToggle(beginToggle(new Map(), "council", false), "council", false, null);
    const stale = [entry("council", "bundled", true)];
    expect(settledToggles(applied, stale)).toBe(applied);
    expect(rowFor(applied, stale[0]!).enabled).toBe(false);
    expect(settledToggles(applied, [entry("council", "bundled", false)]).size).toBe(0);
  });

  it("keeps a quick earlier change when a second skill is switched before the first saves", () => {
    const first = beginToggle(new Map(), "council", false);
    expect(nextDisabledSkills(["Other"], first, "review-loop", false)).toEqual([
      "Other",
      "council",
      "review-loop",
    ]);
    expect(nextDisabledSkills(["Council", "x"], new Map(), "council", true)).toEqual(["x"]);
  });
});

describe("packSkillFolder", () => {
  it("packs the folder under its own name, splitting long paths into the ustar prefix", async () => {
    const long = `my-skill/${"d".repeat(60)}/${"f".repeat(60)}.md`;
    const result = packSkillFolder([
      { path: "my-skill/SKILL.md", file: text("---\nname: my-skill\n---\n") },
      { path: "my-skill/scripts/run.sh", file: text("#!/bin/sh\n") },
      { path: long, file: text("x") },
    ]);
    if (!result.ok) throw new Error(`refused: ${result.problem}`);
    expect(result.archive.name).toBe("my-skill.tar");
    const entries = await tarEntries(result.archive);
    expect(entries.map((item) => item.path)).toEqual([
      "my-skill/SKILL.md",
      "my-skill/scripts/run.sh",
      long,
    ]);
    expect(entries[1]!.body).toBe("#!/bin/sh\n");
    // Plain read/write only: no setuid, setgid, sticky or exec bits from the browser.
    expect(new Set(entries.map((item) => item.mode))).toEqual(new Set(["0000644"]));
  });

  it.each([
    ["a parent segment", "my-skill/../escape.md"],
    ["an absolute path", "/etc/passwd"],
    ["a control character", "my-skill/bad\u0007name.md"],
    ["a backslash", "my-skill\\SKILL.md"],
    ["a drive colon", "C:/SKILL.md"],
  ])("refuses %s", (_label, path) => {
    expect(
      packSkillFolder([
        { path: "my-skill/SKILL.md", file: text("x") },
        { path, file: text("x") },
      ]),
    ).toEqual({ ok: false, problem: "unsafe", path });
  });

  it("refuses a duplicate path and a folder without SKILL.md at its top level", () => {
    expect(
      packSkillFolder([
        { path: "my-skill/SKILL.md", file: text("x") },
        { path: "my-skill/SKILL.md", file: text("y") },
      ]),
    ).toMatchObject({ ok: false, problem: "unsafe" });
    expect(packSkillFolder([{ path: "my-skill/nested/SKILL.md", file: text("x") }])).toEqual({
      ok: false,
      problem: "no-skill",
    });
  });
});
