import { clientCall, readForgeReleases } from "$lib/api";
import type { IssueReadSelection } from "$lib/forge-issues";
import type { ForgeApprovalSubject, ForgeReadOwner, ForgeReleaseRead, ForgeReleasesResponse, ForgeReleaseWrite, ForgeSelectedReleaseAsset, ForgeResourceHandle, ForgeRelease, ForgeReleaseAssetRequest } from "@melonsmasher/noli-contracts";

export class ReleaseReader {
  #epoch = 0;
  #requests = new Map<string, number>();
  #selection: IssueReadSelection | null = null;
  constructor(private readonly publication: () => unknown, private readonly send = readForgeReleases) {}
  reset(selection: IssueReadSelection | null) { this.#epoch++; this.#requests.clear(); this.#selection = selection; }
  async read(slot: string, read: ForgeReleaseRead, offline = false): Promise<ForgeReleasesResponse | null> {
    const selection = this.#selection;
    if (!selection) return null;
    const epoch = this.#epoch, publication = this.publication(), serial = (this.#requests.get(slot) ?? 0) + 1;
    this.#requests.set(slot, serial);
    const current = () => epoch === this.#epoch && publication === this.publication() && this.#requests.get(slot) === serial;
    try {
      const response = await this.send(selection.machineId, selection.owner, { read, offline });
      if (!current()) return null;
      if (JSON.stringify(response.owner) !== JSON.stringify(selection.owner) || response.context.authorization_generation !== selection.authorizationGeneration
        || selection.owner.type === "repository" && (response.context.account !== selection.owner.account || JSON.stringify(response.context.repository) !== JSON.stringify(selection.owner.repository))) {
        throw new Error("The release response belongs to another account or repository. Refresh the selection.");
      }
      return response;
    } catch (error) { if (!current()) return null; throw error; }
  }
}
export function releaseActionLabel(operation: ForgeReleaseWrite): string {
  switch (operation.action) {
    case "create": return operation.content.draft ? "Create draft" : "Create and publish release";
    case "edit": return "Save release changes";
    case "publish": return "Publish release";
    case "upload_asset": return "Upload selected asset";
    case "delete_asset": return "Delete asset";
    case "delete_release": return "Delete release";
    case "server_unsigned_tag": return "Create unsigned server tag";
    case "delete_tag": return "Delete tag";
    case "gitlab_release_link": return "Add package release link";
    case "gitlab_package_upload": return "Upload GitLab package";
    case "gitlab_asset_link": return "Add release asset link";
    case "local_tag": return operation.signed ? "Create locally signed tag" : "Create local annotated tag";
    case "push_tag": return "Push exact tag";
  }
}
export function releaseApprovalSubject(owner: ForgeReadOwner): ForgeApprovalSubject {
  return owner.type === "thread" ? { kind: "thread", thread_id: owner.thread_id }
    : { kind: "repository_human", repository: owner.repository };
}
export async function prepareRelease(selection: IssueReadSelection, target: ForgeResourceHandle, operation: ForgeReleaseWrite) {
  const subject = releaseApprovalSubject(selection.owner);
  return (await clientCall(selection.machineId, { command: "forge.approvals", subject, request: { op: "prepare", proposal: { target, payload: { kind: "release", operation }, precondition: { kind: "create" } } } })).result;
}
export async function releaseAssetRequest(selection: IssueReadSelection, request: ForgeReleaseAssetRequest) {
  return (await clientCall(selection.machineId, { command: "forge.release_assets", owner: selection.owner, request })).result;
}
export async function selectReleaseFile(selection: IssueReadSelection, file: File, current: () => boolean): Promise<ForgeSelectedReleaseAsset> {
  if (file.size > 32 * 1024 * 1024) throw new Error("Choose a file no larger than 32 MiB.");
  const allowed = ["application/zip", "application/gzip", "application/pdf", "text/plain", "image/png", "image/jpeg", "image/gif", "image/webp", "video/mp4", "video/webm", "video/quicktime"];
  const content_type = allowed.includes(file.type) ? file.type : "application/octet-stream";
  const begun = await releaseAssetRequest(selection, { action: "begin", name: file.name, size: file.size, content_type });
  if (begun.state !== "staging") throw new Error("Asset selection did not start.");
  const selection_id = begun.selection_id;
  try {
    for (let offset = 0; offset < file.size; offset += 256 * 1024) {
      if (!current()) throw new Error("The account or repository changed during file selection.");
      const bytes = new Uint8Array(await file.slice(offset, offset + 256 * 1024).arrayBuffer());
      const next = await releaseAssetRequest(selection, { action: "append", selection_id, offset, bytes: Array.from(bytes) });
      if (next.state !== "staging" || next.received !== offset + bytes.length) throw new Error("Asset selection was interrupted. Select the file again.");
    }
    if (!current()) throw new Error("The account or repository changed during file selection.");
    const sealed = await releaseAssetRequest(selection, { action: "seal", selection_id });
    if (sealed.state !== "selected") throw new Error("Asset selection is incomplete.");
    return sealed.asset;
  } catch (error) {
    // Discard only the locally captured staging ticket, never a provider asset.
    await releaseAssetRequest(selection, { action: "discard", selection_id, confirmed: true }).catch(() => {});
    throw error;
  }
}
export async function releaseRevision(release: ForgeRelease): Promise<string> {
  // Rust struct serialization has a fixed field order; use the server's declared DTO order.
  const ordered = { id: release.id, tag: release.tag, target_sha: release.target_sha, name: release.name, body: release.body,
    draft: release.draft, prerelease: release.prerelease, web_url: release.web_url, author_id: release.author_id, created_at: release.created_at,
    assets: release.assets.map(asset => ({ id: asset.id, name: asset.name, size: asset.size, sha256: asset.sha256, web_url: asset.web_url, kind: asset.kind })), assets_complete: release.assets_complete,
    handle: { origin: release.handle.origin, account: release.handle.account, repository: release.handle.repository, kind: release.handle.kind, resource: release.handle.resource, web_url: release.handle.web_url } };
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(JSON.stringify(ordered)));
  return Array.from(new Uint8Array(bytes), byte => byte.toString(16).padStart(2, "0")).join("");
}
