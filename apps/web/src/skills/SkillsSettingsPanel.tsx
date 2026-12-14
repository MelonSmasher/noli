import type { EnvironmentId } from "@noli/contracts";
import * as Schema from "effect/Schema";
import { T, useGT, useMessages, Var } from "gt-react";
import { PlusIcon } from "lucide-react";
import { useRef, useState } from "react";

import { FleetScopeMarker, useFleetView } from "../components/settings/FleetScopeMarker";
import {
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
} from "../components/settings/settingsLayout";
import {
  useOptionalSettingsScope,
  useSettingsScope,
} from "../components/settings/SettingsScopeContext";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../components/ui/alert-dialog";
import { Button } from "../components/ui/button";
import { Spinner } from "../components/ui/spinner";
import { Switch } from "../components/ui/switch";
import { toastManager } from "../components/ui/toast";
import { useLocalStorage } from "../hooks/useLocalStorage";
import { randomUUID } from "../lib/utils";
import { usePrimaryEnvironmentId } from "../state/environments";
import { InstallSkillDialog, type InstallSkill } from "./InstallSkillDialog";
import { SkillDetailsDialog, type SkillDetailsState } from "./SkillDetailsDialog";
import {
  absentDisabledSkills,
  beginToggle,
  dismissToggle,
  finishToggle,
  nextDisabledSkills,
  settledToggles,
  skillGroups,
  visibleOperations,
  type SkillOperationView,
  type SkillRow,
  type SkillToggles,
  type StartedInstall,
} from "./skills.logic";
import { useSkills } from "./useSkills";

const DISMISSED_OPERATIONS_KEY = "noli:skills-dismissed-operations:v1";
const DismissedOperations = Schema.Array(Schema.String);
const NO_DISMISSED: ReadonlyArray<string> = [];
const MAX_DISMISSED = 128;

/** Settings → Skills: the selected machine's skills, which may be a remote one. */
export function SkillsSettingsPanel() {
  const gt = useGT();
  const { environment } = useSettingsScope();
  if (environment === null) {
    return (
      <SettingsPageContainer>
        <SettingsSection id="skills" title={gt`Skills`}>
          {null}
        </SettingsSection>
      </SettingsPageContainer>
    );
  }
  return (
    <SkillsSettings key={environment.environmentId} environmentId={environment.environmentId} />
  );
}

export function SkillsSettings({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const m = useMessages();
  const skills = useSkills(environmentId);
  const scope = useOptionalSettingsScope()?.scope;
  const projectScoped = scope?.kind === "project" || scope?.kind === "checkout";
  // Replication is per machine: only this machine's own settings say what they share.
  const isPrimary = usePrimaryEnvironmentId() === environmentId;
  const fleetView = useFleetView(isPrimary ? environmentId : null);
  const sharedAcrossFleet =
    fleetView !== null &&
    fleetView.status.group !== null &&
    !fleetView.machineSettings.includes("disabledSkills");
  const [toggles, setToggles] = useState<SkillToggles>(new Map());
  const [started, setStarted] = useState<ReadonlyMap<string, StartedInstall>>(new Map());
  const [dismissedList, setDismissedList] = useLocalStorage(
    DISMISSED_OPERATIONS_KEY,
    NO_DISMISSED,
    DismissedOperations,
  );
  const [installOpen, setInstallOpen] = useState(false);
  const [details, setDetails] = useState<SkillDetailsState | null>(null);
  const [deleting, setDeleting] = useState<{ name: string; busy: boolean } | null>(null);
  // Never reset, so a skill that answers late can't replace one opened after it.
  const detailRequests = useRef(0);

  const entries = skills.state?.skills ?? [];
  if (skills.state !== null) {
    const settled = settledToggles(toggles, entries);
    if (settled !== toggles) setToggles(settled);
  }
  const canToggle =
    skills.canManage && skills.canWriteSettings && skills.disabledSkills !== null && !projectScoped;
  const operations = visibleOperations(
    skills.state?.operations ?? [],
    started,
    new Set(dismissedList),
  );
  const removing = new Set(
    (skills.state?.operations ?? []).flatMap((operation) =>
      operation.kind === "remove" &&
      (operation.state === "pending" || operation.state === "running") &&
      operation.name !== null
        ? [operation.name]
        : [],
    ),
  );
  const absent =
    sharedAcrossFleet && skills.state !== null && skills.disabledSkills !== null
      ? absentDisabledSkills(skills.disabledSkills, entries)
      : [];

  const toggle = async (name: string, enabled: boolean) => {
    if (skills.disabledSkills === null) return;
    const list = nextDisabledSkills(skills.disabledSkills, toggles, name, enabled);
    setToggles((current) => beginToggle(current, name, enabled));
    const reply = await skills.saveDisabledSkills(list);
    setToggles((current) => finishToggle(current, name, enabled, reply.ok ? null : reply.message));
  };

  const install: InstallSkill = async (source, from) => {
    const operationId = randomUUID();
    setStarted((current) => new Map(current).set(operationId, from));
    const reply = await skills.install({ source, trust: true, operationId });
    if (!reply.ok) {
      setStarted((current) => {
        const next = new Map(current);
        next.delete(operationId);
        return next;
      });
      return reply.message;
    }
    // An identical install already waiting answers with its own operation.
    if (reply.value.id !== operationId) {
      setStarted((current) => new Map(current).set(reply.value.id, from));
    }
    return null;
  };

  const dismiss = (operationId: string) =>
    setDismissedList((current) => [...current, operationId].slice(-MAX_DISMISSED));

  const retry = async (operationId: string, url: string) => {
    const failure = await install({ _tag: "link", url }, { kind: "link", url });
    if (failure === null) dismiss(operationId);
    else
      toastManager.add({
        type: "error",
        title: gt`Couldn't install the skill`,
        description: failure,
      });
  };

  const remove = async (name: string) => {
    setDeleting({ name, busy: true });
    const reply = await skills.remove(name, randomUUID());
    setDeleting(null);
    if (!reply.ok) {
      toastManager.add({
        type: "error",
        title: gt`Couldn't delete ${{ name }}`,
        description: reply.message,
      });
    }
  };

  const view = async (name: string) => {
    const request = ++detailRequests.current;
    setDetails({ name, status: "loading" });
    const reply = await skills.readDetail(name);
    if (request !== detailRequests.current) return;
    setDetails(
      reply.ok
        ? { name, status: "loaded", detail: reply.value }
        : { name, status: "failed", message: reply.message },
    );
  };

  const notices = [
    projectScoped ? (
      <SettingsRow
        key="project"
        title={<T>Skills apply to the whole machine</T>}
        description={<T>Select All projects to turn them on or off.</T>}
      />
    ) : null,
    absent.length === 0 ? null : (
      <SettingsRow
        key="absent"
        title={<T>Turned off across machines</T>}
        description={
          <T>
            <Var>{absent.join(", ")}</Var> stays off on every machine, but this machine doesn't have
            it.
          </T>
        }
      />
    ),
    ...operations.map((view) => (
      <OperationRow
        key={view.operation.id}
        view={view}
        onDismiss={() => dismiss(view.operation.id)}
        onRetry={(url) => void retry(view.operation.id, url)}
      />
    )),
  ].filter((notice) => notice !== null);

  return (
    <SettingsPageContainer>
      <SettingsSection
        id="skills"
        title={gt`Skills`}
        description={
          <T>
            Instructions and scripts agents load when a task calls for them. Installed skills stay
            on this machine.
          </T>
        }
        headerAction={
          <span className="flex items-center gap-2">
            {isPrimary && !projectScoped ? (
              <FleetScopeMarker settingKeys={["disabledSkills"]} />
            ) : null}
            {skills.canManage ? (
              <Button size="sm" variant="outline" onClick={() => setInstallOpen(true)}>
                <PlusIcon aria-hidden />
                <T>Install skill</T>
              </Button>
            ) : null}
          </span>
        }
        variant={notices.length === 0 ? "plain" : "grouped"}
      >
        {notices}
      </SettingsSection>
      {skills.state === null ? (
        <SettingsSection id="skills-list" title={gt`Skills`} hideTitle>
          {skills.error === null ? (
            <SettingsRow
              title={
                <span className="inline-flex items-center gap-2">
                  <Spinner size="sm" tone="muted" />
                  <T>Checking skills…</T>
                </span>
              }
              role="status"
              aria-live="polite"
              aria-busy="true"
            />
          ) : (
            <SettingsRow
              title={<T>Couldn't load skills</T>}
              description={<span role="alert">{skills.error}</span>}
              control={
                <Button variant="outline" size="sm" onClick={() => skills.refresh()}>
                  <T>Try again</T>
                </Button>
              }
            />
          )}
        </SettingsSection>
      ) : entries.length === 0 ? (
        <SettingsSection id="skills-list" title={gt`Skills`} hideTitle>
          <SettingsRow title={<T>No skills on this machine yet</T>} />
        </SettingsSection>
      ) : (
        skillGroups(entries, toggles).map((group) => (
          <SettingsSection
            key={group.source}
            id={`skills-${group.source}`}
            title={m(group.label)}
            description={m(group.description)}
          >
            {group.rows.map((row) => (
              <SkillRowView
                key={row.entry.name}
                row={row}
                canToggle={canToggle}
                canDelete={skills.canManage}
                removing={removing.has(row.entry.name)}
                onToggle={(enabled) => void toggle(row.entry.name, enabled)}
                onDismissFailure={() =>
                  setToggles((current) => dismissToggle(current, row.entry.name))
                }
                onView={() => void view(row.entry.name)}
                onDelete={() => setDeleting({ name: row.entry.name, busy: false })}
              />
            ))}
          </SettingsSection>
        ))
      )}
      <InstallSkillDialog
        open={installOpen}
        onOpenChange={setInstallOpen}
        environmentId={environmentId}
        onInstall={install}
      />
      <SkillDetailsDialog
        details={details}
        environmentId={environmentId}
        onClose={() => {
          detailRequests.current++;
          setDetails(null);
        }}
        readFile={skills.readFile}
      />
      <AlertDialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (!open && deleting?.busy !== true) setDeleting(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>{gt`Delete ${{ name: deleting?.name ?? "" }}?`}</AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                Agents on this machine stop getting it and its files are removed. Install it again
                to get it back.
              </T>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose
              disabled={deleting?.busy === true}
              render={<Button variant="outline" disabled={deleting?.busy === true} />}
            >
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              variant="destructive"
              disabled={deleting?.busy === true}
              onClick={() => {
                if (deleting !== null) void remove(deleting.name);
              }}
            >
              {deleting?.busy === true ? <Spinner size="sm" /> : null}
              <T>Delete</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </SettingsPageContainer>
  );
}

function SkillRowView({
  row,
  canToggle,
  canDelete,
  removing,
  onToggle,
  onDismissFailure,
  onView,
  onDelete,
}: {
  readonly row: SkillRow;
  readonly canToggle: boolean;
  readonly canDelete: boolean;
  readonly removing: boolean;
  readonly onToggle: (enabled: boolean) => void;
  readonly onDismissFailure: () => void;
  readonly onView: () => void;
  readonly onDelete: () => void;
}) {
  const gt = useGT();
  const { entry } = row;
  return (
    <SettingsRow
      title={entry.name}
      description={
        <>
          {entry.description === undefined ? null : <span>{entry.description}</span>}
          {row.failure === null ? null : (
            <span role="alert" className="mt-1 flex items-center gap-2 text-destructive">
              <span>{gt`Couldn't save: ${{ reason: row.failure }}`}</span>
              <Button variant="ghost" size="compact" onClick={onDismissFailure}>
                <T>Dismiss</T>
              </Button>
            </span>
          )}
        </>
      }
      control={
        <span className="flex items-center gap-2">
          <Switch
            checked={row.enabled}
            disabled={!canToggle || row.pending || removing}
            aria-label={gt`Use ${{ name: entry.name }}`}
            onCheckedChange={(checked) => onToggle(checked)}
          />
          <Button variant="ghost" size="sm" onClick={onView}>
            <T>View</T>
          </Button>
          {canDelete && entry.source === "custom" && entry.removable ? (
            <Button variant="ghost" size="sm" disabled={removing} onClick={onDelete}>
              <T>Delete…</T>
            </Button>
          ) : null}
        </span>
      }
    />
  );
}

function OperationRow({
  view,
  onDismiss,
  onRetry,
}: {
  readonly view: SkillOperationView;
  readonly onDismiss: () => void;
  readonly onRetry: (url: string) => void;
}) {
  const gt = useGT();
  const { operation, started } = view;
  const running = operation.state === "pending" || operation.state === "running";
  const failed = operation.state === "failed";
  const name = operation.name;
  const title =
    operation.kind === "remove"
      ? running
        ? gt`Deleting ${{ name: name ?? "" }}…`
        : gt`Couldn't delete ${{ name: name ?? "" }}`
      : running
        ? name === null
          ? gt`Installing a skill…`
          : gt`Installing ${{ name }}…`
        : operation.state === "succeeded"
          ? name === null
            ? gt`Installed the skill`
            : gt`Installed ${{ name }}`
          : name === null
            ? gt`Couldn't install the skill`
            : gt`Couldn't install ${{ name }}`;
  return (
    <SettingsRow
      role={running ? "status" : failed ? "alert" : undefined}
      title={
        <span className="inline-flex items-center gap-2">
          {running ? <Spinner size="sm" tone="muted" /> : null}
          {title}
        </span>
      }
      description={
        failed ? (
          <>
            {operation.message === null ? null : <span>{operation.message}</span>}
            {operation.kind === "install" && started?.kind === "upload" ? (
              <span className="block">
                <T>Choose the file again to retry.</T>
              </span>
            ) : null}
          </>
        ) : undefined
      }
      control={
        running ? undefined : (
          <span className="flex items-center gap-2">
            {failed && started?.kind === "link" ? (
              <Button variant="outline" size="sm" onClick={() => onRetry(started.url)}>
                <T>Retry</T>
              </Button>
            ) : null}
            <Button variant="ghost" size="sm" onClick={onDismiss}>
              <T>Dismiss</T>
            </Button>
          </span>
        )
      }
    />
  );
}
