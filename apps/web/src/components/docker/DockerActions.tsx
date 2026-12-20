import { dockerResourceName } from "@noli/client-runtime/docker/stack-map";
import type { AtomCommandResult } from "@noli/client-runtime/state/runtime";
import {
  DOCKER_LOG_TAIL_MAX,
  type DockerAdoptOwner,
  type DockerResource,
  type DockerResourceScope,
} from "@noli/contracts";
import { T, useGT, useMessages, Var } from "gt-react";
import {
  EllipsisIcon,
  PinIcon,
  PinOffIcon,
  PlayIcon,
  RotateCwIcon,
  ScrollTextIcon,
  SquareIcon,
  Trash2Icon,
  UndoIcon,
} from "lucide-react";
import { useState, type ReactNode } from "react";

import { readLocalApi } from "../../localApi";
import { dockerEnvironment } from "../../state/docker";
import { useEnvironmentQuery } from "../../state/query";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { toastManager } from "../ui/toast";
import { openDockerCleanup } from "./dockerCleanupDialogStore";
import { failureText } from "./DockerOwnership";
import { useDocumentVisible, useDockerSurface } from "./dockerSurfaceContext";

type CommandResult = AtomCommandResult<unknown, unknown>;

/** Docker refusals arrive as sentences; they go to a toast, since the map has no row to hold them. */
function reportFailure(result: CommandResult, title: string) {
  const description = failureText(result, title);
  if (description !== null) toastManager.add({ type: "error", title, description });
}

/** A container's log: its last lines, then new ones, only while this is open. */
export function DockerLogsDialog({
  container,
  onOpenChange,
}: {
  readonly container: DockerResource;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const m = useMessages();
  const { environmentId } = useDockerSurface();
  const name = dockerResourceName(container);
  // Followed only while its window shows; shown again, it reads the last lines anew.
  const visible = useDocumentVisible();
  const logs = useEnvironmentQuery(
    visible
      ? dockerEnvironment.logs({
          environmentId,
          input: { container: container.id, tail: DOCKER_LOG_TAIL_MAX, follow: true },
        })
      : null,
    m,
  );
  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-4xl">
        <DialogHeader>
          <DialogTitle>
            <T>
              Logs of{" "}
              <span className="font-chrome">
                <Var>{name}</Var>
              </span>
            </T>
          </DialogTitle>
          <DialogDescription>
            {logs.data?.truncated ? (
              <T>
                The newest lines; earlier output is left out. New lines appear while this is open.
              </T>
            ) : (
              <T>New lines appear while this is open.</T>
            )}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {logs.error !== null ? (
            <p role="alert" className="text-sm text-destructive-foreground">
              {logs.error}
            </p>
          ) : (
            // Reversed, so the view stays on the newest line as lines arrive.
            <div className="flex max-h-[60vh] flex-col-reverse overflow-auto rounded-sm border border-border bg-background">
              <pre className="px-3 py-2 font-mono text-xs break-all whitespace-pre-wrap text-foreground/90">
                {logs.data === null || logs.data.text === "" ? (
                  <span className="text-muted-foreground">
                    <T>Waiting for output…</T>
                  </span>
                ) : (
                  logs.data.text
                )}
              </pre>
            </div>
          )}
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}

/**
 * A container's or volume's actions: logs, stop, start, restart, Keep and remove for a container;
 * Keep and remove for a volume. Yours only shows its logs.
 */
export function DockerResourceMenu({
  resource,
  trigger,
}: {
  readonly resource: DockerResource;
  /** A bead's face; without it the menu opens from an ellipsis button. */
  readonly trigger?: ReactNode;
}) {
  const gt = useGT();
  const { environmentId, operate } = useDockerSurface();
  const stop = useAtomCommand(dockerEnvironment.stop, { reportFailure: false });
  const start = useAtomCommand(dockerEnvironment.start, { reportFailure: false });
  const restart = useAtomCommand(dockerEnvironment.restart, { reportFailure: false });
  const remove = useAtomCommand(dockerEnvironment.remove, { reportFailure: false });
  const setKeep = useAtomCommand(dockerEnvironment.setKeep, { reportFailure: false });
  const release = useAtomCommand(dockerEnvironment.release, { reportFailure: false });
  const [busy, setBusy] = useState(false);
  const [logsOpen, setLogsOpen] = useState(false);
  const name = dockerResourceName(resource);
  const container = resource.kind === "container";
  const yours = resource.owner.kind === "user";
  const running = resource.state === "running" || resource.state === "paused";

  const run = async (action: () => Promise<CommandResult>, title: string) => {
    setBusy(true);
    const result = await action();
    setBusy(false);
    reportFailure(result, title);
  };
  const confirmRemove = async () => {
    const confirmed =
      (await readLocalApi()?.dialogs.confirm(
        container
          ? gt`Remove the container ${{ name }}? Its anonymous volumes stay.`
          : gt`Remove the volume ${{ name }}? Its data goes with it.`,
        { variant: "destructive", confirmLabel: gt`Remove` },
      )) ?? false;
    if (!confirmed) return;
    await run(
      () => remove({ environmentId, input: { kind: resource.kind, id: resource.id } }),
      gt`Could not remove ${{ name }}`,
    );
  };

  const items = [
    container && operate ? (
      <MenuItem key="logs" onClick={() => setLogsOpen(true)}>
        <ScrollTextIcon />
        <T>Logs</T>
      </MenuItem>
    ) : null,
    container && operate && !yours ? (
      running ? (
        <MenuItem
          key="stop"
          disabled={busy}
          onClick={() =>
            void run(
              () => stop({ environmentId, input: { container: resource.id } }),
              gt`Could not stop ${{ name }}`,
            )
          }
        >
          <SquareIcon />
          <T>Stop</T>
        </MenuItem>
      ) : (
        <MenuItem
          key="start"
          disabled={busy}
          onClick={() =>
            void run(
              () => start({ environmentId, input: { container: resource.id } }),
              gt`Could not start ${{ name }}`,
            )
          }
        >
          <PlayIcon />
          <T>Start</T>
        </MenuItem>
      )
    ) : null,
    container && operate && !yours && running ? (
      <MenuItem
        key="restart"
        disabled={busy}
        onClick={() =>
          void run(
            () => restart({ environmentId, input: { container: resource.id } }),
            gt`Could not restart ${{ name }}`,
          )
        }
      >
        <RotateCwIcon />
        <T>Restart</T>
      </MenuItem>
    ) : null,
    operate && !yours ? (
      <MenuItem
        key="keep"
        disabled={busy}
        onClick={() =>
          void run(
            () =>
              setKeep({
                environmentId,
                input: { kind: resource.kind, id: resource.id, keep: !resource.keep },
              }),
            gt`Keep could not be changed`,
          )
        }
      >
        {resource.keep ? <PinOffIcon /> : <PinIcon />}
        {resource.keep ? <T>Unkeep</T> : <T>Keep</T>}
      </MenuItem>
    ) : null,
    // Adopt's way back: what you adopted returns to yours (a compose container with its stack).
    operate && resource.attribution === "adopted" ? (
      <MenuItem
        key="release"
        disabled={busy}
        onClick={() =>
          void run(
            () =>
              release({
                environmentId,
                input: {
                  target:
                    resource.kind === "container" && resource.compose !== undefined
                      ? { type: "compose", project: resource.compose.project }
                      : { type: "resource", kind: resource.kind, id: resource.id },
                },
              }),
            gt`Could not release ${{ name }}`,
          )
        }
      >
        <UndoIcon />
        <T>Release to yours</T>
      </MenuItem>
    ) : null,
    operate && !yours ? (
      <MenuItem
        key="remove"
        variant="destructive"
        disabled={busy}
        onClick={() => void confirmRemove()}
      >
        <Trash2Icon />
        <T>Remove…</T>
      </MenuItem>
    ) : null,
  ].filter((item) => item !== null);
  if (items.length === 0) return null;

  return (
    <>
      <Menu>
        <MenuTrigger
          className={trigger === undefined ? "-my-1 -me-1" : "group/bead"}
          aria-label={gt`Actions for ${{ name }}`}
          render={
            trigger === undefined ? (
              <Button size="icon-xs" variant="ghost" />
            ) : (
              <Button size="xs" variant="outline" />
            )
          }
        >
          {trigger ?? <EllipsisIcon className="size-3.5" />}
        </MenuTrigger>
        <MenuPopup align="end">{items}</MenuPopup>
      </Menu>
      {logsOpen ? <DockerLogsDialog container={resource} onOpenChange={setLogsOpen} /> : null}
    </>
  );
}

/** A lane's Stop, Start and Clean up…, each named for the lane it acts on. */
export function DockerLaneActions({
  owner,
  name,
  running,
  stopped,
  cleanupScope,
}: {
  readonly owner: DockerAdoptOwner;
  readonly name: string;
  readonly running: number;
  readonly stopped: number;
  readonly cleanupScope: DockerResourceScope;
}) {
  const gt = useGT();
  const { environmentId, operate } = useDockerSurface();
  const stopLane = useAtomCommand(dockerEnvironment.stopLane, { reportFailure: false });
  const startLane = useAtomCommand(dockerEnvironment.startLane, { reportFailure: false });
  const [busy, setBusy] = useState(false);
  const act = async (action: "stop" | "start") => {
    setBusy(true);
    const result = await (action === "stop" ? stopLane : startLane)({
      environmentId,
      input: { owner },
    });
    setBusy(false);
    reportFailure(
      result,
      action === "stop" ? gt`Could not stop ${{ name }}` : gt`Could not start ${{ name }}`,
    );
  };
  return (
    <span className="flex shrink-0 items-center gap-1">
      {operate && running > 0 ? (
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          aria-label={gt`Stop ${{ name }}`}
          onClick={() => void act("stop")}
        >
          <T>Stop</T>
        </Button>
      ) : null}
      {operate && running === 0 && stopped > 0 ? (
        <Button
          size="xs"
          variant="ghost"
          disabled={busy}
          aria-label={gt`Start ${{ name }}`}
          onClick={() => void act("start")}
        >
          <T>Start</T>
        </Button>
      ) : null}
      <DockerLaneCleanup scope={cleanupScope} name={name} />
    </span>
  );
}

function DockerLaneCleanup({
  scope,
  name,
}: {
  readonly scope: DockerResourceScope;
  readonly name: string;
}) {
  const gt = useGT();
  const { environmentId, clean } = useDockerSurface();
  if (!clean) return null;
  return (
    <Button
      size="xs"
      variant="ghost"
      aria-label={gt`Clean up ${{ name }}…`}
      onClick={() => openDockerCleanup({ environmentId, scope, preset: "cleanup" })}
    >
      <T>Clean up…</T>
    </Button>
  );
}
