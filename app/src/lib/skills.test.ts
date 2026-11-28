import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { boundedSkillText, failureMessage, finishedOperations, installedSkill, reconcileIntents, settleIntents, skillDetail, skillDocument, skillDirectory, skillGroups, skillInventory, skillMetadata, skillPath, skillRow, uploadSkill, SKILL_FILE_LIMIT, SKILL_TEXT_LIMIT, type Skill, type SkillIntent } from "./skills";
import { NATIVE_PAGES } from "./native-settings";
import { SETTINGS_SECTIONS, scopeSentence } from "./settings-sections";

function directoryFile(path: string, text: string): File {
  const file = new File([text], path.split("/").at(-1)!);
  Object.defineProperty(file, "webkitRelativePath", { value: path });
  return file;
}
test("skills are a machine-only top-level section, not a native page", () => {
  expect(SETTINGS_SECTIONS.filter(section => section.id === "skills")).toHaveLength(1);
  expect(NATIVE_PAGES.some(page => (page.id as string) === "skills")).toBe(false);
  expect(scopeSentence("skills", true)?.machineOnly).toBe(true);
});
test("bundled skills cannot become deletable even if inventory says removable", () => {
  const item = { id: "opaque", name: "Review", source: "bundled", enabled: false, managed: true, removable: true, toggleable: true };
  expect(skillInventory({ items: [item] })[0]).toEqual({ ...item, removable: false });
  expect(() => skillInventory({ items: [{ ...item, id: null }] })).toThrow();
});
test("custom, registry and auto-learn skills keep their delete action from the server", () => {
  for (const source of ["custom", "registry", "auto-learn"]) {
    const item = { id: source, name: source, source, enabled: true, managed: false, removable: true, toggleable: true };
    expect(skillInventory({ items: [item] })[0]!.removable).toBe(true);
    expect(skillInventory({ items: [{ ...item, removable: false }] })[0]!.removable).toBe(false);
  }
});
test("file preview enforces a byte bound including multibyte text", () => {
  expect(boundedSkillText("hello")).toBe("hello");
  expect(() => boundedSkillText("é".repeat(SKILL_TEXT_LIMIT / 2 + 1))).toThrow();
  expect(() => boundedSkillText(null)).toThrow();
});
test("directory tar preserves nested relative paths and valid checksummed headers", async () => {
  const archive = skillDirectory([directoryFile("demo/SKILL.md", "# Demo"), directoryFile("demo/scripts/run.sh", "echo hi")]);
  expect(archive.name).toBe("skill.tar");
  const bytes = new Uint8Array(await archive.arrayBuffer());
  const decoder = new TextDecoder();
  expect(decoder.decode(bytes.slice(0, 100)).replace(/\0.*$/s, "")).toBe("demo/SKILL.md");
  expect(decoder.decode(bytes.slice(1024, 1124)).replace(/\0.*$/s, "")).toBe("demo/scripts/run.sh");
  const checksum = Number.parseInt(decoder.decode(bytes.slice(148, 154)), 8);
  const header = bytes.slice(0, 512); header.fill(32, 148, 156);
  expect(header.reduce((sum, byte) => sum + byte, 0)).toBe(checksum);
  expect(decoder.decode(bytes.slice(512, 518))).toBe("# Demo");
});
test("directory upload refuses traversal, missing skill roots, duplicates and oversized files", () => {
  for (const path of ["/root/SKILL.md", "demo/../SKILL.md", "C:\\demo\\SKILL.md", "demo//SKILL.md"]) expect(skillPath(path)).toBe(false);
  expect(() => skillDirectory([directoryFile("demo/README.md", "x")])).toThrow();
  expect(() => skillDirectory([directoryFile("demo/SKILL.md", "x"), directoryFile("demo/SKILL.md", "y")])).toThrow();
  const large = directoryFile("demo/SKILL.md", "x"); Object.defineProperty(large, "size", { value: SKILL_FILE_LIMIT + 1 });
  expect(() => skillDirectory([large])).toThrow();
});
test("upload uses bounded sequential chunks, hashes and progress before finish", async () => {
  const calls: { name: string; parameters: Record<string, unknown>; confirmed: boolean }[] = [];
  const progress: number[] = [];
  await uploadSkill(new File(["abcdefg"], "SKILL.md"), async (name, parameters = {}, confirmed = false) => {
    calls.push({ name, parameters, confirmed });
    return name === "skills.upload.begin" ? { upload_id: "upload", chunk_size: 3 } : { received: true };
  }, sent => progress.push(sent));
  expect(calls.map(call => call.name)).toEqual(["skills.upload.begin", "skills.upload.chunk", "skills.upload.chunk", "skills.upload.chunk", "skills.upload.finish"]);
  expect(calls.every(call => call.confirmed)).toBe(true);
  expect(calls[0]!.parameters.sha256).toMatch(/^[a-f0-9]{64}$/);
  expect(calls.slice(1, 4).map(call => call.parameters.offset)).toEqual([0, 3, 6]);
  expect(calls.slice(1, 4).map(call => atob(call.parameters.content_base64 as string))).toEqual(["abc", "def", "g"]);
  expect(progress).toEqual([3, 6, 7]);
});
test("failed chunks never finish an upload", async () => {
  const names: string[] = [];
  await expect(uploadSkill(new File(["abc"], "SKILL.md"), async name => {
    names.push(name);
    if (name === "skills.upload.begin") return { upload_id: "x", chunk_size: 3 };
    throw new Error("Offline");
  }, () => {})).rejects.toThrow("Offline");
  expect(names).not.toContain("skills.upload.finish");
});
test("skills UI routes every workflow to a captured selected machine and profile, with app controls only", async () => {
  const read = (path: string) => readFile(new URL(`./components/settings/${path}`, import.meta.url), "utf8");
  const [page, install, details] = await Promise.all([read("SkillsSettings.svelte"), read("skills/InstallDialog.svelte"), read("skills/SkillDetails.svelte")]);
  expect(page).toContain('clientCall(machine, { command: "omp.control", profile: targetProfile');
  expect(page).toContain("token === generation && machine === machineId && targetProfile === profile");
  // Optimistic: the intent is recorded before the machine is asked.
  expect(page.indexOf('setIntent({ id: skill.id, action, state: "sending" })')).toBeLessThan(page.indexOf("await owner.workflow(`skills.${action}`"));
  expect(page).toContain('skill.source !== "bundled"');
  expect(page).toContain("pollWhileVisible(");
  expect(page).toContain('role="switch"');
  expect(page).toContain('role="alertdialog"');
  expect(page).toContain('role="menu"');
  for (const source of [page, install, details]) {
    expect(source).not.toContain("window.confirm");
    expect(source).not.toContain("setInterval");
    expect(source).not.toContain("!local");
  }
  // File pickers are styled buttons; the native inputs are never visible.
  expect(install.match(/type="file"/g)).toHaveLength(2);
  expect(install.match(/class="visually-hidden" type="file"/g)).toHaveLength(2);
  expect(install).toContain("webkitdirectory");
  expect(details).toContain("<Markdown source={document_.body}");
  expect(details).toContain("<CodeBlock {text} {language}");
});

const skill = (id: string, source: string, extra: Partial<Skill> = {}): Skill => ({ id, name: id, source, enabled: true, managed: source === "bundled", removable: source === "custom", toggleable: true, ...extra });
test("skills group by source in a fixed order and leave out empty groups", () => {
  const groups = skillGroups([skill("b", "custom"), skill("x", "plugin-cache"), skill("a", "bundled"), skill("l", "auto-learn"), skill("c", "custom")], []);
  expect(groups.map(group => [group.label, group.rows.map(row => row.skill.id)])).toEqual([["Bundled", ["a"]], ["Custom", ["b", "c"]], ["Auto-learned", ["l"]], ["Plugin-cache", ["x"]]]);
  expect(skillGroups([], [])).toEqual([]);
});
test("rows show the intended state while a change is in flight and revert beside the machine's reason when it fails", () => {
  const off = skill("s", "custom", { enabled: false });
  expect(skillRow(off, undefined)).toEqual({ skill: off, enabled: false, pending: null, error: null });
  expect(skillRow(off, { id: "s", action: "enable", state: "sending" })).toEqual({ skill: off, enabled: true, pending: "enable", error: null });
  expect(skillRow(off, { id: "s", action: "enable", state: "accepted", operationId: "1" }).enabled).toBe(true);
  // Applied but not yet re-listed: the intended state without a spinner.
  expect(skillRow(off, { id: "s", action: "enable", state: "applied", appliedAt: 1 })).toEqual({ skill: off, enabled: true, pending: null, error: null });
  expect(skillRow(off, { id: "s", action: "remove", state: "applied", appliedAt: 1 }).pending).toBe("remove");
  const reason = "Bundled skills can be disabled but not deleted";
  expect(skillRow(off, { id: "s", action: "enable", state: "failed", error: reason })).toEqual({ skill: off, enabled: false, pending: null, error: { action: "enable", message: reason } });
  expect(skillRow(off, { id: "s", action: "remove", state: "failed" }).error?.message).toBe("The machine could not apply this change.");
  // A refused delete (stale list, another client) leaves the skill in place with the machine's reason.
  const bundled = skill("b", "bundled");
  expect(skillRow(bundled, { id: "b", action: "remove", state: "failed", error: reason })).toEqual({ skill: bundled, enabled: true, pending: null, error: { action: "remove", message: reason } });
  expect(failureMessage({ class: "input", code: "skills.bundled", message: reason, correlation_id: "", retry: { kind: "never" } })).toBe(reason);
});
test("errors are reported per skill with the machine's message verbatim", () => {
  const intents: SkillIntent[] = [
    { id: "a", action: "disable", state: "accepted", operationId: "op-a" },
    { id: "b", action: "remove", state: "accepted", operationId: "op-b" },
    { id: "c", action: "enable", state: "accepted", operationId: "op-c" },
  ];
  const settled = settleIntents(intents, [
    { operation_id: "op-a", workflow: "skills.disable", state: "applied" },
    { operation_id: "op-b", workflow: "skills.remove", state: "failed", error: "Native SDK rejected the request; existing state is preserved where supported" },
    { operation_id: "op-c", workflow: "skills.enable", state: "running" },
  ], 4);
  expect(settled).toEqual([
    { id: "a", action: "disable", state: "applied", operationId: "op-a", appliedAt: 4 },
    { id: "b", action: "remove", state: "failed", operationId: "op-b", error: "Native SDK rejected the request; existing state is preserved where supported" },
    intents[2]!,
  ]);
  const rows = skillGroups([skill("a", "bundled"), skill("b", "custom"), skill("c", "custom", { enabled: false })], settled).flatMap(group => group.rows);
  expect(rows.map(row => row.error?.message ?? null)).toEqual([null, "Native SDK rejected the request; existing state is preserved where supported", null]);
  // Nothing finished: the same array, so nothing re-renders.
  const unchanged = intents.slice(2);
  expect(settleIntents(unchanged, [], 4)).toBe(unchanged);
  expect(failureMessage(new Error("Skill URL must resolve only to public addresses"))).toBe("Skill URL must resolve only to public addresses");
  expect(failureMessage({ code: "x", message: "Too many pending skill operations." })).toBe("Too many pending skill operations.");
});
test("only an inventory requested after a change applied ends it; failures stay until dismissed", () => {
  const items = [skill("a", "custom"), skill("b", "custom")];
  const intents: SkillIntent[] = [
    { id: "a", action: "disable", state: "applied", appliedAt: 3 },
    { id: "b", action: "enable", state: "failed", error: "x" },
    { id: "gone", action: "remove", state: "applied", appliedAt: 3 },
  ];
  // Requested before (or as) it applied: the inventory may predate the change.
  expect(reconcileIntents(intents, items, 3)).toEqual(intents.slice(0, 2));
  expect(reconcileIntents(intents, items, 4)).toEqual([intents[1]!]);
  expect(installedSkill(items, [...items, skill("new", "custom")])?.id).toBe("new");
  expect(installedSkill(items, items)).toBeUndefined();
});
test("frontmatter becomes key/value metadata and details are validated", () => {
  expect(skillMetadata("name: modernize\ndescription: >-\n  Modernize a codebase\n  safely.\nlicense: \"MIT\"\nallowed-tools:\n  - read\n  - bash\nnotes: |\n  one\n  two")).toEqual([
    { key: "name", value: "modernize" }, { key: "description", value: "Modernize a codebase safely." }, { key: "license", value: "MIT" }, { key: "allowed-tools", value: "read, bash" }, { key: "notes", value: "one\ntwo" },
  ]);
  expect(skillDetail({ content: "# a", files: [{ path: "references/a.md", size: 3 }, { path: "SKILL.md", size: 3 }, { path: "scripts/run.sh", size: 9 }] })).toEqual({ content: "# a", files: [{ path: "SKILL.md", size: 3 }, { path: "references/a.md", size: 3 }, { path: "scripts/run.sh", size: 9 }] });
  for (const files of [[{ path: "../x", size: 1 }], [{ path: "a", size: -1 }], "nope"]) expect(() => skillDetail({ content: "", files })).toThrow();
  expect(() => skillDetail({ files: [] })).toThrow();
});
test("a repeated frontmatter key yields one metadata entry, so the detail sheet's keyed list never repeats a key", () => {
  const metadata = skillMetadata(skillDocument("---\nname: dup\nlicense: MIT\nversion: 1\nlicense: Apache-2.0\n---\nBody").frontmatter);
  expect(metadata).toEqual([{ key: "name", value: "dup" }, { key: "license", value: "Apache-2.0" }, { key: "version", value: "1" }]);
  expect(new Set(metadata.map(entry => entry.key)).size).toBe(metadata.length);
});

test("accepted skill operation projection is bounded and carries visible failures", async () => {
  const { skillOperations } = await import("./skills");
  expect(skillOperations(null)).toEqual([]);
  expect(skillOperations({ operations: [{ state: "pending" }] })).toEqual([]);
  const operations = Array.from({ length: 129 }, (_, index) => ({ operation_id: String(index), workflow: "skills.install", state: index === 128 ? "failed" : "pending", error: "x".repeat(4096) }));
  const projected = skillOperations({ operations });
  expect(projected).toHaveLength(128);
  expect(projected[127]?.state).toBe("failed");
  expect(projected[127]?.error).toHaveLength(2048);
});
test("completion reports only operations finished since the previous poll", () => {
  const old = { operation_id: "old", workflow: "skills.install", state: "failed" as const, error: "Skill URL must resolve only to public addresses" };
  const toggle = { operation_id: "toggle", workflow: "skills.enable", state: "running" as const };
  const finished = finishedOperations([old, toggle], [old, { ...toggle, state: "applied" }]);
  expect(finished).toEqual([{ ...toggle, state: "applied" }]);
  expect(finished.some(operation => operation.state === "failed")).toBe(false);
  expect(finishedOperations([old], [old])).toEqual([]);
  expect(finishedOperations([], [{ ...toggle, state: "failed" }])).toEqual([]);
});
test("SKILL.md frontmatter is shown as metadata, not rendered as Markdown", () => {
  expect(skillDocument("---\nname: review-loop\ndescription: Use when asked.\n---\n# review-loop\n")).toEqual({ frontmatter: "name: review-loop\ndescription: Use when asked.", body: "# review-loop\n" });
  expect(skillDocument("---\r\nname: a\r\n---\r\nBody")).toEqual({ frontmatter: "name: a", body: "Body" });
  expect(skillDocument("# Plain\n\n---\nnot frontmatter\n---\n")).toEqual({ frontmatter: "", body: "# Plain\n\n---\nnot frontmatter\n---\n" });
  expect(skillDocument("---\nunterminated: true\n")).toEqual({ frontmatter: "", body: "---\nunterminated: true\n" });
});
