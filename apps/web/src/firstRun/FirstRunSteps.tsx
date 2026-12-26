import { sourceControlInstallHintText } from "@noli/client-runtime/contract-labels";
import { ensureLocalApi } from "../localApi";
import { ForgeClientChoice } from "../components/settings/ExternalProfile";
import { type ReactNode, useState, useEffect, useEffectEvent, useRef } from "react";
import { sourceControlClients } from "@noli/client-runtime/source-control-clients";
import { Button } from "../components/ui/button";
import { CheckboxMark } from "../components/ui/checkbox";
import { AntigravityIcon, ClaudeCodeIcon, CodexIcon } from "../components/Icons";
import { NoliDotMark } from "../components/brand/NoliDotMark";
import { sourceControlEnvironment } from "../state/sourceControl";
import { sourceControlIcon } from "../sourceControlPresentation";
import {
  SourceControlProfiles,
  useSourceControlPickers,
} from "../components/settings/SourceControlSettings";
import { MeshMark } from "./SetupArtwork";
import { cn } from "../lib/utils";
import { useAtomValue } from "@effect/atom-react";
import {
  isProfileCliTool,
  sourceControlTool,
  type SourceControlProviderDiscoveryItem,
  type AccountRecord,
  type EnvironmentId,
  isManagedDriverAllowed,
  ProviderDriverKind,
  type ManagedToolKey,
  type ProviderInstanceId,
} from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { part, plural, useGT, useMessages } from "gt-react";

import { readLocalStorageValue, writeLocalStorageValue } from "../hooks/useLocalStorage";
import { meshStatusAtomFor } from "../mesh/state";
import { welcomeAgentState } from "../onboarding/welcomePage.logic";
import { accounts } from "../state/accounts";
import { useEnvironmentQuery } from "../state/query";
import { serverEnvironment } from "../state/server";
import { useEnvironments } from "../state/environments";
import { managedToolsStateAtom } from "../updates/useManagedTool";
import { AccountsStep } from "./AccountsStep";
import { ClientsStep, useClientInstalls } from "./ClientsStep";
import { FirstRunNote } from "./FirstRunLayout";
import {
  FIRST_RUN_HARNESSES,
  CLIENT_TOOL_ORDER,
  clientRows,
  harnessesToAdd,
  meshStep,
  NO_FIRST_RUN_CHOICES,
} from "./firstRunSteps.logic";
import { firstRunChoicesKey, StoredFirstRunChoices } from "./firstRunState";
import { useDescribeMeshState } from "../mesh/MeshPairingRows";
import { MeshStep } from "./MeshStep";
import { useWaitingFleetAccounts } from "./useWaitingFleetAccounts";

const NO_ACCOUNTS: ReadonlyArray<AccountRecord> = [];

const cliNames: Readonly<Record<string, string>> = {
  github: "gh",
  gitlab: "glab",
  "cursor-origin": "origin",
  forgejo: "fj / gt",
  gitcafe: "cafe",
  "azure-devops": "az + devops",
  "tanstack-source": "src",
};
const isForgeTool = (tool: ManagedToolKey) =>
  tool === "gh" || tool === "glab" || isProfileCliTool(tool);
type Step = "agents" | "providers" | "mesh" | "install" | "accounts";
function focusHeading(node: HTMLHeadingElement | null) {
  node?.focus();
}
function SetupTile({
  label,
  icon,
  detail,
  checked,
  toggle,
}: {
  label: string;
  icon: ReactNode;
  detail?: string | undefined;
  checked: boolean;
  toggle: (value: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      aria-label={label}
      onClick={() => toggle(!checked)}
      className={cn(
        "flex min-h-32 cursor-pointer flex-col items-center justify-center gap-3 rounded-md border px-2 py-4 text-center hover:border-primary focus-visible:outline-2 focus-visible:-outline-offset-4 focus-visible:outline-dotted focus-visible:outline-primary",
        checked ? "border-primary bg-accent" : "border-border bg-card",
      )}
    >
      {icon}
      <span className="flex items-center justify-center gap-2 text-sm font-medium">
        <CheckboxMark checked={checked} variant="contrast" />
        {label}
      </span>
      <span className="min-h-4 font-chrome text-xs text-muted-foreground">{detail}</span>
    </button>
  );
}
export function FirstRunSteps({
  environmentId,
  isPrimary,
  setupInstanceId,
  onImportSourceEnabled,
  children,
  label,
  reviewProjects,
  hasAccountsOrImport,
  onStart,
}: {
  readonly children?: ReactNode;
  readonly label?: string;
  readonly reviewProjects?: boolean;
  readonly hasAccountsOrImport?: boolean;
  readonly onStart?: () => void;
  readonly environmentId: EnvironmentId;
  readonly isPrimary: boolean;
  readonly setupInstanceId: ProviderInstanceId | undefined;
  // The project scan reads only agents that are on; a new Claude or Codex account can find more.
  readonly onImportSourceEnabled: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const pickers = useSourceControlPickers(environmentId);
  const serverConfig = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const providers = useAtomValue(serverEnvironment.providersValueAtom(environmentId));
  const meshStatus = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(isPrimary ? environmentId : null)),
    () => null,
  );
  const accountList =
    AsyncResult.getOrElse(useAtomValue(accounts.list({ environmentId, input: {} })), () => null)
      ?.accounts ?? NO_ACCOUNTS;
  const { environments } = useEnvironments();
  const managedTools =
    environments.find((environment) => environment.environmentId === environmentId)?.serverConfig
      ?.environment.capabilities.managedTools === true;
  const includeSourceControl =
    serverConfig?.environment?.capabilities.managedSourceControl === true;
  const toolsQuery = useEnvironmentQuery(
    managedTools ? managedToolsStateAtom(environmentId, includeSourceControl) : null,
    messages,
  );
  const tools = toolsQuery.data;
  const key = firstRunChoicesKey(environmentId);
  const [stored, setStored] = useState(() =>
    readLocalStorageValue(key, null, StoredFirstRunChoices),
  );
  const latestChoices = useRef(stored ?? NO_FIRST_RUN_CHOICES);
  const store = (next: NonNullable<typeof stored>) => {
    latestChoices.current = next;
    setStored(next);
    writeLocalStorageValue(key, next, null, StoredFirstRunChoices);
  };
  const choices = stored ?? NO_FIRST_RUN_CHOICES;

  const describeMesh = useDescribeMeshState();
  const mesh = meshStep(meshStatus, isPrimary, choices);
  const clients = clientRows(tools ?? null, accountList, choices);
  const toAdd = harnessesToAdd(providers, (driver) =>
    isManagedDriverAllowed(serverConfig?.managedPolicy, driver),
  );
  const waiting = useWaitingFleetAccounts(environmentId);
  const antigravityStarting = (providers ?? []).some(
    (provider) =>
      provider.driver === "antigravity" &&
      welcomeAgentState(provider, serverConfig?.settings) === "checking",
  );

  const [directSetup] = useState(() => !!setupInstanceId && !stored?.resumeAccounts);
  const [step, setStep] = useState<Step>(() =>
    setupInstanceId || reviewProjects || stored?.resumeAccounts ? "accounts" : "agents",
  );
  const stage =
    directSetup || reviewProjects ? "accounts" : step === "mesh" && !mesh ? "install" : step;
  const discovery = useEnvironmentQuery(
    stage === "agents" || reviewProjects || (stage === "accounts" && !stored?.providers?.length)
      ? null
      : sourceControlEnvironment.discovery({
          environmentId,
          input: serverConfig?.environment?.capabilities.sourceControlProfiles
            ? { includeSettingsStatus: true }
            : {},
        }),
    messages,
  );
  const items = discovery.data?.sourceControlProviders ?? [];
  const client =
    stored?.forgeClient ??
    (items.find((item) => item.kind === "forgejo")?.executable === "gt" ? "gt" : "fj");
  const selected = stored?.providers ?? [];
  const selectedProviders = items
    .filter((item) => selected.includes(item.kind))
    .map((item) => ({ ...item, ...item.clients?.find((c) => c.executable === client) }));
  const toolAllowed = (tool: ManagedToolKey) => {
    const driver =
      tool === "opencode" ? "opencode" : FIRST_RUN_HARNESSES.find((h) => h.tool === tool)?.driver;
    return (
      driver === undefined ||
      isManagedDriverAllowed(serverConfig?.managedPolicy, ProviderDriverKind.make(driver))
    );
  };
  const selectedClients = clients.flatMap((row) => {
    if (!isForgeTool(row.tool)) return row.selected && toolAllowed(row.tool) ? [row] : [];
    return choices.tools[row.tool] !== false &&
      selectedProviders.some((p) => sourceControlTool(p.kind, client) === row.tool)
      ? [{ ...row, selected: true }]
      : [];
  });
  const installedForges = selectedClients
    .filter((r) => isForgeTool(r.tool) && r.version)
    .map((r) => r.tool)
    .join(",");
  const previousForges = useRef(installedForges);
  const refreshDiscovery = useEffectEvent(discovery.refresh);
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- an installed CLI changes the server discovery result outside the settings window.
  useEffect(() => {
    if (stage !== "accounts") return;
    if (installedForges && previousForges.current !== installedForges) refreshDiscovery();
    previousForges.current = installedForges;
  }, [installedForges, stage, previousForges]);
  const installs = useClientInstalls({
    environmentId,
    rows: selectedClients,
    includeSourceControl,
  });
  const stages: Step[] = [
    "agents",
    "providers",
    ...(mesh ? ["mesh" as const] : []),
    "install",
    "accounts",
  ];
  const index = stages.indexOf(stage);
  const titles = {
    agents: gt`Agents`,
    providers: gt`Source control`,
    mesh: gt`Mesh`,
    install: gt`Install`,
    accounts: gt`Accounts`,
  };
  const heading = {
    agents: gt`Choose your agents`,
    providers: gt`Choose source control`,
    mesh: gt`Connect with Noli Mesh`,
    install: gt`Review your setup`,
    accounts: gt`Connect your accounts`,
  };
  const next = () => setStep(stages[index + 1] ?? "accounts");
  const update = (tool: ManagedToolKey, value: boolean) =>
    store({ ...choices, tools: { ...choices.tools, [tool]: value } });
  const waitingForTools = managedTools && !tools && !toolsQuery.error;
  const agentRows = clients.filter((row) => !isForgeTool(row.tool) && toolAllowed(row.tool));
  const agentCount = agentRows.filter((row) => row.selected).length;
  const unresolvedTools =
    stage === "install" && managedTools && (!tools || toolsQuery.error)
      ? CLIENT_TOOL_ORDER.filter((tool) =>
          isForgeTool(tool)
            ? (includeSourceControl || !isProfileCliTool(tool)) &&
              choices.tools[tool] !== false &&
              selected.some((kind) => sourceControlTool(kind, client) === tool)
            : choices.tools[tool] && toolAllowed(tool),
        )
      : [];
  const unresolvedChoices =
    (stage === "providers" || stage === "install") && selectedProviders.length < selected.length;
  const awaitingChoices = unresolvedChoices && discovery.isPending;
  const amount = installs.toInstall.length;
  const noSelection =
    !hasAccountsOrImport &&
    !toAdd.some((h) => clients.some((r) => r.tool === h.tool && r.version !== null)) &&
    !unresolvedTools.length &&
    !selectedClients.length &&
    !selected.length &&
    !waiting.length &&
    !providers?.some((p) => FIRST_RUN_HARNESSES.some((h) => h.driver === p.driver));
  const accountRows = toAdd.filter(
    (h) =>
      setupInstanceId === h.driver ||
      selectedClients.some((row) => row.tool === h.tool) ||
      clients.some((r) => r.tool === h.tool && r.version !== null) ||
      !managedTools,
  );
  function advance() {
    if (stage === "install") {
      if (noSelection && onStart) return onStart();
      pickers.enableNew(selectedProviders);
      if (installs.canMaintain) for (const row of installs.toInstall) void installs.install(row);
      store({ ...choices, resumeAccounts: true });
    } else if (stage === "mesh" && mesh?.phase === "off") {
      store({ ...choices, meshSkipped: true });
    }
    next();
  }
  function actionLabel() {
    if (stage === "install" && noSelection) return gt`Start Noli`;
    if (stage === "install" && amount && installs.canMaintain)
      return gt`${plural({ count: amount }, { one: part`Install ${{ count: amount }} tool`, other: part`Install ${{ count: amount }} tools` })}`;
    if (
      (stage === "providers" && !selected.length) ||
      (stage === "agents" && !agentCount) ||
      (stage === "mesh" && mesh?.phase === "off")
    )
      return gt`Skip`;
    return gt`Continue`;
  }
  if (reviewProjects) return <>{children}</>;
  return (
    <>
      {discovery.data?.settingsUnavailable ? (
        <p role="alert" className="mb-4 text-sm text-warning">
          {gt`Noli can’t read the server settings. Source control sign-ins are blocked until you fix the settings file and rescan.`}{" "}
          <Button size="xs" variant="outline" onClick={discovery.refresh}>{gt`Retry`}</Button>
        </p>
      ) : null}
      <ol
        aria-label={gt`Setup progress`}
        className="mb-9 flex items-center justify-between gap-2 font-chrome text-xs"
      >
        {stages.map((key, i) => (
          <li
            key={key}
            aria-current={key === stage ? "step" : undefined}
            className="flex items-center gap-1 last:flex-none sm:flex-1 sm:gap-3 sm:after:h-px sm:after:flex-1 sm:after:bg-border last:after:hidden"
          >
            <button
              type="button"
              disabled={i >= index || directSetup}
              onClick={() => {
                if (stage === "accounts") store({ ...choices, resumeAccounts: false });
                setStep(key);
              }}
              className="flex items-center gap-1.5"
              aria-label={titles[key]}
            >
              <span
                className={cn(
                  "grid size-6 place-items-center rounded-sm border",
                  i === index
                    ? "border-primary bg-primary text-primary-foreground"
                    : i < index
                      ? "text-success"
                      : "text-muted-foreground",
                )}
              >
                {i < index ? "✓" : i + 1}
              </span>
              <span className={i === index ? "" : "hidden sm:inline"}>{titles[key]}</span>
            </button>
          </li>
        ))}
      </ol>
      {stage !== "accounts" ? (
        <div className="mb-7 flex flex-col items-center gap-3 text-center">
          {stage === "mesh" ? <MeshMark /> : <NoliDotMark className="h-12 w-24" />}
          <h1
            key={stage}
            tabIndex={-1}
            ref={focusHeading}
            className="text-3xl font-semibold tracking-tight outline-none"
          >
            {heading[stage]}
          </h1>
          <p className="text-sm text-muted-foreground">
            {stage === "agents"
              ? gt`Select the coding agents you want to install.`
              : stage === "providers"
                ? gt`Choose the providers you use. You can connect accounts after installation.`
                : stage === "mesh"
                  ? gt`Use Noli across your machines on Tailscale.`
                  : label}
          </p>
        </div>
      ) : (
        <h1 tabIndex={-1} ref={focusHeading} className="mb-5 text-2xl font-semibold outline-none">
          {heading.accounts}
        </h1>
      )}
      {(stage === "agents" && managedTools && toolsQuery.error) || unresolvedTools.length > 0 ? (
        <div role="status" className="flex flex-wrap items-center gap-2 py-3 text-sm">
          {unresolvedTools.length > 0 ? (
            <span className="font-chrome">{unresolvedTools.join(", ")}</span>
          ) : null}
          {toolsQuery.error ?? gt`Checking for updates…`}
          {toolsQuery.error ? (
            <Button size="xs" variant="outline" onClick={toolsQuery.refresh}>{gt`Retry`}</Button>
          ) : null}
          {unresolvedTools.length > 0 ? (
            <Button
              size="xs"
              variant="outline"
              onClick={() =>
                store({
                  ...choices,
                  tools: {
                    ...choices.tools,
                    ...Object.fromEntries(unresolvedTools.map((tool) => [tool, false])),
                  },
                })
              }
            >{gt`Skip`}</Button>
          ) : null}
        </div>
      ) : null}
      {stage === "agents" && !agentRows.length && !toolsQuery.error ? (
        <p role="status">
          {waitingForTools ? gt`Checking for updates…` : gt`This connection cannot install tools.`}
        </p>
      ) : null}
      {stage === "agents" ? (
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {agentRows.map((row) => {
            const Icon =
              row.tool === "claude-code"
                ? ClaudeCodeIcon
                : row.tool === "codex"
                  ? CodexIcon
                  : row.tool === "antigravity"
                    ? AntigravityIcon
                    : null;
            return (
              <SetupTile
                key={row.tool}
                label={row.label}
                checked={row.selected}
                icon={
                  Icon ? (
                    <Icon className="size-10" />
                  ) : (
                    <svg aria-hidden className="size-10" viewBox="0 0 24 24">
                      <path
                        fill="currentColor"
                        fillRule="evenodd"
                        d="M22 24H2V0h20zM17 5H7v14h10z"
                      />
                    </svg>
                  )
                }
                detail={
                  row.accountCount
                    ? [
                        row.version ? gt`Installed` : null,
                        gt`Accounts · ${{ count: row.accountCount }}`,
                      ]
                        .filter(Boolean)
                        .join(" · ")
                    : row.version
                      ? gt`Installed`
                      : row.tool === "opencode"
                        ? gt`Custom endpoints`
                        : undefined
                }
                toggle={(value) => update(row.tool, value)}
              />
            );
          })}
        </div>
      ) : null}
      {stage === "providers" ? (
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {items.map((item) => {
            const definition = sourceControlClients.find(item.kind);
            if (!definition) return null;
            const Icon = sourceControlIcon(definition);
            const tool = sourceControlTool(item.kind, client);
            return (
              <SetupTile
                key={item.kind}
                label={item.label}
                checked={selected.includes(item.kind)}
                icon={<Icon className="size-10" />}
                detail={item.kind === "bitbucket" ? gt`API only` : cliNames[item.kind]}
                toggle={(value) =>
                  store({
                    ...choices,
                    tools: tool ? { ...choices.tools, [tool]: value } : choices.tools,
                    providers: value
                      ? [...selected, item.kind]
                      : selected.filter((k) => k !== item.kind),
                  })
                }
              />
            );
          })}
        </div>
      ) : null}
      {stage === "providers" && selectedProviders.some((item) => item.kind === "forgejo") ? (
        <ForgeClientChoice
          client={client}
          onChange={(client) =>
            store({
              ...choices,
              forgeClient: client,
              tools: { ...choices.tools, gt: client === "gt" },
            })
          }
        />
      ) : null}
      {stage !== "agents" && discovery.error ? (
        <div className="flex flex-wrap items-center gap-2" role="alert">
          {discovery.error}
          <Button variant="outline" size="xs" onClick={discovery.refresh}>{gt`Retry`}</Button>
        </div>
      ) : null}
      {unresolvedChoices && !awaitingChoices ? (
        <div className="flex flex-wrap items-center gap-2 text-sm" role="status">
          {gt`Some selected providers are unavailable.`}
          {!discovery.error ? (
            <Button variant="outline" size="xs" onClick={discovery.refresh}>{gt`Retry`}</Button>
          ) : null}
          <Button
            variant="outline"
            size="xs"
            onClick={() =>
              store({
                ...choices,
                providers: selectedProviders.map((p) => p.kind),
              })
            }
          >{gt`Skip unavailable providers`}</Button>
        </div>
      ) : null}
      {stage === "providers" && !items.length && !discovery.error ? (
        <p role="status">
          {discovery.isPending ? gt`Checking providers…` : gt`No providers available.`}
        </p>
      ) : null}
      {stage === "mesh" && mesh && meshStatus ? (
        <MeshStep
          status={meshStatus}
          phase={mesh.phase}
          skipped={mesh.skipped}
          onSkippedChange={(meshSkipped) => store({ ...latestChoices.current, meshSkipped })}
        />
      ) : null}
      {stage === "install" ? (
        <div className="divide-y divide-border">
          {selectedClients.map((row) => (
            <div key={row.tool} className="flex justify-between py-3 text-sm">
              {row.label}
              <span className="font-chrome text-xs">{row.version ?? installs.detailOf(row)}</span>
            </div>
          ))}
          {selectedProviders
            .filter((item) => !clients.some((r) => r.tool === sourceControlTool(item.kind, client)))
            .map((item) => (
              <ProviderInstallRow
                key={item.kind}
                item={item}
                client={client}
                onRefresh={discovery.refresh}
              />
            ))}
          {mesh ? (
            <div className="flex justify-between py-3 text-sm">
              {gt`Noli Mesh`}
              <span>
                {mesh.phase === "online"
                  ? gt`Connected`
                  : mesh.phase === "off" || !meshStatus
                    ? gt`Skipped`
                    : describeMesh(meshStatus)}
              </span>
            </div>
          ) : null}
          {awaitingChoices ? (
            <p role="status">{gt`Checking providers…`}</p>
          ) : noSelection ? (
            <p className="py-3">{gt`You can add agents and Git tools later in Settings.`}</p>
          ) : null}
        </div>
      ) : null}
      {stage === "agents" || stage === "providers" ? (
        <p
          aria-live="polite"
          className="mt-4 text-center font-chrome text-xs text-muted-foreground"
        >
          {gt`Selected`} · {stage === "agents" ? agentCount : selected.length}
        </p>
      ) : null}
      {stage === "accounts" ? (
        <>
          {!directSetup ? (
            <Button
              size="xs"
              variant="ghost"
              onClick={() => {
                store({ ...choices, resumeAccounts: false });
                setStep("install");
              }}
            >{gt`Back`}</Button>
          ) : null}
          <ClientsStep
            rows={selectedClients.filter((row) => !row.version || row.tool === "opencode")}
            installs={installs}
          />
          <AccountsStep
            environmentId={environmentId}
            toAdd={accountRows}
            waiting={waiting}
            setupDriver={setupInstanceId}
            onImportSourceEnabled={onImportSourceEnabled}
          />
          {antigravityStarting ? (
            <FirstRunNote>{gt`Starting Antigravity for the first time takes about a minute.`}</FirstRunNote>
          ) : null}
          {selectedProviders.length ? (
            <SourceControlProfiles
              environmentId={environmentId}
              initialClient={client}
              offered={pickers.control}
              items={selectedProviders}
              onRefresh={discovery.refresh}
            />
          ) : null}
          {children}
        </>
      ) : (
        <div className="mt-8 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-4">
          {index > 0 ? (
            <Button
              variant="ghost"
              onClick={() => setStep(stages[index - 1] ?? "agents")}
            >{gt`Back`}</Button>
          ) : (
            <span className="font-chrome text-xs">{label}</span>
          )}
          <Button
            disabled={
              (stage === "agents" && waitingForTools) ||
              unresolvedChoices ||
              unresolvedTools.length > 0
            }
            onClick={advance}
          >
            {actionLabel()}
          </Button>
        </div>
      )}
    </>
  );
}

function ProviderInstallRow({
  item,
  client,
  onRefresh,
}: {
  item: SourceControlProviderDiscoveryItem;
  client: "fj" | "gt";
  onRefresh: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const missing = item.status === "missing" && item.kind !== "bitbucket";
  const instructions =
    item.kind === "azure-devops"
      ? "https://learn.microsoft.com/cli/azure/install-azure-cli"
      : item.kind === "forgejo"
        ? client === "gt"
          ? "https://gitea.com/gitea/cli"
          : "https://codeberg.org/forgejo-contrib/forgejo-cli"
        : undefined;
  function status() {
    if (item.devopsExtension === false) return gt`Install Azure DevOps extension`;
    if (item.kind === "bitbucket") return gt`API only`;
    if (item.kind === "forgejo")
      return missing ? gt`${{ client }} · External install required` : client;
    return missing ? gt`External install required` : cliNames[item.kind];
  }
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 py-3 text-sm">
      {item.label}
      <span className="font-chrome text-xs">{status()}</span>
      {item.devopsExtension === false ? (
        <code className="w-full break-words text-xs text-muted-foreground">
          az extension add --name azure-devops
        </code>
      ) : missing ? (
        <p className="w-full wrap-anywhere text-xs text-muted-foreground">
          {sourceControlInstallHintText(item.installHint, messages)}
        </p>
      ) : null}
      {missing || item.devopsExtension === false ? (
        <div className="flex w-full flex-wrap items-center gap-2">
          {missing && instructions ? (
            <Button
              size="xs"
              variant="outline"
              onClick={() => void ensureLocalApi().shell.openExternal(instructions)}
            >
              {gt`Instructions`} ↗
            </Button>
          ) : null}
          <Button size="xs" variant="ghost" onClick={onRefresh}>{gt`Check again`}</Button>
        </div>
      ) : null}
    </div>
  );
}
