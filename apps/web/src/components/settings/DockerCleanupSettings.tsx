import type { DockerCleanupRules, DockerRemovalDelayDays } from "@noli/contracts";
import { resolveDockerCleanup } from "@noli/shared/projectSettings";
import { T, useGT } from "gt-react";

import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import type { ScopedSettingsTarget } from "./scopedSettings";
import { SettingsScopeNotice } from "./SettingsScopeNotice";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsRow, SettingsSection } from "./settingsLayout";
import {
  useClearScopedSettings,
  useScopedSettings,
  useUpdateScopedSettings,
} from "./useScopedSettings";

type Gt = ReturnType<typeof useGT>;
type Kind = "containers" | "networks" | "volumes" | "images";

/** The settings page offers exactly these: off, right away and after 7 days. */
const DELAY_CHOICES = ["off", "0", "7"] as const;

function delayLabel(days: DockerRemovalDelayDays, gt: Gt): string {
  if (days === null) return gt({ context: "setting value" })`Off`;
  if (days === 0) return gt`Right away`;
  return gt`After ${{ days }} days`;
}

function kindLabel(kind: Kind, gt: Gt): string {
  switch (kind) {
    case "containers":
      return gt`Containers`;
    case "networks":
      return gt`Networks`;
    case "volumes":
      return gt`Volumes`;
    case "images":
      return gt`Images`;
  }
}

/**
 * The strip the rules draw: removed on delete, each waiting delay, and what moves to the project.
 * Without anything waiting it has no waiting column.
 */
function LifecycleStrip({ rules }: { readonly rules: DockerCleanupRules }) {
  const gt = useGT();
  const delays: ReadonlyArray<readonly [Kind, number | null]> = [
    ["containers", rules.containersOnDelete ? 0 : null],
    ["networks", rules.networksOnDelete ? 0 : null],
    ["volumes", rules.volumesOnDelete],
    ["images", rules.imagesOnDelete],
  ];
  const removed = delays.filter(([, days]) => days === 0).map(([kind]) => kindLabel(kind, gt));
  const waiting = [
    ...new Set(delays.flatMap(([, days]) => (days !== null && days > 0 ? [days] : []))),
  ]
    .toSorted((a, b) => a - b)
    .map((days) => ({
      days,
      kinds: delays.filter(([, each]) => each === days).map(([kind]) => kindLabel(kind, gt)),
    }));
  const moved = [
    ...delays.filter(([, days]) => days === null).map(([kind]) => kindLabel(kind, gt)),
    gt`Anything marked Keep`,
  ];
  const columns = [
    ...(removed.length > 0
      ? [{ key: "removed", label: gt`Removed on delete`, items: removed }]
      : []),
    ...waiting.map(({ days, kinds }) => ({
      key: `after-${days}`,
      label: delayLabel(days, gt),
      items: kinds,
    })),
    { key: "moved", label: gt`Moves to project`, items: moved },
  ];
  return (
    <div
      className="grid divide-x divide-border border-b border-border bg-card"
      style={{ gridTemplateColumns: `repeat(${columns.length}, minmax(0, 1fr))` }}
    >
      {columns.map((column) => (
        <div key={column.key} className="flex min-w-0 flex-col gap-1 px-3 py-2.5 sm:px-4">
          <span className="font-chrome text-xs text-muted-foreground">{column.label}</span>
          <span className="text-sm text-foreground">{column.items.join(", ")}</span>
        </div>
      ))}
    </div>
  );
}

function DelaySelect({
  label,
  value,
  mixed,
  onChange,
}: {
  readonly label: string;
  readonly value: DockerRemovalDelayDays;
  readonly mixed: boolean;
  readonly onChange: (value: DockerRemovalDelayDays) => void;
}) {
  const gt = useGT();
  const current = value === null ? "off" : String(value);
  return (
    <Select
      value={mixed ? null : current}
      onValueChange={(next) => {
        // While mixed, the first machine's value is a change for the others.
        if (next === null || (!mixed && next === current)) return;
        onChange(next === "off" ? null : Number(next));
      }}
    >
      <SelectTrigger size="sm" aria-label={label}>
        <SelectValue>{mixed ? gt`Mixed` : delayLabel(value, gt)}</SelectValue>
      </SelectTrigger>
      <SelectPopup align="end" alignItemWithTrigger={false}>
        {/* A value set another way (an API write) stays listed until it is changed. */}
        {[
          ...DELAY_CHOICES,
          ...(DELAY_CHOICES.some((choice) => choice === current) ? [] : [current]),
        ].map((choice) => (
          <SelectItem key={choice} value={choice}>
            {delayLabel(choice === "off" ? null : Number(choice), gt)}
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
  );
}

const projectMode = (entry: ScopedSettingsTarget | null) =>
  entry?.sources.dockerCleanup === "project"
    ? (entry.settings.dockerCleanup?.mode ?? "inherit")
    : "inherit";

/**
 * Settings › Agents › Docker: what happens to a thread's Docker resources when it is deleted or
 * archived, per machine, and per project as Inherit, Off or Custom like worktree cleanup.
 */
export function DockerCleanupSettings() {
  const gt = useGT();
  const { scope, connectedEnvironments, targets, target } = useSettingsScope();
  const scopedSettings = useScopedSettings();
  const updateSettings = useUpdateScopedSettings();
  const clearSettings = useClearScopedSettings();
  const isProjectScope = scope.kind === "project" || scope.kind === "checkout";
  const rules = resolveDockerCleanup(scopedSettings, null);
  const mode = projectMode(target);
  const mixedModes = targets.some((entry) => projectMode(entry) !== mode);
  const mixed = (key: keyof DockerCleanupRules) =>
    targets.some((entry) => resolveDockerCleanup(entry.settings, null)[key] !== rules[key]);
  const status = (key: keyof DockerCleanupRules) =>
    mixed(key) ? gt`Mixed across selected machines` : undefined;
  const update = (patch: Partial<DockerCleanupRules>) =>
    updateSettings({ dockerCleanup: { mode: "custom", rules: patch } });

  if (
    connectedEnvironments.some(
      (environment) => environment.serverConfig?.environment.capabilities.docker !== true,
    )
  ) {
    return (
      <SettingsSection id="docker-cleanup" title={gt`When a thread is deleted`} variant="plain">
        <SettingsScopeNotice inline target="all">
          {gt`Update the selected machines to set Docker deletion rules.`}
        </SettingsScopeNotice>
      </SettingsSection>
    );
  }

  const showRules = !isProjectScope || (!mixedModes && mode === "custom");
  return (
    <SettingsSection id="docker-cleanup" title={gt`When a thread is deleted`}>
      {isProjectScope ? (
        <SettingsRow
          title={gt`Docker cleanup`}
          description={
            mode === "off"
              ? gt`Every Docker resource of a deleted thread moves to this project, and archiving stops nothing.`
              : mode === "custom"
                ? gt`Use these rules for this project.`
                : gt`Use each machine's Docker deletion rules.`
          }
          serverScoped
          settingKeys={["dockerCleanup"]}
          mixed={mixedModes}
          control={
            <Select
              value={mixedModes ? null : mode}
              onValueChange={(next) => {
                if (next === "inherit") clearSettings(["dockerCleanup"]);
                else if (next === "off") updateSettings({ dockerCleanup: { mode: "off" } });
                else if (next === "custom")
                  updateSettings({ dockerCleanup: { mode: "custom", rules: {} } });
              }}
            >
              <SelectTrigger size="sm" aria-label={gt`Docker cleanup`}>
                <SelectValue>
                  {mixedModes
                    ? gt`Mixed`
                    : mode === "inherit"
                      ? gt`Inherit`
                      : mode === "off"
                        ? gt({ context: "setting value" })`Off`
                        : gt`Custom`}
                </SelectValue>
              </SelectTrigger>
              <SelectPopup align="end" alignItemWithTrigger={false}>
                <SelectItem value="inherit">
                  <T>Inherit</T>
                </SelectItem>
                <SelectItem value="off">{gt({ context: "setting value" })`Off`}</SelectItem>
                <SelectItem value="custom">
                  <T>Custom</T>
                </SelectItem>
              </SelectPopup>
            </Select>
          }
        />
      ) : null}
      {mixedModes ? null : <LifecycleStrip rules={rules} />}
      {showRules ? (
        <>
          <SettingsRow
            title={gt`Remove containers`}
            description={gt`A compose stack's containers are removed together.`}
            status={status("containersOnDelete")}
            serverScoped={!isProjectScope}
            control={
              <Switch
                aria-label={gt`Remove containers`}
                checked={rules.containersOnDelete}
                onCheckedChange={(containersOnDelete) => update({ containersOnDelete })}
              />
            }
          />
          <SettingsRow
            title={gt`Remove networks`}
            description={gt`Once no container uses them.`}
            status={status("networksOnDelete")}
            serverScoped={!isProjectScope}
            control={
              <Switch
                aria-label={gt`Remove networks`}
                checked={rules.networksOnDelete}
                onCheckedChange={(networksOnDelete) => update({ networksOnDelete })}
              />
            }
          />
          <SettingsRow
            title={gt`Remove volumes`}
            description={gt`Volumes can hold data you want. Waiting gives you time to mark one Keep.`}
            status={status("volumesOnDelete")}
            serverScoped={!isProjectScope}
            control={
              <DelaySelect
                label={gt`Remove volumes`}
                value={rules.volumesOnDelete}
                mixed={mixed("volumesOnDelete")}
                onChange={(volumesOnDelete) => update({ volumesOnDelete })}
              />
            }
          />
          <SettingsRow
            title={gt`Remove images`}
            description={gt`Only images the thread built or pulled, and only if nothing else uses them.`}
            status={status("imagesOnDelete")}
            serverScoped={!isProjectScope}
            control={
              <DelaySelect
                label={gt`Remove images`}
                value={rules.imagesOnDelete}
                mixed={mixed("imagesOnDelete")}
                onChange={(imagesOnDelete) => update({ imagesOnDelete })}
              />
            }
          />
          <SettingsRow
            title={gt`Stop containers when a thread is archived`}
            description={gt`Unarchiving starts the same containers again.`}
            status={status("stopOnArchive")}
            serverScoped={!isProjectScope}
            control={
              <Switch
                aria-label={gt`Stop containers when a thread is archived`}
                checked={rules.stopOnArchive}
                onCheckedChange={(stopOnArchive) => update({ stopOnArchive })}
              />
            }
          />
        </>
      ) : null}
    </SettingsSection>
  );
}
