import type { NativeSetting } from "@melonsmasher/noli-contracts";
import { settingValue } from "../../native-settings";

/** Missing structured settings keep their declared shape instead of becoming text inputs. */
export function nativeModelValue(setting: NativeSetting, fleet: boolean): unknown {
  const value = settingValue(setting, fleet);
  if (value != null) return structuredClone(value);
  if (["object", "record"].includes(setting.value_type)) return {};
  if (setting.value_type === "array") return [];
  if (setting.value_type === "boolean") return false;
  if (setting.value_type === "number") return 0;
  return "";
}
