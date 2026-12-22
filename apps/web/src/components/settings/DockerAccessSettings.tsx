import { useAtomValue } from "@effect/atom-react";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import {
  AuthAccessWriteScope,
  type DockerPolicy,
  type DockerPolicyRule,
  type DockerProjectPolicy,
  type DockerRuleMode,
  type EnvironmentId,
  type ProjectId,
} from "@noli/contracts";
import { msg, T, useGT, useMessages } from "gt-react";
import { useState } from "react";

import { serverEnvironment } from "../../state/server";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingResetButton, SettingsRow, SettingsSection } from "./settingsLayout";

const RULES = {
  privileged: {
    title: msg("Privileged containers"),
    description: msg("Every capability and this machine's devices, close to root on the host."),
  },
  capabilities: {
    title: msg("Added capabilities"),
    description: msg("Linux capabilities beyond Docker's defaults."),
  },
  securityOptions: {
    title: msg("Unconfined security options"),
    description: msg("Turning off seccomp, AppArmor or SELinux for a container."),
  },
  devices: {
    title: msg("Host devices"),
    description: msg("Devices from this machine passed into a container."),
  },
  gpus: {
    title: msg("GPUs"),
    description: msg("GPUs passed into a container."),
  },
  sysctls: {
    title: msg("Kernel parameters"),
    description: msg("Sysctls set on a container."),
  },
  hostNamespaces: {
    title: msg("Host namespaces"),
    description: msg(
      "Sharing this machine's network, processes, IPC, users, host name or cgroups.",
    ),
  },
  bindMounts: {
    title: msg("Folders outside the project"),
    description: msg("Bind mounts from outside the thread's worktree and the project's folder."),
  },
  volumeDrivers: {
    title: msg("Volume drivers and options"),
    description: msg(
      "Volumes with a driver other than local, or with driver options, which can mount any folder on this machine.",
    ),
  },
  publishedPorts: {
    title: msg("Ports open to the network"),
    description: msg(
      "Ports published on an address other than loopback, on a machine other hosts can reach.",
    ),
  },
} satisfies Record<DockerPolicyRule, { readonly title: string; readonly description: string }>;
/** Opus's two groups: rules that reach into the host, then rules that reach files and network. */
const RULE_GROUPS = [
  {
    id: "machine",
    title: msg("Reaching into this machine"),
    rules: [
      "privileged",
      "hostNamespaces",
      "capabilities",
      "securityOptions",
      "devices",
      "gpus",
      "sysctls",
    ],
  },
  {
    id: "files",
    title: msg("Reaching your files and network"),
    rules: ["bindMounts", "volumeDrivers", "publishedPorts"],
  },
] as const satisfies ReadonlyArray<{
  readonly id: string;
  readonly title: string;
  readonly rules: ReadonlyArray<DockerPolicyRule>;
}>;

const MODE_LABELS = {
  ask: msg({ context: "Docker rule: ask the user in the thread" })`Ask`,
  allow: msg({ context: "Docker rule: allow without asking" })`Allow`,
  refuse: msg({ context: "Docker rule: refuse the request" })`Refuse`,
} as const;
const MODES = ["ask", "allow", "refuse"] as const;

// Out of the component: the React Compiler cannot compile a computed key in a destructuring pattern.
function withoutKey<T extends object, K extends keyof T>(record: T, key: K): Omit<T, K> {
  const { [key]: _removed, ...rest } = record;
  return rest;
}

const isDefaultProject = (project: DockerProjectPolicy) =>
  Object.keys(project.rules).length === 0 &&
  project.allowedBindRoots.length === 0 &&
  !project.agentProjectScope &&
  !project.codexDockerApprovals;

const EMPTY_PROJECT: DockerProjectPolicy = {
  rules: {},
  allowedBindRoots: [],
  agentProjectScope: false,
  codexDockerApprovals: false,
};

/**
 * The machine's `dockerPolicy`, shown at once as changed and saved whole. Until the setting this
 * client last saw changes, the pending value stands; a failed save drops it and says why.
 */
function useDockerPolicy(environmentId: EnvironmentId) {
  const m = useMessages();
  const saved = useAtomValue(
    serverEnvironment.settingsValueAtom(environmentId),
    (settings) => settings?.dockerPolicy ?? null,
  );
  const canWrite = useEnvironmentScope(environmentId, AuthAccessWriteScope);
  const save = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const [pending, setPending] = useState<{
    readonly base: DockerPolicy | null;
    readonly policy: DockerPolicy;
  } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const policy = pending !== null && pending.base === saved ? pending.policy : saved;

  const write = async (next: DockerPolicy) => {
    if (!canWrite) return;
    const entry = { base: saved, policy: next };
    setPending(entry);
    setError(null);
    const result = await save({ environmentId, input: { patch: { dockerPolicy: next } } });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      setPending((current) => (current === entry ? null : current));
      const failure = squashAtomCommandFailure(result);
      setError(
        failure instanceof Error
          ? failure.message
          : m(msg("Docker access could not be saved. The previous rules still apply.")),
      );
    }
  };
  return { policy, canWrite, write, error };
}

/**
 * Ask, Allow or Refuse as three keys. At project scope a rule the project leaves alone latches
 * nothing and outlines the machine's value; Reset returns an overridden rule to it.
 */
function ModeSwitch({
  value,
  inherited,
  disabled,
  label,
  onChange,
}: {
  readonly value: DockerRuleMode | undefined;
  /** At project scope: the machine's mode, which an unset rule follows. */
  readonly inherited?: DockerRuleMode;
  readonly disabled: boolean;
  readonly label: string;
  readonly onChange: (mode: DockerRuleMode | undefined) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  return (
    <span className="flex items-center gap-1.5">
      {inherited !== undefined && value !== undefined && !disabled ? (
        <SettingResetButton
          ariaLabel={gt`Reset ${{ rule: label }} to this machine's rule`}
          tooltip={gt`Use this machine's rule: ${{ mode: m(MODE_LABELS[inherited]) }}`}
          onClick={() => onChange(undefined)}
        />
      ) : null}
      <ToggleGroup
        variant="latch"
        aria-label={label}
        disabled={disabled}
        value={value === undefined ? [] : [value]}
        onValueChange={(next) => {
          const mode = MODES.find((candidate) => candidate === next[0]);
          // Pressing the latched key again leaves it latched; Reset is the way back to inherit.
          if (mode !== undefined && mode !== value) onChange(mode);
        }}
      >
        {MODES.map((mode) => (
          <Toggle
            key={mode}
            value={mode}
            data-tone={mode}
            data-inherited={value === undefined && inherited === mode ? "" : undefined}
            aria-label={
              value === undefined && inherited === mode
                ? gt`${{ mode: m(MODE_LABELS[mode]) }}, this machine's rule`
                : undefined
            }
          >
            {m(MODE_LABELS[mode])}
          </Toggle>
        ))}
      </ToggleGroup>
    </span>
  );
}

/** "Always allow this folder" answers: each stays listed, with Remove as its way back. */
function AllowedFolders({
  roots,
  disabled,
  onRemove,
}: {
  readonly roots: ReadonlyArray<string>;
  readonly disabled: boolean;
  readonly onRemove: (root: string) => void;
}) {
  const gt = useGT();
  return (
    <div className="mt-2 mb-2 border-s-2 border-border ps-3">
      <p className="text-xs text-muted-foreground">
        <T>
          Folders agents may mount without asking, besides the project and its worktrees. Refuse on
          this rule still wins.
        </T>
      </p>
      <ul className="mt-1 flex flex-col">
        {roots.map((root) => (
          <li key={root} className="flex min-h-7 min-w-0 items-center gap-3">
            <code className="min-w-0 flex-1 truncate font-chrome text-xs text-foreground">
              {root}
            </code>
            <Button
              size="xs"
              variant="ghost"
              disabled={disabled}
              aria-label={gt`Remove ${{ folder: root }}`}
              onClick={() => onRemove(root)}
            >
              <T>Remove</T>
            </Button>
          </li>
        ))}
      </ul>
    </div>
  );
}

function ProjectsWithEntries({
  environmentId,
  policy,
}: {
  readonly environmentId: EnvironmentId;
  readonly policy: DockerPolicy;
}) {
  const gt = useGT();
  const { groups, search, selectScope } = useSettingsScope();
  const projects = Object.entries(policy.projects).flatMap(([projectId, project]) => {
    if (isDefaultProject(project)) return [];
    const group = groups.find((candidate) =>
      candidate.memberProjects.some(
        (member) => member.environmentId === environmentId && member.id === projectId,
      ),
    );
    return group === undefined ? [] : [{ projectId, project, group }];
  });
  if (projects.length === 0) return null;
  return (
    <SettingsRow
      title={gt`Projects with their own Docker access`}
      description={gt`Open a project to see or remove what it allows.`}
    >
      <ul className="flex flex-col gap-1 pb-2">
        {projects.map(({ projectId, project, group }) => (
          <li key={projectId} className="flex min-w-0 items-center gap-3">
            <span className="min-w-0 flex-1 truncate text-sm text-foreground">
              {group.displayName}
            </span>
            <span className="shrink-0 font-chrome text-xs text-muted-foreground">
              {[
                ...(Object.keys(project.rules).length > 0 ? [gt`rules`] : []),
                ...(project.allowedBindRoots.length > 0 ? [gt`folders`] : []),
                ...(project.agentProjectScope ? [gt`project resources`] : []),
                ...(project.codexDockerApprovals ? ["Codex"] : []),
              ].join(" · ")}
            </span>
            <Button
              size="xs"
              variant="outline"
              onClick={() =>
                selectScope({
                  project: group.projectKey,
                  ...(search.machine ? { machine: search.machine } : {}),
                })
              }
            >
              <T>Open</T>
            </Button>
          </li>
        ))}
      </ul>
    </SettingsRow>
  );
}

/**
 * What agents may do through the Docker socket Noli gives each thread on one machine: the machine's
 * rules, or one project's overrides and allowances.
 */
export function DockerAccessSettings({
  environmentId,
  projectId,
}: {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId | null;
}) {
  const gt = useGT();
  const m = useMessages();
  const { policy, canWrite, write, error } = useDockerPolicy(environmentId);
  if (policy === null) return null;
  const project = projectId === null ? null : (policy.projects[projectId] ?? EMPTY_PROJECT);
  const writeProject = (next: DockerProjectPolicy) => {
    if (projectId === null) return;
    const others = withoutKey(policy.projects, projectId);
    void write({
      ...policy,
      projects: isDefaultProject(next) ? others : { ...others, [projectId]: next },
    });
  };
  const setRule = (rule: DockerPolicyRule, mode: DockerRuleMode | undefined) => {
    if (project === null) {
      if (mode !== undefined) void write({ ...policy, rules: { ...policy.rules, [rule]: mode } });
      return;
    }
    const rules = withoutKey(project.rules, rule);
    writeProject({ ...project, rules: mode === undefined ? rules : { ...rules, [rule]: mode } });
  };

  return (
    <SettingsSection
      id="docker-access"
      title={gt`Agent access`}
      description={
        project === null
          ? gt`For requests beyond an ordinary container. Threads in Full access are never asked.`
          : gt`This project's rules. An outlined key is this machine's rule, which a rule follows until you choose another. Threads in Full access are never asked.`
      }
    >
      {!canWrite ? (
        <p className="px-3 py-2 text-xs text-muted-foreground sm:px-4">
          <T>
            Changing Docker access needs full access to this machine; change it on that machine.
          </T>
        </p>
      ) : null}
      {error !== null ? (
        <p role="alert" className="px-3 py-2 text-xs text-destructive-foreground sm:px-4">
          {error}
        </p>
      ) : null}
      {project === null ? (
        <SettingsRow
          title={gt`Give agents a Docker socket`}
          description={gt`Each thread gets its own, which checks every request against these rules.`}
          control={
            <Switch
              checked={policy.agentSockets}
              disabled={!canWrite}
              onCheckedChange={(checked) => void write({ ...policy, agentSockets: checked })}
              aria-label={gt`Give agents a Docker socket`}
            />
          }
        />
      ) : (
        <>
          {!policy.agentSockets ? (
            <p className="px-3 py-2 text-xs text-muted-foreground sm:px-4">
              <T>
                Agents get no Docker socket on this machine. Turn it on with All projects selected.
              </T>
            </p>
          ) : null}
          <SettingsRow
            title={gt`Agents may act on this project's resources`}
            description={gt`Not only their own thread's: containers, volumes and networks the project keeps.`}
            control={
              <Switch
                checked={project.agentProjectScope}
                disabled={!canWrite}
                onCheckedChange={(checked) =>
                  writeProject({ ...project, agentProjectScope: checked })
                }
                aria-label={gt`Agents may act on this project's resources`}
              />
            }
          />
        </>
      )}
      {RULE_GROUPS.map((group) => (
        <div key={group.id} role="group" aria-labelledby={`docker-rules-${group.id}`}>
          <h3
            id={`docker-rules-${group.id}`}
            className="px-3 pt-3 pb-1 font-chrome text-xs text-muted-foreground sm:px-4"
          >
            {m(group.title)}
          </h3>
          {group.rules.map((rule) => (
            <SettingsRow
              key={rule}
              title={m(RULES[rule].title)}
              description={m(RULES[rule].description)}
              control={
                <ModeSwitch
                  value={project === null ? policy.rules[rule] : project.rules[rule]}
                  {...(project === null ? {} : { inherited: policy.rules[rule] })}
                  disabled={!canWrite}
                  label={m(RULES[rule].title)}
                  onChange={(mode) => setRule(rule, mode)}
                />
              }
            >
              {rule === "bindMounts" && project !== null && project.allowedBindRoots.length > 0 ? (
                <AllowedFolders
                  roots={project.allowedBindRoots}
                  disabled={!canWrite}
                  onRemove={(root) =>
                    writeProject({
                      ...project,
                      allowedBindRoots: project.allowedBindRoots.filter((entry) => entry !== root),
                    })
                  }
                />
              ) : null}
            </SettingsRow>
          ))}
        </div>
      ))}
      {project === null ? (
        <ProjectsWithEntries environmentId={environmentId} policy={policy} />
      ) : (
        <>
          {project.codexDockerApprovals ? (
            <SettingsRow
              title={gt`Codex: Always for Docker in this project`}
              description={gt`Noli lets this project's Codex threads run Docker commands outside Codex's sandbox without asking, in Auto-accept edits. Each still goes through the thread's Docker socket.`}
              control={
                <Button
                  size="xs"
                  variant="outline"
                  disabled={!canWrite}
                  aria-label={gt`Remove Codex: Always for Docker in this project`}
                  onClick={() => writeProject({ ...project, codexDockerApprovals: false })}
                >
                  <T>Remove</T>
                </Button>
              }
            />
          ) : null}
        </>
      )}
    </SettingsSection>
  );
}
