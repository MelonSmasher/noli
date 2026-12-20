import {
  dockerDeletionFate,
  dockerFateKey,
  dockerFateRules,
  parseDockerFateKey,
  type DockerFate,
  type DockerFateKind,
} from "@noli/client-runtime/docker/fate";
import type { DockerCleanupRules } from "@noli/contracts";
import { resolveDockerCleanup } from "@noli/shared/projectSettings";
import { T, useGT } from "gt-react";

import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { dockerFateLabel } from "../docker/dockerFate";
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

/** Waits a select offers besides "with the thread" and "left to the project". */
const WAIT_DAYS = [7] as const;

function fateChoices(kind: DockerFateKind, current: DockerFate): ReadonlyArray<DockerFate> {
  const choices: Array<DockerFate> = [{ kind: "with-thread" }];
  if (kind === "volumes" || kind === "images") {
    for (const days of WAIT_DAYS) choices.push({ kind: "after", days });
  }
  choices.push({ kind: "project" });
  // A wait set another way (an API write) stays listed until it is changed.
  const key = dockerFateKey(current);
  return choices.some((choice) => dockerFateKey(choice) === key) ? choices : [...choices, current];
}

function kindTitle(kind: DockerFateKind, gt: Gt): string {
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

function kindDescription(kind: DockerFateKind, gt: Gt): string {
  switch (kind) {
    case "containers":
      return gt`A compose stack goes together.`;
    case "networks":
      return gt`Once no container is on them.`;
    case "volumes":
      return gt`Can hold data you want; the wait gives you time to mark one Keep.`;
    case "images":
      return gt`Only those the thread built or pulled, and only if nothing else uses them.`;
  }
}

function FateSelect({
  kind,
  fate,
  mixed,
  onChange,
}: {
  readonly kind: DockerFateKind;
  readonly fate: DockerFate;
  readonly mixed: boolean;
  readonly onChange: (fate: DockerFate) => void;
}) {
  const gt = useGT();
  const current = dockerFateKey(fate);
  return (
    <Select
      value={mixed ? null : current}
      onValueChange={(next) => {
        // While mixed, the first machine's value is a change for the others.
        if (next === null || (!mixed && next === current)) return;
        const parsed = parseDockerFateKey(next);
        if (parsed !== null) onChange(parsed);
      }}
    >
      <SelectTrigger size="sm" aria-label={kindTitle(kind, gt)}>
        <SelectValue>{mixed ? gt`Mixed` : dockerFateLabel(fate, gt)}</SelectValue>
      </SelectTrigger>
      <SelectPopup align="end" alignItemWithTrigger={false}>
        {fateChoices(kind, fate).map((choice) => (
          <SelectItem key={dockerFateKey(choice)} value={dockerFateKey(choice)}>
            {dockerFateLabel(choice, gt)}
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
  );
}

const FATE_KINDS: ReadonlyArray<DockerFateKind> = ["containers", "networks", "volumes", "images"];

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
    <SettingsSection
      id="docker-cleanup"
      title={gt`When a thread is deleted`}
      description={gt`Anything marked Keep moves to its project instead.`}
    >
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
      {showRules ? (
        <>
          {FATE_KINDS.map((kind) => {
            const fate = dockerDeletionFate(rules, kind);
            const fateMixed = targets.some(
              (entry) =>
                dockerFateKey(
                  dockerDeletionFate(resolveDockerCleanup(entry.settings, null), kind),
                ) !== dockerFateKey(fate),
            );
            return (
              <SettingsRow
                key={kind}
                title={kindTitle(kind, gt)}
                description={kindDescription(kind, gt)}
                status={fateMixed ? gt`Mixed across selected machines` : undefined}
                serverScoped={!isProjectScope}
                control={
                  <FateSelect
                    kind={kind}
                    fate={fate}
                    mixed={fateMixed}
                    onChange={(next) => update(dockerFateRules(kind, next))}
                  />
                }
              />
            );
          })}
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
