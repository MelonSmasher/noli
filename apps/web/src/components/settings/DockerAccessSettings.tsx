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
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsRow, SettingsSection } from "./settingsLayout";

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
const RULE_ORDER = Object.keys(RULES) as ReadonlyArray<DockerPolicyRule>;

const MODE_LABELS = {
  ask: msg({ context: "Docker rule: ask the user in the thread" })`Ask`,
  allow: msg({ context: "Docker rule: allow without asking" })`Allow`,
  refuse: msg({ context: "Docker rule: refuse the request" })`Refuse`,
} as const;
const MODES = ["ask", "allow", "refuse"] as const;
/** The project select's value for a rule the project leaves to the machine. */
const INHERIT = "inherit";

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

function ModeSelect({
  value,
  inherited,
  disabled,
  label,
  onChange,
}: {
  readonly value: DockerRuleMode | undefined;
  /** At project scope: the machine's mode, offered as Inherit. */
  readonly inherited?: DockerRuleMode;
  readonly disabled: boolean;
  readonly label: string;
  readonly onChange: (mode: DockerRuleMode | undefined) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const inheritLabel =
    inherited === undefined ? "" : gt`Like this machine: ${{ mode: m(MODE_LABELS[inherited]) }}`;
  return (
    <Select
      value={value ?? INHERIT}
      disabled={disabled}
      onValueChange={(next) => {
        if (next === INHERIT) onChange(undefined);
        const mode = MODES.find((candidate) => candidate === next);
        if (mode !== undefined) onChange(mode);
      }}
    >
      <SelectTrigger size="sm" aria-label={label}>
        <SelectValue>{value === undefined ? inheritLabel : m(MODE_LABELS[value])}</SelectValue>
      </SelectTrigger>
      <SelectPopup align="end" alignItemWithTrigger={false}>
        {inherited !== undefined ? <SelectItem value={INHERIT}>{inheritLabel}</SelectItem> : null}
        {MODES.map((mode) => (
          <SelectItem key={mode} value={mode}>
            {m(MODE_LABELS[mode])}
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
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
    const { [projectId]: _previous, ...others } = policy.projects;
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
    const { [rule]: _previous, ...rules } = project.rules;
    writeProject({ ...project, rules: mode === undefined ? rules : { ...rules, [rule]: mode } });
  };

  return (
    <SettingsSection
      id="docker-access"
      title={gt`Agent access`}
      description={
        project === null
          ? gt`What Noli does when an agent's Docker request goes beyond an ordinary container: ask you in the thread, allow it, or refuse it. In Full access threads, Ask allows.`
          : gt`This project's rules. One left on Like this machine follows the machine's.`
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
          description={gt`Each thread gets its own socket, which checks what it asks for against these rules. Off: no agent gets a socket from Noli.`}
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
      {RULE_ORDER.map((rule) => (
        <SettingsRow
          key={rule}
          title={m(RULES[rule].title)}
          description={m(RULES[rule].description)}
          control={
            <ModeSelect
              value={project === null ? policy.rules[rule] : project.rules[rule]}
              {...(project === null ? {} : { inherited: policy.rules[rule] })}
              disabled={!canWrite}
              label={m(RULES[rule].title)}
              onChange={(mode) => setRule(rule, mode)}
            />
          }
        />
      ))}
      {project === null ? (
        <ProjectsWithEntries environmentId={environmentId} policy={policy} />
      ) : (
        <>
          {project.allowedBindRoots.length > 0 ? (
            <SettingsRow
              title={gt`Folders agents may mount`}
              description={gt`Allowed for this project besides its folder and its threads' worktrees. A Refuse rule above still wins.`}
            >
              <ul className="flex flex-col gap-1 pb-2">
                {project.allowedBindRoots.map((root) => (
                  <li key={root} className="flex min-w-0 items-center gap-3">
                    <code className="min-w-0 flex-1 truncate font-chrome text-xs text-foreground">
                      {root}
                    </code>
                    <Button
                      size="xs"
                      variant="outline"
                      disabled={!canWrite}
                      aria-label={gt`Remove ${{ folder: root }}`}
                      onClick={() =>
                        writeProject({
                          ...project,
                          allowedBindRoots: project.allowedBindRoots.filter(
                            (entry) => entry !== root,
                          ),
                        })
                      }
                    >
                      <T>Remove</T>
                    </Button>
                  </li>
                ))}
              </ul>
            </SettingsRow>
          ) : null}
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
