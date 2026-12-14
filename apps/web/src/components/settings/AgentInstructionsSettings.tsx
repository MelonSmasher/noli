import { AGENT_INSTRUCTIONS_MAX_CHARS } from "@noli/contracts";
import { useGT } from "gt-react";
import { useRef } from "react";

import { Textarea } from "../ui/textarea";
import { SettingsRow, SettingResetButton } from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import { useSearchableSetting } from "./settingsSearch";
import {
  useScopedSettings,
  useScopedSettingsMixed,
  useUpdateScopedSettings,
} from "./useScopedSettings";

/** The user's instructions for every agent, which Noli writes into each harness's own home. */
export function AgentInstructionsSettings() {
  const gt = useGT();
  const searchableSetting = useSearchableSetting();
  const settings = useScopedSettings();
  const { scope, targets } = useSettingsScope();
  const scopeKey = targets.map((target) => target.environmentId).join(",");
  const edited = useRef(false);
  const updateSettings = useUpdateScopedSettings();
  const mixed = useScopedSettingsMixed(["agentInstructions"]);
  // A project's own CLAUDE.md or AGENTS.md is how a project adds instructions.
  const projectScoped = scope.kind === "project" || scope.kind === "checkout";

  return (
    <SettingsRow
      serverScoped
      settingKeys={["agentInstructions"]}
      {...searchableSetting("agent-instructions")}
      description={
        projectScoped
          ? gt`These apply to the whole environment. Select All projects to change them; a project adds its own in its CLAUDE.md or AGENTS.md.`
          : gt`Every agent reads these, as Claude's CLAUDE.md, Codex's AGENTS.md and Antigravity's GEMINI.md. A project's own instruction files still apply.`
      }
      resetAction={
        !projectScoped && (mixed || settings.agentInstructions !== "") ? (
          <SettingResetButton
            ariaLabel={gt`Clear agent instructions`}
            onClick={() => updateSettings({ agentInstructions: "" })}
          />
        ) : null
      }
    >
      <div className="mt-3 max-w-2xl pb-3.5">
        <Textarea
          key={`${scopeKey}:${mixed}:${settings.agentInstructions}`}
          aria-label={gt`Agent instructions`}
          disabled={projectScoped}
          maxLength={AGENT_INSTRUCTIONS_MAX_CHARS}
          onChange={() => {
            edited.current = true;
          }}
          rows={6}
          defaultValue={mixed ? "" : settings.agentInstructions}
          placeholder={
            mixed
              ? gt`Mixed. Enter instructions to apply to all selected environments.`
              : gt`Prefer small commits. Ask before adding a dependency.`
          }
          onBlur={(event) => {
            const value = event.target.value.trim();
            if (edited.current && (mixed || value !== settings.agentInstructions))
              updateSettings({ agentInstructions: value });
            edited.current = false;
          }}
        />
      </div>
    </SettingsRow>
  );
}
