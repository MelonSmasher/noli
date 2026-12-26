import { FORGEJO_MACHINE_LOGIN } from "@noli/contracts";
import * as Hash from "effect/Hash";
import { ManagedSourceProfiles } from "./ManagedSourceProfiles";
import { useEnvironmentSettings } from "../../hooks/useSettings";
import { Input } from "../ui/input";
import { AsyncResult } from "effect/reactivity";
import { accounts } from "../../state/accounts";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { ExternalProfile, type ForgeClient } from "./ExternalProfile";
import { RefreshIcon } from "~/components/ui/refresh-icon";

import { useAtomValue } from "@effect/atom-react";
import { Link } from "@tanstack/react-router";
import * as Option from "effect/Option";
import { useState, type ReactNode } from "react";
import { textDirection } from "../../textDirection";
import type {
  EnvironmentId,
  ProjectId,
  SourceControlDiscoveryResult,
  SourceControlProviderAuth,
  SourceControlProviderDiscoveryItem,
  VcsDriverKind,
  VcsDiscoveryItem,
} from "@noli/contracts";
import { sourceControlTool, isProfileCliTool } from "@noli/contracts";
import { selectCheckoutAxis } from "./settingsScopeAxis";
import { useSettingsScope } from "./SettingsScopeContext";
import { ProjectDefaultsSettings } from "./ProjectDefaultsSettings";
import { useLiveRefresh } from "../../hooks/useLiveRefresh";
import { cn } from "../../lib/utils";
import { useEnvironmentQuery, useEnvironmentQueryIsNewer } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { sourceControlEnvironment, settingsDiscoveryInput } from "../../state/sourceControl";
import { useAtomCommand } from "../../state/use-atom-command";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";

import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "../ui/empty";
import { Skeleton } from "../ui/skeleton";
import { Switch } from "../ui/switch";
import { mSource, msg, T, useGT, useMessages, Var } from "gt-react";
import type { MessageResolver } from "../../i18n/messages";

import { GitIcon, JujutsuIcon, type Icon } from "../Icons";
import { IssueTrackerSettings } from "./IssueTrackerSettings";
import { ForgeAccountsSettings } from "./ForgeAccountsSettings";
import { SourceControlHostSettings } from "./SourceControlHostSettings";
import { SourceControlAccountSettings } from "./SourceControlAccountSettings";
import { SourceControlTokenSettings } from "./SourceControlTokenSettings";
import { RedactedAccount } from "./RedactedSensitiveText";
import { SourceControlWritingSettingsSection } from "./SourceControlWritingSettings";
import {
  SettingsPageContainer,
  SettingsSearchTarget,
  SettingsSection,
  useSettingsSearchTargetId,
} from "./settingsLayout";
import { useSearchableSetting, sourceControlHostSettingsSearchId } from "./settingsSearch";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";
import { sourceControlInstallHintText } from "@noli/client-runtime/contract-labels";
import { isSourceControlProviderOffered } from "@noli/client-runtime/operations/projects";
import { sourceControlClients } from "@noli/client-runtime/source-control-clients";
import { sourceControlIcon } from "~/sourceControlPresentation";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

const EMPTY_DISCOVERY_RESULT: SourceControlDiscoveryResult = {
  versionControlSystems: [],
  sourceControlProviders: [],
};

const VCS_ICONS: Partial<Record<VcsDriverKind, Icon>> = {
  git: GitIcon,
  jj: JujutsuIcon,
};

const SOURCE_CONTROL_SKELETON_ROWS = ["primary", "secondary"] as const;
function optionLabel(value: Option.Option<string>): string | null {
  return Option.getOrNull(value);
}

function isProviderDiscoveryItem(
  item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem,
): item is SourceControlProviderDiscoveryItem {
  return "auth" in item;
}

function isVcsNotReady(item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem): boolean {
  return !isProviderDiscoveryItem(item) && !item.implemented;
}

function authPresentation(
  auth: SourceControlProviderAuth,
  resolve: MessageResolver = mSource,
): {
  readonly label: string;
  readonly badge: "secondary" | null;
} {
  if (auth.status === "authenticated") {
    return { label: resolve(msg("Authenticated")), badge: null };
  }
  if (auth.status === "unauthenticated") {
    return { label: resolve(msg("Not authenticated")), badge: "secondary" };
  }
  return { label: resolve(msg("Status unknown")), badge: null };
}

function itemStatusDot(item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem): string {
  if (isVcsNotReady(item)) return "bg-muted-foreground/35";
  if (isProviderDiscoveryItem(item)) {
    return item.status === "available" && item.auth.status === "authenticated"
      ? "bg-success"
      : "bg-muted-foreground/35";
  }
  if (item.status !== "available") return "bg-warning";
  return "bg-success";
}

function sourceControlItemIcon(
  item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem,
): ReactNode {
  const host = isProviderDiscoveryItem(item) ? sourceControlClients.find(item.kind) : undefined;
  const Icon = isProviderDiscoveryItem(item)
    ? host && sourceControlIcon(host)
    : VCS_ICONS[item.kind];
  return Icon ? <Icon className="size-4.5 text-foreground/80" aria-hidden /> : null;
}

function SourceControlItemMark({
  item,
  hideStatus = false,
}: {
  readonly hideStatus?: boolean;
  readonly item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem;
}) {
  const dotClassName = itemStatusDot(item);
  const icon = sourceControlItemIcon(item);

  if (hideStatus) return icon;
  if (!icon) {
    return <span className={cn("size-2 shrink-0 rounded-full", dotClassName)} aria-hidden />;
  }

  return (
    <span className="relative inline-flex size-5 shrink-0 items-center justify-center">
      {icon}
      <span
        className={cn(
          "pointer-events-none absolute -left-0.5 -top-0.5 size-2 rounded-full ring-2 ring-background",
          dotClassName,
        )}
        aria-hidden
      />
    </span>
  );
}

function itemSummary({
  item,
  auth,
  authAccount,
  resolve,
}: {
  readonly item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem;
  readonly auth: SourceControlProviderAuth | null;
  readonly authAccount: string | null;
  readonly resolve: MessageResolver;
}) {
  const installHint = sourceControlInstallHintText(item.installHint, resolve);
  if (isVcsNotReady(item)) {
    return (
      <span>
        <T>
          Support for <Var>{item.label}</Var> is coming soon.
        </T>
      </span>
    );
  }

  if (item.status !== "available") {
    return (
      <span>
        <T>
          Not available on this server: <Var>{installHint}</Var>
        </T>
      </span>
    );
  }

  if (auth) {
    if (auth.status === "authenticated") {
      const authDetail = optionLabel(auth.detail);
      return (
        <>
          {authAccount ? (
            <span>
              <T>
                Authenticated as{" "}
                <Var>
                  <RedactedAccount account={authAccount} />
                </Var>
              </T>
            </span>
          ) : (
            <span>
              <T>Authenticated</T>
            </span>
          )}
          {authDetail ? <span>· {authDetail}</span> : null}
        </>
      );
    }

    if (!item.executable && auth.status === "unauthenticated") {
      return (
        <span>
          <T>
            Available. <Var>{installHint}</Var>
          </T>
        </span>
      );
    }

    if (auth.status === "unauthenticated" && auth.accounts?.some((entry) => entry.authenticated)) {
      return (
        <span>
          {optionLabel(auth.detail) ?? (
            <T>
              Every <Var>{item.label}</Var> host is turned off.
            </T>
          )}
        </span>
      );
    }

    if (auth.status === "unauthenticated") {
      return (
        <span>
          <T>
            <Var>{item.label}</Var> is not authenticated on this server. Sign in or configure
            credentials using the{" "}
            <code className="rounded bg-muted px-1 py-px text-2xs">
              <Var>{item.executable}</Var>
            </code>{" "}
            tool on the server host to enable change request features.
          </T>
        </span>
      );
    }
    const authDetail = optionLabel(auth.detail);
    return (
      <span>
        <T>
          Could not verify <Var>{item.label}</Var>. <Var>{authDetail ?? installHint}</Var>
        </T>
      </span>
    );
  }

  return (
    <span>
      <T>Available</T>
    </span>
  );
}

function DiscoveryItemRow({
  item,
  overrideLabel,
  hideDiscoveryAuth = false,
  installMachine,
  offered,
  children,
}: {
  readonly item: VcsDiscoveryItem | SourceControlProviderDiscoveryItem;
  readonly overrideLabel?: string | undefined;
  readonly hideDiscoveryAuth?: boolean;
  readonly installMachine?: EnvironmentId | undefined;
  /** A provider's switch chooses whether the project pickers offer it; a VCS switch only reports. */
  readonly offered?: {
    readonly checked: boolean;
    readonly disabled: boolean;
    readonly onChange: (checked: boolean) => void;
  };
  readonly children?: ReactNode;
}) {
  const messages = useMessages();
  const gt = useGT();
  const version = optionLabel(item.version);
  const auth =
    !hideDiscoveryAuth && !overrideLabel && isProviderDiscoveryItem(item) ? item.auth : null;
  const authStatus = auth ? authPresentation(auth, messages) : null;
  const authAccount = auth ? optionLabel(auth.account) : null;
  return (
    <div
      className={cn(
        "first:rounded-t-xl last:rounded-b-xl transition-colors hover:bg-muted/20",
        isVcsNotReady(item) && "opacity-80",
      )}
    >
      <div className="px-3 py-3 sm:px-4">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <SourceControlItemMark
                item={item}
                hideStatus={hideDiscoveryAuth || !!overrideLabel}
              />
              <span className="truncate text-sm font-medium text-foreground">{item.label}</span>
              {version ? <code className="text-xs text-muted-foreground">{version}</code> : null}
              {isVcsNotReady(item) ? (
                <Badge variant="warning" size="sm">
                  <T>Coming Soon</T>
                </Badge>
              ) : null}
              {authStatus?.badge ? (
                <Badge variant={authStatus.badge} size="sm">
                  {authStatus.label}
                </Badge>
              ) : null}
            </div>
            <p className="flex min-w-0 flex-wrap items-center gap-x-1 text-xs leading-normal text-muted-foreground/80">
              {overrideLabel ? (
                <>
                  {gt`Project override`} · {overrideLabel}
                </>
              ) : (
                itemSummary({ item, auth, authAccount, resolve: messages })
              )}
            </p>
          </div>
          <div className="flex w-full shrink-0 items-center gap-2 sm:w-auto sm:justify-end">
            {offered &&
            installMachine &&
            (item.status === "missing" ||
              (isProviderDiscoveryItem(item) && item.cliInstalled === false)) ? (
              <Button
                size="xs"
                variant="outline"
                render={
                  <Link
                    to="/settings/about"
                    hash="managed-tools"
                    search={{ machine: installMachine }}
                  />
                }
              >
                <T context="verb, installs a tool">Install</T>
              </Button>
            ) : null}
            {offered ? (
              <>
                {" "}
                <span className="font-chrome text-xs">
                  <T>Show in pickers</T>
                </span>
                <SharedTooltipTrigger
                  render={
                    <Switch
                      checked={offered.checked}
                      disabled={offered.disabled}
                      onCheckedChange={offered.onChange}
                      aria-label={gt`Offer ${{ label: item.label }} when adding or publishing a project`}
                    />
                  }
                  label={
                    <>
                      <T>Offer when adding or publishing a project</T>
                    </>
                  }
                />
              </>
            ) : !isProviderDiscoveryItem(item) && !isVcsNotReady(item) ? (
              <Switch
                checked={item.status === "available"}
                disabled
                aria-label={gt`${{ label: item.label }} availability`}
              />
            ) : null}
          </div>
        </div>
      </div>

      {children ? <div className="space-y-4 px-3 pb-4">{children}</div> : null}
    </div>
  );
}

function SourceControlSectionSkeleton({
  title,
  headerAction,
}: {
  readonly title: ReactNode;
  readonly headerAction?: ReactNode;
}) {
  return (
    <SettingsSection title={title} headerAction={headerAction}>
      {SOURCE_CONTROL_SKELETON_ROWS.map((row) => (
        <div key={row} className="first:rounded-t-xl last:rounded-b-xl px-3 py-3 sm:px-4">
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0 flex-1 space-y-2">
              <div className="flex items-center gap-2">
                <span className="relative inline-flex size-5 shrink-0 items-center justify-center">
                  <Skeleton className="size-4.5" />
                  <Skeleton
                    shape="pill"
                    className="pointer-events-none absolute -left-0.5 -top-0.5 size-2"
                    aria-hidden
                  />
                </span>
                <Skeleton shape="pill" className="h-4 w-28" />
                <Skeleton shape="pill" className="h-5 w-14" />
              </div>
              <Skeleton shape="pill" className="h-3 w-full max-w-xs" />
            </div>
            <div className="flex shrink-0 items-center gap-2">
              <Skeleton className="size-7" />
              <Skeleton shape="pill" className="h-5 w-9" />
            </div>
          </div>
        </div>
      ))}
    </SettingsSection>
  );
}

function EmptySourceControlDiscovery({
  error,
  isPending,
  onScan,
}: {
  readonly error: string | null;
  readonly isPending: boolean;
  readonly onScan: () => void;
}) {
  const searchableSetting = useSearchableSetting();
  const gt = useGT();
  const hasError = error !== null;

  return (
    <SettingsSection id={searchableSetting("source-control").id} title={gt`Server environment`}>
      <Empty>
        <EmptyMedia variant="icon">
          <PullRequestGlyph.pullRequest />
        </EmptyMedia>
        <EmptyHeader>
          <EmptyTitle>
            {hasError ? gt`Could not scan the server environment` : gt`Nothing detected yet`}
          </EmptyTitle>
          <EmptyDescription>
            {hasError
              ? error
              : gt`Install Git on the server, add optional hosting integrations or credentials your workspace needs, then rescan.`}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button size="sm" variant="outline" onClick={onScan} disabled={isPending}>
            <RefreshIcon size="sm" refreshing={isPending} />
            <T>Scan</T>
          </Button>
        </EmptyContent>
      </Empty>
    </SettingsSection>
  );
}

export function SourceControlSettingsPanel() {
  const searchableSetting = useSearchableSetting();
  const gt = useGT();
  const { scope, environment, connectedEnvironments, search, selectScope } = useSettingsScope();
  const checkouts = scope.kind === "project" || scope.kind === "checkout" ? scope.members : [];
  const checkout = checkouts.length === 1 ? checkouts[0] : undefined;
  const chooseCheckout = checkouts.length > 1;

  const environmentId =
    !chooseCheckout &&
    environment?.connection.phase === "connected" &&
    (!checkout || checkout.environmentId === environment.environmentId)
      ? environment.environmentId
      : null;
  const aggregate = scope.environmentIds.length !== 1 && connectedEnvironments.length > 1;
  const environmentSuffix =
    aggregate && environment ? (
      <>
        {" · "}
        <span dir={textDirection(environment.label)}>{environment.label}</span>
      </>
    ) : null;
  const discovery = useEnvironmentQuery(
    environmentId === null
      ? null
      : sourceControlEnvironment.discovery({
          environmentId,
          input: settingsDiscoveryInput(
            environment?.serverConfig?.environment.capabilities.sourceControlProfiles,
          ),
        }),
    useMessages(),
  );
  const result = discovery.data ?? EMPTY_DISCOVERY_RESULT;
  const hasVersionControlSystems = result.versionControlSystems.length > 0;
  const hasDiscoveryItems = hasVersionControlSystems || result.sourceControlProviders.length > 0;
  const isInitialScanPending = discovery.isPending && discovery.data === null;
  const handleScan = () => {
    discovery.refresh();
  };
  // A CLI login on the server host changes nothing the client reads, so returning to the window
  // asks again. Discovery runs every hosting CLI, too costly for a timer nobody asked for.
  useLiveRefresh(
    () => {
      if (!discovery.isPending) discovery.refresh();
    },
    {
      enabled: environmentId !== null,
      key: `source-control-discovery:${environmentId}`,
      intervalMs: null,
    },
  );
  const pickers = useSourceControlPickers(environmentId);
  const scanButton = (
    <SharedTooltipTrigger
      render={
        <Button
          size="icon-xs"
          variant="ghost-muted"
          onClick={handleScan}
          disabled={discovery.isPending}
          aria-label={gt`Rescan server environment`}
        >
          <RefreshIcon refreshing={discovery.isPending} />
        </Button>
      }
      label={
        <>
          <T>Rescan Git and hosting integrations</T>
        </>
      }
    />
  );

  return (
    <SettingsPageContainer>
      <ProjectDefaultsSettings category="source-control" />
      {discovery.data?.settingsUnavailable ? (
        <p role="alert" className="px-4 py-3 text-sm text-warning">
          {gt`Noli can’t read the server settings. Source control sign-ins and all HTTPS Git credential helpers are disabled until you fix the settings file and rescan.`}
        </p>
      ) : null}
      {chooseCheckout ? (
        <SettingsSection
          id={searchableSetting("source-control").id}
          title={gt`Source control providers`}
        >
          <p className="mb-2 text-sm text-muted-foreground">{gt`Choose a checkout to manage its source control accounts.`}</p>
          <div className="flex flex-col items-start gap-1">
            {checkouts.map((member) => (
              <SharedTooltipTrigger
                key={member.physicalProjectKey}
                label={member.workspaceRoot}
                render={
                  <Button
                    size="sm"
                    variant="outline"
                    className="max-w-full"
                    onClick={() => selectScope(selectCheckoutAxis(search, member))}
                  >
                    <span className="min-w-0 truncate">
                      {member.environmentLabel ?? member.environmentId} · {member.workspaceRoot}
                    </span>
                  </Button>
                }
              />
            ))}
          </div>
        </SettingsSection>
      ) : environmentId === null ? (
        <SettingsSection id={searchableSetting("source-control").id} title={gt`Server environment`}>
          <p className="px-4 py-3 text-sm text-muted-foreground">
            <T>
              Connect an environment to inspect its version control tools and hosting integrations.
            </T>
          </p>
        </SettingsSection>
      ) : isInitialScanPending ? (
        <>
          <SourceControlSectionSkeleton
            title={
              <>
                {gt`Version Control`}
                {environmentSuffix}
              </>
            }
            headerAction={scanButton}
          />
          <SourceControlSectionSkeleton title={gt`Source control providers`} />
        </>
      ) : hasDiscoveryItems ? (
        <>
          {hasVersionControlSystems ? (
            <SettingsSection
              id={searchableSetting("source-control").id}
              title={
                <>
                  {gt`Version Control`}
                  {environmentSuffix}
                </>
              }
              headerAction={scanButton}
            >
              {result.versionControlSystems.map((item) => (
                <DiscoveryItemRow key={`vcs:${item.kind}`} item={item} />
              ))}
            </SettingsSection>
          ) : null}

          {result.sourceControlProviders.length > 0 ? (
            <SettingsSection
              id={hasVersionControlSystems ? undefined : searchableSetting("source-control").id}
              title={
                hasVersionControlSystems ? (
                  gt`Source control providers`
                ) : (
                  <>
                    {gt`Source control providers`}
                    {environmentSuffix}
                  </>
                )
              }
              headerAction={hasVersionControlSystems ? null : scanButton}
            >
              {checkout ? (
                <p className="mb-2 break-all font-chrome text-xs text-muted-foreground">
                  {environment?.label} · {checkout.workspaceRoot}
                </p>
              ) : null}
              <SourceControlProfiles
                key={checkout?.physicalProjectKey ?? environmentId}
                environmentId={environmentId}
                items={result.sourceControlProviders}
                projectId={checkout?.id}
                onRefresh={handleScan}
                offered={pickers.control}
              />
            </SettingsSection>
          ) : null}
        </>
      ) : (
        <EmptySourceControlDiscovery
          error={discovery.error}
          isPending={discovery.isPending}
          onScan={handleScan}
        />
      )}
      {environmentId && !isInitialScanPending
        ? (["github", "gitlab"] as const).map((kind) =>
            result.sourceControlProviders.some((p) => p.kind === kind) ? null : (
              <SettingsSection
                key={environmentId + kind}
                title={kind === "github" ? "GitHub" : "GitLab"}
              >
                <ForgeAccountsSettings
                  environmentId={environmentId}
                  provider={kind}
                  projectId={checkout?.id}
                />
              </SettingsSection>
            ),
          )
        : null}
      {environmentId === null ? null : (
        <IssueTrackerSettings key={environmentId} environmentId={environmentId} />
      )}

      <SourceControlWritingSettingsSection />
    </SettingsPageContainer>
  );
}

export function useSourceControlPickers(environmentId: EnvironmentId | null) {
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const offered = config?.settings.offeredSourceControlProviders;
  const update = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save source control providers",
  });
  const allowed = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const save = (values: Record<string, boolean>) => {
    if (allowed && environmentId && Object.keys(values).length)
      void update({ environmentId, input: { patch: { offeredSourceControlProviders: values } } });
  };
  return {
    control: (item: SourceControlProviderDiscoveryItem) => ({
      checked: isSourceControlProviderOffered(offered, item.kind),
      disabled: !allowed,
      onChange: (checked: boolean) => save({ [item.kind]: checked }),
    }),
    enableNew: (items: readonly SourceControlProviderDiscoveryItem[]) => {
      if (!config) return;
      // A fleet preference already set to off is an explicit choice.
      save(
        Object.fromEntries(
          items
            .filter(
              ({ kind }) =>
                offered?.[kind] === undefined && !isSourceControlProviderOffered(offered, kind),
            )
            .map(({ kind }) => [kind, true]),
        ),
      );
    },
  };
}

export function SourceControlProfiles({
  environmentId,
  items,
  projectId,
  initialClient,
  onRefresh: handleScan,
  offered,
}: {
  readonly environmentId: EnvironmentId;
  readonly items: readonly SourceControlProviderDiscoveryItem[];
  readonly projectId?: ProjectId | undefined;
  readonly onRefresh: () => void;
  readonly initialClient?: ForgeClient;
  readonly offered?: (item: SourceControlProviderDiscoveryItem) => {
    checked: boolean;
    disabled: boolean;
    onChange: (checked: boolean) => void;
  };
}) {
  const gt = useGT();
  const target = useSettingsSearchTargetId();
  const [credentialsFor, editCredentials] = useState<string>();
  const [choice, setClient] = useState(initialClient);
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const supportsProfiles = config?.environment?.capabilities?.sourceControlProfiles === true;
  const profiles = config?.settings.sourceControlProfiles ?? {};
  const records =
    AsyncResult.getOrElse(useAtomValue(accounts.list({ environmentId, input: {} })), () => null)
      ?.accounts ?? [];
  const [selected, select] = useState<string>();
  const [previous, setPrevious] = useState<string | null>();
  if (target !== previous) {
    setPrevious(target);
    if (target) {
      const match = items.find((x) => sourceControlHostSettingsSearchId(x.kind) === target);
      select(match?.kind);
      editCredentials(match?.kind);
    }
  }
  const entry = items.find((x) => x.kind === selected) ?? items[0];
  const [probes, setProbes] = useState<Record<string, string>>({});
  const provider = entry?.kind;
  const probeId = provider ? probes[provider] : undefined;
  const profileQuery =
    supportsProfiles && probeId && profiles[probeId]
      ? sourceControlEnvironment.discovery({ environmentId, input: { profileId: probeId } })
      : null;
  const probe = useEnvironmentQuery(profileQuery, useMessages());
  const newer = useEnvironmentQueryIsNewer(
    profileQuery,
    profileQuery
      ? sourceControlEnvironment.discovery({ environmentId, input: settingsDiscoveryInput(true) })
      : null,
  );
  const checkProfile = (id: string) => {
    if (probeId === id) probe.refresh();
    else if (provider) setProbes((current) => ({ ...current, [provider]: id }));
  };
  if (!entry) return null;
  const bindings = config?.settings.sourceControlProfileIds ?? {};
  const assignment = projectId ? entry.kind + ":" + projectId : entry.kind;
  const override = projectId ? bindings[assignment] : undefined;
  const forgejoDefaults =
    entry.kind === "forgejo"
      ? Object.entries(bindings)
          .filter(([key]) => key.startsWith("forgejo@"))
          .map(([, id]) => id)
      : [];
  const profileId =
    override ??
    (entry.kind === "forgejo"
      ? forgejoDefaults.length === 1
        ? forgejoDefaults[0]
        : undefined
      : bindings[entry.kind]);
  const profile = profileId ? profiles[profileId] : undefined;
  const client = profile?.forgeClient ?? choice ?? (entry.executable === "gt" ? "gt" : "fj");
  const tool = sourceControlTool(entry.kind, client);
  const canOfferTool =
    tool && (!isProfileCliTool(tool) || config?.environment?.capabilities.managedSourceControl);
  const status = entry.clients?.find((c) => c.executable === client);
  const checked =
    newer && profile && profileId === probeId
      ? probe.data?.sourceControlProviders.find((row) => row.kind === entry.kind)
      : undefined;
  const item = checked ?? (status ? { ...entry, ...status } : entry);
  const forge = item.kind === "github" ? "github" : item.kind === "gitlab" ? "gitlab" : null;
  const project = projectId !== undefined;
  const hasMachineSettings =
    forge === "github" ||
    (!forge && supportsProfiles && !!sourceControlClients.find(item.kind)?.settings);
  const showMachineSettings = hasMachineSettings && credentialsFor === item.kind;
  const useProfiles = !forge && supportsProfiles && !showMachineSettings;
  const login =
    !project &&
    !forge &&
    forgejoDefaults.length <= 1 &&
    !(profileId && showMachineSettings) &&
    (!hasMachineSettings || showMachineSettings || profile?.cliLogin) &&
    (!profileId ||
      profile?.cliLogin ||
      profile?.kind === "forgejo" ||
      profile?.kind === "azure-devops" ||
      profile?.kind === "cursor-origin") ? (
      <ExternalProfile
        inactive={item.kind === "forgejo" && !!profileId}
        key={`login-${environmentId}-${profileId ?? item.kind}`}
        profileId={profileId}
        profile={profile}
        environmentId={environmentId}
        client={client}
        setClient={setClient}
        item={item}
        onRefresh={profileId ? () => checkProfile(profileId) : handleScan}
      />
    ) : null;
  const hostSettingsPanel = (item: SourceControlProviderDiscoveryItem) => {
    const definition = sourceControlClients.find(item.kind);
    if (!definition?.settings) return undefined;
    const { credentials } = definition;
    if (credentials) {
      return (
        <SettingsSearchTarget id={sourceControlHostSettingsSearchId(item.kind)}>
          <div className="grid gap-6">
            <SourceControlTokenSettings
              key={`token-${environmentId}-${item.kind}`}
              environmentId={environmentId}
              definition={definition}
              credentials={credentials}
              onSaved={handleScan}
            />
            {!profileId && item.status === "available" ? (
              <SourceControlAccountSettings
                key={item.kind}
                environmentId={environmentId}
                definition={definition}
                credentials={credentials}
                auth={item.auth}
                onSaved={handleScan}
              />
            ) : null}
          </div>
        </SettingsSearchTarget>
      );
    }
    return (
      <SettingsSearchTarget id={sourceControlHostSettingsSearchId(item.kind)}>
        <SourceControlHostSettings
          key={item.kind}
          environmentId={environmentId}
          definition={{ ...definition, settings: definition.settings }}
          onSaved={handleScan}
        />
      </SettingsSearchTarget>
    );
  };

  return (
    <div className="flex min-w-0 flex-col gap-4 p-3 md:flex-row">
      {items.length > 1 ? (
        <>
          <div className="md:hidden">
            <Select
              value={item.kind}
              onValueChange={(kind) => {
                if (kind) {
                  select(kind);
                  editCredentials(undefined);
                }
              }}
            >
              <SelectTrigger aria-label={gt`Source control providers`}>
                <SelectValue>{item.label}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {items.map((p) => (
                  <SelectItem key={p.kind} value={p.kind}>
                    {p.label}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </div>
          <nav
            aria-label={gt`Source control providers`}
            className="hidden gap-1 md:flex md:w-44 md:shrink-0 md:flex-col md:border-e md:border-border md:pe-3"
          >
            {items.map((entry) => {
              const definition = sourceControlClients.find(entry.kind);
              const Icon = definition
                ? sourceControlIcon(definition)
                : PullRequestGlyph.pullRequest;
              return (
                <button
                  key={entry.kind}
                  type="button"
                  aria-current={entry.kind === item.kind ? "true" : undefined}
                  onClick={() => {
                    select(entry.kind);
                    editCredentials(undefined);
                  }}
                  className="flex shrink-0 items-center gap-2 border-s-2 border-transparent px-2 py-3 text-start text-sm hover:bg-muted aria-current:border-primary aria-current:bg-muted aria-current:text-foreground"
                >
                  <Icon className="size-5 shrink-0" />
                  {entry.label}
                  <span className="ms-auto font-chrome text-xs">
                    {entry.kind === "github" || entry.kind === "gitlab"
                      ? records.filter((a) => a.kind === entry.kind).length
                      : Object.values(profiles).filter((p) => p.kind === entry.kind).length}
                  </span>
                </button>
              );
            })}
          </nav>
        </>
      ) : null}
      <div className="min-w-0 flex-1">
        <DiscoveryItemRow
          item={item}
          installMachine={canOfferTool ? environmentId : undefined}
          hideDiscoveryAuth={
            (!!profileId && !profile) ||
            forgejoDefaults.length > 0 ||
            (!!forge &&
              supportsProfiles &&
              !showMachineSettings &&
              (project ||
                forge !== "github" ||
                !config?.settings.sourceControlHosts.github?.tokens))
          }
          overrideLabel={
            entry.kind === "forgejo" && override === FORGEJO_MACHINE_LOGIN
              ? gt`This machine`
              : override
                ? profile?.label
                : undefined
          }
          {...(offered && !project ? { offered: offered(item) } : {})}
        >
          {(["github", "gitlab"] as const).map((kind) => {
            const driver = items.find((entry) => entry.kind === kind);
            if (!driver) return null;
            return (
              <ForgeAccountsSettings
                key={environmentId + kind}
                visible={kind === forge && (project || credentialsFor !== kind)}
                environmentId={environmentId}
                projectId={projectId}
                installed={driver.cliInstalled ?? driver.status === "available"}
                provider={kind}
              />
            );
          })}
          {project ? (
            <Button
              variant="outline"
              size="xs"
              render={<Link to="/settings/source-control" search={{ machine: environmentId }} />}
            >{gt`Manage`}</Button>
          ) : null}
          {useProfiles ? (
            <ManagedSourceProfiles
              login={login}
              key={environmentId + ":" + assignment}
              environmentId={environmentId}
              item={item}
              client={client}
              profiles={profiles}
              active={profileId}
              bindings={bindings}
              project={project}
              assignment={assignment}
              overridden={!!override}
              onCheckProfile={checkProfile}
              onRefresh={handleScan}
            />
          ) : null}
          {supportsProfiles &&
          !forge &&
          !profileId &&
          !forgejoDefaults.length &&
          item.auth.status === "authenticated" ? (
            <DetectedProfile environmentId={environmentId} item={item} project={project} />
          ) : null}
          {!useProfiles ? login : null}
          {!project && hasMachineSettings ? (
            <Button
              size="xs"
              variant="outline"
              onClick={() => editCredentials(credentialsFor === item.kind ? undefined : item.kind)}
            >
              {credentialsFor === item.kind ? gt`Done` : gt`Edit machine credentials`}
            </Button>
          ) : null}
          {showMachineSettings && profile ? (
            <p className="text-xs text-muted-foreground">
              {gt`Default`} · {profile.label}
            </p>
          ) : null}
          {project || (hasMachineSettings && !showMachineSettings) ? null : hostSettingsPanel(item)}
        </DiscoveryItemRow>
      </div>
    </div>
  );
}

function DetectedProfile({
  environmentId,
  item,
  project,
}: {
  environmentId: EnvironmentId;
  item: SourceControlProviderDiscoveryItem;
  project: boolean;
}) {
  const gt = useGT();
  const account = optionLabel(item.auth.account);
  const host = optionLabel(item.auth.host);
  const client = JSON.stringify([item.kind, item.executable ?? null, host]);
  const id = client + " " + Hash.string(account ?? "");
  const names = useEnvironmentSettings(
    environmentId,
    (settings) => settings.sourceControlProfileNames,
  );
  const name = names?.[id];
  const canEdit = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const update = useAtomCommand(serverEnvironment.updateSettings, {
    label: "name source control profile",
  });
  const [editing, edit] = useState<string>();
  if (!account) return null;
  return (
    <div className="flex flex-wrap items-center gap-3 px-4 py-2 text-sm">
      <span>
        {name ?? item.label} · <RedactedAccount account={account} /> ·{" "}
        {[host, gt`This machine only`].filter(Boolean).join(" · ")}
      </span>
      {!project && canEdit ? (
        editing === id ? (
          <form
            className="flex flex-wrap gap-2"
            onSubmit={async (event) => {
              event.preventDefault();
              const label = new FormData(event.currentTarget).get("label")?.toString().trim();
              const result = await update({
                environmentId,
                input: {
                  patch: {
                    sourceControlProfileNames: {
                      ...Object.fromEntries(
                        Object.keys(names ?? {})
                          .filter((key) => key === client || key.startsWith(client + " "))
                          .map((key) => [key, null]),
                      ),
                      [id]: label || null,
                    },
                  },
                },
              });
              if (result._tag === "Success") edit(undefined);
            }}
          >
            <Input
              name="label"
              defaultValue={name ?? ""}
              aria-label={gt`Profile name`}
              placeholder={gt`Profile name`}
              maxLength={120}
            />
            <Button type="submit" size="xs">{gt`Save`}</Button>
            <Button
              type="button"
              size="xs"
              variant="ghost"
              onClick={() => edit(undefined)}
            >{gt`Cancel`}</Button>
          </form>
        ) : (
          <Button size="xs" variant="outline" onClick={() => edit(id)}>{gt`Manage`}</Button>
        )
      ) : null}
    </div>
  );
}
