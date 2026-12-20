import type {
  DockerResource,
  DockerVolumeEntry,
  DockerVolumeFile,
  DockerVolumeListing,
  DockerVolumeRef,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { T, useGT, Var } from "gt-react";
import {
  ChevronRightIcon,
  CopyIcon,
  FileIcon,
  FolderIcon,
  HardDriveIcon,
  Link2Icon,
} from "lucide-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { useClientSettings } from "../../hooks/useSettings";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { formatBytes } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { dockerEnvironment } from "../../state/docker";
import { useAtomCommand } from "../../state/use-atom-command";
import { formatFullTimestamp } from "../../timestampFormat";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Spinner } from "../ui/spinner";
import { failureText } from "./DockerOwnership";
import { useDockerSurface } from "./dockerSurfaceContext";

type Loaded<A> =
  | { readonly state: "loading" }
  | { readonly state: "ready"; readonly value: A }
  | { readonly state: "failed"; readonly message: string };

const byKind = (left: DockerVolumeEntry, right: DockerVolumeEntry) =>
  Number(right.type === "folder") - Number(left.type === "folder") ||
  left.name.localeCompare(right.name);

/**
 * A Thread or Project volume, read-only: one folder's direct entries and a text preview, read on
 * the machine through a helper container that is never started.
 */
export function DockerVolumeFilesDialog({
  volume,
  onOpenChange,
}: {
  readonly volume: DockerResource;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const gt = useGT();
  const { environmentId } = useDockerSurface();
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  const listFiles = useAtomCommand(dockerEnvironment.listVolumeFiles, { reportFailure: false });
  const readFile = useAtomCommand(dockerEnvironment.readVolumeFile, { reportFailure: false });
  const closeFiles = useAtomCommand(dockerEnvironment.closeVolumeFiles, { reportFailure: false });
  const { copyToClipboard, isCopied } = useCopyToClipboard();
  const [folder, setFolder] = useState<ReadonlyArray<string>>([]);
  const [listing, setListing] = useState<Loaded<DockerVolumeListing>>({ state: "loading" });
  const [selected, setSelected] = useState<string | null>(null);
  const [preview, setPreview] = useState<Loaded<DockerVolumeFile> | null>(null);
  // One read at a time: a newer one aborts the last, so the machine stops reading it too.
  const inFlight = useRef<AbortController | null>(null);
  const ref: DockerVolumeRef = { name: volume.name, createdAt: volume.createdAt };

  const begin = () => {
    inFlight.current?.abort();
    const controller = new AbortController();
    inFlight.current = controller;
    return controller;
  };

  const readFolder = async (parts: ReadonlyArray<string>, controller: AbortController) => {
    const result = await listFiles(
      { environmentId, input: { volume: ref, path: parts.join("/") } },
      { signal: controller.signal },
    );
    if (controller.signal.aborted) return;
    if (result._tag === "Success") setListing({ state: "ready", value: result.value });
    else {
      setListing({
        state: "failed",
        message: failureText(result, gt`Could not read this folder.`) ?? "",
      });
    }
  };

  const openFolder = (parts: ReadonlyArray<string>) => {
    const controller = begin();
    setFolder(parts);
    setSelected(null);
    setPreview(null);
    setListing({ state: "loading" });
    void readFolder(parts, controller);
  };

  const openFile = async (name: string) => {
    const controller = begin();
    setSelected(name);
    setPreview({ state: "loading" });
    const result = await readFile(
      { environmentId, input: { volume: ref, path: [...folder, name].join("/") } },
      { signal: controller.signal },
    );
    if (controller.signal.aborted) return;
    if (result._tag === "Success") setPreview({ state: "ready", value: result.value });
    else {
      setPreview({
        state: "failed",
        message: failureText(result, gt`Could not read this file.`) ?? "",
      });
    }
  };

  const opened = useEffectEvent(() => void readFolder([], begin()));
  const closed = useEffectEvent(() => {
    inFlight.current?.abort();
    void closeFiles({ environmentId, input: { volume: ref } });
  });
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- the machine holds a helper container while this is open: the first read makes it, closing removes it.
  useEffect(() => {
    // oxlint-disable-next-line react/set-state-in-effect -- state changes only once the read answers.
    opened();
    return closed;
  }, []);

  const shownPath = `/${[...folder, ...(selected === null ? [] : [selected])].join("/")}`;
  const entries = listing.state === "ready" ? listing.value.entries.toSorted(byKind) : [];

  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-5xl">
        <DialogHeader>
          <DialogTitle>
            <T>
              Files in{" "}
              <span className="font-chrome">
                <Var>{volume.name}</Var>
              </span>
            </T>
          </DialogTitle>
          <DialogDescription>
            <T>
              Read-only. Noli reads the volume through a helper container that is never started, and
              removes it when this closes.
            </T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="flex flex-col gap-3">
            <div className="flex min-w-0 items-center gap-1">
              <nav
                aria-label={gt`Folder path`}
                className="flex min-w-0 flex-1 flex-wrap items-center gap-0.5 text-sm"
              >
                <Button size="xs" variant="ghost" onClick={() => openFolder([])}>
                  <HardDriveIcon />
                  <span className="font-chrome">{volume.name}</span>
                </Button>
                {folder.map((part, index) => (
                  <span
                    key={folder.slice(0, index + 1).join("/")}
                    className="flex min-w-0 items-center gap-0.5"
                  >
                    <ChevronRightIcon aria-hidden className="size-3 text-muted-foreground" />
                    <Button
                      size="xs"
                      variant="ghost"
                      className="min-w-0"
                      aria-current={index === folder.length - 1 ? "page" : undefined}
                      onClick={() => openFolder(folder.slice(0, index + 1))}
                    >
                      <span className="truncate font-chrome">{part}</span>
                    </Button>
                  </span>
                ))}
              </nav>
              <Button
                size="xs"
                variant="outline"
                className="shrink-0"
                onClick={() => copyToClipboard(shownPath, undefined)}
              >
                <CopyIcon />
                {isCopied ? <T>Copied</T> : <T>Copy path</T>}
              </Button>
            </div>
            {listing.state === "ready" && listing.value.cutShort ? (
              <p className="text-xs text-muted-foreground">
                <T>
                  Cut short: Noli stops reading a folder after 500 entries or 2 seconds, so entries
                  after a large subfolder may be missing.
                </T>
              </p>
            ) : null}
            {listing.state === "ready" && listing.value.changed ? (
              <p className="text-xs text-warning-foreground">
                <T>This folder changed while Noli read it; the list may be incomplete.</T>
              </p>
            ) : null}
            <div className="grid min-h-0 gap-3 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
              <div className="max-h-[60vh] min-h-40 overflow-auto rounded-sm border border-border">
                {listing.state === "loading" ? (
                  <div className="flex items-center gap-2 p-3 text-sm text-muted-foreground">
                    <Spinner className="size-4" />
                    <T>Reading…</T>
                  </div>
                ) : listing.state === "failed" ? (
                  <p role="alert" className="p-3 text-sm text-destructive-foreground">
                    {listing.message}
                  </p>
                ) : entries.length === 0 ? (
                  <p className="p-3 text-sm text-muted-foreground">
                    <T>This folder is empty.</T>
                  </p>
                ) : (
                  <ul className="flex flex-col py-1">
                    {entries.map((entry) => (
                      <li key={entry.name}>
                        <VolumeEntryRow
                          entry={entry}
                          selected={entry.name === selected}
                          onOpen={() =>
                            entry.type === "folder"
                              ? openFolder([...folder, entry.name])
                              : void openFile(entry.name)
                          }
                        />
                      </li>
                    ))}
                  </ul>
                )}
              </div>
              <div className="flex max-h-[60vh] min-h-40 flex-col overflow-hidden rounded-sm border border-border bg-background">
                {preview === null ? (
                  <p className="p-3 text-sm text-muted-foreground">
                    <T>Choose a file to preview it.</T>
                  </p>
                ) : preview.state === "loading" ? (
                  <div className="flex items-center gap-2 p-3 text-sm text-muted-foreground">
                    <Spinner className="size-4" />
                    <T>Reading…</T>
                  </div>
                ) : preview.state === "failed" ? (
                  <p role="alert" className="p-3 text-sm text-destructive-foreground">
                    {preview.message}
                  </p>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center gap-x-3 border-b border-border px-3 py-1.5 text-xs text-muted-foreground">
                      <span className="font-chrome text-foreground/85">{selected}</span>
                      <span>{formatBytes(preview.value.sizeBytes)}</span>
                      {preview.value.modifiedAt === null ? null : (
                        <span>
                          {formatFullTimestamp(
                            DateTime.formatIso(preview.value.modifiedAt),
                            timestampFormat,
                          )}
                        </span>
                      )}
                    </div>
                    <FilePreview file={preview.value} />
                  </>
                )}
              </div>
            </div>
          </div>
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}

function VolumeEntryRow({
  entry,
  selected,
  onOpen,
}: {
  readonly entry: DockerVolumeEntry;
  readonly selected: boolean;
  readonly onOpen: () => void;
}) {
  if (entry.type === "link" || entry.type === "other") {
    // Links are listed, never followed: a target can point anywhere on the machine.
    return (
      <div className="flex min-w-0 items-center gap-2 px-3 py-1 text-sm text-muted-foreground">
        {entry.type === "link" ? (
          <Link2Icon aria-hidden className="size-3.5 shrink-0" />
        ) : (
          <FileIcon aria-hidden className="size-3.5 shrink-0" />
        )}
        <span className="min-w-0 truncate font-chrome">{entry.name}</span>
        {entry.target === undefined ? null : (
          <span className="min-w-0 truncate font-chrome">→ {entry.target}</span>
        )}
      </div>
    );
  }
  const Icon = entry.type === "folder" ? FolderIcon : FileIcon;
  return (
    <button
      type="button"
      onClick={onOpen}
      aria-current={selected ? "true" : undefined}
      className={cn(
        "flex w-full min-w-0 items-center gap-2 px-3 py-1 text-left text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none",
        selected && "bg-accent",
      )}
    >
      <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      <span className="min-w-0 flex-1 truncate font-chrome">{entry.name}</span>
      {entry.sizeBytes === undefined ? null : (
        <span className="shrink-0 text-xs text-muted-foreground">
          {formatBytes(entry.sizeBytes)}
        </span>
      )}
    </button>
  );
}

function FilePreview({ file }: { readonly file: DockerVolumeFile }) {
  const size = formatBytes(file.sizeBytes);
  switch (file.content._tag) {
    case "binary":
      return (
        <p className="p-3 text-sm text-muted-foreground">
          <T>
            A binary file of <Var>{size}</Var>. Only text is previewed.
          </T>
        </p>
      );
    case "changed":
      return (
        <p className="p-3 text-sm text-warning-foreground">
          <T>This file changed while Noli read it. Open it again to read it as it is now.</T>
        </p>
      );
    case "text":
      return (
        <div className="min-h-0 flex-1 overflow-auto">
          {file.content.truncated ? (
            <p className="px-3 pt-2 text-xs text-muted-foreground">
              <T>Showing the first 256 KB.</T>
            </p>
          ) : null}
          <pre className="px-3 py-2 font-mono text-xs break-all whitespace-pre-wrap text-foreground/90">
            {file.content.text}
          </pre>
        </div>
      );
  }
}
