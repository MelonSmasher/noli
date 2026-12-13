import { type FleetDesiredValue, decodeFleetTargetsValue } from "@noli/contracts";
import * as Exit from "effect/Exit";

import { encodePolicyPointer, parsePolicyPointer, policyFieldClass } from "./policyFields.ts";

/** The fleet-profile key holding the machines that skip the fleet's value for `setting`. */
export const targetsField = (setting: string): string => encodePolicyPointer(["targets", setting]);

/** A target set in its canonical form: no exclusions is `default`, every machine. */
export const targetsDesired = (except: ReadonlyArray<string>): FleetDesiredValue => {
  const sorted = [...new Set(except)].sort();
  return sorted.length === 0 ? { mode: "default" } : { mode: "set", value: { except: sorted } };
};

/** Every setting the fleet layer leaves out, with the machines it leaves out, by setting. */
export const settingTargets = (
  fleet: ReadonlyMap<string, FleetDesiredValue>,
): Array<{ readonly setting: string; readonly except: ReadonlyArray<string> }> => {
  const targets: Array<{ readonly setting: string; readonly except: ReadonlyArray<string> }> = [];
  for (const [field, desired] of fleet) {
    const setting =
      policyFieldClass(field) === "targets" ? parsePolicyPointer(field)?.[1] : undefined;
    if (setting === undefined || desired.mode !== "set") continue;
    const value = decodeFleetTargetsValue(desired.value);
    if (Exit.isSuccess(value) && value.value.except.length > 0) {
      targets.push({ setting, except: value.value.except });
    }
  }
  return targets.sort((a, b) => a.setting.localeCompare(b.setting));
};

/** The setting fields whose fleet value skips `author`. */
export const excludedFields = (
  fleet: ReadonlyMap<string, FleetDesiredValue>,
  author: string,
): ReadonlySet<string> =>
  new Set(
    settingTargets(fleet)
      .filter((target) => target.except.includes(author))
      .map((target) => encodePolicyPointer([target.setting])),
  );

/** Settings the fleet agrees on a value for, `default` included. */
export const agreedFleetSettings = (fleet: ReadonlyMap<string, FleetDesiredValue>): string[] =>
  [...fleet]
    .filter(
      ([field, desired]) => desired.mode !== "inherit" && policyFieldClass(field) === "portable",
    )
    .map(([field]) => field.slice(1))
    .sort();
