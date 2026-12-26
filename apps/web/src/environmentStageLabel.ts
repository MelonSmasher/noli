import { useAtomValue } from "@effect/atom-react";
import type { DesktopAppStageLabel } from "@noli/contracts";

import { APP_STAGE_LABEL } from "./branding";
import { resolveServerBackedAppStageLabel } from "./branding.logic";
import { useShowsEnvironmentStage } from "./hooks/useSettings";
import { primaryServerConfigAtom } from "./state/server";

/** The label that marks a Dev or Nightly build. A stable build has none, and Settings can hide it. */
export function useEnvironmentStageLabel(): DesktopAppStageLabel | null {
  const shown = useShowsEnvironmentStage();
  const primaryServerVersion = useAtomValue(
    primaryServerConfigAtom,
    (config) => config?.environment.serverVersion ?? null,
  );
  const label = resolveServerBackedAppStageLabel({
    primaryServerVersion,
    fallbackStageLabel: APP_STAGE_LABEL,
  });
  return shown ? label : null;
}
