import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@noli/client-runtime/state/runtime";
import {
  AuthTerminalOperateScope,
  type DockerAccessEntry,
  type DockerAdoptInput,
  type DockerPolicyBreaks,
  type DockerResource,
  type EnvironmentId,
  type ProjectId,
  type ThreadId,
} from "@noli/contracts";
import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { dockerEnvironment } from "../../state/docker";
import { useThreadShell } from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { useEnvironmentScope } from "../../state/session";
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
import { SettingsSection } from "./settingsLayout";

type CommandResult = AtomCommandResult<unknown, unknown>;

function failureText(result: CommandResult, fallback: string): string | null {
  if (result._tag !== "Failure" || isAtomCommandInterrupted(result)) return null;
  const failure = squashAtomCommandFailure(result);
  return failure instanceof Error ? failure.message : fallback;
}

function ThreadTitle({
  environmentId,
  threadId,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
}) {
  const shell = useThreadShell({ environmentId, threadId });
  return <>{shell?.title ?? threadId}</>;
}

/** Adopt confirms what moves and what each item's config breaks: it never passed the proxy. */
function AdoptDialog({
  environmentId,
  input,
  open,
  onOpenChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly input: DockerAdoptInput;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const gt = useGT();
  const preview = useAtomCommand(dockerEnvironment.previewAdopt, { reportFailure: false });
  const adopt = useAtomCommand(dockerEnvironment.adopt, { reportFailure: false });
  const [items, setItems] = useState<ReadonlyArray<DockerPolicyBreaks> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = async () => {
    setItems(null);
    setError(null);
    const result = await preview({ environmentId, input });
    if (result._tag === "Success") setItems(result.value.items);
    else setError(failureText(result, gt`Could not read what Adopt would move.`));
  };
  const confirm = async () => {
    setBusy(true);
    const result = await adopt({ environmentId, input });
    setBusy(false);
    const failure = failureText(result, gt`Adopt failed.`);
    if (failure !== null) setError(failure);
    else if (result._tag === "Success") onOpenChange(false);
  };

  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (next) void load();
        onOpenChange(next);
      }}
    >
      <AlertDialogPopup>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {input.to.kind === "thread" ? (
              <T>
                Adopt into{" "}
                <Var>
                  <ThreadTitle environmentId={environmentId} threadId={input.to.threadId} />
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

/**
 * A resource's ownership actions: Adopt for yours (into the thread it points at, or the project
 * the page shows), Keep / unkeep and Release for what threads and projects own.
 */
export function DockerResourceActions({
  environmentId,
  resource,
  projectId,
}: {
  readonly environmentId: EnvironmentId;
  readonly resource: DockerResource;
  readonly projectId: ProjectId | null;
}) {
  const gt = useGT();
  const canOperate = useEnvironmentScope(environmentId, AuthTerminalOperateScope);
  const setKeep = useAtomCommand(dockerEnvironment.setKeep, { reportFailure: false });
  const release = useAtomCommand(dockerEnvironment.release, { reportFailure: false });
  const [adopting, setAdopting] = useState<DockerAdoptInput | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!canOperate) return null;

  // A compose container moves with its stack; anything else alone.
  const target: DockerAdoptInput["target"] =
    resource.kind === "container" && resource.compose !== undefined
      ? { type: "compose", project: resource.compose.project }
      : { type: "resource", kind: resource.kind, id: resource.id };
  const run = async (action: () => Promise<CommandResult>, fallback: string) => {
    setBusy(true);
    setError(null);
    const failure = failureText(await action(), fallback);
    setBusy(false);
    if (failure !== null) setError(failure);
  };

  const buttons =
    resource.owner.kind === "user" ? (
      <>
        {resource.inferredThreadId !== undefined ? (
          <Button
            size="xs"
            variant="ghost"
            onClick={() =>
              setAdopting({
                target,
                to: { kind: "thread", threadId: resource.inferredThreadId! },
              })
            }
          >
            {target.type === "compose" ? gt`Adopt stack into thread` : gt`Adopt into thread`}
          </Button>
        ) : null}
        {projectId !== null ? (
          <Button
            size="xs"
            variant="ghost"
            onClick={() => setAdopting({ target, to: { kind: "project", projectId } })}
          >
            {target.type === "compose" ? gt`Adopt stack into project` : gt`Adopt into project`}
          </Button>
        ) : null}
      </>
    ) : (
      <>
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          onClick={() =>
            void run(
              () =>
                setKeep({
                  environmentId,
                  input: { kind: resource.kind, id: resource.id, keep: !resource.keep },
                }),
              gt`Keep could not be changed.`,
            )
          }
        >
          {resource.keep ? gt`Unkeep` : gt`Keep`}
        </Button>
        {resource.attribution === "adopted" ? (
          <Button
            size="xs"
            variant="ghost"
            disabled={busy}
            onClick={() =>
              void run(
                () => release({ environmentId, input: { target } }),
                gt`It could not be released.`,
              )
            }
          >
            {gt`Release`}
          </Button>
        ) : null}
      </>
    );

  return (
    <span className="flex shrink-0 items-center gap-1">
      {buttons}
      {error !== null ? (
        <span role="alert" className="max-w-48 truncate text-2xs text-destructive-foreground">
          {error}
        </span>
      ) : null}
      {adopting !== null ? (
        <AdoptDialog
          environmentId={environmentId}
          input={adopting}
          open
          onOpenChange={(open) => {
            if (!open) setAdopting(null);
          }}
        />
      ) : null}
    </span>
  );
}

/** Revoke confirms which of the thread's own containers stop with it. */
function RevokeButton({
  environmentId,
  threadId,
  resources,
  onRevoked,
}: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly resources: ReadonlyArray<DockerAccessEntry> | null;
  readonly onRevoked: () => void;
}) {
  const gt = useGT();
  const preview = useAtomCommand(dockerEnvironment.previewRevoke, { reportFailure: false });
  const revoke = useAtomCommand(dockerEnvironment.revokeAccess, { reportFailure: false });
  const [open, setOpen] = useState(false);
  const [stops, setStops] = useState<ReadonlyArray<{ id: string; name: string }> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = {
    threadId,
    ...(resources === null
      ? {}
      : { resources: resources.map((entry) => ({ kind: entry.kind, id: entry.id })) }),
  };

  const load = async () => {
    setStops(null);
    setError(null);
    const result = await preview({ environmentId, input });
    if (result._tag === "Success") setStops(result.value.stops);
    else setError(failureText(result, gt`Could not read what Revoke would stop.`));
  };
  const confirm = async () => {
    setBusy(true);
    const result = await revoke({ environmentId, input });
    setBusy(false);
    const failure = failureText(result, gt`Revoke failed.`);
    if (failure !== null) {
      setError(failure);
      return;
    }
    setOpen(false);
    onRevoked();
  };

  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (next) void load();
        setOpen(next);
      }}
    >
      <Button size="xs" variant="ghost" onClick={() => setOpen(true)}>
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
            ) : stops.length === 0 ? (
              <T>
                The thread loses access at once and its open logs and shells on them close. None of
                its own containers use them.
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
          <Button
            variant="destructive"
            disabled={stops === null || busy}
            onClick={() => void confirm()}
          >
            <T>Revoke</T>
          </Button>
        </AlertDialogFooter>
      </AlertDialogPopup>
    </AlertDialog>
  );
}

/** The resources of yours threads have access to, by thread, each with Revoke. */
export function DockerAccessHeld({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const m = useMessages();
  const canOperate = useEnvironmentScope(environmentId, AuthTerminalOperateScope);
  const query = useEnvironmentQuery(dockerEnvironment.access({ environmentId, input: {} }), m);
  const entries = query.data?.entries ?? [];
  if (query.error === null && entries.length === 0) return null;
  const byThread = new Map<ThreadId, Array<DockerAccessEntry>>();
  for (const entry of entries) {
    byThread.set(entry.threadId, [...(byThread.get(entry.threadId) ?? []), entry]);
  }
  return (
    <SettingsSection
      id="docker-access-held"
      title={gt`Access to yours`}
      description={gt`Resources of yours that threads may use because you allowed it. They stay yours: no rule or cleanup touches them.`}
    >
      {query.error !== null ? (
        <p className="px-3 text-sm text-destructive-foreground sm:px-4">{query.error}</p>
      ) : (
        <div className="flex flex-col gap-3">
          {[...byThread].map(([threadId, held]) => (
            <section
              key={threadId}
              className="rounded-sm border border-border bg-card"
              aria-label={threadId}
            >
              <div className="flex items-center gap-2 border-b border-border px-3 py-2 sm:px-4">
                <h3 className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">
                  <ThreadTitle environmentId={environmentId} threadId={threadId} />
                </h3>
                {canOperate ? (
                  <RevokeButton
                    environmentId={environmentId}
                    threadId={threadId}
                    resources={null}
                    onRevoked={query.refresh}
                  />
                ) : null}
              </div>
              <ul className="py-1">
                {held.map((entry) => (
                  <li
                    key={`${entry.kind}:${entry.id}`}
                    className="flex min-w-0 items-center gap-2.5 px-3 py-1.5 sm:px-4"
                  >
                    <span className="min-w-0 flex-1 truncate font-chrome text-xs text-foreground">
                      {entry.kind} {entry.name}
                      {entry.replacement ? (
                        <span className="ms-2 text-muted-foreground">
                          <T>rebuilt by the thread</T>
                        </span>
                      ) : null}
                    </span>
                    {entry.state !== undefined ? (
                      <span className="shrink-0 font-chrome text-xs text-muted-foreground">
                        {entry.state}
                      </span>
                    ) : null}
                    {canOperate ? (
                      <RevokeButton
                        environmentId={environmentId}
                        threadId={threadId}
                        resources={[entry]}
                        onRevoked={query.refresh}
                      />
                    ) : null}
                  </li>
                ))}
              </ul>
            </section>
          ))}
          {query.data !== null && query.data.more > 0 ? (
            <p className="px-3 font-chrome text-xs text-muted-foreground sm:px-4">
              <T>
                <Var>{query.data.more}</Var> more
              </T>
            </p>
          ) : null}
        </div>
      )}
    </SettingsSection>
  );
}
