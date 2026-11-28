import { invoke, isTauri } from "@tauri-apps/api/core";

let pending = false;
let last = 0;

/** Record only a closed category. Diagnostic IPC failures never recurse. */
export function recordUiFailure(operation: "ui_error" | "ui_unhandled_rejection" | "ui_ipc_failure"): void {
  const now = Date.now();
  if (!isTauri() || pending || now - last < 1000) return;
  last = now; pending = true;
  void invoke("client_diagnostics_record_ui", { operation })
    .catch(() => { /* No fallback uploads or raw-error logging. */ })
    .finally(() => { pending = false; });
}

/** Never submit browser messages, stacks, URLs, rejection values or source text. */
export function observeUiFailures(): () => void {
  if (!isTauri()) return () => {};
  const error = () => recordUiFailure("ui_error");
  const rejection = () => recordUiFailure("ui_unhandled_rejection");
  window.addEventListener("error", error);
  window.addEventListener("unhandledrejection", rejection);
  return () => {
    window.removeEventListener("error", error);
    window.removeEventListener("unhandledrejection", rejection);
  };
}
