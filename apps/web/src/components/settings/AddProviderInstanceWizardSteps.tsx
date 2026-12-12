import { useMessages } from "gt-react";

import { WizardSteps } from "../ui/wizard";
import {
  addProviderWizardSteps,
  resolveWizardNavigation,
  type WizardNavigation,
} from "./AddProviderInstanceDialog.logic";

interface AddProviderInstanceWizardStepsProps {
  /** A harness's steps are not clickable: its sign-in step only opens once the account exists. */
  readonly isHarness: boolean;
  readonly currentStep: number;
  readonly summaries: readonly (string | null)[];
  readonly instanceIdError: string | null;
  readonly onNavigation: (navigation: WizardNavigation) => void;
  readonly disabled?: boolean;
}

export function AddProviderInstanceWizardSteps({
  isHarness,
  currentStep,
  summaries,
  instanceIdError,
  onNavigation,
  disabled = false,
}: AddProviderInstanceWizardStepsProps) {
  const m = useMessages();
  const steps = addProviderWizardSteps(isHarness);
  return (
    <WizardSteps
      steps={steps.map((step) => m(step))}
      currentStep={currentStep}
      summaries={summaries}
      isStepDisabled={() => disabled || isHarness}
      onStepChange={(requestedStep) =>
        onNavigation(
          resolveWizardNavigation(currentStep, requestedStep, steps.length, {
            instanceIdError,
          }),
        )
      }
    />
  );
}
