import { useGT, plural, part } from "gt-react";
import {
  ArrowUpCircleIcon,
  CircleCheckIcon,
  DownloadIcon,
  TriangleAlertIcon,
  XIcon,
} from "lucide-react";
import { memo } from "react";

import { Button } from "../components/ui/button";
import { Popover, PopoverPopup, PopoverTrigger } from "../components/ui/popover";
import type { UpdateNoticeItem } from "./updateNotices.logic";
import { useUpdateNotices } from "./useUpdateNotices";

/**
 * Updates waiting for a click, in the sidebar footer: one item stands in the row itself, several
 * open as a list. Update installs in place; nothing installs without it.
 */
export const SidebarUpdateNotice = memo(function SidebarUpdateNotice() {
  const { items, start, dismiss } = useUpdateNotices();
  return <UpdateNoticeView items={items} onUpdate={start} onDismiss={dismiss} />;
});

export function UpdateNoticeView({
  items,
  onUpdate,
  onDismiss,
}: {
  readonly items: ReadonlyArray<UpdateNoticeItem>;
  readonly onUpdate: (item: UpdateNoticeItem) => Promise<void>;
  readonly onDismiss: (item: UpdateNoticeItem) => void;
}) {
  const gt = useGT();
  const [first] = items;
  if (first === undefined) return null;
  if (items.length === 1) {
    return (
      <div className="mx-(--sidebar-row-content-inset) shrink-0 rounded-md border border-input bg-popover px-2 py-1.5">
        <UpdateNoticeRow item={first} onUpdate={onUpdate} onDismiss={onDismiss} />
      </div>
    );
  }
  const failed = items.some((item) => item.state === "failed");
  const running = items.filter((item) => item.state === "running").length;
  const waiting = items.filter((item) => item.state === "offer").length;
  const title = failed
    ? gt`An update did not finish`
    : running > 0
      ? gt`${plural({ count: running }, { one: "Installing an update…", other: part`Installing ${{ count: running }} updates…` })}`
      : waiting > 0
        ? gt`${plural({ count: waiting }, { one: "1 update available", other: part`${{ count: waiting }} updates available` })}`
        : gt`Updates installed`;
  return (
    <Popover>
      <div className="mx-(--sidebar-row-content-inset) shrink-0">
        <PopoverTrigger
          render={
            <Button
              variant={failed ? "warning-outline" : "outline"}
              size="compact"
              className="w-full justify-start"
            />
          }
        >
          {failed ? (
            <TriangleAlertIcon />
          ) : running > 0 ? (
            <DownloadIcon />
          ) : waiting > 0 ? (
            <ArrowUpCircleIcon />
          ) : (
            <CircleCheckIcon />
          )}
          <span className="min-w-0 truncate">{title}</span>
        </PopoverTrigger>
      </div>
      <PopoverPopup side="top" align="start" padding="compact">
        <ul className="flex w-72 max-w-full flex-col gap-2.5">
          {items.map((item) => (
            <li key={item.key}>
              <UpdateNoticeRow item={item} onUpdate={onUpdate} onDismiss={onDismiss} />
            </li>
          ))}
        </ul>
      </PopoverPopup>
    </Popover>
  );
}

function UpdateNoticeRow({
  item,
  onUpdate,
  onDismiss,
}: {
  readonly item: UpdateNoticeItem;
  readonly onUpdate: (item: UpdateNoticeItem) => Promise<void>;
  readonly onDismiss: (item: UpdateNoticeItem) => void;
}) {
  const gt = useGT();
  const { name, version, machine, state, detail } = item;
  const title = version === null ? name : `${name} ${version}`;
  const status =
    detail ??
    (state === "done"
      ? gt`Updated`
      : gt({ context: "an update can be installed" })`Update available`);
  return (
    <div className="flex items-center gap-1.5 text-xs">
      <div className="min-w-0 flex-1">
        <p className="break-words text-foreground">{title}</p>
        <p
          role={state === "failed" ? "alert" : "status"}
          className={
            state === "failed"
              ? "break-words text-warning-foreground"
              : "break-words text-muted-foreground"
          }
        >
          {machine === null ? status : `${machine} · ${status}`}
        </p>
      </div>
      {item.target === null ? null : (
        <Button
          size="micro"
          aria-label={
            state === "failed"
              ? machine === null
                ? gt`Try again: ${{ name }}`
                : gt`Try again: ${{ name }} on ${{ machine }}`
              : machine === null
                ? gt`Update ${{ name }}`
                : gt`Update ${{ name }} on ${{ machine }}`
          }
          onClick={() => void onUpdate(item)}
        >
          {state === "failed"
            ? gt`Try again`
            : gt({ context: "verb, installs a newer version" })`Update`}
        </Button>
      )}
      {/* A dismissed row would hide how the running update ends. */}
      {state === "running" ? null : (
        <Button
          variant="ghost-muted"
          size="icon-tiny"
          aria-label={
            machine === null
              ? gt`Dismiss the ${{ name }} notice`
              : gt`Dismiss the ${{ name }} notice for ${{ machine }}`
          }
          onClick={() => onDismiss(item)}
        >
          <XIcon className="size-3" />
        </Button>
      )}
    </div>
  );
}
