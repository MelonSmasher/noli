import { ComposerDrafts, type ComposerDraft } from "../src/lib/composer-drafts";

// Test-only interception preserves native requests, transactions and persistence.
declare global { var draftSmoke: { phase: string }; }
const config = globalThis.draftSmoke;
const sentinel = { text: "Native durable draft — café 🐝\nsecond line", images: [{ name: "sentinel.png", mime_type: "image/png", data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB" }] };
const finalSentinel = { text: "Recovered after closed connection — 東京 🌻", images: [{ name: "recovered.png", mime_type: "image/png", data: "AA==" }] };
const secret = "PRIVATE_RAW_DIAGNOSTIC_SENTINEL";
function check(value: unknown, label: string): asserts value { if (!value) throw new Error(label); }
const pause = () => {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, 5);
  return promise;
};
async function until(predicate: () => boolean, label: string) {
  const deadline = Date.now() + 5000;
  while (!predicate()) { if (Date.now() > deadline) throw new Error(`Timed out: ${label}`); await pause(); }
}
function create(): ComposerDraft {
  return { text: "", images: [], editorReplacement: null, loading: false, saving: false, error: null, attachmentError: "", reading: 0, textVersion: 0, imagesVersion: 0 };
}
const manager = () => new ComposerDrafts(create, async () => "", () => {});
function diagnostic(draft: ComposerDraft, stage: string, name: string) {
  check(draft.error?.includes(stage) && draft.error.includes(name), `Missing ${stage}/${name}: ${draft.error}`);
  check(!draft.error.includes(secret), "Raw diagnostic leaked");
}
function exact(draft: ComposerDraft, expected = sentinel) {
  check(draft.text === expected.text && JSON.stringify(draft.images) === JSON.stringify(expected.images), "Exact text/image sentinel mismatch");
}
let latest: IDBDatabase;
const nativeOpen = IDBFactory.prototype.open;
let failOpen = false;
IDBFactory.prototype.open = function (...args: Parameters<IDBFactory["open"]>) {
  if (failOpen) { failOpen = false; throw new DOMException(secret, "SecurityError"); }
  const request = nativeOpen.apply(this, args);
  request.addEventListener("success", () => { latest = request.result; });
  return request;
};
const nativePut = IDBObjectStore.prototype.put;
const nativeGet = IDBObjectStore.prototype.get;
let fault: "none" | "duplicate" | "abort" | "raw" = "none";
let failRead = false;
let readObserver: (() => void) | undefined;
let writeObserver: (() => void) | undefined;
IDBObjectStore.prototype.put = function (value, key) {
  if (fault === "raw") { const error = new Error(secret); error.name = secret; throw error; }
  if (fault === "duplicate") { this.add(value, key); return this.add(value, key); }
  const request = nativePut.call(this, value, key);
  request.addEventListener("success", () => { writeObserver?.(); if (fault === "abort") this.transaction.abort(); });
  return request;
};
IDBObjectStore.prototype.get = function (key) {
  const request = nativeGet.call(this, key);
  request.addEventListener("success", () => { readObserver?.(); if (failRead) this.transaction.abort(); });
  return request;
};
async function idle(draft: ComposerDraft) { await until(() => !draft.loading && !draft.saving, "draft idle"); }
async function run() {
  const drafts = manager();
  const draft = drafts.get("local/native-smoke#");
  await drafts.ready(draft); await idle(draft);
  if (config.phase === "read") {
    exact(draft, finalSentinel); check(!draft.error, "Recovery warning");
    const recoveredHydration = drafts.get("local/hydration-smoke#");
    await drafts.ready(recoveredHydration); await idle(recoveredHydration);
    exact(recoveredHydration); check(!recoveredHydration.error, "Hydration recovery warning");
    return;
  }
  drafts.text(draft, "Old committed draft without attachments");
  await idle(draft); check(!draft.error, "Initial commit failed");
  fault = "duplicate";
  drafts.text(draft, sentinel.text);
  drafts.images(draft, sentinel.images);
  await idle(draft); exact(draft);
  diagnostic(draft, "request-failed", "ConstraintError");
  drafts.retry(draft); await idle(draft); diagnostic(draft, "request-failed", "ConstraintError"); exact(draft);
  fault = "none";
  writeObserver = () => check(!!draft.error, "Warning cleared before commit");
  drafts.retry(draft); await idle(draft); writeObserver = undefined;
  check(!draft.error, "Commit did not clear warning");
  fault = "abort";
  drafts.retry(draft); await idle(draft); diagnostic(draft, "transaction-aborted", "AbortError"); exact(draft);
  fault = "raw";
  drafts.retry(draft); await idle(draft);
  check(draft.error?.includes("UnknownError") && !draft.error.includes(secret), "Unknown error was not sanitized");
  // Keep both new fields uncommitted before provoking the silently closed handle.
  drafts.text(draft, finalSentinel.text);
  drafts.images(draft, finalSentinel.images);
  await idle(draft); exact(draft, finalSentinel);
  fault = "none";
  latest!.close(); // Normal close emits no close event: the next transaction really throws.
  drafts.retry(draft); await idle(draft); diagnostic(draft, "connection-invalidated", "InvalidStateError");
  exact(draft, finalSentinel);
  drafts.retry(draft); await idle(draft); check(!draft.error, "Closed handle retry failed");
  exact(draft, finalSentinel);
  latest!.close(); latest!.dispatchEvent(new Event("close"));
  drafts.retry(draft); await idle(draft); check(!draft.error, "Unexpected close did not reopen");

  const hydration = manager();
  failRead = true;
  const recovering = hydration.get("local/hydration-smoke#");
  await hydration.ready(recovering); await idle(recovering);
  diagnostic(recovering, "transaction-aborted", "AbortError");
  hydration.text(recovering, sentinel.text);
  hydration.images(recovering, sentinel.images);
  await idle(recovering); exact(recovering);
  failRead = false; fault = "abort";
  readObserver = () => check(!!recovering.error, "Warning lost during retry read");
  writeObserver = () => check(!!recovering.error, "Warning lost before aborted write");
  hydration.retry(recovering); await idle(recovering);
  diagnostic(recovering, "transaction-aborted", "AbortError"); exact(recovering);
  readObserver = undefined; fault = "none";
  hydration.retry(recovering); await idle(recovering); writeObserver = undefined;
  check(!recovering.error, "Hydration recovery commit did not clear warning"); exact(recovering);

  failOpen = true;
  const opening = manager();
  const reopened = opening.get("local/open-smoke#");
  await opening.ready(reopened); await idle(reopened);
  diagnostic(reopened, "open-failed", "SecurityError");
  opening.retry(reopened); await idle(reopened); check(!reopened.error, "Open failure cached forever");
}
window.onerror = (_message, _source, _line, _column, error) => { document.title = `IDB_FAIL ${error?.message ?? "scenario exception"}`; };
window.onunhandledrejection = event => { document.title = `IDB_FAIL ${String(event.reason)}`; };
void run().then(() => { document.title = `IDB_OK ${config.phase}`; }).catch(error => { document.title = `IDB_FAIL ${error.message}`; });
