// Typed client for the app shell. Server values use generated protocol types;
// desktop-only editor discovery has its own small native IPC contract.
import type { EditorInfo } from "./editors";
import type { DesktopUpdateView } from "./desktop-update";
import { StreamDelivery, yieldFrame } from "./stream-delivery";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { recordUiFailure } from "./ui-diagnostics";
import type {
  Cursor,
  DiagnosticsFilter,
  DiagnosticsReport,
  ErrorClass,
  ForgeLoginBegin,
  ForgeLoginConfiguration,
  ForgeLoginView,
  ForgeOriginId,
  ForgeResourceHandle,
  ForgeReadOwner,
  ForgeIssuesRequest,
  ForgeBoardsRequest,
  ForgeReleasesRequest,
  ForgeIssueDraftRequest,
  ForgeWriteProposal,
  ForgeApprovalSubject,
  MachineView,
  MeshRequest,
  MeshStatus,
  PairingHintCode,
  Retry,
  StreamBatch,
  StreamEnvelope,
  StreamRequest,
  TaskAttemptPage,
  UiCommand,
  UiCommandResult,
  UiError as UiErrorPayload,
} from "@melonsmasher/noli-contracts";

/** A `UiError` from the shell or a server, thrown so callers can `catch` it. */
export class UiError extends Error {
  readonly class: ErrorClass;
  readonly code: string;
  readonly correlationId: string;
  readonly retry: Retry;

  constructor(payload: UiErrorPayload) {
    super(payload.message);
    this.name = "UiError";
    this.class = payload.class;
    this.code = payload.code;
    this.correlationId = payload.correlation_id;
    this.retry = payload.retry;
  }
}

// Record keyed by the generated union, so adding an error class to the schema
// fails type-checking here until it is listed.
const ERROR_CLASSES: Record<ErrorClass, true> = {
  input: true,
  auth: true,
  capability: true,
  conflict: true,
  agent: true,
  transport: true,
  workspace: true,
  storage: true,
  unavailable: true,
  cancelled: true,
  internal: true,
};

function isUiErrorPayload(value: unknown): value is UiErrorPayload {
  if (typeof value !== "object" || value === null) return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v.class === "string" &&
    Object.hasOwn(ERROR_CLASSES, v.class) &&
    typeof v.code === "string" &&
    typeof v.message === "string" &&
    typeof v.correlation_id === "string" &&
    typeof v.retry === "object" &&
    v.retry !== null &&
    typeof (v.retry as Record<string, unknown>).kind === "string"
  );
}

/**
 * Invokes one shell command. Anything the shell rejects without a well-formed
 * `UiError` (for example an IPC failure) becomes an `internal` `UiError`, so
 * callers handle exactly one error type.
 */
async function shell<T>(name: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(name, args);
  } catch (err) {
    if (isUiErrorPayload(err)) throw new UiError(err);
    recordUiFailure("ui_ipc_failure");
    throw new UiError({
      class: "internal",
      code: "ipc_failed",
      message: err instanceof Error ? err.message : String(err),
      correlation_id: "",
      retry: { kind: "never" },
    });
  }
}

/** Result variant for a given command name. */
export type ResultFor<C extends UiCommand["command"]> = Extract<UiCommandResult, { command: C }>;

/** Every known machine, this device first. */
export function clientMachines(): Promise<MachineView[]> {
  return shell("client_machines");
}

/** Local helper status; also reconciles approved outgoing servers with the pool. */
export function meshStatus(): Promise<MeshStatus> {
  return shell("mesh_status");
}

/** This device's pairing QR code, made from the helper's status; showing it grants nothing. */
export function meshPairingHint(): Promise<PairingHintCode> {
  return shell("mesh_pairing_hint");
}

/** Mesh trust changes are only available through the trusted main webview. */
export function meshRequest(request: MeshRequest): Promise<unknown> {
  return shell("mesh_request", { request });
}

/** Changes a display name only; a paired server's identity cannot be edited. */
export function machineUpdate(machineId: string, label: string): Promise<MachineView> {
  return shell("machine_update", { machineId, label });
}

/** Retries a machine's connection now. */
export function machineReconnect(machineId: string): Promise<null> {
  return shell("machine_reconnect", { machineId });
}
/** Diagnostics on this device only, through the trusted main webview. */
export function clientDiagnosticsGet(filter: DiagnosticsFilter): Promise<DiagnosticsReport> {
  return shell("client_diagnostics_get", { filter });
}

export function clientDiagnosticsCapture(durationMinutes: number): Promise<DiagnosticsReport> {
  return shell("client_diagnostics_capture", { durationMinutes });
}

export function clientDiagnosticsExport(filter: DiagnosticsFilter): Promise<DiagnosticsReport> {
  return shell("client_diagnostics_export", { filter });
}

/** Save generated text on this device, only at a native-dialog-selected path. False means cancelled. */
export function saveTextFile(kind: "csv" | "diagnostics", text: string): Promise<boolean> {
  return shell("text_file_save", { kind, text });
}


/**
 * Sends one command to a machine's server. Resolves with the result variant
 * matching the command, or rejects with a `UiError`. Pass `expected` (the
 * target's revision) only where a stale check is wanted.
 */
export async function clientCall<C extends UiCommand>(
  machineId: string,
  command: C,
  expected: Cursor | null = null,
): Promise<ResultFor<C["command"]>> {
  const result = await shell<UiCommandResult>("client_call", { machineId, call: { command, expected } });
  if (result.command !== command.command) {
    throw new UiError({
      class: "internal",
      code: "result_mismatch",
      message: `expected result for ${command.command}, got ${result.command}`,
      correlation_id: "",
      retry: { kind: "never" },
    });
  }
  return result as ResultFor<C["command"]>;
}

/** Reads an explicit handle under its owning thread. Web destinations never call this API. */
export async function readForgeResource(machineId: string, threadId: string, handle: ForgeResourceHandle, offline: boolean) {
  const { result } = await clientCall(machineId, { command: "forge.resources", thread_id: threadId, request: { action: "read", handle, offline } });
  return result.snapshot;
}

/** Each connected server resolves its own acting account. Account IDs are not fleet authority. */
export async function readAttemptPage(machineId: string, issue: ForgeResourceHandle, before: string | null): Promise<TaskAttemptPage> {
  const repository = { origin: issue.origin, id: issue.repository };
  const { result: actor } = await clientCall(machineId, { command: "forge", request: { op: "cache_context", repository } });
  if (actor.op !== "cache_context") throw new Error("This machine did not return its acting account.");
  const handle = { ...issue, account: actor.result.account };
  const { result } = await clientCall(machineId, { command: "tasks.attempt_history", request: { issue: handle, before } });
  return result;
}

/** Issue reads use the same typed client/Tauri transport as every server command. */
export async function readForgeIssues(machineId: string, owner: ForgeReadOwner, request: ForgeIssuesRequest) {
  return (await clientCall(machineId, { command: "forge.issues", owner, request })).result;
}

export async function readForgeBoards(machineId: string, owner: ForgeReadOwner, request: ForgeBoardsRequest) {
  return (await clientCall(machineId, { command: "forge.boards", owner, request })).result;
}

export async function readForgeReleases(machineId: string, owner: ForgeReadOwner, request: ForgeReleasesRequest) {
  return (await clientCall(machineId, { command: "forge.releases", owner, request })).result;
}

export async function readIssueWrite(machineId: string, owner: ForgeReadOwner, target: ForgeResourceHandle, comments = false) {
  return (await clientCall(machineId, { command: "forge.issue_write_read", owner, target, comments })).result;
}

export async function issueDrafts(machineId: string, owner: ForgeReadOwner, request: ForgeIssueDraftRequest) {
  return (await clientCall(machineId, { command: "forge.issue_drafts", owner, request })).result;
}

/** Prepare only. The canonical input dock owns exact approval and final-send. */
export async function prepareIssueWrite(machineId: string, subject: ForgeApprovalSubject, proposal: ForgeWriteProposal) {
  return (await clientCall(machineId, { command: "forge.approvals", subject, request: { op: "prepare", proposal } })).result;
}

/** Reads the effective public registration and its native revision fence. */
export function forgeLoginConfiguration(machineId: string, origin: ForgeOriginId): Promise<ForgeLoginConfiguration> {
  return shell<ForgeLoginConfiguration>("forge_login_configuration", { machineId, origin });
}

/** Starts sign-in in the native controller, which owns browser launch and callbacks. */
export function forgeLoginBegin(machineId: string, request: ForgeLoginBegin, configurationRevision: string): Promise<ForgeLoginView> {
  return shell<ForgeLoginView>("forge_login_begin", { machineId, request, configurationRevision });
}

/** Waits for a newer view or a terminal result; this is not a polling endpoint. */
export function forgeLoginObserve(machineId: string, id: string, after: number): Promise<ForgeLoginView> {
  return shell<ForgeLoginView>("forge_login_observe", { machineId, id, after });
}

/** Requests cancellation; a racing credential installation may still have committed. */
export function forgeLoginCancel(machineId: string, id: string): Promise<void> {
  return shell<void>("forge_login_cancel", { machineId, id });
}

/** Opens a stream on a machine; the shell keeps it open across reconnects. */
export function clientOpen(machineId: string, stream: StreamRequest): Promise<number> {
  return shell("client_open", { machineId, stream });
}

export function clientClose(machineId: string, streamId: number): Promise<null> {
  return shell("client_close", { machineId, streamId });
}

/** Native folder picker on this device; `create` asks for a new folder. */
export function pickFolder(create: boolean): Promise<string | null> {
  return shell("dialog_pick_folder", { create });
}

/** Opens an http(s) link in the system browser. */
export function openLink(url: string): Promise<null> {
  return shell("links_open", { url });
}

export function desktopUpdateState(): Promise<DesktopUpdateView> {
  return shell("desktop_update_state");
}

export function desktopUpdateCheck(): Promise<DesktopUpdateView> {
  return shell("desktop_update_check");
}

export function desktopUpdateInstall(offerId: string): Promise<DesktopUpdateView> {
  return shell("desktop_update_install", { offerId });
}

export function desktopUpdateResolve(attemptId: string): Promise<DesktopUpdateView> {
  return shell("desktop_update_resolve", { attemptId });
}

export function onDesktopUpdate(handler: (view: DesktopUpdateView) => void): Promise<UnlistenFn> {
  return listen<DesktopUpdateView>("noli://desktop-update", (event) => handler(event.payload));
}

/** Installed applications on this desktop, not on the selected server. */
export function listEditors(): Promise<EditorInfo[]> {
  return shell("editors_list");
}

export function openEditor(machineId: string, editorId: string, path: string, terminalId: string | null = null): Promise<null> {
  return shell("editors_open", { machineId, editorId, path, terminalId });
}

/** Saves a conversation attachment on this device; false means the user cancelled. */
export function attachmentSave(
  machineId: string,
  threadId: string,
  attachmentId: string,
  name: string,
  size: number,
  requestId: string,
): Promise<boolean> {
  return shell("attachment_save", { machineId, threadId, attachmentId, name, size, requestId });
}

/** Cancels staging before the atomic save; false means it has already finished. */
export function attachmentCancel(requestId: string): Promise<boolean> {
  return shell("attachment_cancel", { requestId });
}

export function onMachines(handler: (machines: MachineView[]) => void): Promise<UnlistenFn> {
  return listen<MachineView[]>("noli://machines", (e) => handler(e.payload));
}

/** Stream events for this page, applied in acknowledged batches (see stream-delivery.ts). */
export const streams = new StreamDelivery({
  attach: () => shell("client_attach"),
  next: (applied) => shell<StreamBatch | null>("client_next", { applied }),
  yieldFrame,
  sleep: (ms) => {
    const { promise, resolve } = Promise.withResolvers<void>();
    setTimeout(resolve, ms);
    return promise;
  },
});

/** Delivers every stream envelope to the store; a throw stops delivery unacknowledged. */
export function startStreams(apply: (envelope: StreamEnvelope) => void | Promise<void>, failed: (error: unknown) => void): Promise<void> {
  return streams.start(apply, failed);
}

/** Observes envelopes the store has applied; errors never block delivery. */
export function observeStreams(listener: (envelope: StreamEnvelope) => void): () => void {
  return streams.observe(listener);
}
