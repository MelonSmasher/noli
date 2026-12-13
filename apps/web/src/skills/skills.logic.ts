import type { SkillEntry, SkillOperation, SkillSource } from "@noli/contracts";
import { msg } from "gt-react";

export const SKILL_FILE_LIMIT = 16 * 1024 * 1024;
export const SKILL_TOTAL_LIMIT = 64 * 1024 * 1024;
const SKILL_MAX_ENTRIES = 10_000;
const SKILL_MAX_DEPTH = 24;

export const SKILL_GROUPS: ReadonlyArray<{
  readonly source: SkillSource;
  readonly label: string;
  readonly description: string;
}> = [
  {
    source: "bundled",
    label: msg("Bundled"),
    description: msg("They come with Noli and update with it. Turn off any you don't need."),
  },
  {
    source: "custom",
    label: msg("Custom"),
    description: msg("Installed on this machine. Every agent here can use them."),
  },
  {
    source: "provider",
    label: msg("From providers"),
    description: msg("Found by an agent on its own, in its plugins or project folders."),
  },
];

/** A switch flipped on this page, from the click until the skill list shows its result. */
export interface SkillToggle {
  readonly enabled: boolean;
  readonly state: "sending" | "applied" | "failed";
  readonly message?: string;
}
export type SkillToggles = ReadonlyMap<string, SkillToggle>;

/** `disabledSkills` matches names ignoring case. */
const skillKey = (name: string) => name.toLowerCase();

export interface SkillRow {
  readonly entry: SkillEntry;
  readonly enabled: boolean;
  readonly pending: boolean;
  readonly failure: string | null;
}

export interface SkillGroup {
  readonly source: SkillSource;
  readonly label: string;
  readonly description: string;
  readonly rows: ReadonlyArray<SkillRow>;
}

/** The intended value while a change is in flight; the machine's value beside a failure. */
export function skillRow(entry: SkillEntry, toggle: SkillToggle | undefined): SkillRow {
  if (toggle === undefined || toggle.state === "failed") {
    return {
      entry,
      enabled: entry.enabled,
      pending: false,
      failure: toggle?.message ?? null,
    };
  }
  return { entry, enabled: toggle.enabled, pending: toggle.state === "sending", failure: null };
}

/** Bundled, Custom, then From providers, each sorted by name; empty groups are left out. */
export function skillGroups(
  entries: ReadonlyArray<SkillEntry>,
  toggles: SkillToggles,
): ReadonlyArray<SkillGroup> {
  return SKILL_GROUPS.flatMap((group) => {
    const rows = entries
      .filter((entry) => entry.source === group.source)
      .toSorted((left, right) => left.name.localeCompare(right.name))
      .map((entry) => skillRow(entry, toggles.get(skillKey(entry.name))));
    return rows.length === 0 ? [] : [{ ...group, rows }];
  });
}

export function beginToggle(toggles: SkillToggles, name: string, enabled: boolean): SkillToggles {
  return new Map(toggles).set(skillKey(name), { enabled, state: "sending" });
}

/** Ends the change the click started; a later click on the same skill supersedes it. */
export function finishToggle(
  toggles: SkillToggles,
  name: string,
  enabled: boolean,
  failure: string | null,
): SkillToggles {
  const key = skillKey(name);
  const current = toggles.get(key);
  if (current?.state !== "sending" || current.enabled !== enabled) return toggles;
  return new Map(toggles).set(
    key,
    failure === null
      ? { enabled, state: "applied" }
      : { enabled, state: "failed", message: failure },
  );
}

export function dismissToggle(toggles: SkillToggles, name: string): SkillToggles {
  const key = skillKey(name);
  if (!toggles.has(key)) return toggles;
  const next = new Map(toggles);
  next.delete(key);
  return next;
}

/** Drops changes the list now shows, and those for skills that are gone. Same map when none end. */
export function settledToggles(
  toggles: SkillToggles,
  entries: ReadonlyArray<SkillEntry>,
): SkillToggles {
  if (toggles.size === 0) return toggles;
  const byKey = new Map(entries.map((entry) => [skillKey(entry.name), entry]));
  let next: Map<string, SkillToggle> | null = null;
  for (const [key, toggle] of toggles) {
    const entry = byKey.get(key);
    if (entry !== undefined && !(toggle.state === "applied" && entry.enabled === toggle.enabled)) {
      continue;
    }
    next ??= new Map(toggles);
    next.delete(key);
  }
  return next ?? toggles;
}

/**
 * The `disabledSkills` a switch saves: the saved list with every change still in flight applied
 * first, so two quick clicks on different skills don't undo each other.
 */
export function nextDisabledSkills(
  disabled: ReadonlyArray<string>,
  toggles: SkillToggles,
  name: string,
  enabled: boolean,
): ReadonlyArray<string> {
  const apply = (list: ReadonlyArray<string>, key: string, on: boolean, display: string) => {
    const kept = list.filter((entry) => skillKey(entry) !== key);
    return on ? kept : [...kept, display];
  };
  let list = disabled;
  for (const [key, toggle] of toggles) {
    if (toggle.state !== "failed") list = apply(list, key, toggle.enabled, key);
  }
  return apply(list, skillKey(name), enabled, name);
}

/** Names `disabledSkills` turns off that this machine has no skill for. */
export function absentDisabledSkills(
  disabled: ReadonlyArray<string>,
  entries: ReadonlyArray<SkillEntry>,
): ReadonlyArray<string> {
  const present = new Set(entries.map((entry) => skillKey(entry.name)));
  return disabled.filter((name) => !present.has(skillKey(name)));
}

/** Where an install this window started came from, which a retry needs. */
export type StartedInstall =
  | { readonly kind: "link"; readonly url: string }
  | { readonly kind: "upload"; readonly fileName: string };

export interface SkillOperationView {
  readonly operation: SkillOperation;
  readonly started: StartedInstall | null;
}

/**
 * The operations the page lists: everything still running, failures until dismissed, and the
 * installs this window started until their result is dismissed. Removals that worked show only
 * as the row going away.
 */
export function visibleOperations(
  operations: ReadonlyArray<SkillOperation>,
  started: ReadonlyMap<string, StartedInstall>,
  dismissed: ReadonlySet<string>,
): ReadonlyArray<SkillOperationView> {
  return operations.flatMap((operation) => {
    const source = started.get(operation.id) ?? null;
    const running = operation.state === "pending" || operation.state === "running";
    const shown =
      running ||
      (!dismissed.has(operation.id) &&
        (operation.state === "failed" || (operation.kind === "install" && source !== null)));
    return shown ? [{ operation, started: source }] : [];
  });
}

/** The file types an upload can be: `SKILL.md` on its own, or an archive of a skill's folder. */
export function skillUploadMimeType(fileName: string): string | null {
  if (fileName === "SKILL.md") return "text/markdown";
  const lower = fileName.toLowerCase();
  if (lower.endsWith(".zip")) return "application/zip";
  if (lower.endsWith(".tar")) return "application/x-tar";
  if (lower.endsWith(".tar.gz") || lower.endsWith(".tgz")) return "application/gzip";
  return null;
}

/** http(s) only and without a user name or password, which the machine refuses too. */
export function isSkillLink(value: string): boolean {
  if (!URL.canParse(value)) return false;
  const url = new URL(value);
  return (
    (url.protocol === "http:" || url.protocol === "https:") &&
    url.username === "" &&
    url.password === ""
  );
}

/** A relative `/`-separated path an extractor accepts: no `..`, absolute, `\`, `:` or control characters. */
export function isSkillPath(path: string): boolean {
  if (path === "" || path.startsWith("/") || path.includes("\\") || path.includes(":")) {
    return false;
  }
  if (/[\u0000-\u001f\u007f]/u.test(path)) return false;
  const parts = path.split("/");
  return (
    parts.length <= SKILL_MAX_DEPTH &&
    parts.every((part) => part !== "" && part !== "." && part !== "..")
  );
}

export interface SkillFolderFile {
  /** The path the browser reports, starting with the chosen folder's name. */
  readonly path: string;
  readonly file: Blob;
}

export type SkillFolderResult =
  | { readonly ok: true; readonly archive: File }
  | { readonly ok: false; readonly problem: "count" }
  | { readonly ok: false; readonly problem: "unsafe" | "long-path"; readonly path: string }
  | { readonly ok: false; readonly problem: "too-large" | "no-skill" };

const encoder = new TextEncoder();
const byteLength = (value: string) => encoder.encode(value).length;

function ustarHeader(name: string, prefix: string, size: number) {
  const header = new Uint8Array(512);
  const field = (offset: number, value: string) => header.set(encoder.encode(value), offset);
  field(0, name);
  // Browsers don't expose file modes, so every file is plain read/write: no exec, setuid or sticky bits.
  field(100, "0000644\0");
  field(108, "0000000\0");
  field(116, "0000000\0");
  field(124, `${size.toString(8).padStart(11, "0")}\0`);
  field(136, "00000000000\0");
  header.fill(0x20, 148, 156);
  header[156] = 0x30;
  field(257, "ustar\0");
  field(263, "00");
  field(345, prefix);
  const checksum = header.reduce((sum, byte) => sum + byte, 0);
  field(148, `${checksum.toString(8).padStart(6, "0")}\0 `);
  return header;
}

/**
 * Packs a chosen folder into an uncompressed ustar archive, the folder's own name as its one
 * root, without reading the files' bytes together. Limits and path rules match the machine's.
 */
export function packSkillFolder(files: ReadonlyArray<SkillFolderFile>): SkillFolderResult {
  if (files.length === 0 || files.length > SKILL_MAX_ENTRIES)
    return { ok: false, problem: "count" };
  const parts: BlobPart[] = [];
  const paths = new Set<string>();
  let total = 0;
  for (const { path, file } of files) {
    if (!isSkillPath(path) || paths.has(path)) return { ok: false, problem: "unsafe", path };
    paths.add(path);
    total += file.size;
    if (file.size > SKILL_FILE_LIMIT || total > SKILL_TOTAL_LIMIT) {
      return { ok: false, problem: "too-large" };
    }
    let name = path;
    let prefix = "";
    if (byteLength(name) > 100) {
      const split = path.lastIndexOf("/");
      prefix = path.slice(0, Math.max(split, 0));
      name = path.slice(split + 1);
      if (split < 0 || byteLength(prefix) > 155 || byteLength(name) > 100) {
        return { ok: false, problem: "long-path", path };
      }
    }
    parts.push(ustarHeader(name, prefix, file.size), file);
    if (file.size % 512 !== 0) parts.push(new Uint8Array(512 - (file.size % 512)));
  }
  const hasSkill = [...paths].some(
    (path) => path === "SKILL.md" || (path.split("/").length === 2 && path.endsWith("/SKILL.md")),
  );
  if (!hasSkill) return { ok: false, problem: "no-skill" };
  parts.push(new Uint8Array(1024));
  const root = files[0]!.path.split("/")[0]!;
  const archiveName = root === "SKILL.md" ? "skill.tar" : `${root}.tar`;
  return { ok: true, archive: new File(parts, archiveName, { type: "application/x-tar" }) };
}

/** Splits off `SKILL.md`'s YAML frontmatter, which Markdown would render as a heading. */
export function skillDocument(text: string): {
  readonly frontmatter: string;
  readonly body: string;
} {
  const match = /^---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/u.exec(text);
  return match
    ? { frontmatter: match[1]!, body: text.slice(match[0].length) }
    : { frontmatter: "", body: text };
}

/** Frontmatter as key/value pairs: block scalars joined, YAML lists as comma lists, last key wins. */
export function skillMetadata(
  frontmatter: string,
): ReadonlyArray<{ readonly key: string; readonly value: string }> {
  const lines = frontmatter.split(/\r?\n/u);
  const entries = new Map<string, string>();
  for (let index = 0; index < lines.length && entries.size < 64; index++) {
    const match = /^([A-Za-z0-9_.-]+):[ \t]*(.*)$/u.exec(lines[index]!);
    if (!match) continue;
    const nested: string[] = [];
    while (index + 1 < lines.length && /^\s+\S/u.test(lines[index + 1]!)) {
      nested.push(lines[++index]!.trim());
    }
    let value = match[2]!.trim();
    if (/^[>|][-+]?$/u.test(value)) value = nested.join(value.startsWith(">") ? " " : "\n");
    else if (!value) value = nested.map((line) => line.replace(/^-\s*/u, "")).join(", ");
    entries.set(match[1]!, value.replace(/^(["'])(.*)\1$/u, "$2"));
  }
  return [...entries].map(([key, value]) => ({ key, value }));
}
