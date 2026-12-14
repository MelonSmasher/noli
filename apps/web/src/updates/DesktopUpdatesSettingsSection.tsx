import { useAtomValue } from "@effect/atom-react";
import { T, useGT, useMessages, Var } from "gt-react";

import { Button, InlineButton } from "../components/ui/button";
import { SettingsRow, SettingsSection } from "../components/settings/settingsLayout";
import { Switch } from "../components/ui/switch";
import { useNowMinute } from "../hooks/useNowMinute";
import { formatRelativeTimeLabel } from "../timestampFormat";
import {
  DesktopUpdateOfferActions,
  DesktopUpdateOfferNotes,
  DesktopUpdateProgressView,
} from "./DesktopUpdateDetails";
import {
  checkForDesktopUpdate,
  desktopUpdatesAtom,
  getDesktopUpdatesBridge,
  resolveDesktopUpdateRecovery,
  setDesktopUpdateAutomaticChecks,
} from "./desktopUpdates";
import {
  automaticChecksSwitch,
  canCheckForDesktopUpdate,
  describeOffer,
  desktopUpdateProgress,
  desktopUpdatesErrorMessage,
  installChannelSummary,
} from "./desktopUpdates.logic";

/** Settings > About: the desktop's version, last check, install channel and current offer. */
export function DesktopUpdatesSettingsSection() {
  return getDesktopUpdatesBridge() ? <DesktopUpdatesSettingsContent /> : null;
}

function DesktopUpdatesSettingsContent() {
  const gt = useGT();
  const m = useMessages();
  const state = useAtomValue(desktopUpdatesAtom);
  // The minute tick keeps "Last checked" current while Settings is open.
  const now = Date.parse(`${useNowMinute()}:00Z`);
  const { view, local } = state;
  if (view === null) return null;
  const checking = view.checking || local.checking;
  const checkError =
    local.error?.kind === "check"
      ? desktopUpdatesErrorMessage(local.error, m)
      : (view.checkError?.message ?? null);
  const otherError =
    local.error !== null && local.error.kind !== "check"
      ? desktopUpdatesErrorMessage(local.error, m)
      : null;
  const channel = installChannelSummary(view.install, m);
  const progress = desktopUpdateProgress(view, local);
  const offer = progress === null ? describeOffer(view) : null;
  const { recovery } = view;
  const automaticChecks = automaticChecksSwitch(state);
  return (
    <SettingsSection id="software-updates" title={gt`Software updates`}>
      <SettingsRow
        title={gt`Check for updates`}
        description={
          checking
            ? gt`Checking for updates…`
            : view.checkedMs === null
              ? gt`Not checked yet.`
              : gt`Last checked ${{
                  time: formatRelativeTimeLabel(new Date(view.checkedMs).toISOString(), now, m),
                }}.`
        }
        status={
          checkError === null ? null : (
            <span className="text-destructive-foreground" role="alert">
              {checkError}
            </span>
          )
        }
        control={
          <Button
            size="sm"
            variant="outline"
            disabled={!canCheckForDesktopUpdate(state)}
            onClick={() => void checkForDesktopUpdate()}
          >
            <T>Check for updates</T>
          </Button>
        }
      />
      <SettingsRow
        title={gt`Check automatically`}
        description={gt`Look for a new version at startup and every six hours. When off, Noli checks only when you ask.`}
        devicePreference
        managed={automaticChecks.lockedReason ?? undefined}
        control={
          <Switch
            checked={automaticChecks.checked}
            disabled={automaticChecks.disabled}
            onCheckedChange={(checked) => void setDesktopUpdateAutomaticChecks(Boolean(checked))}
            aria-label={gt`Check for updates automatically`}
          />
        }
      />
      <SettingsRow title={gt`Install method`} description={channel.title} status={channel.detail} />
      {recovery ? (
        <SettingsRow
          title={gt`Update interrupted`}
          description={recovery.message}
          status={
            <span className="flex flex-col gap-1">
              {recovery.backupPath ? (
                <span>
                  <T>
                    Backup:{" "}
                    <code className="break-all">
                      <Var>{recovery.backupPath}</Var>
                    </code>
                  </T>
                </span>
              ) : null}
              <span>
                <InlineButton
                  tone="muted"
                  render={<a href={recovery.docsUrl} target="_blank" rel="noreferrer noopener" />}
                >
                  <T>Recovery instructions</T>
                </InlineButton>
              </span>
            </span>
          }
          control={
            <Button
              size="sm"
              variant="outline"
              disabled={local.resolving}
              onClick={() => void resolveDesktopUpdateRecovery(recovery.attemptId)}
            >
              <T>Dismiss</T>
            </Button>
          }
        />
      ) : null}
      <SettingsRow
        title={gt`Available update`}
        description={
          progress
            ? gt`Updating from ${{ current: view.currentVersion }} to ${{ version: progress.version }}.`
            : offer
              ? gt`Version ${{ version: offer.offer.version }} is available. This app is on ${{ current: view.currentVersion }}.`
              : view.checkedMs === null
                ? gt`This app is on version ${{ current: view.currentVersion }}.`
                : gt`Version ${{ current: view.currentVersion }} is the latest.`
        }
        status={
          progress ? (
            <DesktopUpdateProgressView progress={progress} />
          ) : offer && (offer.failure || offer.note) ? (
            <div className="flex flex-col gap-1">
              <DesktopUpdateOfferNotes card={offer} />
            </div>
          ) : null
        }
        control={offer ? <DesktopUpdateOfferActions card={offer} local={local} /> : null}
      />
      {otherError === null ? null : (
        <p className="text-destructive-foreground text-xs" role="alert">
          {otherError}
        </p>
      )}
    </SettingsSection>
  );
}
