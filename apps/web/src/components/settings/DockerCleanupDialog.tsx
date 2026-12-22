import { dockerResourcesInput } from "@noli/client-runtime/state/docker";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@noli/client-runtime/state/runtime";
import {
  DOCKER_CLEANUP_DEFAULT_KINDS,
  DOCKER_CLEANUP_PLAN_TTL_MS,
  type DockerCleanupItem,
  type DockerCleanupKind,
  type DockerCleanupPlan,
  type DockerCleanupPreset,
  type DockerCleanupResult,
  type DockerCleanupSkipped,
  type DockerOwner,
  type DockerResourceKey,
  type DockerResourceScope,
  type EnvironmentId,
  type ExecutionEnvironmentCapabilities,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { AsyncResult } from "effect/reactivity";
import { getMessages, msg, part, plural, T, useGT, useMessages, Var } from "gt-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { formatBytes } from "../../lib/formatBytes";
import { cn } from "../../lib/utils";
import { formatRelativeTimeLabel } from "../../timestampFormat";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { dockerEnvironment } from "../../state/docker";
import { closeDockerCleanup, type DockerCleanupRequest } from "../docker/dockerCleanupDialogStore";
import { useProject, useServerConfigs, useThreadShell } from "../../state/entities";
import { useEnvironments } from "../../state/environments";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import {
  Dialog,
  DialogClose,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { toastManager } from "../ui/toast";
import { Toggle, ToggleGroup } from "../ui/toggle-group";

type Gt = ReturnType<typeof useGT>;

const PRUNE_ORDER: ReadonlyArray<DockerCleanupKind> = [
  "stoppedContainers",
  "unusedNetworks",
  "danglingImages",
  "unusedImages",
  "unusedVolumes",
];

const keyOf = (item: DockerResourceKey) => `${item.kind}:${item.id}`;
const DAY_MS = 24 * 60 * 60 * 1000;

function categoryTitle(kind: DockerCleanupKind, gt: Gt): string {
  switch (kind) {
    case "stoppedContainers":
      return gt`Stopped containers`;
    case "unusedNetworks":
      return gt`Unused networks`;
    case "danglingImages":
      return gt`Dangling images`;
    case "unusedImages":
      return gt`Unused images`;
    case "unusedVolumes":
      return gt`Unused volumes`;
  }
}

function categoryHint(kind: DockerCleanupKind, gt: Gt): string {
  switch (kind) {
    case "stoppedContainers":
      return gt`Exited containers made by threads`;
    case "unusedNetworks":
      return gt`No container attached`;
    case "danglingImages":
      return gt`Untagged build layers a thread created`;
    case "unusedImages":
      return gt`Tagged images from one thread; nothing uses them`;
    case "unusedVolumes":
      return gt`Can hold data you want, so never ticked for you`;
  }
}

function skippedText(skipped: DockerCleanupSkipped, gt: Gt): string {
  const { count } = skipped;
  const what = {
    container: gt`${plural({ count }, { one: part`${{ count }} container`, other: part`${{ count }} containers` })}`,
    network: gt`${plural({ count }, { one: part`${{ count }} network`, other: part`${{ count }} networks` })}`,
    volume: gt`${plural({ count }, { one: part`${{ count }} volume`, other: part`${{ count }} volumes` })}`,
    image: gt`${plural({ count }, { one: part`${{ count }} image`, other: part`${{ count }} images` })}`,
  }[skipped.kind];
  switch (skipped.reason) {
    case "kept":
      return gt`${{ what }} marked Keep`;
    case "waiting":
      return gt`${{ what }} already waiting to be removed`;
    case "shared":
      return gt`${{ what }} another thread also uses`;
    case "otherTags":
      return gt`${{ what }} with tags no thread made`;
    case "inUse":
      return gt`${{ what }} still in use`;
  }
}

/** Everything in scope the plan leaves alone, as one list: in use, kept, yours, shared cache. */
function notIncludedParts(plan: DockerCleanupPlan, gt: Gt): ReadonlyArray<string> {
  const yours = plan.yours?.kinds.reduce((sum, kind) => sum + kind.count, 0) ?? 0;
  const yoursBytes = plan.yours?.kinds.reduce((sum, kind) => sum + kind.bytes, 0) ?? 0;
  return [
    ...plan.skipped.map((entry) => skippedText(entry, gt)),
    ...(plan.preset === "prune" && plan.project !== null && plan.project.count > 0
      ? [
          gt`${plural({ count: plan.project.count }, { one: part`${{ count: plan.project.count }} project resource, which By owner lists`, other: part`${{ count: plan.project.count }} project resources, which By owner lists` })}`,
        ]
      : []),
    ...(yours > 0
      ? [
          gt`${plural({ count: yours }, { one: part`${{ count: yours }} of yours (${{ size: formatBytes(yoursBytes) }})`, other: part`${{ count: yours }} of yours (${{ size: formatBytes(yoursBytes) }})` })}`,
        ]
      : []),
    ...(plan.buildCacheBytes !== null && plan.buildCacheBytes > 0
      ? [gt`${{ size: formatBytes(plan.buildCacheBytes) }} of shared build cache`]
      : []),
  ];
}

function NotIncluded({ plan }: { readonly plan: DockerCleanupPlan }) {
  const gt = useGT();
  const parts = notIncludedParts(plan, gt);
  if (parts.length === 0) return null;
  return (
    <p className="rounded-sm border border-border/70 bg-background px-2.5 py-2 text-xs leading-5 text-muted-foreground">
      <T>
        <strong className="font-semibold text-foreground">Not included:</strong>{" "}
        <Var>{parts.join(", ")}</Var>.
      </T>
    </p>
  );
}

/** Nothing in the plan can go: the plan is empty for this tab and scope. */
function isEmptyPlan(plan: DockerCleanupPlan): boolean {
  return plan.preset === "prune"
    ? plan.kinds.every((kind) => kind.count === 0)
    : plan.items.length === 0 && plan.moreItems === 0;
}

function EmptyPlan({
  plan,
  machine,
}: {
  readonly plan: DockerCleanupPlan;
  readonly machine: string;
}) {
  const gt = useGT();
  const parts = notIncludedParts(plan, gt);
  return (
    <div className="flex flex-col items-center gap-1.5 rounded-sm border border-border/70 bg-background px-4 py-6 text-center">
      <p className="text-sm font-semibold text-foreground">
        <T>
          Nothing to clean up on <Var>{machine}</Var>
        </T>
      </p>
      <p className="max-w-md text-xs leading-5 text-muted-foreground">
        <T>
          What agents made here is running, in use or marked Keep. Your own resources and Docker's
          built-in networks are never touched.
        </T>
      </p>
      {parts.length > 0 ? (
        <p className="max-w-md font-chrome text-2xs leading-4 text-muted-foreground">
          {parts.join(", ")}
        </p>
      ) : null}
    </div>
  );
}

function itemName(item: DockerCleanupItem): string {
  if (item.name !== "") return item.name;
  return item.kind === "image" ? "<none>:<none>" : item.id.slice(0, 12);
}

function itemStatus(item: DockerCleanupItem, nowMs: number, gt: Gt): string {
  if (item.removeAfter !== undefined) {
    const days = Math.ceil((DateTime.toEpochMillis(item.removeAfter) - nowMs) / DAY_MS);
    return days <= 0
      ? gt`Removing now`
      : gt`Removes in ${plural({ count: days }, { one: part`${{ count: days }} day`, other: part`${{ count: days }} days` })}`;
  }
  switch (item.category) {
    case "stoppedContainers":
      return item.owner.kind === "user" ? gt`Stopped, yours` : gt`Stopped`;
    case "unusedNetworks":
      return gt`No container attached`;
    case "unusedVolumes":
      return gt`Unused`;
    case "danglingImages":
      return gt`Dangling`;
    case "unusedImages":
      return gt`Unused`;
  }
}

const SIZE_CLASS = "w-16 shrink-0 text-end font-chrome text-xs tabular-nums";

/** Quick prune: one row per kind, ticked as a whole, its items one press away. */
function PrunePlan({
  plan,
  kinds,
  disabled,
  onToggleKind,
}: {
  readonly plan: DockerCleanupPlan;
  readonly kinds: ReadonlyArray<DockerCleanupKind>;
  readonly disabled: boolean;
  readonly onToggleKind: (kind: DockerCleanupKind) => void;
}) {
  const gt = useGT();
  const [shown, setShown] = useState<DockerCleanupKind | null>(null);
  return (
    <ul className="divide-y divide-border/70 border-y border-border">
      {PRUNE_ORDER.map((kind) => {
        const total = plan.kinds.find((entry) => entry.kind === kind);
        const count = total?.count ?? 0;
        const items = plan.items.filter((item) => item.category === kind);
        const title = categoryTitle(kind, gt);
        return (
          <li key={kind} className={cn("flex flex-col py-2", count === 0 && "opacity-55")}>
            <div className="flex min-w-0 items-center gap-2.5 px-0.5">
              <Checkbox
                checked={count > 0 && kinds.includes(kind)}
                disabled={disabled || count === 0}
                aria-label={title}
                onCheckedChange={() => onToggleKind(kind)}
              />
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="text-sm font-medium text-foreground">{title}</span>
                <span className="text-xs text-muted-foreground">{categoryHint(kind, gt)}</span>
              </span>
              <span className="w-8 shrink-0 text-end font-chrome text-xs tabular-nums text-foreground">
                {count}
              </span>
              <span className={cn(SIZE_CLASS, "text-foreground")}>
                {kind === "unusedNetworks" || count === 0 ? "–" : formatBytes(total?.bytes ?? 0)}
              </span>
              <Button
                size="xs"
                variant="ghost"
                className={cn(count === 0 && "invisible")}
                disabled={count === 0}
                aria-expanded={shown === kind}
                aria-label={shown === kind ? gt`Hide ${{ title }}` : gt`Show ${{ title }}`}
                onClick={() => setShown(shown === kind ? null : kind)}
              >
                {shown === kind ? gt`Hide` : gt`Show`}
              </Button>
            </div>
            {shown === kind && count > 0 ? (
              <ul className="mt-1.5 ms-7 flex flex-col">
                {items.map((item) => (
                  <li key={keyOf(item)} className="flex min-w-0 items-center gap-2 py-0.5">
                    <span className="min-w-0 flex-1 truncate font-chrome text-xs text-foreground">
                      {itemName(item)}
                    </span>
                    <span className={cn(SIZE_CLASS, "text-muted-foreground")}>
                      {item.sizeBytes === undefined ? "–" : formatBytes(item.sizeBytes)}
                    </span>
                  </li>
                ))}
                {count > items.length ? (
                  <li className="py-0.5 font-chrome text-xs text-muted-foreground">
                    <T>
                      And <Var>{count - items.length}</Var> more
                    </T>
                  </li>
                ) : null}
              </ul>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}

function OwnerHead({
  environmentId,
  owner,
}: {
  readonly environmentId: EnvironmentId;
  readonly owner: DockerOwner;
}) {
  const gt = useGT();
  const thread = useThreadShell(
    owner.kind === "thread" ? { environmentId, threadId: owner.threadId } : null,
  );
  const project = useProject(
    owner.kind === "user" ? null : { environmentId, projectId: owner.projectId },
  );
  const name =
    owner.kind === "thread"
      ? (thread?.title ?? gt`A deleted thread`)
      : owner.kind === "project"
        ? (project?.title ?? owner.projectId)
        : gt`Yours`;
  const chip =
    owner.kind === "thread"
      ? (project?.title ?? null)
      : owner.kind === "project"
        ? gt({ context: "Docker cleanup: resources left to a project" })`project`
        : null;
  return (
    <h3 className="flex min-w-0 items-center gap-2 border-b border-border pb-1 text-xs font-semibold text-foreground">
      <span className="min-w-0 truncate">{name}</span>
      {chip !== null ? (
        <span className="shrink-0 rounded-xs bg-secondary px-1 font-chrome text-2xs font-normal text-muted-foreground">
          {chip}
        </span>
      ) : null}
    </h3>
  );
}

/** By owner: every resource the owners in scope have that nothing else uses, ticked one by one. */
function OwnerPlan({
  environmentId,
  plan,
  disabled,
  onToggleItem,
}: {
  readonly environmentId: EnvironmentId;
  readonly plan: DockerCleanupPlan;
  readonly disabled: boolean;
  readonly onToggleItem: (item: DockerCleanupItem) => void;
}) {
  const gt = useGT();
  const nowMs = DateTime.toEpochMillis(plan.expiresAt) - DOCKER_CLEANUP_PLAN_TTL_MS;
  const groups = new Map<string, { owner: DockerOwner; items: Array<DockerCleanupItem> }>();
  for (const item of plan.items) {
    const key =
      item.owner.kind === "thread"
        ? `thread:${item.owner.threadId}`
        : item.owner.kind === "project"
          ? `project:${item.owner.projectId}`
          : "user";
    const group = groups.get(key) ?? { owner: item.owner, items: [] };
    group.items.push(item);
    groups.set(key, group);
  }
  return (
    <div className="flex flex-col gap-3">
      {[...groups.entries()].map(([key, group]) => (
        <section key={key} className="flex flex-col gap-0.5">
          <OwnerHead environmentId={environmentId} owner={group.owner} />
          <ul className="flex flex-col">
            {group.items.map((item) => {
              const name = itemName(item);
              const pending = item.removeAfter !== undefined;
              return (
                <li key={keyOf(item)} className="flex min-w-0 items-center gap-2.5 px-0.5 py-1">
                  <Checkbox
                    checked={item.selected}
                    disabled={disabled}
                    aria-label={gt`Remove ${{ name }}`}
                    onCheckedChange={() => onToggleItem(item)}
                  />
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate font-chrome text-xs text-foreground">{name}</span>
                    {/* Every tag removing the image removes, not only the one it is named by. */}
                    {item.tags !== undefined && item.tags.length > 1 ? (
                      <span className="truncate font-chrome text-2xs text-muted-foreground">
                        {item.tags.slice(1).join(", ")}
                      </span>
                    ) : null}
                  </span>
                  <span
                    className={cn(
                      "shrink-0 font-chrome text-2xs",
                      pending ? "text-warning-foreground" : "text-muted-foreground",
                    )}
                  >
                    {itemStatus(item, nowMs, gt)}
                  </span>
                  <span className={cn(SIZE_CLASS, "text-foreground")}>
                    {item.sizeBytes === undefined ? "–" : formatBytes(item.sizeBytes)}
                  </span>
                </li>
              );
            })}
          </ul>
        </section>
      ))}
      {plan.moreItems > 0 ? (
        <p className="font-chrome text-xs text-muted-foreground">
          <T>
            And <Var>{plan.moreItems}</Var> more
          </T>
        </p>
      ) : null}
    </div>
  );
}

function failureText(result: AtomCommandResult<unknown, unknown>, fallback: string): string | null {
  if (result._tag !== "Failure" || isAtomCommandInterrupted(result)) return null;
  const failure = squashAtomCommandFailure(result);
  return failure instanceof Error ? failure.message : fallback;
}

/**
 * Waits for the lanes to report the cleanup finished, then turns the loading toast into its
 * result. The lanes keep the last few results, so one that lands first is still found.
 */
function noticeWhenFinished(input: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly capabilities: ExecutionEnvironmentCapabilities | undefined;
  readonly cleanupId: string;
  readonly machine: string;
  readonly toastId: ReturnType<typeof toastManager.add>;
}) {
  const { environmentId, scope, capabilities, cleanupId, machine, toastId } = input;
  let done = false;
  let unsubscribe: (() => void) | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const finish = async (result: DockerCleanupResult | null) => {
    if (done) return;
    done = true;
    unsubscribe?.();
    if (timer !== null) clearTimeout(timer);
    const m = await getMessages();
    if (result === null) {
      toastManager.update(toastId, {
        type: "info",
        title: m(msg`Docker cleanup on ${{ machine }} is still running`),
        timeout: 8_000,
      });
      return;
    }
    const { removed, skipped } = result;
    toastManager.update(toastId, {
      type: "success",
      title: m(
        msg`Docker cleanup on ${{ machine }} freed ${{ bytes: formatBytes(result.freedBytes) }}`,
      ),
      description: [
        m(
          msg`${plural({ count: removed }, { one: part`Removed ${{ count: removed }} resource.`, other: part`Removed ${{ count: removed }} resources.` })}`,
        ),
        ...(skipped === 0
          ? []
          : [
              m(
                msg`${plural({ count: skipped }, { one: part`${{ count: skipped }} skipped: it changed since the preview, or Docker refused it.`, other: part`${{ count: skipped }} skipped: they changed since the preview, or Docker refused them.` })}`,
              ),
            ]),
      ].join(" "),
      timeout: 8_000,
    });
  };
  timer = setTimeout(() => void finish(null), DOCKER_CLEANUP_PLAN_TTL_MS);
  const stop = appAtomRegistry.subscribe(
    dockerEnvironment.resources({
      environmentId,
      input: dockerResourcesInput(scope, capabilities),
    }),
    (value) => {
      if (!AsyncResult.isSuccess(value)) return;
      const result = value.value?.finishedCleanups.find((entry) => entry.cleanupId === cleanupId);
      if (result !== undefined) void finish(result);
    },
    { immediate: true },
  );
  // It may have finished while subscribing.
  if (done) stop();
  else unsubscribe = stop;
}

/**
 * Clean up for one machine, on its Quick prune or By owner tab: a preview first (disk use counted
 * again on open), a new plan for every change of tab or ticks, then the plan applied; removal runs
 * on the machine after. With nothing to remove it says so and offers only Close.
 */
export function DockerCleanupDialog({ request }: { readonly request: DockerCleanupRequest }) {
  const { environmentId, scope } = request;
  const gt = useGT();
  const messages = useMessages();
  const { environments } = useEnvironments();
  const machine =
    environments.find((environment) => environment.environmentId === environmentId)?.label ??
    environmentId;
  const capabilities = useServerConfigs().get(environmentId)?.environment.capabilities;
  const refreshDiskUse = useAtomCommand(dockerEnvironment.refreshDiskUse, { reportFailure: false });
  const preview = useAtomCommand(dockerEnvironment.previewCleanup, { reportFailure: false });
  const apply = useAtomCommand(dockerEnvironment.applyCleanup, { reportFailure: false });
  const [preset, setPreset] = useState<DockerCleanupPreset>(request.preset);
  const [kinds, setKinds] = useState<ReadonlyArray<DockerCleanupKind>>(
    DOCKER_CLEANUP_DEFAULT_KINDS,
  );
  // Each tab keeps its own selection: Quick prune ticks kinds, By owner ticks items.
  const [toggled, setToggled] = useState<ReadonlyArray<DockerResourceKey>>([]);
  const [plan, setPlan] = useState<DockerCleanupPlan | null>(null);
  // The shown plan's token answers an earlier selection once a newer preview failed.
  const [stale, setStale] = useState(false);
  const [loading, setLoading] = useState(true);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Why nothing was removed; it stays through the fresh preview until the user changes something.
  const [applyError, setApplyError] = useState<string | null>(null);
  // Only the newest preview's answer is shown; an older one may land after it.
  const latest = useRef(0);

  const load = async (
    next: DockerCleanupPreset,
    nextKinds: ReadonlyArray<DockerCleanupKind>,
    nextToggled: ReadonlyArray<DockerResourceKey>,
  ) => {
    const request = ++latest.current;
    setLoading(true);
    setError(null);
    const result = await preview({
      environmentId,
      input:
        next === "prune"
          ? { preset: next, scope, kinds: nextKinds, toggled: [] }
          : { preset: next, scope, kinds: DOCKER_CLEANUP_DEFAULT_KINDS, toggled: nextToggled },
    });
    if (request !== latest.current) return;
    setLoading(false);
    setStale(result._tag !== "Success");
    if (result._tag === "Success") setPlan(result.value);
    else setError(failureText(result, gt`Could not read what a cleanup would remove.`));
  };

  // Sizes come from the last disk count; count again so the estimate is current.
  const countDisk = useEffectEvent(() => refreshDiskUse({ environmentId, input: {} }));
  // A tab or ticks changed during the count were previewed with the old sizes; read them again.
  const loadCounted = useEffectEvent(() => void load(preset, kinds, toggled));
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- counts disk use and reads the first plan from the machine when the dialog opens
  useEffect(() => {
    // Closed during the count: no plan for a dialog that is gone.
    let open = true;
    void countDisk().then(() => {
      if (open) loadCounted();
    });
    return () => {
      open = false;
    };
  }, []);

  const switchTab = (next: DockerCleanupPreset) => {
    if (next === preset) return;
    setApplyError(null);
    setPreset(next);
    setPlan(null);
    void load(next, kinds, toggled);
  };

  const toggleKind = (kind: DockerCleanupKind) => {
    const next = kinds.includes(kind) ? kinds.filter((each) => each !== kind) : [...kinds, kind];
    setApplyError(null);
    setKinds(next);
    void load(preset, next, toggled);
  };

  const toggleItem = (item: DockerCleanupItem) => {
    const key = keyOf(item);
    const next = toggled.some((each) => keyOf(each) === key)
      ? toggled.filter((each) => keyOf(each) !== key)
      : [...toggled, { kind: item.kind, id: item.id }];
    setApplyError(null);
    setToggled(next);
    void load(preset, kinds, next);
  };

  const confirm = async () => {
    if (plan === null || stale) return;
    setApplying(true);
    setApplyError(null);
    const result = await apply({ environmentId, input: { planToken: plan.planToken } });
    setApplying(false);
    if (result._tag !== "Success") {
      setApplyError(failureText(result, gt`The cleanup could not start.`));
      // A refused token is spent or expired; a fresh plan lets the user try again.
      void load(preset, kinds, toggled);
      return;
    }
    closeDockerCleanup();
    const count = result.value.count;
    const m = await getMessages();
    const toastId = toastManager.add({
      type: "loading",
      title: m(
        msg`${plural({ count }, { one: part`Removing ${{ count }} Docker resource on ${{ machine }}`, other: part`Removing ${{ count }} Docker resources on ${{ machine }}` })}`,
      ),
      description: m(
        msg`About ${{ bytes: formatBytes(result.value.estimateBytes) }}. Each is checked again first.`,
      ),
      timeout: 0,
    });
    noticeWhenFinished({
      environmentId,
      scope,
      capabilities,
      cleanupId: result.value.cleanupId,
      machine,
      toastId,
    });
  };

  const busy = loading || applying;
  const shown = plan !== null && plan.preset === preset ? plan : null;
  const empty = shown !== null && isEmptyPlan(shown);
  const count = shown?.selectedCount ?? 0;
  const nowMs =
    shown === null ? 0 : DateTime.toEpochMillis(shown.expiresAt) - DOCKER_CLEANUP_PLAN_TTL_MS;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeDockerCleanup();
      }}
    >
      <DialogPopup className="max-w-xl">
        <DialogHeader>
          <DialogTitle>
            <T>
              Clean up Docker on <Var>{machine}</Var>
            </T>
          </DialogTitle>
          <DialogDescription>
            <T>
              Preview what can be removed. Nothing goes until you confirm, and your own resources
              are never included.
            </T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="flex flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <ToggleGroup
                aria-label={gt`What to clean up`}
                value={[preset]}
                onValueChange={(next) => {
                  const value = next[0];
                  if (value === "prune" || value === "cleanup") switchTab(value);
                }}
              >
                <Toggle value="prune" disabled={applying}>
                  <T>Quick prune</T>
                </Toggle>
                <Toggle value="cleanup" disabled={applying}>
                  <T>By owner</T>
                </Toggle>
              </ToggleGroup>
              {shown?.diskCountedAt ? (
                <span className="font-chrome text-2xs text-muted-foreground">
                  {gt`Disk counted ${{
                    when: formatRelativeTimeLabel(
                      DateTime.formatIso(shown.diskCountedAt),
                      nowMs,
                      messages,
                    ),
                  }}`}
                </span>
              ) : null}
            </div>
            {shown === null ? (
              error === null ? (
                <p className="py-6 text-center text-sm text-muted-foreground">
                  <T>Counting disk use and reading what can go…</T>
                </p>
              ) : null
            ) : empty ? (
              <EmptyPlan plan={shown} machine={machine} />
            ) : (
              <>
                {preset === "prune" ? (
                  <PrunePlan
                    plan={shown}
                    kinds={kinds}
                    disabled={applying}
                    onToggleKind={toggleKind}
                  />
                ) : (
                  <OwnerPlan
                    environmentId={environmentId}
                    plan={shown}
                    disabled={applying}
                    onToggleItem={toggleItem}
                  />
                )}
                <NotIncluded plan={shown} />
              </>
            )}
            {applyError !== null ? (
              <p role="alert" className="text-sm text-destructive-foreground">
                {applyError}
              </p>
            ) : null}
            {error !== null ? (
              <p role="alert" className="text-sm text-destructive-foreground">
                {error}
              </p>
            ) : null}
          </div>
        </DialogPanel>
        <DialogFooter className="sm:items-center">
          {empty ? (
            <DialogClose render={<Button variant="outline" />}>
              <T>Close</T>
            </DialogClose>
          ) : (
            <>
              <span className="me-auto font-chrome text-xs text-muted-foreground tabular-nums">
                {shown === null ? null : count > 0 ? (
                  <T>
                    Frees about <Var>{formatBytes(shown.totalBytes)}</Var>
                  </T>
                ) : (
                  <T>Nothing selected</T>
                )}
              </span>
              <DialogClose render={<Button variant="outline" />}>
                <T>Cancel</T>
              </DialogClose>
              <Button
                variant="destructive"
                disabled={busy || stale || shown === null || count === 0}
                onClick={() => void confirm()}
              >
                {gt`${plural({ count }, { one: part`Remove ${{ count }} resource`, other: part`Remove ${{ count }} resources` })}`}
              </Button>
            </>
          )}
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
