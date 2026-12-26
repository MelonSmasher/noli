import type {
  EnvironmentId,
  IssueContextRecord,
  IssueTrackerConnectionList,
  ProjectId,
  ScopedThreadRef,
} from "@noli/contracts";
import { resolveIssueLinkTarget } from "@noli/client-runtime/issue-links";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import { useNavigate } from "@tanstack/react-router";
import { msg, useMessages } from "gt-react";
import type { MouseEvent } from "react";

import { useOpenLink } from "../browser/useOpenLink";
import { stackedThreadToast, toastManager } from "../components/ui/toast";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { environmentServerConfigsAtom } from "../state/server";

import { readIssueListPreferences } from "../components/issue/issueListPreferences";
import {
  ISSUES_PANEL_REF,
  PULL_REQUESTS_PANEL_REF,
  rightPanelHostRef,
  useRightPanelStore,
} from "../rightPanelStore";
import { readProjects } from "../state/entities";

/**
 * Opens an issue link beside the thread, and says whether it did. Anything else — a host no
 * project here is on, a link that merely looks like one — is left alone for the caller to handle
 * as the ordinary link it is. Mirrors `useOpenChangeRequestLink`: a reader following a link the
 * agent wrote is reading the thread, and should still be reading it afterwards.
 */
export function useOpenIssueLink(
  threadRef?: ScopedThreadRef,
  panelRef?: ScopedThreadRef,
): (
  event: Pick<
    MouseEvent<HTMLElement>,
    "preventDefault" | "stopPropagation" | "metaKey" | "ctrlKey"
  > &
    Partial<Pick<MouseEvent<HTMLElement>, "shiftKey" | "altKey">>,
  targetUrl: string,
  targetEnvironmentId?: EnvironmentId,
  trackers?: IssueTrackerConnectionList,
) => boolean {
  const navigate = useNavigate();
  return (event, targetUrl, targetEnvironmentId, trackers) => {
    // Shift and Alt keep their browser meaning (new window, download), as on commit links.
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return false;
    const resolvedPanelRef = panelRef ?? threadRef;
    // A list page's panel ref is a placeholder, not an environment; the link names its own.
    const environmentId = threadRef?.environmentId ?? targetEnvironmentId;
    if (resolvedPanelRef === undefined || environmentId === undefined) return false;
    // Read at click time so config/project pushes do not re-render every mounted markdown block.
    const serverConfigs = appAtomRegistry.get(environmentServerConfigsAtom);
    if (serverConfigs.get(environmentId)?.environment.capabilities.issues !== true) return false;
    const target = resolveIssueLinkTarget({
      url: targetUrl,
      projects: readProjects().filter((project) => project.environmentId === environmentId),
      trackers,
    });
    if (target === null) return false;
    event.preventDefault();
    event.stopPropagation();
    const surface = {
      projectId: target.ref.projectId,
      tracker: target.ref.tracker,
      ...(target.ref.host === undefined ? {} : { host: target.ref.host }),
      scope: target.ref.scope,
      key: target.ref.key,
      url: targetUrl,
    };
    // A list page's panel is the Issues page's: the pull request list's own panel shows pull
    // requests only. Opening the tab here, not only through the URL, also brings back one that
    // is already open.
    if (resolvedPanelRef === PULL_REQUESTS_PANEL_REF || resolvedPanelRef === ISSUES_PANEL_REF) {
      useRightPanelStore.getState().openIssue(ISSUES_PANEL_REF, { ...surface, environmentId });
      const selection = {
        selectedEnvironmentId: environmentId,
        selectedProjectId: target.ref.projectId,
        ...(target.ref.host === undefined ? {} : { selectedHost: target.ref.host }),
        tracker: target.ref.tracker,
        scope: target.ref.scope,
        key: target.ref.key,
      };
      // Already on the Issues page, the list keeps the filters it is showing.
      if (window.location.pathname === "/issues") {
        void navigate({
          from: "/issues",
          to: "/issues",
          search: (previous) => ({ ...previous, ...selection }),
        });
      } else {
        void navigate({ to: "/issues", search: { ...readIssueListPreferences(), ...selection } });
      }
      return true;
    }
    useRightPanelStore.getState().openIssue(resolvedPanelRef, {
      ...(resolvedPanelRef.environmentId === environmentId ? {} : { environmentId }),
      ...surface,
    });
    return true;
  };
}

/**
 * Opens an issue chip's issue beside the thread, read through the thread's project; a modified
 * click, or a thread with no project or no issues, opens the tracker's page instead.
 */
export function useOpenIssueReference(
  threadRef: ScopedThreadRef | undefined,
  projectId: ProjectId | undefined,
) {
  const m = useMessages();
  const openLink = useOpenLink(threadRef);
  return (event: MouseEvent<HTMLElement>, record: IssueContextRecord) => {
    if (event.button > 1) return;
    event.preventDefault();
    event.stopPropagation();
    const external =
      event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button === 1;
    if (
      !external &&
      threadRef !== undefined &&
      projectId !== undefined &&
      // Read at click time: a chip in history must not re-render for every machine's config change.
      appAtomRegistry.get(environmentServerConfigsAtom).get(threadRef.environmentId)?.environment
        .capabilities.issues === true
    ) {
      useRightPanelStore.getState().openIssue(rightPanelHostRef(threadRef), {
        projectId,
        tracker: record.tracker,
        host: record.host,
        scope: record.scope,
        key: record.key,
        url: record.url,
      });
      return;
    }
    void openLink(record.url, { event, threadRef }).catch((error: unknown) => {
      console.error(error);
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: m(msg("Unable to open issue link")),
          description: thrownErrorMessage(error, m) ?? m(msg("An error occurred.")),
        }),
      );
    });
  };
}
