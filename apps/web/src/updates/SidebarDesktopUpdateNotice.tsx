import { useAtomValue } from "@effect/atom-react";
import {
  ArrowUpCircleIcon,
  CircleCheckIcon,
  DownloadIcon,
  RefreshCwIcon,
  TriangleAlertIcon,
  XIcon,
} from "lucide-react";
import { useGT, useMessages } from "gt-react";
import { memo } from "react";

import { Button } from "../components/ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../components/ui/popover";
import { SharedTooltipTrigger } from "../components/ui/shared-tooltip";
import { DesktopUpdateNoticeDetails } from "./DesktopUpdateDetails";
import {
  dismissDesktopUpdateCompletion,
  dismissDesktopUpdateOffer,
  desktopUpdatesAtom,
  getDesktopUpdatesBridge,
} from "./desktopUpdates";
import {
  describeDesktopUpdateNotice,
  desktopUpdateHeadline,
  desktopUpdateHeadlineTitle,
  isWarningHeadline,
} from "./desktopUpdates.logic";

/** A compact sidebar footer notice that appears only when an update has something to say. */
export const SidebarDesktopUpdateNotice = memo(function SidebarDesktopUpdateNotice() {
  return getDesktopUpdatesBridge() ? <SidebarDesktopUpdateNoticeContent /> : null;
});

function SidebarDesktopUpdateNoticeContent() {
  const gt = useGT();
  const m = useMessages();
  const { view, local } = useAtomValue(desktopUpdatesAtom);
  const notice = describeDesktopUpdateNotice(view, local);
  if (view === null || notice === null) return null;
  const headline = desktopUpdateHeadline(notice);
  const warning = isWarningHeadline(headline);
  const title = desktopUpdateHeadlineTitle(headline, m);
  const icon = warning ? (
    <TriangleAlertIcon />
  ) : headline.kind === "completed" ? (
    <CircleCheckIcon />
  ) : headline.kind === "progress" ? (
    <DownloadIcon />
  ) : headline.kind === "checking" ? (
    <RefreshCwIcon />
  ) : (
    <ArrowUpCircleIcon />
  );
  const dismiss =
    headline.kind === "offer" || headline.kind === "failed"
      ? { label: gt`Dismiss update`, run: () => dismissDesktopUpdateOffer(headline.offerId) }
      : headline.kind === "completed"
        ? {
            label: gt`Close confirmation`,
            run: () => dismissDesktopUpdateCompletion(headline.version),
          }
        : null;
  return (
    <Popover>
      <div className="group/desktop-update relative mx-(--sidebar-row-content-inset) shrink-0">
        <SharedTooltipTrigger
          render={
            <PopoverTrigger
              render={
                <Button
                  variant={warning ? "warning-outline" : "outline"}
                  size="compact"
                  className="w-full justify-start"
                />
              }
            />
          }
          label={title}
          align="start"
        >
          {icon}
          <span className="mr-5 min-w-0 truncate">{title}</span>
        </SharedTooltipTrigger>
        {dismiss ? (
          <span className="absolute inset-y-0 right-1 flex items-center opacity-0 transition-opacity focus-within:opacity-100 group-hover/desktop-update:opacity-100 pointer-coarse:opacity-100">
            <Button
              variant={warning ? "ghost-warning" : "ghost-muted"}
              size="icon-tiny"
              aria-label={dismiss.label}
              onClick={dismiss.run}
            >
              <XIcon className="size-3" />
            </Button>
          </span>
        ) : null}
      </div>
      <PopoverPopup side="top" align="start" padding="compact">
        <DesktopUpdateNoticeDetails notice={notice} view={view} local={local} />
      </PopoverPopup>
    </Popover>
  );
}
