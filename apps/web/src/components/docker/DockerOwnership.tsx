import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@noli/client-runtime/state/runtime";
import {
  type DockerAdoptInput,
  type DockerPolicyBreaks,
  type DockerResourceKey,
  type EnvironmentId,
  type ThreadId,
} from "@noli/contracts";
import { T, useGT, Var } from "gt-react";
import { useRef, useState } from "react";

import { dockerEnvironment } from "../../state/docker";
import { useQuietThreadShell } from "../../state/entities";
import { useAtomCommand } from "../../state/use-atom-command";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Button } from "../ui/button";

type CommandResult = AtomCommandResult<unknown, unknown>;

export function failureText(result: CommandResult, fallback: string | null): string | null {
  if (result._tag !== "Failure" || isAtomCommandInterrupted(result)) return null;
  const failure = squashAtomCommandFailure(result);
  return failure instanceof Error ? failure.message : fallback;
}

export function ThreadTitle({
  environmentId,
  threadId,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
}) {
  const shell = useQuietThreadShell({ environmentId, threadId });
  return <>{shell?.title ?? threadId}</>;
}

const itemKeys = (items: ReadonlyArray<DockerPolicyBreaks>) =>
  items
    .map((item) => `${item.kind}:${item.id}`)
    .toSorted()
    .join(" ");

/**
 * Adopt confirms what moves and what each item's config breaks: it never passed the proxy. The
 * preview loads from the button's click: Base UI calls `onOpenChange` only for its own triggers.
 * The target is fixed at that click, as live lanes reorder; Adopt reads the preview again first,
 * and a changed answer is shown to confirm rather than moved.
 */
export function AdoptButton({
  environmentId,
  input,
  label,
}: {
  readonly environmentId: EnvironmentId;
  readonly input: DockerAdoptInput;
  readonly label: string;
}) {
  const gt = useGT();
  const preview = useAtomCommand(dockerEnvironment.previewAdopt, { reportFailure: false });
  const adopt = useAtomCommand(dockerEnvironment.adopt, { reportFailure: false });
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<ReadonlyArray<DockerPolicyBreaks> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [target, setTarget] = useState(input);
  // Each close starts a new session, so a confirm still awaiting after Cancel does nothing.
  const session = useRef(0);
  const openChange = (next: boolean) => {
    if (!next) session.current += 1;
    setOpen(next);
  };

  const load = async (shown: DockerAdoptInput) => {
    const opened = session.current;
    setItems(null);
    setError(null);
    const result = await preview({ environmentId, input: shown });
    // A preview from a dialog closed since would overwrite the newer one.
    if (session.current !== opened) return;
    if (result._tag === "Success") setItems(result.value.items);
    else setError(failureText(result, gt`Could not read what Adopt would move.`));
  };
  const confirm = async () => {
    if (items === null) return;
    // A confirm starts a new session: a preview still loading must not overwrite its outcome.
    const shown = ++session.current;
    setBusy(true);
    setError(null);
    const check = await preview({ environmentId, input: target });
    if (session.current !== shown) return;
    if (check._tag !== "Success" || itemKeys(check.value.items) !== itemKeys(items)) {
      setBusy(false);
      if (check._tag === "Success") {
        setItems(check.value.items);
        setError(gt`What Adopt would move changed. Check it again.`);
      } else setError(failureText(check, gt`Could not read what Adopt would move.`));
      return;
    }
    const result = await adopt({ environmentId, input: target });
    if (session.current !== shown) return;
    setBusy(false);
    const failure = failureText(result, gt`Adopt failed.`);
    if (failure !== null) setError(failure);
    else if (result._tag === "Success") openChange(false);
  };

  return (
    <AlertDialog open={open} onOpenChange={openChange}>
      <Button
        size="xs"
        variant="outline"
        onClick={() => {
          setTarget(input);
          setBusy(false);
          setOpen(true);
          void load(input);
        }}
      >
        {label}
      </Button>
      <AlertDialogPopup>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {target.to.kind === "thread" ? (
              <T>
                Adopt into{" "}
                <Var>
                  <ThreadTitle environmentId={environmentId} threadId={target.to.threadId} />
                </Var>
                ?
              </T>
            ) : (
              <T>Adopt into this project?</T>
            )}
          </AlertDialogTitle>
          <AlertDialogDescription>
            <T>
              Its agents can then manage these like their own, and the deletion rules apply to them.
              They were made outside Noli, so nothing checked them against the Docker rules.
            </T>
          </AlertDialogDescription>
        </AlertDialogHeader>
        <div className="px-6 text-sm">
          {items === null ? (
            error === null ? (
              <p className="text-muted-foreground">
                <T>Reading…</T>
              </p>
            ) : null
          ) : (
            <ul className="flex flex-col gap-1.5">
              {items.map((item) => (
                <li key={`${item.kind}:${item.id}`} className="flex flex-col">
                  <span className="font-chrome text-xs text-foreground">
                    {item.kind} {item.name || item.id.slice(0, 12)}
                  </span>
                  {item.breaks.length > 0 ? (
                    <span className="text-xs text-warning-foreground">
                      <T>
                        Under the Docker rules it would <Var>{item.breaks.join("; ")}</Var>.
                      </T>
                    </span>
                  ) : null}
                </li>
              ))}
            </ul>
          )}
          {error !== null ? (
            <p role="alert" className="mt-2 text-destructive-foreground">
              {error}
            </p>
          ) : null}
        </div>
        <AlertDialogFooter>
          <AlertDialogClose render={<Button variant="outline" />}>
            <T>Cancel</T>
          </AlertDialogClose>
          <Button disabled={items === null || busy} onClick={() => void confirm()}>
            <T>Adopt</T>
          </Button>
        </AlertDialogFooter>
      </AlertDialogPopup>
    </AlertDialog>
  );
}

const stopKeys = (stops: ReadonlyArray<{ readonly id: string }>) =>
  stops
    .map((stop) => stop.id)
    .toSorted()
    .join(" ");

/** Revoke confirms which of the thread's own containers stop with it; loaded as Adopt's is. */
export function RevokeButton({
  environmentId,
  threadId,
  resources,
  label,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly resources: ReadonlyArray<DockerResourceKey> | null;
  /** Names the resource on the button, for a list of several. */
  readonly label?: string;
}) {
  const gt = useGT();
  const preview = useAtomCommand(dockerEnvironment.previewRevoke, { reportFailure: false });
  const revoke = useAtomCommand(dockerEnvironment.revokeAccess, { reportFailure: false });
  const [open, setOpen] = useState(false);
  const [stops, setStops] = useState<ReadonlyArray<{ id: string; name: string }> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The preview failed: Revoke still ends access, and the thread is told what it couldn't stop.
  const [unread, setUnread] = useState(false);
  const session = useRef(0);
  const openChange = (next: boolean) => {
    if (!next) session.current += 1;
    setOpen(next);
  };
  const input = {
    threadId,
    ...(resources === null ? {} : { resources: resources.map(({ kind, id }) => ({ kind, id })) }),
  };

  const load = async () => {
    const opened = session.current;
    setStops(null);
    setError(null);
    setUnread(false);
    const result = await preview({ environmentId, input });
    if (session.current !== opened) return;
    setUnread(result._tag !== "Success");
    setStops(result._tag === "Success" ? result.value.stops : []);
    // Why it couldn't be read: an engine that isn't answering fails the revoke too.
    if (result._tag !== "Success") setError(failureText(result, null));
  };
  // A list the dialog showed is checked again so a changed one can be confirmed again, as Adopt's
  // is. A revoke always takes effect: with no list yet, or none readable, it goes straight on,
  // and the server says in the thread what it couldn't check or stop.
  const confirm = async () => {
    // A confirm starts a new session: a preview still loading must not overwrite its outcome.
    const shown = ++session.current;
    setBusy(true);
    setError(null);
    const check = stops === null || unread ? null : await preview({ environmentId, input });
    if (session.current !== shown) return;
    if (
      check !== null &&
      stops !== null &&
      check._tag === "Success" &&
      stopKeys(check.value.stops) !== stopKeys(stops)
    ) {
      setBusy(false);
      setUnread(false);
      setStops(check.value.stops);
      setError(gt`What Revoke would stop changed. Check it again.`);
      return;
    }
    const result = await revoke({ environmentId, input });
    if (session.current !== shown) return;
    setBusy(false);
    const failure = failureText(result, gt`Revoke failed.`);
    if (failure !== null) {
      setError(failure);
      return;
    }
    openChange(false);
  };

  return (
    <AlertDialog open={open} onOpenChange={openChange}>
      <Button
        size="xs"
        variant="ghost"
        aria-label={label === undefined ? undefined : gt`Revoke access to ${{ name: label }}`}
        onClick={() => {
          setBusy(false);
          setOpen(true);
          void load();
        }}
      >
        {resources === null ? gt`Revoke all` : gt`Revoke`}
      </Button>
      <AlertDialogPopup>
        <AlertDialogHeader>
          <AlertDialogTitle>
            <T>
              Revoke{" "}
              <Var>
                <ThreadTitle environmentId={environmentId} threadId={threadId} />
              </Var>
              ’s access?
            </T>
          </AlertDialogTitle>
          <AlertDialogDescription>
            {stops === null ? (
              error === null ? (
                <T>Reading…</T>
              ) : null
            ) : unread ? (
              <T>
                The thread loses access at once and its open logs and shells on them close. Noli
                couldn't read which of its own containers use them; any it can't stop, the thread is
                told about.
              </T>
            ) : stops.length === 0 ? (
              <T>
                The thread loses access at once and its open logs and shells on them close. Noli
                found none of its own containers using them; any it couldn't check, the thread is
                told about.
              </T>
            ) : (
              <T>
                The thread loses access at once and its open logs and shells on them close. These
                containers of its own use them and are stopped:{" "}
                <Var>{stops.map((stop) => stop.name).join(", ")}</Var>.
              </T>
            )}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {error !== null ? (
          <p role="alert" className="px-6 text-sm text-destructive-foreground">
            {error}
          </p>
        ) : null}
        <AlertDialogFooter>
          <AlertDialogClose render={<Button variant="outline" />}>
            <T>Cancel</T>
          </AlertDialogClose>
          <Button variant="destructive" disabled={busy} onClick={() => void confirm()}>
            <T>Revoke</T>
          </Button>
        </AlertDialogFooter>
      </AlertDialogPopup>
    </AlertDialog>
  );
}
