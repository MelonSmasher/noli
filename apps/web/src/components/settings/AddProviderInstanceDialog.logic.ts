import { msg } from "gt-react";

export type WizardNavigation =
  | { readonly kind: "navigate"; readonly step: number }
  | { readonly kind: "blocked"; readonly step: number; readonly error: string };

const IDENTITY_STEP = 1;

const HARNESS_WIZARD_STEPS = [
  msg({ context: "wizard step" })`Provider`,
  msg({ context: "wizard step" })`Sign in`,
] as const;

const CONFIGURED_DRIVER_WIZARD_STEPS = [
  msg({ context: "wizard step" })`Provider`,
  msg({ context: "wizard step" })`Identity`,
  msg({ context: "wizard step" })`Config`,
] as const;

/** A harness adds an account and signs it in; any other driver gets an identity and a config. */
export function addProviderWizardSteps(isHarness: boolean) {
  return isHarness ? HARNESS_WIZARD_STEPS : CONFIGURED_DRIVER_WIZARD_STEPS;
}

export interface ProviderIdentityDraft {
  readonly label: string;
  readonly accentColor: string;
  readonly instanceIdOverride: string | null;
}

export function resolveWizardNavigation(
  currentStep: number,
  requestedStep: number,
  stepCount: number,
  validation: { readonly instanceIdError: string | null },
): WizardNavigation {
  const lastStep = Math.max(0, stepCount - 1);
  const targetStep = Math.max(0, Math.min(lastStep, requestedStep));
  const movesForwardPastIdentity = currentStep <= IDENTITY_STEP && targetStep > IDENTITY_STEP;

  if (movesForwardPastIdentity && validation.instanceIdError !== null) {
    return {
      kind: "blocked",
      step: Math.min(IDENTITY_STEP, lastStep),
      error: validation.instanceIdError,
    };
  }

  return { kind: "navigate", step: targetStep };
}
