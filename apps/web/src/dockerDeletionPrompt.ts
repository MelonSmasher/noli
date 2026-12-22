import type {
  DockerCleanupRules,
  DockerProjectRemovalPreview,
  DockerDeletionItem,
  DockerResourceKind,
  DockerThreadDeletionPreview,
} from "@noli/contracts";
import { msg, part, plural } from "gt-react";

import type { MessageResolver } from "./i18n/messages";
import { formatBytes } from "./lib/formatBytes";

/** A rule that is off leaves its resources to the project; only then does deletion ask. */
export function dockerRulesLeaveAny(rules: DockerCleanupRules): boolean {
  return (
    !rules.containersOnDelete ||
    !rules.networksOnDelete ||
    rules.volumesOnDelete === null ||
    rules.imagesOnDelete === null
  );
}

const KIND_ORDER: ReadonlyArray<DockerResourceKind> = ["container", "network", "volume", "image"];

function kindCount(kind: DockerResourceKind, count: number, m: MessageResolver): string {
  switch (kind) {
    case "container":
      return m(
        msg`${plural({ count }, { one: part`${{ count }} container`, other: part`${{ count }} containers` })}`,
      );
    case "network":
      return m(
        msg`${plural({ count }, { one: part`${{ count }} network`, other: part`${{ count }} networks` })}`,
      );
    case "volume":
      return m(
        msg`${plural({ count }, { one: part`${{ count }} volume`, other: part`${{ count }} volumes` })}`,
      );
    case "image":
      return m(
        msg`${plural({ count }, { one: part`${{ count }} image`, other: part`${{ count }} images` })}`,
      );
  }
}

function ruleOff(kind: DockerResourceKind, project: string, m: MessageResolver): string {
  switch (kind) {
    case "container":
      return m(msg`Container removal is off for ${{ project }}.`);
    case "network":
      return m(msg`Network removal is off for ${{ project }}.`);
    case "volume":
      return m(msg`Volume removal is off for ${{ project }}.`);
    case "image":
      return m(msg`Image removal is off for ${{ project }}.`);
  }
}

function itemText(item: DockerDeletionItem, m: MessageResolver): string {
  const name =
    item.sizeBytes === undefined ? item.name : `${item.name} (${formatBytes(item.sizeBytes)})`;
  const count = item.removedWith?.length ?? 0;
  return count === 0
    ? name
    : m(
        msg`${{ name }}, whose ${plural({ count }, { one: part`${{ count }} anonymous volume goes`, other: part`${{ count }} anonymous volumes go` })} with it`,
      );
}

function countsText(preview: DockerThreadDeletionPreview, m: MessageResolver): string {
  return KIND_ORDER.flatMap((kind) => {
    const count = preview.items.filter((item) => item.kind === kind).length;
    return count === 0 ? [] : [kindCount(kind, count, m)];
  }).join(", ");
}

/**
 * The question asked after the worktree prompt when a rule is off. Its buttons say what each
 * choice does, since Cancel would read as not deleting the thread.
 */
export function dockerDeletionPrompt(
  input: {
    readonly preview: DockerThreadDeletionPreview;
    readonly threadTitle: string;
    readonly projectTitle: string;
  },
  m: MessageResolver,
) {
  const { preview, threadTitle: title, projectTitle: project } = input;
  const count = preview.items.length + preview.more;
  const volumesOnly = preview.items.every((item) => item.kind === "volume");
  const kinds = KIND_ORDER.filter((kind) => preview.items.some((item) => item.kind === kind));
  const list = preview.items.map((item) => itemText(item, m)).join(", ");
  const more = preview.more;
  const message = [
    volumesOnly
      ? m(
          msg`${plural({ count }, { "=1": "Remove this thread's Docker volume too?", other: "Remove this thread's Docker volumes too?" })}`,
        )
      : m(msg("Remove this thread's Docker resources too?")),
    [
      m(msg`“${{ title }}” has ${{ counts: countsText(preview, m) }}: ${{ list }}.`),
      ...(more > 0 ? [m(msg`And ${{ more }} more.`)] : []),
      ...kinds.map((kind) => ruleOff(kind, project, m)),
    ].join(" "),
    "",
    m(
      msg`${plural({ count }, { "=1": "If you keep it, it moves to the project and shows in Docker cleanup.", other: "If you keep them, they move to the project and show in Docker cleanup." })}`,
    ),
  ].join("\n");
  return {
    message,
    confirmLabel: volumesOnly
      ? m(msg`${plural({ count }, { "=1": "Remove volume", other: "Remove volumes" })}`)
      : m(msg`${plural({ count }, { "=1": "Remove it", other: "Remove them" })}`),
    cancelLabel: m(msg`Keep in ${{ project }}`),
  };
}

/** "Thread deleted: 2 volumes kept in billing-api". */
export function dockerKeptNotice(
  input: {
    readonly preview: DockerThreadDeletionPreview;
    readonly projectTitle: string;
  },
  m: MessageResolver,
): string {
  return m(
    msg`Thread deleted: ${{ counts: countsText(input.preview, m) }} kept in ${{ project: input.projectTitle }}`,
  );
}

/** Volume names the project removal question shows; the rest are counted. */
const PROJECT_REMOVAL_VOLUMES_SHOWN = 20;

/**
 * Project removal: what goes with the project, for its confirmation, and the volumes question,
 * since volumes go only when asked and otherwise become yours.
 */
export function dockerProjectRemovalPrompt(
  input: {
    readonly preview: DockerProjectRemovalPreview;
    readonly projectTitle: string;
  },
  m: MessageResolver,
) {
  const { preview, projectTitle: project } = input;
  const counts = [
    ...(preview.containers > 0 ? [kindCount("container", preview.containers, m)] : []),
    ...(preview.networks > 0 ? [kindCount("network", preview.networks, m)] : []),
    ...(preview.images > 0 ? [kindCount("image", preview.images, m)] : []),
  ].join(", ");
  const count = preview.volumes.length + preview.moreVolumes;
  const kept = preview.kept;
  const shown = preview.volumes.slice(0, PROJECT_REMOVAL_VOLUMES_SHOWN);
  const names = shown
    .map((volume) =>
      volume.sizeBytes === undefined
        ? volume.name
        : `${volume.name} (${formatBytes(volume.sizeBytes)})`,
    )
    .join(", ");
  const more = count - shown.length;
  return {
    note:
      counts === "" && kept === 0
        ? null
        : [
            ...(counts === "" ? [] : [m(msg`Docker: ${{ counts }} are removed with it.`)]),
            ...(kept === 0
              ? []
              : [
                  m(
                    msg`${plural({ count: kept }, { one: part`${{ count: kept }} kept Docker resource stays on the machine as yours.`, other: part`${{ count: kept }} kept Docker resources stay on the machine as yours.` })}`,
                  ),
                ]),
          ].join(" "),
    volumes:
      count === 0
        ? null
        : {
            message: [
              m(
                msg`${plural({ count }, { "=1": "Remove the project's Docker volume too?", other: "Remove the project's Docker volumes too?" })}`,
              ),
              [
                m(
                  msg`${{ project }} and its threads have ${{ counts: kindCount("volume", count, m) }}: ${{ names }}.`,
                ),
                ...(more > 0 ? [m(msg`And ${{ more }} more.`)] : []),
                ...(preview.moreVolumes > 0
                  ? [
                      m(
                        msg`${plural({ count: preview.moreVolumes }, { one: part`Removing takes the first ${{ removable: preview.volumes.length }}; the other one stays on the machine as yours.`, other: part`Removing takes the first ${{ removable: preview.volumes.length }}; the other ${{ count: preview.moreVolumes }} stay on the machine as yours.` })}`,
                      ),
                    ]
                  : []),
              ].join(" "),
              "",
              m(
                msg`${plural({ count }, { "=1": "If you keep it, it stays on the machine as yours.", other: "If you keep them, they stay on the machine as yours." })}`,
              ),
            ].join("\n"),
            confirmLabel: m(
              msg`${plural({ count }, { "=1": "Remove volume", other: "Remove volumes" })}`,
            ),
            cancelLabel: m(
              msg`${plural({ count }, { "=1": "Keep volume", other: "Keep volumes" })}`,
            ),
          },
  };
}
