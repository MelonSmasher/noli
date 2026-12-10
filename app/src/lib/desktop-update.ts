export type DesktopUpdateView = {
  current_version: string;
  install: { kind: "self"; requires_admin: boolean } | { kind: "link" | "managed"; reason: string };
  checking: boolean;
  checked_ms: number | null;
  check_error: { message: string; retry_at_ms: number | null } | null;
  offer: null | {
    id: string; version: string; tag: string; release_url: string; published_ms: number | null; self_install: boolean;
  };
  operation: null | {
    offer_id: string; version: string;
    phase: "downloading" | "verifying" | "saving_drafts" | "installing" | "restarting" | "confirming";
    downloaded_bytes: number; total_bytes: number | null;
  };
  failure: null | {
    offer_id: string | null; version: string | null;
    stage: "download" | "verify" | "drafts" | "install" | "relaunch"; message: string; retryable: boolean;
  };
  recovery: null | {
    attempt_id: string; from_version: string; to_version: string;
    state: "interrupted" | "relaunch_failed" | "health_failed";
    message: string; backup_path: string | null; docs_url: string;
  };
  completed: null | { from_version: string; version: string };
};
