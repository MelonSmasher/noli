import type { DesktopUpdateView } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  automaticChecksSwitch,
  canCheckForDesktopUpdate,
  canInstallDesktopUpdate,
  describeDesktopUpdateNotice,
  desktopUpdateHeadline,
  desktopUpdateHeadlineTitle,
  type DesktopUpdatesLocal,
  dismissCompletion,
  dismissOffer,
  INITIAL_DESKTOP_UPDATES_STATE,
  installRefusal,
  isWarningHeadline,
} from "./desktopUpdates.logic";

const local: DesktopUpdatesLocal = INITIAL_DESKTOP_UPDATES_STATE.local;

const idle: DesktopUpdateView = {
  currentVersion: "1.0.0",
  install: { kind: "self", requiresAdmin: false },
  checking: false,
  checkedMs: 1_700_000_000_000,
  checkError: null,
  offer: null,
  operation: null,
  failure: null,
  recovery: null,
  completed: null,
  automaticChecks: { enabled: true, lockedReason: null },
};

const offer = {
  id: "offer-2",
  version: "2.0.0",
  tag: "v2.0.0",
  releaseUrl: "https://example.test/releases/tag/v2.0.0",
  publishedMs: null,
  selfInstall: true,
} as const;

const offered: DesktopUpdateView = { ...idle, offer };

describe("describeDesktopUpdateNotice", () => {
  it("shows nothing while idle or during a background check", () => {
    expect(describeDesktopUpdateNotice(null, local)).toBeNull();
    expect(describeDesktopUpdateNotice(idle, local)).toBeNull();
    expect(describeDesktopUpdateNotice({ ...idle, checking: true }, local)).toBeNull();
  });

  it("shows a check the user asked for, and its failure with a way to check again", () => {
    const checking = describeDesktopUpdateNotice(idle, { ...local, checking: true });
    expect(checking?.check).toEqual({ kind: "checking" });

    const failed = describeDesktopUpdateNotice(
      { ...idle, checkError: { message: "rate-limited", retryAtMs: null } },
      local,
    );
    expect(failed?.check).toEqual({ kind: "error", message: "rate-limited" });
    expect(failed && desktopUpdateHeadline(failed)).toEqual({ kind: "check_error" });
  });

  it("offers a self-installable release until it is dismissed", () => {
    const notice = describeDesktopUpdateNotice(offered, local);
    expect(notice?.offer).toEqual({ offer, failure: null, action: "install", note: null });
    expect(notice?.check).toBeNull();
    expect(notice && desktopUpdateHeadline(notice)).toEqual({
      kind: "offer",
      offerId: "offer-2",
      version: "2.0.0",
    });

    const dismissed = dismissOffer(local, "offer-2");
    expect(describeDesktopUpdateNotice(offered, dismissed)).toBeNull();
    // A different release is a new offer.
    expect(
      describeDesktopUpdateNotice({ ...offered, offer: { ...offer, id: "offer-3" } }, dismissed),
    ).not.toBeNull();
  });

  it("asks for the administrator password or explains a link offer", () => {
    expect(
      describeDesktopUpdateNotice(
        { ...offered, install: { kind: "self", requiresAdmin: true } },
        local,
      )?.offer?.note,
    ).toEqual({ kind: "admin" });

    const link = describeDesktopUpdateNotice(
      {
        ...offered,
        install: { kind: "link", reason: "Read-only volume." },
        offer: { ...offer, selfInstall: false },
      },
      local,
    );
    expect(link?.offer).toMatchObject({
      action: null,
      note: { kind: "link", reason: "Read-only volume." },
    });
    const noPayload = describeDesktopUpdateNotice(
      { ...offered, offer: { ...offer, selfInstall: false } },
      local,
    );
    expect(noPayload?.offer?.note).toEqual({ kind: "link", reason: null });
  });

  it("retries only a retryable failure of the current offer", () => {
    const failure = {
      offerId: "offer-2",
      version: "2.0.0",
      stage: "download",
      message: "Download failed.",
      retryable: true,
    } as const;
    const retry = describeDesktopUpdateNotice({ ...offered, failure }, local);
    expect(retry?.offer).toMatchObject({ action: "retry", failure });
    expect(retry && isWarningHeadline(desktopUpdateHeadline(retry))).toBe(true);

    expect(
      describeDesktopUpdateNotice({ ...offered, failure: { ...failure, retryable: false } }, local)
        ?.offer?.action,
    ).toBeNull();
    // A failure of an older offer does not stick to the new one.
    expect(
      describeDesktopUpdateNotice(
        { ...offered, failure: { ...failure, offerId: "offer-1" } },
        local,
      )?.offer?.failure,
    ).toBeNull();
  });

  it("shows progress, not the offer, from the click until the operation ends", () => {
    const starting = describeDesktopUpdateNotice(offered, { ...local, pending: "offer-2" });
    expect(starting?.offer).toBeNull();
    expect(starting?.progress).toEqual({
      version: "2.0.0",
      phase: null,
      downloadedBytes: 0,
      totalBytes: null,
    });
    expect(starting && desktopUpdateHeadlineTitle(desktopUpdateHeadline(starting))).toBe(
      "Starting update…",
    );

    const operation = {
      offerId: "offer-2",
      version: "2.0.0",
      phase: "downloading",
      downloadedBytes: 10,
      totalBytes: 100,
    } as const;
    // Dismissing the offer does not hide an update that is already running.
    const running = describeDesktopUpdateNotice(
      { ...offered, operation },
      dismissOffer(local, "offer-2"),
    );
    expect(running?.progress).toEqual({
      version: "2.0.0",
      phase: "downloading",
      downloadedBytes: 10,
      totalBytes: 100,
    });
    expect(running && desktopUpdateHeadlineTitle(desktopUpdateHeadline(running))).toBe(
      "Downloading…",
    );
  });

  it("puts a recovery notice above everything until it is resolved", () => {
    const recovery = {
      attemptId: "attempt-1",
      fromVersion: "1.0.0",
      toVersion: "2.0.0",
      state: "health_failed",
      message: "The new version did not start.",
      backupPath: "/backup/previous.AppImage",
      docsUrl: "https://example.test/docs",
    } as const;
    const notice = describeDesktopUpdateNotice(
      { ...offered, recovery, completed: { fromVersion: "0.9.0", version: "1.0.0" } },
      local,
    );
    expect(notice).toMatchObject({ recovery, offer: null, completion: null, progress: null });
    expect(notice && desktopUpdateHeadline(notice)).toEqual({ kind: "recovery" });
  });

  it("confirms a completed update until the confirmation is closed", () => {
    const view: DesktopUpdateView = {
      ...idle,
      currentVersion: "2.0.0",
      completed: { fromVersion: "1.0.0", version: "2.0.0" },
    };
    const notice = describeDesktopUpdateNotice(view, local);
    expect(notice?.completion).toBe("2.0.0");
    expect(notice && desktopUpdateHeadlineTitle(desktopUpdateHeadline(notice))).toBe(
      "Updated to 2.0.0",
    );
    expect(describeDesktopUpdateNotice(view, dismissCompletion(local, "2.0.0"))).toBeNull();
  });
});

describe("update requests", () => {
  it("checks only when no check is running", () => {
    expect(canCheckForDesktopUpdate({ view: idle, local })).toBe(true);
    expect(canCheckForDesktopUpdate({ view: { ...idle, checking: true }, local })).toBe(false);
    expect(canCheckForDesktopUpdate({ view: idle, local: { ...local, checking: true } })).toBe(
      false,
    );
    expect(canCheckForDesktopUpdate({ view: null, local })).toBe(false);
  });

  it("installs only the offer on screen, once, with no recovery pending", () => {
    expect(canInstallDesktopUpdate({ view: offered, local }, "offer-2")).toBe(true);
    expect(canInstallDesktopUpdate({ view: offered, local }, "offer-1")).toBe(false);
    expect(
      canInstallDesktopUpdate(
        { view: offered, local: { ...local, pending: "offer-2" } },
        "offer-2",
      ),
    ).toBe(false);
    expect(
      canInstallDesktopUpdate(
        { view: { ...offered, offer: { ...offer, selfInstall: false } }, local },
        "offer-2",
      ),
    ).toBe(false);
  });

  it("re-reads a changed offer instead of reporting it, and reports other refusals", () => {
    expect(installRefusal({ ok: true })).toBeNull();
    expect(installRefusal({ ok: false, code: "offer_changed" })).toBeNull();
    expect(installRefusal({ ok: false, code: "busy" })).toEqual({ kind: "busy" });
    expect(installRefusal({ ok: false, code: "unresolved_attempt" })).toEqual({
      kind: "unresolved_attempt",
    });
  });

  it("clears an error when an offer is dismissed", () => {
    const next = dismissOffer({ ...local, error: { kind: "busy" } }, "offer-2");
    expect(next).toMatchObject({ error: null, dismissedOffers: ["offer-2"] });
    expect(dismissOffer(next, "offer-2").dismissedOffers).toEqual(["offer-2"]);
  });

  it("shows a pending automatic-checks choice and locks the switch under a managed policy", () => {
    expect(automaticChecksSwitch({ view: idle, local })).toEqual({
      checked: true,
      disabled: false,
      lockedReason: null,
    });
    expect(
      automaticChecksSwitch({ view: idle, local: { ...local, automaticChecks: false } }),
    ).toEqual({ checked: false, disabled: true, lockedReason: null });
    const managed: DesktopUpdateView = {
      ...idle,
      automaticChecks: { enabled: false, lockedReason: "Acme manages Noli updates." },
    };
    expect(automaticChecksSwitch({ view: managed, local })).toEqual({
      checked: false,
      disabled: true,
      lockedReason: "Acme manages Noli updates.",
    });
  });
});
