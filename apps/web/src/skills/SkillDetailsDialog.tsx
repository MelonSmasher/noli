import type { EnvironmentId, SkillDetail, SkillFile } from "@noli/contracts";
import { formatAttachmentSize } from "@noli/client-runtime/state/attachments";
import { T, useMessages } from "gt-react";
import { useRef, useState } from "react";

import ChatMarkdown from "../components/ChatMarkdown";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../components/ui/dialog";
import { Spinner } from "../components/ui/spinner";
import { cn } from "../lib/utils";
import { skillDocument, skillMetadata } from "./skills.logic";
import type { SkillsReply } from "./useSkills";

export type SkillDetailsState =
  | { readonly name: string; readonly status: "loading" }
  | { readonly name: string; readonly status: "failed"; readonly message: string }
  | { readonly name: string; readonly status: "loaded"; readonly detail: SkillDetail };

type OpenFile =
  | { readonly path: string; readonly status: "loading" }
  | { readonly path: string; readonly status: "failed"; readonly message: string }
  | { readonly path: string; readonly status: "loaded"; readonly file: SkillFile };

/**
 * View: a skill's frontmatter, its rendered `SKILL.md`, and its files, each opened on demand.
 * A dialog, not a sheet: Settings is itself a dialog and a docked sheet sits beneath it.
 */
export function SkillDetailsDialog({
  details,
  environmentId,
  onClose,
  readFile,
}: {
  readonly details: SkillDetailsState | null;
  readonly environmentId: EnvironmentId;
  readonly onClose: () => void;
  readonly readFile: (name: string, path: string) => Promise<SkillsReply<SkillFile>>;
}) {
  return (
    <Dialog
      open={details !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-2xl">
        {details === null ? null : (
          <>
            <DialogHeader>
              <DialogTitle>{details.name}</DialogTitle>
              {details.status === "loaded" && details.detail.entry.description !== undefined ? (
                <DialogDescription>{details.detail.entry.description}</DialogDescription>
              ) : null}
            </DialogHeader>
            <DialogPanel>
              {details.status === "loading" ? (
                <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
                  <Spinner size="sm" tone="muted" />
                  <T>Loading…</T>
                </p>
              ) : details.status === "failed" ? (
                <p role="alert" className="text-sm text-destructive">
                  {details.message}
                </p>
              ) : (
                <SkillDetailsBody
                  key={details.name}
                  name={details.name}
                  detail={details.detail}
                  environmentId={environmentId}
                  readFile={readFile}
                />
              )}
            </DialogPanel>
          </>
        )}
      </DialogPopup>
    </Dialog>
  );
}

function SkillDetailsBody({
  name,
  detail,
  environmentId,
  readFile,
}: {
  readonly name: string;
  readonly detail: SkillDetail;
  readonly environmentId: EnvironmentId;
  readonly readFile: (name: string, path: string) => Promise<SkillsReply<SkillFile>>;
}) {
  const m = useMessages();
  const [openFile, setOpenFile] = useState<OpenFile | null>(null);
  // Never reset, so a file that answers late can't replace one opened after it.
  const requests = useRef(0);
  const skillText = detail.document === null ? null : skillDocument(detail.document);
  const metadata = skillText === null ? [] : skillMetadata(skillText.frontmatter);

  const open = async (path: string) => {
    const request = ++requests.current;
    setOpenFile({ path, status: "loading" });
    const reply = await readFile(name, path);
    if (request !== requests.current) return;
    setOpenFile(
      reply.ok
        ? { path, status: "loaded", file: reply.value }
        : { path, status: "failed", message: reply.message },
    );
  };

  return (
    <div className="grid gap-6">
      {metadata.length === 0 ? null : (
        <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
          {metadata.map((entry) => (
            <div key={entry.key} className="contents">
              <dt className="text-muted-foreground">{entry.key}</dt>
              <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{entry.value}</dd>
            </div>
          ))}
        </dl>
      )}
      {skillText === null ? (
        <p className="text-sm text-muted-foreground">
          <T>SKILL.md is not readable text.</T>
        </p>
      ) : (
        <ChatMarkdown
          text={skillText.body}
          cwd={undefined}
          environmentId={environmentId}
          parseRawHtml={false}
        />
      )}
      <section className="grid gap-2">
        <h3 className="text-sm font-semibold">
          <T>Files</T>
        </h3>
        <ul className="grid gap-0.5 text-sm">
          {detail.files.map((file) => (
            <li key={file.path}>
              <button
                type="button"
                className={cn(
                  "flex w-full min-w-0 items-center justify-between gap-3 rounded-md px-2 py-1 text-start hover:bg-accent",
                  openFile?.path === file.path && "bg-accent",
                )}
                aria-pressed={openFile?.path === file.path}
                onClick={() => void open(file.path)}
              >
                <span className="min-w-0 truncate font-mono text-xs">{file.path}</span>
                <span className="shrink-0 text-xs text-muted-foreground">
                  {formatAttachmentSize(file.size, m, undefined)}
                </span>
              </button>
            </li>
          ))}
        </ul>
        {openFile === null ? null : <OpenFileView file={openFile} />}
      </section>
    </div>
  );
}

function OpenFileView({ file }: { readonly file: OpenFile }) {
  return (
    <div className="grid gap-1.5 rounded-lg border border-border/60 p-3">
      <p className="font-mono text-xs text-muted-foreground">{file.path}</p>
      {file.status === "loading" ? (
        <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner size="sm" tone="muted" />
          <T>Loading…</T>
        </p>
      ) : file.status === "failed" ? (
        <p role="alert" className="text-sm text-destructive">
          {file.message}
        </p>
      ) : file.file.text === null ? (
        <p className="text-sm text-muted-foreground">
          <T>Binary or too large to show.</T>
        </p>
      ) : (
        <pre className="max-h-96 overflow-auto font-mono text-xs whitespace-pre">
          {file.file.text}
        </pre>
      )}
    </div>
  );
}
