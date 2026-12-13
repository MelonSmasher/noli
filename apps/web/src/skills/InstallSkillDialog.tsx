import type { EnvironmentId, SkillInstallSource } from "@noli/contracts";
import { T, useGT, useMessages, Var } from "gt-react";
import { useRef, useState, type ReactNode } from "react";

import { Button } from "../components/ui/button";
import { Checkbox } from "../components/ui/checkbox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../components/ui/dialog";
import { Input } from "../components/ui/input";
import { Spinner } from "../components/ui/spinner";
import { ToggleGroup, ToggleGroupItem } from "../components/ui/toggle-group";
import {
  isSkillLink,
  packSkillFolder,
  skillUploadMimeType,
  type SkillFolderResult,
  type StartedInstall,
} from "./skills.logic";
import { uploadSkillFile } from "./uploadSkillFile";

type SourceTab = "file" | "folder" | "link";

/** Starts an install; answers null once the machine accepted it, or why it didn't. */
export type InstallSkill = (
  source: SkillInstallSource,
  started: StartedInstall,
) => Promise<string | null>;

export function InstallSkillDialog({
  open,
  onOpenChange,
  environmentId,
  onInstall,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly environmentId: EnvironmentId;
  readonly onInstall: InstallSkill;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-lg">
        {open ? (
          <InstallSkillForm
            environmentId={environmentId}
            onInstall={onInstall}
            onClose={() => onOpenChange(false)}
          />
        ) : null}
      </DialogPopup>
    </Dialog>
  );
}

function InstallSkillForm({
  environmentId,
  onInstall,
  onClose,
}: {
  readonly environmentId: EnvironmentId;
  readonly onInstall: InstallSkill;
  readonly onClose: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const [tab, setTab] = useState<SourceTab>("file");
  const [file, setFile] = useState<File | null>(null);
  const [folder, setFolder] = useState<ReadonlyArray<File> | null>(null);
  const [url, setUrl] = useState("");
  const [trusted, setTrusted] = useState(false);
  const [busy, setBusy] = useState<"uploading" | "installing" | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const folderInput = useRef<HTMLInputElement>(null);
  const formId = "install-skill-form";

  const folderProblem = (result: Exclude<SkillFolderResult, { ok: true }>) => {
    switch (result.problem) {
      case "count":
        return gt`Choose a folder with 1 to 10,000 files.`;
      case "unsafe":
        return gt`${{ path: result.path }} has a path a skill can't use.`;
      case "long-path":
        return gt`${{ path: result.path }} is too long for a skill archive.`;
      case "too-large":
        return gt`Skills are limited to 16 MiB per file and 64 MiB in total.`;
      case "no-skill":
        return gt`The folder needs SKILL.md at its top level.`;
    }
  };

  const install = async (source: SkillInstallSource, started: StartedInstall) => {
    setBusy("installing");
    const failure = await onInstall(source, started);
    setBusy(null);
    if (failure === null) onClose();
    else setProblem(failure);
  };

  const submit = async () => {
    setProblem(null);
    if (tab === "link") {
      const address = url.trim();
      if (!isSkillLink(address)) {
        setProblem(gt`Enter an http or https address.`);
        return;
      }
      await install({ _tag: "link", url: address }, { kind: "link", url: address });
      return;
    }
    let upload: File;
    if (tab === "file") {
      if (file === null) {
        setProblem(gt`Choose a file first.`);
        return;
      }
      upload = file;
    } else {
      if (folder === null) {
        setProblem(gt`Choose a folder first.`);
        return;
      }
      const packed = packSkillFolder(
        folder.map((entry) => ({ path: entry.webkitRelativePath || entry.name, file: entry })),
      );
      if (!packed.ok) {
        setProblem(folderProblem(packed));
        return;
      }
      upload = packed.archive;
    }
    const mimeType = skillUploadMimeType(upload.name);
    if (mimeType === null) {
      setProblem(gt`Choose SKILL.md, .zip, .tar, .tar.gz or .tgz.`);
      return;
    }
    setBusy("uploading");
    const uploaded = await uploadSkillFile({ environmentId, file: upload, mimeType, resolve: m });
    setBusy(null);
    if (!uploaded.ok) {
      setProblem(uploaded.message);
      return;
    }
    await install(
      { _tag: "upload", attachmentId: uploaded.attachmentId, fileName: upload.name },
      { kind: "upload", fileName: upload.name },
    );
  };

  const folderName = folder?.[0]?.webkitRelativePath.split("/")[0] || null;

  return (
    <>
      <DialogHeader>
        <DialogTitle>
          <T>Install a skill</T>
        </DialogTitle>
        <DialogDescription>
          <T>Every agent on this machine can load it.</T>
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <form
          id={formId}
          className="grid gap-4"
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <ToggleGroup
            aria-label={gt`Where the skill comes from`}
            value={[tab]}
            onValueChange={(values) => {
              const next = values[0];
              if (next === "file" || next === "folder" || next === "link") {
                setTab(next);
                setProblem(null);
              }
            }}
          >
            <ToggleGroupItem value="file">
              <T>File</T>
            </ToggleGroupItem>
            <ToggleGroupItem value="folder">
              <T>Folder</T>
            </ToggleGroupItem>
            <ToggleGroupItem value="link">
              <T>Link</T>
            </ToggleGroupItem>
          </ToggleGroup>
          {tab === "file" ? (
            <SourcePicker
              hint={<T>SKILL.md, .zip, .tar, .tar.gz or .tgz.</T>}
              chosen={file?.name ?? null}
              onChoose={() => fileInput.current?.click()}
              choose={<T>Choose file…</T>}
            >
              <input
                ref={fileInput}
                type="file"
                className="sr-only"
                tabIndex={-1}
                aria-label={gt`Skill file`}
                accept=".md,.zip,.tar,.gz,.tgz"
                onChange={(event) => {
                  setFile(event.target.files?.[0] ?? null);
                  setProblem(null);
                }}
              />
            </SourcePicker>
          ) : null}
          {tab === "folder" ? (
            <SourcePicker
              hint={<T>A folder with SKILL.md at its top level.</T>}
              chosen={folderName}
              onChoose={() => folderInput.current?.click()}
              choose={<T>Choose folder…</T>}
            >
              <input
                ref={(node) => {
                  folderInput.current = node;
                  node?.setAttribute("webkitdirectory", "");
                }}
                type="file"
                multiple
                className="sr-only"
                tabIndex={-1}
                aria-label={gt`Skill folder`}
                onChange={(event) => {
                  const chosen = event.target.files;
                  setFolder(chosen === null || chosen.length === 0 ? null : [...chosen]);
                  setProblem(null);
                }}
              />
            </SourcePicker>
          ) : null}
          {tab === "link" ? (
            <label className="grid gap-1.5 text-sm">
              <span className="font-medium">
                <T>Address</T>
              </span>
              <Input
                value={url}
                inputMode="url"
                autoComplete="off"
                spellCheck={false}
                placeholder="https://"
                onChange={(event) => {
                  setUrl(event.target.value);
                  setProblem(null);
                }}
              />
              <span className="text-xs text-muted-foreground">
                <T>A public http or https address of SKILL.md or an archive of the skill.</T>
              </span>
            </label>
          ) : null}
          <label className="flex items-start gap-2 text-sm">
            <Checkbox
              className="mt-0.5"
              checked={trusted}
              onCheckedChange={(checked) => setTrusted(checked)}
            />
            <span className="grid gap-0.5">
              <span className="font-medium">
                <T>I trust this skill</T>
              </span>
              <span className="text-xs text-muted-foreground">
                <T>
                  It runs as you inside every agent on this machine and can read and change whatever
                  you can.
                </T>
              </span>
            </span>
          </label>
          {problem === null ? null : (
            <p role="alert" className="text-xs text-destructive">
              {problem}
            </p>
          )}
        </form>
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button variant="outline" onClick={onClose}>
          <T>Cancel</T>
        </Button>
        <Button
          type="submit"
          form={formId}
          disabled={!trusted || busy !== null}
          aria-busy={busy !== null}
        >
          {busy !== null ? <Spinner size="sm" /> : null}
          {busy === "uploading" ? (
            <T>Uploading…</T>
          ) : busy === "installing" ? (
            <T>Installing…</T>
          ) : (
            <T>Install</T>
          )}
        </Button>
      </DialogFooter>
    </>
  );
}

function SourcePicker({
  hint,
  chosen,
  choose,
  onChoose,
  children,
}: {
  readonly hint: ReactNode;
  readonly chosen: string | null;
  readonly choose: ReactNode;
  readonly onChoose: () => void;
  readonly children: ReactNode;
}) {
  return (
    <div className="grid gap-1.5 text-sm">
      <div className="flex min-w-0 items-center gap-3">
        <Button type="button" variant="outline" size="sm" onClick={onChoose}>
          {choose}
        </Button>
        {chosen === null ? null : (
          <span className="min-w-0 truncate text-muted-foreground">
            <T>
              Chosen: <Var>{chosen}</Var>
            </T>
          </span>
        )}
        {children}
      </div>
      <span className="text-xs text-muted-foreground">{hint}</span>
    </div>
  );
}
