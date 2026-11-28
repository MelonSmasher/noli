export const SKILL_FILE_LIMIT = 16 * 1024 * 1024;
export const SKILL_TOTAL_LIMIT = 64 * 1024 * 1024;
export const SKILL_TEXT_LIMIT = 1024 * 1024;
export type Skill = { id: string; name: string; description?: string; version?: string; source: string; enabled: boolean; managed: boolean; removable: boolean; toggleable: boolean };
export type SkillFile = { path: string; size: number };
export type SkillOperation = { operation_id: string; workflow: string; state: "pending" | "running" | "applied" | "failed"; error?: string };
export function skillOperations(value: unknown): SkillOperation[] {
  if (!value || typeof value !== "object") return [];
  if (!("operations" in value)) return [];
  const operations = value.operations;
  if (!Array.isArray(operations)) return [];
  return operations.slice(-128).flatMap(operation => {
    if (!operation || typeof operation !== "object" || typeof operation.operation_id !== "string" || operation.operation_id.length > 64 || typeof operation.workflow !== "string" || !["pending", "running", "applied", "failed"].includes(operation.state)) return [];
    const result: SkillOperation = { operation_id: operation.operation_id, workflow: operation.workflow, state: operation.state, error: typeof operation.error === "string" ? operation.error.slice(0, 2048) : undefined };
    return [result];
  });
}
/** Operations that reached a final state since `previous`. Retained older failures are not this poll's outcome. */
export function finishedOperations(previous: readonly SkillOperation[], next: readonly SkillOperation[]): SkillOperation[] {
  return next.filter(operation => (operation.state === "applied" || operation.state === "failed") && previous.some(before => before.operation_id === operation.operation_id && before.state !== operation.state));
}
/** Separates SKILL.md YAML frontmatter, which Markdown would otherwise render as a setext heading. */
export function skillDocument(text: string): { frontmatter: string; body: string } {
  const match = /^---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  return match ? { frontmatter: match[1]!, body: text.slice(match[0].length) } : { frontmatter: "", body: text };
}
/** SKILL.md frontmatter as key/value pairs: block scalars are joined, YAML lists become comma lists.
 *  One entry per key, as YAML keeps one value: a repeated key's last value wins, in its first position. */
export function skillMetadata(frontmatter: string): { key: string; value: string }[] {
  const lines = frontmatter.split(/\r?\n/);
  const entries = new Map<string, string>();
  for (let index = 0; index < lines.length && entries.size < 64; index++) {
    const match = /^([A-Za-z0-9_.-]+):[ \t]*(.*)$/.exec(lines[index]!);
    if (!match) continue;
    const nested: string[] = [];
    while (index + 1 < lines.length && /^\s+\S/.test(lines[index + 1]!)) nested.push(lines[++index]!.trim());
    let value = match[2]!.trim();
    if (/^[>|][-+]?$/.test(value)) value = nested.join(value.startsWith(">") ? " " : "\n");
    else if (!value) value = nested.map(line => line.replace(/^-\s*/, "")).join(", ");
    entries.set(match[1]!, value.replace(/^(["'])(.*)\1$/, "$2"));
  }
  return [...entries].map(([key, value]) => ({ key, value }));
}
export type SkillWorkflow = (name: string, parameters?: Record<string, unknown>, confirmed?: boolean) => Promise<unknown>;

export function skillInventory(value: unknown): Skill[] {
  const items = (value as { items?: unknown[] } | null)?.items;
  if (!Array.isArray(items)) throw new Error("The machine returned an invalid skill inventory.");
  return items.map(value => {
    const item = value as Skill;
    if (!item || typeof item.id !== "string" || typeof item.name !== "string" || typeof item.enabled !== "boolean" || typeof item.removable !== "boolean" || typeof item.toggleable !== "boolean" || typeof item.source !== "string") throw new Error("The machine returned an invalid skill entry.");
    // Only bundled skills are protected: they ship with Noli and come back with every update.
    return { ...item, removable: item.source !== "bundled" && item.removable };
  });
}
export function skillDetail(value: unknown): { content: string; files: SkillFile[] } {
  if (!value || typeof value !== "object" || !("files" in value) || !("content" in value)) throw new Error("The machine returned an invalid skill.");
  const files: unknown = value.files;
  if (!Array.isArray(files) || files.length > 10000) throw new Error("The machine returned an invalid skill file list.");
  const checked = files.map(file => {
    if (!file || typeof file !== "object" || typeof file.path !== "string" || !skillPath(file.path) || !Number.isSafeInteger(file.size) || file.size < 0) throw new Error("The machine returned an invalid skill file list.");
    return { path: file.path, size: file.size as number };
  });
  // SKILL.md leads; the rest keep the machine's order.
  checked.sort((a, b) => Number(b.path === "SKILL.md") - Number(a.path === "SKILL.md"));
  return { content: boundedSkillText(value.content), files: checked };
}

export type SkillAction = "enable" | "disable" | "remove";
/**
 * One change to one skill, from the click until a fresh inventory shows its result. `appliedAt`
 * is the inventory request count when it applied: only a later inventory can show its result.
 */
export type SkillIntent = { id: string; action: SkillAction; state: "sending" | "accepted" | "applied" | "failed"; operationId?: string; error?: string; appliedAt?: number };
export type SkillRow = { skill: Skill; enabled: boolean; pending: SkillAction | null; error: { action: SkillAction; message: string } | null };
export type SkillGroup = { source: string; label: string; description: string; rows: SkillRow[] };
/** Where an install comes from. Files and folders arrive as one upload (a folder as a tar). */
export type SkillSource = { kind: "file"; file: File; label: string } | { kind: "url"; url: string; label: string } | { kind: "registry"; spec: string; label: string };
/** The page's one install, followed from upload to the skill it added. */
export type SkillInstall = { source: SkillSource; state: "uploading" | "accepted" | "applied" | "failed"; progress: number; before: Skill[]; operationId?: string; error?: string; installed?: Skill };

const GROUPS: { source: string; label: string; description: string }[] = [
  { source: "bundled", label: "Bundled", description: "Ship with Noli and update with it. Turn off any you don’t need." },
  { source: "custom", label: "Custom", description: "Installed on this machine." },
  { source: "registry", label: "Registry", description: "Installed from skill registry packages." },
  { source: "auto-learn", label: "Auto-learned", description: "Written by agents as they learn how you work." },
];
export function skillSourceLabel(source: string): string {
  return GROUPS.find(group => group.source === source)?.label ?? source.charAt(0).toUpperCase() + source.slice(1);
}
/**
 * What a row shows: the intended state while a change is in flight (optimistic), the server's
 * state with the failure beside it once a change fails (reverted), and the server's state otherwise.
 */
export function skillRow(skill: Skill, intent: SkillIntent | undefined): SkillRow {
  const live = !!intent && intent.state !== "failed";
  return {
    skill,
    enabled: live && intent.action !== "remove" ? intent.action === "enable" : skill.enabled,
    pending: live && (intent.state !== "applied" || intent.action === "remove") ? intent.action : null,
    error: intent?.state === "failed" ? { action: intent.action, message: intent.error || "The machine could not apply this change." } : null,
  };
}
/** Rows grouped by source in a fixed order (Bundled, Custom, Registry, Auto-learned, then others); empty groups are left out. */
export function skillGroups(items: readonly Skill[], intents: readonly SkillIntent[]): SkillGroup[] {
  const byId = new Map(intents.map(intent => [intent.id, intent]));
  const groups = new Map<string, SkillGroup>(GROUPS.map(group => [group.source, { ...group, rows: [] }]));
  for (const skill of items) {
    let group = groups.get(skill.source);
    if (!group) groups.set(skill.source, group = { source: skill.source, label: skillSourceLabel(skill.source), description: "", rows: [] });
    group.rows.push(skillRow(skill, byId.get(skill.id)));
  }
  return [...groups.values()].filter(group => group.rows.length);
}
/** Accepted intents follow their operation to applied or failed; operations the machine no longer lists leave them unchanged. */
export function settleIntents(intents: readonly SkillIntent[], operations: readonly SkillOperation[], appliedAt: number): SkillIntent[] {
  let changed = false;
  const next = intents.map(intent => {
    if (intent.state !== "accepted") return intent;
    const operation = operations.find(operation => operation.operation_id === intent.operationId);
    if (operation?.state !== "applied" && operation?.state !== "failed") return intent;
    changed = true;
    return operation.state === "applied" ? { ...intent, state: "applied" as const, appliedAt } : { ...intent, state: "failed" as const, error: operation.error };
  });
  return changed ? next : intents as SkillIntent[];
}
/**
 * An inventory requested after an intent applied shows its result, so the intent ends; so do
 * intents for skills that are gone. Failures stay beside their row until dismissed or retried.
 */
export function reconcileIntents(intents: readonly SkillIntent[], items: readonly Skill[], requestedAt: number): SkillIntent[] {
  return intents.filter(intent => !(intent.state === "applied" && (intent.appliedAt ?? 0) < requestedAt) && items.some(item => item.id === intent.id));
}
/** The skill an install added: present after it, absent before it. */
export function installedSkill(before: readonly Skill[], after: readonly Skill[]): Skill | undefined {
  return after.find(item => !before.some(previous => previous.id === item.id));
}
/** An error's own message, verbatim, so the machine's reason reaches the user. */
export function failureMessage(cause: unknown): string {
  if (cause instanceof Error) return cause.message;
  if (cause && typeof cause === "object" && "message" in cause && typeof cause.message === "string") return cause.message;
  return String(cause);
}
export function boundedSkillText(value: unknown): string {
  if (typeof value !== "string" || value.length > SKILL_TEXT_LIMIT || new TextEncoder().encode(value).length > SKILL_TEXT_LIMIT) throw new Error("Skill text exceeds the 1 MiB viewer limit or is not text.");
  return value;
}
export function skillPath(path: string): boolean {
  return !!path && !path.startsWith("/") && !path.includes("\\") && !path.includes(":") && !/[\u0000-\u001f\u007f]/.test(path) && path.split("/").length <= 24 && path.split("/").every(part => !!part && part !== "." && part !== "..");
}
// Build a bounded uncompressed ustar archive without loading directory file bytes together.
// The browser's directory prefix is retained, matching the target's single-root extractor.
export function skillDirectory(files: readonly File[]): File {
  if (!files.length || files.length > 10000) throw new Error("Choose a directory with 1–10,000 files.");
  const encoder = new TextEncoder();
  const parts: BlobPart[] = [];
  let total = 0;
  const paths = new Set<string>();
  for (const file of files) {
    const path = file.webkitRelativePath || file.name;
    if (!skillPath(path) || paths.has(path)) throw new Error("The directory contains an unsafe or duplicate path.");
    paths.add(path);
    if (file.size > SKILL_FILE_LIMIT || (total += file.size) > SKILL_TOTAL_LIMIT) throw new Error("Skills are limited to 16 MiB per file and 64 MiB total.");
    let name = path, prefix = "";
    if (encoder.encode(name).length > 100) {
      const split = path.lastIndexOf("/");
      prefix = path.slice(0, split); name = path.slice(split + 1);
      if (split < 0 || encoder.encode(prefix).length > 155 || encoder.encode(name).length > 100) throw new Error(`Path is too long for a skill archive: ${path}`);
    }
    const header = new Uint8Array(512);
    const field = (offset: number, length: number, value: string) => { const bytes = encoder.encode(value); if (bytes.length > length) throw new Error("Archive field too long."); header.set(bytes, offset); };
    field(0, 100, name); field(100, 8, "0000644\0"); field(108, 8, "0000000\0"); field(116, 8, "0000000\0");
    field(124, 12, file.size.toString(8).padStart(11, "0") + "\0"); field(136, 12, "00000000000\0");
    header.fill(32, 148, 156); header[156] = 48; field(257, 6, "ustar\0"); field(263, 2, "00"); field(345, 155, prefix);
    const checksum = header.reduce((sum, byte) => sum + byte, 0);
    field(148, 8, checksum.toString(8).padStart(6, "0") + "\0 ");
    parts.push(header, file);
    if (file.size % 512) parts.push(new Uint8Array(512 - file.size % 512));
  }
  if (![...paths].some(path => path === "SKILL.md" || path.split("/").length === 2 && path.endsWith("/SKILL.md"))) throw new Error("The directory must contain SKILL.md at its root.");
  parts.push(new Uint8Array(1024));
  return new File(parts, "skill.tar", { type: "application/x-tar" });
}
async function sha256(bytes: ArrayBuffer): Promise<string> {
  return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), byte => byte.toString(16).padStart(2, "0")).join("");
}
export async function uploadSkill(file: File, workflow: SkillWorkflow, progress: (sent: number, total: number) => void): Promise<unknown> {
  // Includes bounded tar headers/padding for a full 10,000-entry directory.
  if (file.size > SKILL_TOTAL_LIMIT + 10000 * 1024 + 1024) throw new Error("The upload exceeds the skill archive limit.");
  if (file.name !== "SKILL.md" && !/\.(zip|tar|tar\.gz|tgz)$/i.test(file.name)) throw new Error("Choose SKILL.md, .zip, .tar, .tar.gz or .tgz.");
  const hash = await sha256(await file.arrayBuffer());
  const begin = await workflow("skills.upload.begin", { filename: file.name, size: file.size, sha256: hash, trust: true }, true) as { upload_id: string; chunk_size: number };
  if (!begin || typeof begin.upload_id !== "string" || !Number.isInteger(begin.chunk_size) || begin.chunk_size <= 0 || begin.chunk_size > 196608) throw new Error("The machine returned an invalid upload session.");
  for (let offset = 0; offset < file.size; offset += begin.chunk_size) {
    const buffer = await file.slice(offset, offset + begin.chunk_size).arrayBuffer();
    const bytes = new Uint8Array(buffer);
    let binary = "";
    for (let start = 0; start < bytes.length; start += 8192) binary += String.fromCharCode(...bytes.subarray(start, start + 8192));
    await workflow("skills.upload.chunk", { upload_id: begin.upload_id, offset, content_base64: btoa(binary), sha256: await sha256(buffer), trust: true }, true);
    progress(offset + bytes.length, file.size);
  }
  return workflow("skills.upload.finish", { upload_id: begin.upload_id, trust: true }, true);
}
