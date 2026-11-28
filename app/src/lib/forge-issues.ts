import type { ForgeIssueQuery, ForgeIssueRead, ForgeIssuesRequest, ForgeIssuesResponse, ForgeReadOwner, ForgeResourceHandle, ForgeFeatureSupport, ForgeAccountPermission, ForgeFreshness } from "@melonsmasher/noli-contracts";

export type IssueSender = (machineId: string, owner: ForgeReadOwner, request: ForgeIssuesRequest) => Promise<ForgeIssuesResponse>;
export interface IssueReadSelection { machineId: string; owner: ForgeReadOwner; connectionGeneration: number; authorizationGeneration: number }
export const issueOwnerKey = (selection: IssueReadSelection): string => JSON.stringify(selection);
export const issueHandleKey = (handle: ForgeResourceHandle): string => JSON.stringify([handle.origin, handle.account, handle.repository, handle.kind, handle.resource]);
export function issueNumber(handle: ForgeResourceHandle): string {
  return "number" in handle.resource ? handle.resource.number ?? "" : "";
}
export function relationVisible(value: { support: ForgeFeatureSupport; permission: ForgeAccountPermission }): boolean {
  return value.support.state === "supported" && value.permission.state === "allowed";
}
export function issueFetchLabel(snapshot: { fetched_ms: number; freshness: ForgeFreshness }): string {
  const fetched = new Date(snapshot.fetched_ms).toLocaleString();
  return snapshot.freshness.state === "fresh" ? `Fetched ${fetched}` : `Stale${snapshot.freshness.reason === "offline" ? " · offline" : ""}. Fetched ${fetched}`;
}
export function defaultIssueQuery(provider: "github" | "gitlab"): ForgeIssueQuery {
  return provider === "github" ? { provider, qualifiers: "is:open" } : { provider, search: "", state: "opened", labels: [], milestone: null, assignee_id: null, author_id: null, confidential: null, order_by: "updated_at", sort: "desc" };
}

/** A latest-request fence per collection. Reset before changing machine, actor or repository. */
export class IssueReader {
  #epoch = 0;
  #selection: IssueReadSelection | null = null;
  #requests = new Map<string, number>();
  constructor(private readonly send: IssueSender, private readonly authorityPublication: () => unknown = () => undefined) {}
  reset(selection: IssueReadSelection | null): void {
    this.#epoch++;
    this.#selection = selection;
    this.#requests.clear();
  }
  invalidate(slot: string): void { this.#requests.set(slot, (this.#requests.get(slot) ?? 0) + 1); }
  async read(slot: string, read: ForgeIssueRead, offline = false): Promise<ForgeIssuesResponse | null> {
    const selection = this.#selection;
    if (!selection) return null;
    const epoch = this.#epoch;
    const publication = this.authorityPublication();
    const request = (this.#requests.get(slot) ?? 0) + 1;
    this.#requests.set(slot, request);
    const current = () => epoch === this.#epoch && this.#requests.get(slot) === request && publication === this.authorityPublication();
    try {
      const response = await this.send(selection.machineId, selection.owner, { read, offline });
      if (!current()) return null;
      if (JSON.stringify(response.owner) !== JSON.stringify(selection.owner)
          || response.context.authorization_generation !== selection.authorizationGeneration) throw new Error("The acting account changed. Select the repository again.");
      if (selection.owner.type === "repository" && (response.context.account !== selection.owner.account
          || JSON.stringify(response.context.repository) !== JSON.stringify(selection.owner.repository))) throw new Error("The issue response belongs to another repository or account.");
      return response;
    } catch (error) {
      if (!current()) return null;
      throw error;
    }
  }
}
