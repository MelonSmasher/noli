import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@noli/client-runtime/state/runtime";
import {
  AuthSettingsWriteScope,
  DOCKER_CLEANUP_DEFAULT_KINDS,
  DOCKER_CLEANUP_PLAN_TTL_MS,
  type DockerCleanupItem,
  type DockerCleanupKind,
  type DockerCleanupKindTotal,
  type DockerCleanupPlan,
  type DockerCleanupPreset,
  type DockerCleanupResult,
  type DockerCleanupSkipped,
  type DockerOwner,
  type DockerResourceKey,
  type DockerResourceScope,
  type EnvironmentId,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { AsyncResult } from "effect/reactivity";
import { msg, part, plural, T, useGT, Var } from "gt-react";
import {
  ContainerIcon,
  HardDriveIcon,
  LayersIcon,
  LockIcon,
  NetworkIcon,
  PinIcon,
} from "lucide-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { m } from "../../i18n/messages";
import { formatBytes } from "../../lib/formatBytes";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { dockerEnvironment } from "../../state/docker";
import {
  closeDockerCleanup,
  openDockerCleanup,
  type DockerCleanupRequest,
} from "../docker/dockerCleanupDialogStore";
import { useProject, useThreadShell } from "../../state/entities";
import { useEnvironments } from "../../state/environments";
import { useEnvironmentScope } from "../../state/session";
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

type Gt = ReturnType<typeof useGT>;

const KIND_ICONS = {
  container: ContainerIcon,
  volume: HardDriveIcon,
  network: NetworkIcon,
  image: LayersIcon,
} as const;

const CATEGORY_ICONS: Record<DockerCleanupKind, typeof ContainerIcon> = {
  stoppedContainers: ContainerIcon,
  unusedNetworks: NetworkIcon,
  unusedVolumes: HardDriveIcon,
  danglingImages: LayersIcon,
  unusedImages: LayersIcon,
};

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
      return gt`Exited, in a thread`;
    case "unusedNetworks":
      return gt`No container attached`;
    case "danglingImages":
      return gt`Untagged images a thread built`;
    case "unusedImages":
      return gt`Tagged, from one thread; nothing uses them`;
    case "unusedVolumes":
      return gt`Can hold data you want, so never ticked for you`;
  }
}

/** "9 stopped containers and 21 unused images". */
function kindCounts(totals: ReadonlyArray<DockerCleanupKindTotal>, gt: Gt): string {
  const parts = totals.flatMap(({ kind, count }) => {
    if (count === 0) return [];
    switch (kind) {
      case "stoppedContainers":
        return [
          gt`${plural({ count }, { one: part`${{ count }} stopped container`, other: part`${{ count }} stopped containers` })}`,
        ];
      case "unusedNetworks":
        return [
          gt`${plural({ count }, { one: part`${{ count }} unused network`, other: part`${{ count }} unused networks` })}`,
        ];
      case "danglingImages":
        return [
          gt`${plural({ count }, { one: part`${{ count }} dangling image`, other: part`${{ count }} dangling images` })}`,
        ];
      case "unusedImages":
        return [
          gt`${plural({ count }, { one: part`${{ count }} unused image`, other: part`${{ count }} unused images` })}`,
        ];
      case "unusedVolumes":
        return [
          gt`${plural({ count }, { one: part`${{ count }} unused volume`, other: part`${{ count }} unused volumes` })}`,
        ];
    }
  });
  return parts.join(", ");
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

function OwnerTitle({
  environmentId,
  owner,
}: {
  readonly environmentId: EnvironmentId;
  readonly owner: DockerOwner;
}) {
  const thread = useThreadShell(
    owner.kind === "thread" ? { environmentId, threadId: owner.threadId } : null,
  );
  const project = useProject(
    owner.kind === "user" ? null : { environmentId, projectId: owner.projectId },
  );
  switch (owner.kind) {
    case "thread":
      return (
        <T>
          Thread <Var>{thread?.title ?? owner.threadId}</Var>
        </T>
      );
    case "project":
      return (
        <T>
          Project <Var>{project?.title ?? owner.projectId}</Var>
        </T>
      );
    case "user":
      return <T>Yours, not removed</T>;
  }
}

function ItemRow({
  item,
  locked,
  disabled,
  onToggle,
  nowMs,
}: {
  readonly item: DockerCleanupItem;
  readonly locked: boolean;
  readonly disabled: boolean;
  readonly onToggle: (item: DockerCleanupItem) => void;
  readonly nowMs: number;
}) {
  const gt = useGT();
  const Icon = KIND_ICONS[item.kind];
  const name = itemName(item);
  return (
    <li className="flex min-w-0 items-center gap-2.5 py-1">
      {locked ? (
        <LockIcon
          aria-label={gt`Yours, not removed`}
          className="size-4 shrink-0 text-muted-foreground"
        />
      ) : (
        <Checkbox
          checked={item.selected}
          disabled={disabled}
          aria-label={gt`Remove ${{ name }}`}
          onCheckedChange={() => onToggle(item)}
        />
      )}
      <Icon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate font-chrome text-xs text-foreground">{name}</span>
        {/* Every tag removing the image removes, not only the one it is named by. */}
        {item.tags !== undefined && item.tags.length > 1 ? (
          <span className="truncate font-chrome text-2xs text-muted-foreground">
            {item.tags.slice(1).join(", ")}
          </span>
        ) : null}
      </span>
      <span className="shrink-0 font-chrome text-xs text-muted-foreground">
        {itemStatus(item, nowMs, gt)}
      </span>
      <span className="w-16 shrink-0 text-end font-chrome text-xs tabular-nums text-muted-foreground">
        {item.sizeBytes === undefined ? "–" : formatBytes(item.sizeBytes)}
      </span>
    </li>
  );
}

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
  const skipped = plan.skipped.filter((entry) => entry.reason !== "inUse");
  const yoursCounts = plan.yours === null ? "" : kindCounts(plan.yours.kinds, gt);
  const yoursBytes = plan.yours?.kinds.reduce((sum, kind) => sum + kind.bytes, 0) ?? 0;
  return (
    <div className="flex flex-col gap-4">
      <ul className="divide-y divide-border border-y border-border">
        {PRUNE_ORDER.map((kind) => {
          const total = plan.kinds.find((entry) => entry.kind === kind);
          const count = total?.count ?? 0;
          const Icon = CATEGORY_ICONS[kind];
          const items = plan.items.filter((item) => item.category === kind);
          const title = categoryTitle(kind, gt);
          return (
            <li key={kind} className="flex flex-col py-2.5">
              <div className="flex min-w-0 items-center gap-3">
                <Checkbox
                  checked={kinds.includes(kind)}
                  disabled={disabled}
                  aria-label={title}
                  onCheckedChange={() => onToggleKind(kind)}
                />
                <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="text-sm text-foreground">{title}</span>
                  <span className="text-xs text-muted-foreground">{categoryHint(kind, gt)}</span>
                </span>
                <span className="w-8 shrink-0 text-end font-chrome text-xs tabular-nums text-foreground">
                  {count}
                </span>
                <span className="w-16 shrink-0 text-end font-chrome text-xs tabular-nums text-foreground">
                  {kind === "unusedNetworks" || count === 0 ? "–" : formatBytes(total?.bytes ?? 0)}
                </span>
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={count === 0}
                  aria-expanded={shown === kind}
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
                      <span className="shrink-0 font-chrome text-xs tabular-nums text-muted-foreground">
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
      <ul className="flex flex-col gap-2 text-sm text-muted-foreground">
        {yoursCounts !== "" ? (
          <li className="flex gap-2">
            <LockIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
            <span>
              <T>
                <strong className="font-medium text-foreground">Yours, not included:</strong>{" "}
                <Var>{yoursCounts}</Var>, <Var>{formatBytes(yoursBytes)}</Var>.
              </T>
            </span>
          </li>
        ) : null}
        {plan.buildCacheBytes !== null && plan.buildCacheBytes > 0 ? (
          <li className="flex gap-2">
            <LayersIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
            <span>
              <T>
                <strong className="font-medium text-foreground">Build cache, not included:</strong>{" "}
                <Var>{formatBytes(plan.buildCacheBytes)}</Var> that Docker shares between your
                builds and agents’, so Noli can’t tell whose it is.
              </T>
            </span>
          </li>
        ) : null}
        {plan.project !== null && plan.project.count > 0 ? (
          <li className="flex gap-2">
            <ContainerIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
            <span>
              <T>
                <strong className="font-medium text-foreground">
                  Project resources, not included:
                </strong>{" "}
                kept, or left by a rule that was off. Clean up removes them.
              </T>
            </span>
          </li>
        ) : null}
        {skipped.length > 0 ? (
          <li className="flex gap-2">
            <PinIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
            <span>
              <T>
                <strong className="font-medium text-foreground">Skipped:</strong>{" "}
                <Var>{skipped.map((entry) => skippedText(entry, gt)).join(", ")}</Var>.
              </T>
            </span>
          </li>
        ) : null}
      </ul>
    </div>
  );
}

function CleanupPlanBody({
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
  const yours = plan.yours;
  const skipped = plan.skipped;
  return (
    <div className="flex flex-col gap-4">
      {groups.size === 0 ? (
        <p className="text-sm text-muted-foreground">
          <T>Nothing here can be removed: every resource is in use, kept or yours.</T>
        </p>
      ) : null}
      {[...groups.entries()].map(([key, group]) => (
        <section key={key} className="flex flex-col">
          <h3 className="border-b border-border pb-1.5 text-sm text-foreground">
            <OwnerTitle environmentId={environmentId} owner={group.owner} />
          </h3>
          <ul className="flex flex-col pt-1">
            {group.items.map((item) => (
              <ItemRow
                key={keyOf(item)}
                item={item}
                locked={false}
                disabled={disabled}
                onToggle={onToggleItem}
                nowMs={nowMs}
              />
            ))}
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
      {yours !== null && yours.items.length > 0 ? (
        <section className="flex flex-col">
          <h3 className="border-b border-border pb-1.5 text-sm text-muted-foreground">
            <T>Yours, not removed</T>
          </h3>
          <ul className="flex flex-col pt-1 opacity-80">
            {yours.items.map((item) => (
              <ItemRow
                key={keyOf(item)}
                item={item}
                locked
                disabled
                onToggle={onToggleItem}
                nowMs={nowMs}
              />
            ))}
          </ul>
          {yours.more > 0 ? (
            <p className="pt-1 font-chrome text-xs text-muted-foreground">
              <T>
                And <Var>{yours.more}</Var> more of yours
              </T>
            </p>
          ) : null}
        </section>
      ) : null}
      {skipped.length > 0 ? (
        <p className="border-t border-border pt-2 text-sm text-muted-foreground">
          <T>
            Skipped: <Var>{skipped.map((entry) => skippedText(entry, gt)).join(" · ")}</Var>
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
  readonly cleanupId: string;
  readonly machine: string;
  readonly toastId: ReturnType<typeof toastManager.add>;
}) {
  const { environmentId, scope, cleanupId, machine, toastId } = input;
  let done = false;
  let unsubscribe: (() => void) | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const finish = (result: DockerCleanupResult | null) => {
    if (done) return;
    done = true;
    unsubscribe?.();
    if (timer !== null) clearTimeout(timer);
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
  timer = setTimeout(() => finish(null), DOCKER_CLEANUP_PLAN_TTL_MS);
  const stop = appAtomRegistry.subscribe(
    dockerEnvironment.resources({ environmentId, input: { scope } }),
    (value) => {
      if (!AsyncResult.isSuccess(value)) return;
      const result = value.value?.finishedCleanups.find((entry) => entry.cleanupId === cleanupId);
      if (result !== undefined) finish(result);
    },
    { immediate: true },
  );
  // It may have finished while subscribing.
  if (done) stop();
  else unsubscribe = stop;
}

/** Prune… and Clean up… for one machine, or Clean up… alone for one lane. */
export function DockerCleanupActions({
  environmentId,
  scope,
  connected,
  presets = ["prune", "cleanup"],
  variant = "outline",
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: DockerResourceScope;
  readonly connected: boolean;
  readonly presets?: ReadonlyArray<DockerCleanupPreset>;
  readonly variant?: "outline" | "ghost";
}) {
  const canClean = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  if (!canClean) return null;
  return (
    <span className="flex shrink-0 items-center gap-1.5">
      {presets.map((preset) => (
        <Button
          key={preset}
          size="xs"
          variant={variant}
          disabled={!connected}
          onClick={() => openDockerCleanup({ environmentId, scope, preset })}
        >
          {preset === "prune" ? <T>Prune…</T> : <T>Clean up…</T>}
        </Button>
      ))}
    </span>
  );
}

/**
 * The prune or cleanup dialog for one machine: a preview first (disk use counted again on open),
 * a new plan for every change of ticks, then the plan applied; removal runs on the machine after.
 */
export function DockerCleanupDialog({ request }: { readonly request: DockerCleanupRequest }) {
  const { environmentId, scope, preset } = request;
  const gt = useGT();
  const { environments } = useEnvironments();
  const machine =
    environments.find((environment) => environment.environmentId === environmentId)?.label ??
    environmentId;
  const refreshDiskUse = useAtomCommand(dockerEnvironment.refreshDiskUse, { reportFailure: false });
  const preview = useAtomCommand(dockerEnvironment.previewCleanup, { reportFailure: false });
  const apply = useAtomCommand(dockerEnvironment.applyCleanup, { reportFailure: false });
  const [kinds, setKinds] = useState<ReadonlyArray<DockerCleanupKind>>(
    DOCKER_CLEANUP_DEFAULT_KINDS,
  );
  const [toggled, setToggled] = useState<ReadonlyArray<DockerResourceKey>>([]);
  const [plan, setPlan] = useState<DockerCleanupPlan | null>(null);
  // The shown plan's token answers an earlier selection once a newer preview failed.
  const [stale, setStale] = useState(false);
  const [loading, setLoading] = useState(true);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState<string | null>(null);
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
      input: { preset: next, scope, kinds: nextKinds, toggled: nextToggled },
    });
    if (request !== latest.current) return;
    setLoading(false);
    setStale(result._tag !== "Success");
    if (result._tag === "Success") setPlan(result.value);
    else setError(failureText(result, gt`Could not read what a cleanup would remove.`));
  };

  // Sizes come from the last disk count; count again so the estimate is current.
  const countDisk = useEffectEvent(() => refreshDiskUse({ environmentId, input: {} }));
  const loadFirst = useEffectEvent(() => load(preset, DOCKER_CLEANUP_DEFAULT_KINDS, []));
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- counts disk use and reads the first plan from the machine when the dialog opens
  useEffect(() => {
    void countDisk().then(loadFirst);
  }, []);

  const toggleKind = (kind: DockerCleanupKind) => {
    const next = kinds.includes(kind) ? kinds.filter((each) => each !== kind) : [...kinds, kind];
    setKinds(next);
    void load(preset, next, toggled);
  };

  const toggleItem = (item: DockerCleanupItem) => {
    const key = keyOf(item);
    const next = toggled.some((each) => keyOf(each) === key)
      ? toggled.filter((each) => keyOf(each) !== key)
      : [...toggled, { kind: item.kind, id: item.id }];
    setToggled(next);
    void load(preset, kinds, next);
  };

  const confirm = async () => {
    if (plan === null || stale) return;
    setApplying(true);
    setError(null);
    const result = await apply({ environmentId, input: { planToken: plan.planToken } });
    setApplying(false);
    if (result._tag !== "Success") {
      setError(failureText(result, gt`The cleanup could not start.`));
      // A refused token is spent or expired; a fresh plan lets the user try again.
      void load(preset, kinds, toggled);
      return;
    }
    closeDockerCleanup();
    const count = result.value.count;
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
      cleanupId: result.value.cleanupId,
      machine,
      toastId,
    });
  };

  const busy = loading || applying;
  const count = plan?.selectedCount ?? 0;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeDockerCleanup();
      }}
    >
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            {preset === "prune" ? (
              <T>
                Prune agent resources on <Var>{machine}</Var>
              </T>
            ) : (
              <T>
                Clean up Docker on <Var>{machine}</Var>
              </T>
            )}
          </DialogTitle>
          <DialogDescription>
            {preset === "prune" ? (
              <T>
                Removes what threads made that nothing uses any more. Your own resources are never
                included.
              </T>
            ) : (
              <T>
                A preview. Nothing is removed until you confirm, and anything that changes before
                then is skipped.
              </T>
            )}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {plan === null ? (
            error === null ? (
              <p className="text-sm text-muted-foreground">
                <T>Counting disk use and reading what can go…</T>
              </p>
            ) : null
          ) : preset === "prune" ? (
            <PrunePlan plan={plan} kinds={kinds} disabled={applying} onToggleKind={toggleKind} />
          ) : (
            <CleanupPlanBody
              environmentId={environmentId}
              plan={plan}
              disabled={applying}
              onToggleItem={toggleItem}
            />
          )}
          {error !== null ? (
            <p role="alert" className="text-sm text-destructive-foreground">
              {error}
            </p>
          ) : null}
        </DialogPanel>
        <DialogFooter className="sm:items-center">
          <span className="me-auto font-chrome text-xs text-muted-foreground">
            {plan !== null && plan.selectedCount > 0 ? (
              <T>
                Frees about <Var>{formatBytes(plan.totalBytes)}</Var>
              </T>
            ) : null}
          </span>
          <DialogClose render={<Button variant="outline" />}>
            <T>Cancel</T>
          </DialogClose>
          <Button
            variant="destructive"
            disabled={busy || stale || plan === null || count === 0}
            onClick={() => void confirm()}
          >
            {preset === "prune"
              ? gt`${plural({ count }, { one: part`Prune ${{ count }} resource`, other: part`Prune ${{ count }} resources` })}`
              : gt`${plural({ count }, { one: part`Remove ${{ count }} resource`, other: part`Remove ${{ count }} resources` })}`}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
