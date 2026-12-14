import { useAtomValue } from "@effect/atom-react";
import {
  AuthSettingsWriteScope,
  type EnvironmentId,
  type SkillDetail,
  type SkillFile,
  type SkillOperation,
  type SkillsInstallInput,
  type SkillsState,
} from "@noli/contracts";
import type { AtomCommandResult } from "@noli/client-runtime/state/runtime";
import { useMessages } from "gt-react";

import type { MessageResolver } from "../i18n/messages";
import { formatEnvironmentQueryError, useEnvironmentQuery } from "../state/query";
import { serverEnvironment } from "../state/server";
import { useEnvironmentScope } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";
import { skillsEnvironment } from "./state";

export type SkillsReply<A> =
  | { readonly ok: true; readonly value: A }
  | { readonly ok: false; readonly message: string };

/** One machine's skills and every change Settings → Skills makes to them. */
export interface SkillsView {
  readonly state: SkillsState | null;
  readonly error: string | null;
  readonly refresh: () => void;
  /** This machine's saved `disabledSkills`; null until its settings arrive. */
  readonly disabledSkills: ReadonlyArray<string> | null;
  readonly canManage: boolean;
  readonly canWriteSettings: boolean;
  readonly saveDisabledSkills: (list: ReadonlyArray<string>) => Promise<SkillsReply<unknown>>;
  readonly install: (input: SkillsInstallInput) => Promise<SkillsReply<SkillOperation>>;
  readonly remove: (name: string, operationId: string) => Promise<SkillsReply<SkillOperation>>;
  readonly readDetail: (name: string) => Promise<SkillsReply<SkillDetail>>;
  readonly readFile: (name: string, path: string) => Promise<SkillsReply<SkillFile>>;
}

function toReply<A, E>(result: AtomCommandResult<A, E>, m: MessageResolver): SkillsReply<A> {
  return result._tag === "Failure"
    ? { ok: false, message: formatEnvironmentQueryError(result.cause, m) }
    : { ok: true, value: result.value };
}

/**
 * Installs and deletes go over `skills.*`; the switches save the `disabledSkills` setting.
 * Nothing assumes the machine is this one.
 */
export function useSkills(environmentId: EnvironmentId): SkillsView {
  const m = useMessages();
  const query = useEnvironmentQuery(skillsEnvironment.state({ environmentId, input: {} }), m);
  const disabledSkills = useAtomValue(
    serverEnvironment.settingsValueAtom(environmentId),
    (settings) => settings?.disabledSkills ?? null,
  );
  // Install and delete need `providers:manage`; the switches also save a setting.
  const canManage = useAtomValue(skillsEnvironment.install.permissionAtom(environmentId));
  const canWriteSettings = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const saveSettings = useAtomCommand(serverEnvironment.updateSettings, { reportFailure: false });
  const installCommand = useAtomCommand(skillsEnvironment.install, { reportFailure: false });
  const removeCommand = useAtomCommand(skillsEnvironment.remove, { reportFailure: false });
  const detailCommand = useAtomCommand(skillsEnvironment.detail, { reportFailure: false });
  const fileCommand = useAtomCommand(skillsEnvironment.file, { reportFailure: false });

  return {
    state: query.data,
    error: query.error,
    refresh: query.refresh,
    disabledSkills,
    canManage,
    canWriteSettings,
    saveDisabledSkills: async (list) =>
      toReply(
        await saveSettings({ environmentId, input: { patch: { disabledSkills: [...list] } } }),
        m,
      ),
    install: async (input) => toReply(await installCommand({ environmentId, input }), m),
    remove: async (name, operationId) =>
      toReply(await removeCommand({ environmentId, input: { name, operationId } }), m),
    readDetail: async (name) => toReply(await detailCommand({ environmentId, input: { name } }), m),
    readFile: async (name, path) =>
      toReply(await fileCommand({ environmentId, input: { name, path } }), m),
  };
}
