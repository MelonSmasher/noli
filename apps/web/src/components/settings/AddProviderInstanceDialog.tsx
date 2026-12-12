import { thrownErrorMessage } from "@noli/client-runtime/errors";
import { m as resolveMessage } from "~/i18n/messages";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";

import { useAtomValue } from "@effect/atom-react";
import { Radio as RadioPrimitive } from "@base-ui/react/radio";
import { CheckIcon, ChevronDownIcon } from "lucide-react";
import { useState } from "react";
import * as Redacted from "effect/Redacted";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import type { MessageResolver } from "../../i18n/messages";
import {
  deriveAvailableInstanceId,
  deriveInstanceId,
} from "@noli/client-runtime/provider-instance-ids";
import { squashAtomCommandFailure } from "@noli/client-runtime/state/runtime";
import type { ProviderClientDefinition } from "@noli/provider-core/client";
import {
  accountInstanceId,
  apiKeyKindForDriver,
  AuthAccessWriteScope,
  AuthProvidersManageScope,
  ProviderInstanceId,
  ProviderDriverKind,
  type EnvironmentId,
  type ProviderInstanceConfig,
  isManagedDriverAllowed,
  signInKindForDriver,
} from "@noli/contracts";

import {
  useEnvironmentSettings,
  usePersistEnvironmentProviderInstanceMutation,
} from "../../hooks/useSettings";

import { cn } from "../../lib/utils";
import { normalizeProviderAccentColor } from "../../providerInstances";
import { managedInstanceLocks, useManagedPolicy } from "../../state/managedPolicy";
import { serverEnvironment } from "../../state/server";
import { accounts } from "../../state/accounts";
import { useAtomCommand } from "../../state/use-atom-command";
import { readEnvironmentScope, useEnvironmentScope } from "../../state/session";
import { Button } from "../ui/button";
import { Dialog } from "../ui/dialog";
import { Badge } from "../ui/badge";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Input } from "../ui/input";
import { RadioGroup } from "../ui/radio-group";
import { toastManager } from "../ui/toast";
import { providerClients } from "./providerDriverMeta";
import { ProviderAccentColorPicker } from "./ProviderAccentColorPicker";
import { SettingsGroup } from "./SettingsGroup";
import { SettingsRow } from "./settingsLayout";
import { ProviderSettingsForm, deriveProviderSettingsFields } from "./ProviderSettingsForm";
import { WizardPanel, WizardPopup, WizardHeader, WizardFooter } from "../ui/wizard";
import {
  addProviderWizardSteps,
  resolveWizardNavigation,
  type ProviderIdentityDraft,
  type WizardNavigation,
} from "./AddProviderInstanceDialog.logic";
import { AddProviderInstanceWizardSteps } from "./AddProviderInstanceWizardSteps";
import { ProviderWizardAuthenticationStep } from "./ProviderWizardAuthenticationStep";
import { AddManagedCodexAccountDialog } from "./CodexSetupSection";
import { MultipleAccountsNote } from "./MultipleAccountsNote";

const INSTANCE_ID_PATTERN = /^[a-zA-Z][a-zA-Z0-9_-]*$/;
const DEFAULT_DRIVER_KIND = ProviderDriverKind.make("codex");
// Test-only driver; offered only when the server builds test drivers.
const LOCAL_ACP_DRIVER_KIND = ProviderDriverKind.make("localAcp");
const DEFAULT_DRIVER_OPTION = providerClients.definitions[0]!;
const FEATURED_DRIVER_OPTIONS = providerClients.definitions.filter(
  (option) => option.featured !== false,
);
const MORE_DRIVER_OPTIONS = providerClients.definitions.filter(
  (option) => option.featured === false,
);
const EMPTY_CONFIG_DRAFT: Record<string, unknown> = {};
function validateInstanceId(
  id: string,
  existing: ReadonlySet<string>,
  resolve: MessageResolver,
): string | null {
  if (id.length === 0) return resolve(msg("Instance ID is required."));
  if (id.length > 64) return resolve(msg("Instance ID must be 64 characters or fewer."));
  if (!INSTANCE_ID_PATTERN.test(id)) {
    return resolve(
      msg("Instance ID must start with a letter and use only letters, digits, '-', or '_'."),
    );
  }
  if (existing.has(id)) return resolve(msg`An instance named '${{ id }}' already exists.`);
  return null;
}

function ProviderOptionGrid({
  options,
  value,
  onValueChange,
  ...labelProps
}: {
  readonly options: ReadonlyArray<ProviderClientDefinition>;
  readonly value: ProviderDriverKind;
  readonly onValueChange: (value: string) => void;
  readonly "aria-label"?: string;
  readonly "aria-labelledby"?: string;
}) {
  return (
    <RadioGroup
      {...labelProps}
      value={value}
      onValueChange={onValueChange}
      className="grid grid-cols-1 sm:grid-cols-2"
    >
      {options.map((option) => (
        <RadioPrimitive.Root
          key={option.driverKind}
          value={option.driverKind}
          className="relative flex cursor-pointer items-center gap-3 rounded-lg bg-card px-3 py-3 text-left text-muted-foreground outline-none ring-1 ring-black/5 hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring data-checked:bg-primary/8 data-checked:text-foreground data-checked:ring-2 data-checked:ring-inset data-checked:ring-primary data-checked:hover:bg-primary/8 dark:bg-white/3 dark:ring-white/5 dark:hover:bg-white/5 dark:data-checked:bg-primary/15 dark:data-checked:ring-primary dark:data-checked:hover:bg-primary/15"
        >
          <ProviderInstanceIcon
            driverKind={option.driverKind}
            displayName={option.label}
            iconClassName="size-4"
          />
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">
            {option.label}
          </span>
          <RadioPrimitive.Indicator
            className="grid size-5 shrink-0 place-items-center rounded-full bg-primary text-primary-foreground"
            aria-hidden
          >
            <CheckIcon className="size-3.5 shrink-0" />
          </RadioPrimitive.Indicator>
          {option.badgeLabel ? (
            <Badge variant="warning" size="sm">
              {option.badgeLabel}
            </Badge>
          ) : null}
        </RadioPrimitive.Root>
      ))}
    </RadioGroup>
  );
}

interface AddProviderInstanceDialogProps {
  readonly open: boolean;
  readonly environmentId: EnvironmentId;
  readonly environmentLabel: string;
  readonly onOpenChange: (open: boolean) => void;
  readonly onCreated?: (instanceId: ProviderInstanceId, driver: ProviderDriverKind) => void;
  /** False leaves out the link to connect a ChatGPT account, as the Welcome page does. */
  readonly offerChatGptAccount?: boolean;
}

export function AddProviderInstanceDialog({
  open,
  environmentId,
  environmentLabel,
  onOpenChange,
  onCreated,
  offerChatGptAccount = true,
}: AddProviderInstanceDialogProps) {
  const gt = useGT();
  const m = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  const persistProviderInstance = usePersistEnvironmentProviderInstanceMutation(environmentId);
  const canManageProviders = useEnvironmentScope(environmentId, AuthProvidersManageScope);
  const testDriversEnabled = useAtomValue(
    serverEnvironment.configValueAtom(environmentId),
    (config) => config?.testDrivers === true,
  );

  const [wizardStep, setWizardStep] = useState(0);
  const [addingChatGptAccount, setAddingChatGptAccount] = useState(false);
  // Drivers the administrator's policy leaves out are not offered at all.
  const managedPolicy = useManagedPolicy(environmentId);
  const isDriverOffered = (option: ProviderClientDefinition) =>
    (option.driverKind !== LOCAL_ACP_DRIVER_KIND || testDriversEnabled) &&
    isManagedDriverAllowed(managedPolicy, option.driverKind);
  const featuredDriverOptions = FEATURED_DRIVER_OPTIONS.filter(isDriverOffered);
  const moreDriverOptions = MORE_DRIVER_OPTIONS.filter(isDriverOffered);
  const [driver, setDriver] = useState<ProviderDriverKind>(
    () => (featuredDriverOptions[0] ?? moreDriverOptions[0])?.driverKind ?? DEFAULT_DRIVER_KIND,
  );
  const [identityByDriver, setIdentityByDriver] = useState<Record<string, ProviderIdentityDraft>>(
    {},
  );
  const [showMoreProviders, setShowMoreProviders] = useState(false);
  const [configByDriver, setConfigByDriver] = useState<Record<string, Record<string, unknown>>>({});
  const [hasAttemptedSubmit, setHasAttemptedSubmit] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [createdInstanceId, setCreatedInstanceId] = useState<ProviderInstanceId | null>(null);
  const canAddAccount = useAtomValue(accounts.add.permissionAtom(environmentId));

  // Reserve Codex/Claude default ids because they run before configuration; other unconfigured slots are
  // available.
  const existingIds = new Set([
    "codex",
    "claudeAgent",
    ...Object.keys(settings.providerInstances ?? {}),
  ]);

  const driverOption = providerClients.get(driver) ?? DEFAULT_DRIVER_OPTION;
  const defaultIdentity: ProviderIdentityDraft = {
    label: driverOption.label,
    accentColor: "",
    instanceIdOverride: null,
  };
  const { label, accentColor, instanceIdOverride } = identityByDriver[driver] ?? defaultIdentity;
  const instanceId =
    instanceIdOverride ??
    deriveAvailableInstanceId(
      (candidateLabel) => {
        if (candidateLabel === driverOption.label) return driver;
        return deriveInstanceId(driver, candidateLabel) || driver;
      },
      label,
      existingIds,
    );
  const driverSettingsFields = deriveProviderSettingsFields(driverOption, undefined, m);
  const instanceIdError = validateInstanceId(instanceId, existingIds, m);
  const showInstanceIdError = hasAttemptedSubmit && instanceIdError !== null;
  const identityStep = 1;
  const previewLabel = label.trim() || gt`${{ provider: driverOption.label }} Workspace`;
  // A harness gets an account, which waits for its sign-in; the wizard then runs that sign-in.
  const signInKind = signInKindForDriver(driver);
  const isHarness = signInKind !== undefined;
  // A harness also runs on an API key, as an account of its own.
  const apiKeyKind = apiKeyKindForDriver(driver);
  const [apiKeyDraft, setApiKeyDraft] = useState<string | null>(null);
  const wizardStepCount = addProviderWizardSteps(isHarness).length;

  const configDraft = configByDriver[driver] ?? EMPTY_CONFIG_DRAFT;
  const wizardStepSummaries = isHarness
    ? [driverOption.label, null]
    : [driverOption.label, previewLabel, null];
  const setConfigDraft = (config: Record<string, unknown> | undefined) => {
    setConfigByDriver((existing) => {
      const next = { ...existing };
      if (config === undefined || Object.keys(config).length === 0) {
        delete next[driver];
      } else {
        next[driver] = config;
      }
      return next;
    });
  };
  const selectDriver = (value: string) => {
    setDriver(ProviderDriverKind.make(value));
    setHasAttemptedSubmit(false);
    setApiKeyDraft(null);
  };
  const setIdentityDraft = (update: Partial<ProviderIdentityDraft>) => {
    setIdentityByDriver((existing) => ({
      ...existing,
      [driver]: { ...(existing[driver] ?? defaultIdentity), ...update },
    }));
  };

  const applyWizardNavigation = (navigation: WizardNavigation) => {
    if (isSaving || createdInstanceId) return;
    if (navigation.kind === "blocked") {
      setHasAttemptedSubmit(true);
    }
    setWizardStep(navigation.step);
  };

  const navigateToStep = (requestedStep: number) => {
    applyWizardNavigation(
      resolveWizardNavigation(wizardStep, requestedStep, wizardStepCount, {
        instanceIdError,
      }),
    );
  };

  // A policy that owns this driver's launch settings also rules out ChatGPT's own runtime.
  const driverLocks = managedInstanceLocks(managedPolicy, driver, m);

  const addAccount = useAtomCommand(accounts.add);
  const handleAddAccount = async () => {
    if (signInKind === undefined || isSaving || createdInstanceId) return;
    if (!readEnvironmentScope(environmentId, AuthAccessWriteScope)) return;
    setIsSaving(true);
    const result = await addAccount({ environmentId, input: { kind: signInKind } });
    setIsSaving(false);
    if (result._tag === "Failure") return;
    const accountInstance = accountInstanceId(result.value.id);
    onCreated?.(accountInstance, driver);
    setCreatedInstanceId(accountInstance);
    // The account's sign-in is the harness wizard's second and last step.
    setWizardStep(1);
  };

  // The key goes to this server's vault only; the account is ready without a sign-in step.
  const handleAddApiKeyAccount = async () => {
    const apiKey = apiKeyDraft?.trim() ?? "";
    if (apiKeyKind === undefined || apiKey.length === 0 || isSaving || createdInstanceId) return;
    if (!readEnvironmentScope(environmentId, AuthAccessWriteScope)) return;
    setIsSaving(true);
    const result = await addAccount({
      environmentId,
      input: { kind: apiKeyKind, apiKey: Redacted.make(apiKey) },
    });
    setIsSaving(false);
    if (result._tag === "Failure") return;
    onCreated?.(accountInstanceId(result.value.id), driver);
    toastManager.add({
      type: "success",
      title: gt`${{ provider: driverOption.label }} account added`,
    });
    onOpenChange(false);
  };

  const handleSave = async () => {
    if (!readEnvironmentScope(environmentId, AuthProvidersManageScope)) return;
    if (isSaving || createdInstanceId) return;
    setHasAttemptedSubmit(true);
    if (instanceIdError !== null) return;

    const config = configByDriver[driver] ?? {};
    const hasConfig = Object.keys(config).length > 0;
    const normalizedAccentColor = normalizeProviderAccentColor(accentColor);

    const nextInstance: ProviderInstanceConfig = {
      driver,
      enabled: true,
      ...(label.trim().length > 0 ? { displayName: label.trim() } : {}),
      ...(normalizedAccentColor ? { accentColor: normalizedAccentColor } : {}),
      ...(hasConfig ? { config } : {}),
    };
    const brandedId = ProviderInstanceId.make(instanceId);
    setIsSaving(true);
    const result = await persistProviderInstance({
      operation: "create",
      instanceId: brandedId,
      instance: nextInstance,
    });
    if (result._tag === "Failure") {
      const error = squashAtomCommandFailure(result);
      setIsSaving(false);
      toastManager.add({
        type: "error",
        title: gt`Could not add provider instance`,
        description:
          error instanceof Error
            ? (thrownErrorMessage(error, resolveMessage) ?? error.message)
            : gt`The settings update failed.`,
      });
      return;
    }
    onCreated?.(brandedId, driver);
    toastManager.add({
      type: "success",
      title: gt`Provider instance added`,
      description: gt`${{ provider: driverOption.label }} instance '${{ instanceId }}' was added.`,
    });
    onOpenChange(false);
  };
  const handleIdentityKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.defaultPrevented || e.key !== "Enter" || e.repeat || e.nativeEvent.isComposing) return;
    if (e.keyCode === 229 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    e.preventDefault();
    navigateToStep(wizardStep + 1);
  };

  if (addingChatGptAccount) {
    return (
      <AddManagedCodexAccountDialog
        environmentId={environmentId}
        onClose={() => onOpenChange(false)}
        onAccountCreated={(instanceId) => onCreated?.(instanceId, ProviderDriverKind.make("codex"))}
      />
    );
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <WizardPopup size="wide">
        <WizardHeader
          title={gt`Add provider`}
          description={
            isHarness ? (
              <T>
                Choose a provider and sign in to it on <Var>{environmentLabel}</Var>.
              </T>
            ) : (
              <T>
                Configure a provider on <Var>{environmentLabel}</Var>.
              </T>
            )
          }
        >
          <AddProviderInstanceWizardSteps
            isHarness={isHarness}
            currentStep={wizardStep}
            summaries={wizardStepSummaries}
            instanceIdError={instanceIdError}
            disabled={isSaving}
            onNavigation={applyWizardNavigation}
          />
        </WizardHeader>

        {createdInstanceId ? (
          <ProviderWizardAuthenticationStep
            environmentId={environmentId}
            environmentLabel={environmentLabel}
            instanceId={createdInstanceId}
            onFinish={() => onOpenChange(false)}
          />
        ) : (
          <>
            <WizardPanel>
              {apiKeyDraft !== null && apiKeyKind !== undefined ? (
                <SettingsGroup variant="plain">
                  <SettingsRow
                    title={
                      <label htmlFor="add-provider-api-key">
                        {apiKeyKind === "claude-api-key" ? (
                          <T>Anthropic API key</T>
                        ) : apiKeyKind === "codex-api-key" ? (
                          <T>OpenAI API key</T>
                        ) : (
                          <T>Gemini API key</T>
                        )}
                      </label>
                    }
                    description={
                      <span id="add-provider-api-key-description">
                        <T>
                          Kept in the vault on <Var>{environmentLabel}</Var>, never in settings.
                          Usage is billed to the key.
                        </T>
                      </span>
                    }
                    control={
                      <Input
                        id="add-provider-api-key"
                        aria-describedby="add-provider-api-key-description"
                        size="sm"
                        type="password"
                        autoComplete="off"
                        className="w-full @min-[32rem]/settings-row:w-56"
                        maxLength={4_096}
                        value={apiKeyDraft}
                        disabled={isSaving}
                        onChange={(event) => setApiKeyDraft(event.target.value)}
                        onKeyDown={(event) => {
                          if (event.key !== "Enter" || event.nativeEvent.isComposing) return;
                          event.preventDefault();
                          void handleAddApiKeyAccount();
                        }}
                      />
                    }
                  />
                </SettingsGroup>
              ) : null}
              <div
                className={cn("grid gap-2", (wizardStep !== 0 || apiKeyDraft !== null) && "hidden")}
              >
                <div id="add-instance-driver-label" className="text-sm font-medium text-foreground">
                  {gt({ context: "wizard step" })`Provider`}
                </div>
                <ProviderOptionGrid
                  options={featuredDriverOptions}
                  value={driver}
                  onValueChange={selectDriver}
                  aria-labelledby="add-instance-driver-label"
                />
                <MultipleAccountsNote environmentId={environmentId} driver={driver} />
                {offerChatGptAccount &&
                driver === "codex" &&
                !driverLocks?.configKeys.has("setupMode") ? (
                  <Button
                    variant="ghost-muted"
                    size="xs"
                    className="w-fit"
                    onClick={() => setAddingChatGptAccount(true)}
                  >
                    <T>Connect a ChatGPT account instead</T>
                  </Button>
                ) : null}
              </div>

              {wizardStep === 0 && apiKeyDraft === null && moreDriverOptions.length > 0 ? (
                <Collapsible open={showMoreProviders} onOpenChange={setShowMoreProviders}>
                  <div className="flex pt-2">
                    <CollapsibleTrigger render={<Button variant="ghost-muted" size="xs" />}>
                      {showMoreProviders ? gt`Show less` : gt`Show more`}
                      <ChevronDownIcon
                        aria-hidden
                        className={cn("transition-transform", showMoreProviders && "rotate-180")}
                      />
                    </CollapsibleTrigger>
                  </div>
                  {/* WizardPanel already animates its height, so the fold opens without its own. */}
                  <CollapsiblePanel animate={false}>
                    <div className="pt-4">
                      <ProviderOptionGrid
                        options={moreDriverOptions}
                        value={driver}
                        onValueChange={selectDriver}
                        aria-label={gt`More providers`}
                      />
                    </div>
                  </CollapsiblePanel>
                </Collapsible>
              ) : null}

              <SettingsGroup
                variant="plain"
                className={cn(wizardStep !== identityStep && "hidden")}
              >
                <SettingsRow
                  title={
                    <label htmlFor="add-provider-label">
                      {gt({ context: "noun, display name" })`Label`}
                    </label>
                  }
                  description={
                    <span id="add-provider-label-description">
                      <T>Shown in the provider list.</T>
                    </span>
                  }
                  control={
                    <Input
                      id="add-provider-label"
                      aria-describedby="add-provider-label-description"
                      size="sm"
                      className="w-full @min-[32rem]/settings-row:w-56"
                      placeholder={gt`e.g. Work`}
                      value={label}
                      onChange={(event) => setIdentityDraft({ label: event.target.value })}
                      onKeyDown={handleIdentityKeyDown}
                    />
                  }
                />
                <SettingsRow
                  title={
                    <label htmlFor="add-provider-instance-id">
                      <T>Instance ID</T>
                    </label>
                  }
                  description={
                    <span id="add-provider-instance-id-description">
                      <T>Letters, digits, '-', or '_'.</T>
                    </span>
                  }
                  status={
                    showInstanceIdError ? (
                      <span
                        id="add-provider-instance-id-error"
                        role="alert"
                        className="text-destructive"
                      >
                        {instanceIdError}
                      </span>
                    ) : undefined
                  }
                  control={
                    <Input
                      id="add-provider-instance-id"
                      aria-describedby={
                        showInstanceIdError
                          ? "add-provider-instance-id-description add-provider-instance-id-error"
                          : "add-provider-instance-id-description"
                      }
                      size="sm"
                      className="w-full @min-[32rem]/settings-row:w-56"
                      placeholder={`${driver}_work`}
                      value={instanceId}
                      onChange={(event) => {
                        setIdentityDraft({ instanceIdOverride: event.target.value });
                      }}
                      onKeyDown={handleIdentityKeyDown}
                      aria-invalid={showInstanceIdError}
                    />
                  }
                />
                <SettingsRow
                  title={gt`Accent color`}
                  description={gt`Optional marker shown in the picker.`}
                  control={
                    <ProviderAccentColorPicker
                      displayName={label || driverOption.label}
                      value={accentColor || undefined}
                      onCommit={(value) => setIdentityDraft({ accentColor: value })}
                      layout="inline"
                    />
                  }
                />
              </SettingsGroup>

              {driverSettingsFields.length > 0 ? (
                <SettingsGroup variant="plain" className={cn(wizardStep !== 2 && "hidden")}>
                  <ProviderSettingsForm
                    definition={driverOption}
                    value={configDraft}
                    idPrefix={`add-provider-${driver}`}
                    variant="settings"
                    onChange={setConfigDraft}
                    managed={
                      driverLocks && { keys: driverLocks.configKeys, reason: driverLocks.reason }
                    }
                    environmentId={environmentId}
                  />
                </SettingsGroup>
              ) : wizardStep === 2 ? (
                <div className="grid gap-2">
                  <p className="text-sm text-muted-foreground">
                    <T>This driver has no required configuration. You can add the instance now.</T>
                  </p>
                </div>
              ) : null}
            </WizardPanel>

            <WizardFooter>
              <Button
                variant={wizardStep === 0 && apiKeyDraft === null ? "ghost-muted" : "outline"}
                size="sm"
                disabled={isSaving}
                onClick={() => {
                  if (apiKeyDraft !== null) {
                    setApiKeyDraft(null);
                    return;
                  }
                  if (wizardStep === 0) {
                    onOpenChange(false);
                    return;
                  }
                  setWizardStep((step) => Math.max(0, step - 1));
                }}
              >
                {wizardStep === 0 && apiKeyDraft === null ? gt`Cancel` : gt`Back`}
              </Button>
              {wizardStep === 0 && apiKeyKind !== undefined && apiKeyDraft !== null ? (
                <Button
                  size="sm"
                  disabled={isSaving || !canAddAccount || apiKeyDraft.trim().length === 0}
                  onClick={() => void handleAddApiKeyAccount()}
                >
                  {isSaving ? gt`Adding...` : gt`Add account`}
                </Button>
              ) : wizardStep === 0 && signInKind !== undefined ? (
                <>
                  {apiKeyKind !== undefined ? (
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={isSaving || !canAddAccount}
                      onClick={() => setApiKeyDraft("")}
                    >
                      <T>Use an API key</T>
                    </Button>
                  ) : null}
                  <Button
                    size="sm"
                    disabled={isSaving || !canAddAccount}
                    onClick={() => void handleAddAccount()}
                  >
                    {isSaving ? gt`Adding...` : gt`Sign in to ${{ provider: driverOption.label }}`}
                  </Button>
                </>
              ) : wizardStep < 2 ? (
                <Button size="sm" onClick={() => navigateToStep(wizardStep + 1)}>
                  <T>Next</T>
                </Button>
              ) : (
                <Button
                  size="sm"
                  disabled={isSaving || !canManageProviders}
                  onClick={() => void handleSave()}
                >
                  {isSaving ? gt`Adding...` : gt`Add instance`}
                </Button>
              )}
            </WizardFooter>
          </>
        )}
      </WizardPopup>
    </Dialog>
  );
}
