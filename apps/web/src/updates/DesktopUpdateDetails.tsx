import type { DesktopUpdateView } from "@noli/contracts";
import { CircleCheckIcon, XIcon } from "lucide-react";
import { T, useGT, useMessages, Var } from "gt-react";
import type { ReactNode } from "react";

import { formatBytes } from "../lib/formatBytes";
import { Button, InlineButton } from "../components/ui/button";
import {
  type DesktopUpdateNotice,
  type DesktopUpdateOfferCard,
  type DesktopUpdateProgress,
  type DesktopUpdatesLocal,
  desktopUpdatePhaseLabel,
  desktopUpdatesErrorMessage,
  offerNoteMessage,
} from "./desktopUpdates.logic";
import {
  checkForDesktopUpdate,
  dismissDesktopUpdateCompletion,
  dismissDesktopUpdateOffer,
  installDesktopUpdate,
  resolveDesktopUpdateRecovery,
} from "./desktopUpdates";

function ExternalLink(props: { readonly href: string; readonly children: ReactNode }) {
  return (
    <InlineButton
      tone="muted"
      render={<a href={props.href} target="_blank" rel="noreferrer noopener" />}
    >
      {props.children}
    </InlineButton>
  );
}

/** Progress is pushed by the desktop; the bar moves only when a new view arrives. */
export function DesktopUpdateProgressView(props: { readonly progress: DesktopUpdateProgress }) {
  const m = useMessages();
  const { phase, downloadedBytes, totalBytes } = props.progress;
  const downloading = phase === "downloading";
  return (
    <div className="flex flex-col gap-1.5" role="status">
      <span className="text-xs">{desktopUpdatePhaseLabel(phase, m)}</span>
      {downloading && totalBytes !== null && totalBytes > 0 ? (
        <div className="h-1 overflow-hidden rounded-full bg-muted">
          <div
            className="h-full rounded-full bg-primary"
            style={{ width: `${Math.min(100, (downloadedBytes / totalBytes) * 100)}%` }}
          />
        </div>
      ) : null}
      {downloading ? (
        <span className="text-muted-foreground text-xs tabular-nums">
          {totalBytes === null ? (
            <T>
              <Var>{formatBytes(downloadedBytes)}</Var> downloaded
            </T>
          ) : (
            <T>
              <Var>{formatBytes(downloadedBytes)}</Var> of <Var>{formatBytes(totalBytes)}</Var>
            </T>
          )}
        </span>
      ) : null}
    </div>
  );
}

/** "Update and relaunch" or "Retry update" for a self-installable offer, else a download link. */
export function DesktopUpdateOfferActions(props: {
  readonly card: DesktopUpdateOfferCard;
  readonly local: DesktopUpdatesLocal;
}) {
  const { card } = props;
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
      {card.action !== null ? (
        <Button
          size="xs"
          disabled={props.local.pending !== null}
          onClick={() => void installDesktopUpdate(card.offer.id)}
        >
          {card.action === "retry" ? <T>Retry update</T> : <T>Update and relaunch</T>}
        </Button>
      ) : null}
      {card.offer.selfInstall ? null : (
        <Button
          size="xs"
          variant="outline"
          render={<a href={card.offer.releaseUrl} target="_blank" rel="noreferrer noopener" />}
        >
          <T context="verb, opens the release page">Download</T>
        </Button>
      )}
      <ExternalLink href={card.offer.releaseUrl}>
        <T>Release notes</T>
      </ExternalLink>
    </div>
  );
}

/** Why the offer failed, or why it is a link or needs a password. */
export function DesktopUpdateOfferNotes(props: { readonly card: DesktopUpdateOfferCard }) {
  const m = useMessages();
  const { card } = props;
  return (
    <>
      {card.failure ? (
        <p className="text-destructive-foreground text-xs" role="alert">
          {card.failure.message}
        </p>
      ) : null}
      {card.note ? (
        <p className="text-muted-foreground text-xs">{offerNoteMessage(card.note, m)}</p>
      ) : null}
    </>
  );
}

/** The sidebar notice's popover: Noli's update card, one section per thing to show. */
export function DesktopUpdateNoticeDetails(props: {
  readonly notice: DesktopUpdateNotice;
  readonly view: DesktopUpdateView;
  readonly local: DesktopUpdatesLocal;
}) {
  const gt = useGT();
  const m = useMessages();
  const { notice, view, local } = props;
  const { recovery, completion, progress, offer, check } = notice;
  return (
    <div className="flex w-64 flex-col gap-3 text-sm">
      {recovery ? (
        <section className="flex flex-col gap-2">
          <h3 className="font-medium">
            <T>Update interrupted</T>
          </h3>
          <p className="text-destructive-foreground text-xs" role="alert">
            {recovery.message}
          </p>
          {recovery.backupPath ? (
            <p className="text-muted-foreground text-xs">
              <T>
                Backup:{" "}
                <code className="break-all">
                  <Var>{recovery.backupPath}</Var>
                </code>
              </T>
            </p>
          ) : null}
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
            <Button
              size="xs"
              variant="outline"
              disabled={local.resolving}
              onClick={() => void resolveDesktopUpdateRecovery(recovery.attemptId)}
            >
              <T>Dismiss</T>
            </Button>
            <ExternalLink href={recovery.docsUrl}>
              <T>Recovery instructions</T>
            </ExternalLink>
          </div>
        </section>
      ) : null}
      {completion !== null ? (
        <section className="flex items-center gap-2">
          <CircleCheckIcon className="size-4 shrink-0 text-success" />
          <span className="min-w-0 flex-1 font-medium">
            <T>
              Updated to <Var>{completion}</Var>
            </T>
          </span>
          <Button
            size="icon-tiny"
            variant="ghost-muted"
            aria-label={gt`Close confirmation`}
            onClick={() => dismissDesktopUpdateCompletion(completion)}
          >
            <XIcon className="size-3" />
          </Button>
        </section>
      ) : null}
      {progress || offer ? (
        <section className="flex flex-col gap-2">
          <div className="flex items-center gap-2">
            <span className="min-w-0 flex-1 font-medium tabular-nums">
              <T>
                <Var>{view.currentVersion}</Var> →{" "}
                <Var>{progress?.version ?? offer?.offer.version}</Var>
              </T>
            </span>
            {offer ? (
              <Button
                size="icon-tiny"
                variant="ghost-muted"
                aria-label={gt`Dismiss update`}
                onClick={() => dismissDesktopUpdateOffer(offer.offer.id)}
              >
                <XIcon className="size-3" />
              </Button>
            ) : null}
          </div>
          {progress ? <DesktopUpdateProgressView progress={progress} /> : null}
          {offer ? (
            <>
              <DesktopUpdateOfferNotes card={offer} />
              <DesktopUpdateOfferActions card={offer} local={local} />
            </>
          ) : null}
        </section>
      ) : null}
      {check ? (
        <section className="flex flex-col gap-2">
          {check.kind === "checking" ? (
            <span className="text-xs" role="status">
              <T>Checking for updates…</T>
            </span>
          ) : (
            <>
              {check.message ? (
                <p className="text-destructive-foreground text-xs" role="alert">
                  {check.message}
                </p>
              ) : null}
              <div>
                <Button size="xs" variant="outline" onClick={() => void checkForDesktopUpdate()}>
                  <T>Check again</T>
                </Button>
              </div>
            </>
          )}
        </section>
      ) : null}
      {notice.error ? (
        <p className="text-destructive-foreground text-xs" role="alert">
          {desktopUpdatesErrorMessage(notice.error, m)}
        </p>
      ) : null}
    </div>
  );
}
