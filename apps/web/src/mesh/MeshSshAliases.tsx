import { useAtomRefresh, useAtomValue } from "@effect/atom-react";
import type { MeshPairedServer } from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import { CheckIcon, CopyIcon } from "lucide-react";
import { useRef, useState } from "react";

import { SettingsRow } from "~/components/settings/settingsLayout";
import {
  ANCHORED_COPY_TOAST_TIMEOUT_MS,
  showAnchoredCopyErrorToast,
} from "~/components/ui/anchoredCopyToast";
import { Button } from "~/components/ui/button";
import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";

import * as MeshApi from "./api";
import { meshSshStatusAtom } from "./state";

function CopyButton({ text, label }: { readonly text: string; readonly label: string }) {
  const gt = useGT();
  const ref = useRef<HTMLButtonElement>(null);
  const { copyToClipboard, isCopied } = useCopyToClipboard<void>({
    onError: (error) => showAnchoredCopyErrorToast(ref, error),
    timeout: ANCHORED_COPY_TOAST_TIMEOUT_MS,
  });
  return (
    <Button
      ref={ref}
      size="sm"
      variant="outline"
      aria-label={label}
      onClick={() => copyToClipboard(text, undefined)}
    >
      {isCopied ? <CheckIcon className="text-success" /> : <CopyIcon />}
      {isCopied ? gt`Copied` : gt`Copy`}
    </Button>
  );
}

/**
 * The OpenSSH aliases `ssh`, editors and terminals use to reach paired servers over the Mesh.
 * Noli adds its lines to `~/.ssh/config` only once the user agrees, here or on a first open.
 */
export function MeshSshAliases({
  servers,
  canManage,
}: {
  readonly servers: ReadonlyArray<MeshPairedServer>;
  readonly canManage: boolean;
}) {
  const gt = useGT();
  const atom = meshSshStatusAtom(servers.map((server) => server.instanceId).join(","));
  const status = AsyncResult.getOrElse(useAtomValue(atom), () => null);
  const refresh = useAtomRefresh(atom);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  if (status === null || !status.supported) return null;

  const write = async () => {
    setPending(true);
    setFailure(null);
    const exit = await Effect.runPromiseExit(MeshApi.refreshSsh);
    if (Exit.isFailure(exit)) {
      const error = Cause.squash(exit.cause);
      setFailure(error instanceof Error ? error.message : gt`Noli Mesh did not answer.`);
    }
    refresh();
    setPending(false);
  };
  const file = "~/.ssh/config";
  const refused = status.config === "moved" || status.config === "linked";
  return (
    <>
      <SettingsRow
        title={gt`SSH aliases`}
        description={
          status.config === "absent"
            ? gt`Editors and terminals here reach paired machines through SSH aliases. Noli adds a few lines for them at the top of ${{ file }} once you agree.`
            : status.config === "moved"
              ? gt`Noli's lines in ${{ file }} are no longer at its top, so Noli leaves the file alone. Move these lines to its top.`
              : status.config === "linked"
                ? gt`${{ file }} is a link, so Noli leaves it alone. Add these lines at its top.`
                : status.aliases.length === 0
                  ? gt`No paired machine serves SSH to this device yet.`
                  : gt`SSH, editors and terminals reach paired machines over Noli Mesh with these aliases.`
        }
        status={
          <>
            {failure ? (
              <span role="alert" className="block text-destructive">
                {failure}
              </span>
            ) : null}
            {refused ? (
              <pre className="mt-2 overflow-x-auto rounded-md bg-muted p-2 font-mono text-xs">
                {status.includeLines}
              </pre>
            ) : null}
          </>
        }
        control={
          <div className="flex flex-wrap justify-end gap-2">
            {refused ? <CopyButton text={status.includeLines} label={gt`Copy the lines`} /> : null}
            {refused ? (
              <Button size="sm" variant="outline" onClick={refresh}>
                {gt`Check again`}
              </Button>
            ) : (
              <Button
                size="sm"
                variant="outline"
                disabled={pending || !canManage}
                onClick={() => void write()}
              >
                {status.config === "absent" ? gt`Add to ${{ file }}` : gt`Refresh aliases`}
              </Button>
            )}
          </div>
        }
      />
      {status.config === "included"
        ? status.aliases.map((alias) => {
            const command = `ssh ${alias.host}`;
            return (
              <SettingsRow
                key={alias.instanceId}
                title={alias.host}
                description={<code className="font-mono text-xs">{command}</code>}
                control={<CopyButton text={command} label={gt`Copy ${{ command }}`} />}
              />
            );
          })
        : null}
    </>
  );
}
