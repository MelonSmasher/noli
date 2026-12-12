import { useAtomValue } from "@effect/atom-react";
import {
  accountInstanceId,
  ProviderDriverKind,
  type ProviderInstanceId,
  type EnvironmentId,
  type ServerProvider,
} from "@noli/contracts";
import { T, useGT } from "gt-react";
import { useState, type ReactNode } from "react";
import { usesChatGptSharing } from "@noli/shared/usageLimits";

import { useEnvironmentSettings } from "../../hooks/useSettings";
import { accounts } from "../../state/accounts";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Dialog } from "../ui/dialog";
import { Input } from "../ui/input";
import { WizardFooter, WizardHeader, WizardPanel, WizardPopup } from "../ui/wizard";
import { MultipleAccountsNote } from "./MultipleAccountsNote";
import { SettingsRow } from "./settingsLayout";

const CODEX_DRIVER_KIND = ProviderDriverKind.make("codex");

export function AddCodexAccountDialog({
  environmentId,
  onClose,
  renderSetup,
  onAccountCreated,
}: {
  readonly environmentId: EnvironmentId;
  readonly onClose: () => void;
  // Told when the account is created; the dialog then runs its own sign-in.
  readonly onAccountCreated?:
    | ((instanceId: ProviderInstanceId, displayName: string) => void)
    | undefined;
  readonly renderSetup: (instanceId: ProviderInstanceId, provider: ServerProvider) => ReactNode;
}) {
  const gt = useGT();
  const canAddAccount = useAtomValue(accounts.add.permissionAtom(environmentId));
  const addAccount = useAtomCommand(accounts.add);
  const updateAccount = useAtomCommand(accounts.update);
  const settings = useEnvironmentSettings(environmentId);
  const providers = useAtomValue(serverEnvironment.providersValueAtom(environmentId));
  const update = useAtomCommand(serverEnvironment.updateSettings, "Add ChatGPT account");
  const [name, setName] = useState(
    () => gt({ context: "default name for a ChatGPT account" })`Personal`,
  );
  const displayName = `ChatGPT - ${name.trim()}`;
  const [instanceId, setInstanceId] = useState<ProviderInstanceId | null>(null);
  const [pending, setPending] = useState(false);
  const provider = providers?.find((candidate) => candidate.instanceId === instanceId);
  // Closes itself once the new account connects; the owner unmounts it after
  // the close animation.
  const connected = usesChatGptSharing(provider);

  // The account comes first; the Codex options its instance runs with stay in settings under its id.
  const createAccount = async () => {
    if (pending || !name.trim() || !canAddAccount) return;
    setPending(true);
    const added = await addAccount({ environmentId, input: { kind: "codex" } });
    if (added._tag === "Success") {
      const id = accountInstanceId(added.value.id);
      await updateAccount({ environmentId, input: { id: added.value.id, label: displayName } });
      await update({
        environmentId,
        input: {
          patch: {
            providerInstances: {
              ...settings.providerInstances,
              [id]: { driver: CODEX_DRIVER_KIND, config: { enabled: true, setupMode: "managed" } },
            },
          },
        },
      });
      onAccountCreated?.(id, displayName);
      setInstanceId(id);
    }
    setPending(false);
  };

  return (
    <Dialog
      open={!connected}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      onOpenChangeComplete={(open) => {
        if (!open && connected) onClose();
      }}
    >
      <WizardPopup size="wide">
        <WizardHeader
          title={instanceId ? displayName : gt`Add ChatGPT account`}
          description={gt`Each account has its own Codex instance and sign-in. Choose the other account on the sign-in page.`}
        />
        <WizardPanel>
          {instanceId ? (
            provider?.setup ? (
              renderSetup(instanceId, provider)
            ) : (
              <SettingsRow title={gt`Codex runtime`} description={gt`Preparing managed setup.`} />
            )
          ) : (
            <form
              id="add-codex-account"
              className="grid gap-3"
              onSubmit={(event) => {
                event.preventDefault();
                void createAccount();
              }}
            >
              <SettingsRow
                title={gt`Account name`}
                description={gt`Shown in the provider list and model picker.`}
                control={
                  <Input
                    aria-label={gt`Account name`}
                    value={name}
                    disabled={pending}
                    onChange={(event) => setName(event.target.value)}
                    placeholder={gt`e.g. Personal or Work`}
                  />
                }
              />
              <MultipleAccountsNote environmentId={environmentId} driver={CODEX_DRIVER_KIND} />
            </form>
          )}
        </WizardPanel>
        <WizardFooter>
          {instanceId ? (
            <Button variant="outline" onClick={onClose}>
              <T>Finish later</T>
            </Button>
          ) : (
            <>
              <Button variant="outline" disabled={pending} onClick={onClose}>
                <T>Cancel</T>
              </Button>
              <Button
                type="submit"
                form="add-codex-account"
                disabled={pending || !name.trim() || !canAddAccount}
              >
                {pending ? gt`Adding account…` : gt`Continue`}
              </Button>
            </>
          )}
        </WizardFooter>
      </WizardPopup>
    </Dialog>
  );
}
