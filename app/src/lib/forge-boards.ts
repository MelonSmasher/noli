import type { ForgeBoardItem, ForgeBoardRead, ForgeBoardsRequest, ForgeBoardsResponse, ForgeReadOwner, ForgeProjectField, ForgeProjectValue, ForgeIssue } from "@melonsmasher/noli-contracts";
import type { IssueReadSelection } from "./forge-issues";

export type BoardSender = (machine: string, owner: ForgeReadOwner, request: ForgeBoardsRequest) => Promise<ForgeBoardsResponse>;

/** Each collection has its own request fence; authority changes invalidate all slots. */
export class BoardReader {
  #epoch = 0;
  #selection: IssueReadSelection | null = null;
  #requests = new Map<string, number>();
  constructor(private readonly send: BoardSender, private readonly publication: () => unknown) {}
  reset(selection: IssueReadSelection | null): void { this.#epoch++; this.#selection = selection; this.#requests.clear(); }
  async read(slot: string, read: ForgeBoardRead, offline = false): Promise<ForgeBoardsResponse | null> {
    const selection = this.#selection;
    if (!selection) return null;
    const epoch = this.#epoch;
    const publication = this.publication();
    const request = (this.#requests.get(slot) ?? 0) + 1;
    this.#requests.set(slot, request);
    const current = () => epoch === this.#epoch && this.#requests.get(slot) === request && publication === this.publication();
    try {
      const response = await this.send(selection.machineId, selection.owner, { read, offline });
      if (!current()) return null;
      if (JSON.stringify(response.owner) !== JSON.stringify(selection.owner) || response.context.authorization_generation !== selection.authorizationGeneration) throw new Error("The acting account changed. Select the repository again.");
      if (selection.owner.type === "repository" && (response.context.account !== selection.owner.account || JSON.stringify(response.context.repository) !== JSON.stringify(selection.owner.repository))) throw new Error("The board response belongs to another account or repository.");
      return response;
    } catch (error) { if (!current()) return null; throw error; }
  }
}

export function fieldValueLabel(field: ForgeProjectField, value: ForgeProjectValue | null): string {
  if (!value) return "No value";
  if (field.kind.type === "single_select" && value.type === "single_select") return field.kind.options.find(option => option.id === value.value)?.name ?? "Unavailable option";
  if (field.kind.type === "iteration" && value.type === "iteration") return field.kind.iterations.find(option => option.id === value.value)?.name ?? "Unavailable iteration";
  return value.value;
}
export function projectFieldValue(field: ForgeProjectField, text: string, clear: boolean): ForgeProjectValue | null {
  if (clear) return null;
  switch (field.kind.type) {
    case "single_select":
      if (!field.kind.options.some(value => value.id === text)) throw new Error("Select an available option.");
      return { type: "single_select", value: text };
    case "iteration":
      if (!field.kind.iterations.some(value => value.id === text)) throw new Error("Select an available iteration.");
      return { type: "iteration", value: text };
    case "number":
      if (!/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(text) || !Number.isFinite(Number(text))) throw new Error("Enter a finite number.");
      return { type: "number", value: text };
    case "date": {
      const date = new Date(`${text}T00:00:00.000Z`);
      if (!/^\d{4}-\d{2}-\d{2}$/.test(text) || text.startsWith("0000") || !Number.isFinite(date.getTime()) || date.toISOString().slice(0, 10) !== text) throw new Error("Enter a valid date.");
      return { type: "date", value: text };
    }
    case "text":
      if (new TextEncoder().encode(text).length > 1024 || text.includes("\0")) throw new Error("Text is limited to 1,024 bytes.");
      return { type: "text", value: text };
  }
}
export function groupBoardItems(items: ForgeBoardItem[], field?: ForgeProjectField): { key: string; label: string; items: ForgeBoardItem[] }[] {
  if (!field) return [{ key: "all", label: "", items }];
  const groups = new Map<string, { key: string; label: string; items: ForgeBoardItem[] }>();
  for (const item of items) {
    const value = item.fields.find(value => value.field_id === field.id)?.value ?? null;
    const key = JSON.stringify(value);
    let group = groups.get(key);
    if (!group) { group = { key, label: fieldValueLabel(field, value), items: [] }; groups.set(key, group); }
    group.items.push(item);
  }
  return [...groups.values()];
}
export function groupIssuePage(items: ForgeIssue[], by: string): { key: string; items: ForgeIssue[] }[] {
  const groups = new Map<string, ForgeIssue[]>();
  for (const issue of items) {
    const keys = by === "state" ? [issue.state] : by === "milestone" ? [issue.milestone?.title ?? "No milestone"] : by === "labels" ? issue.labels.length ? issue.labels : ["No labels"] : [""];
    for (const key of keys) { const group = groups.get(key); if (group) group.push(issue); else groups.set(key, [issue]); }
  }
  return [...groups].map(([key, items]) => ({ key, items }));
}
