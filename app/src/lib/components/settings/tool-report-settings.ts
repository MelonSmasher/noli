import type { NativeSetting } from "@melonsmasher/noli-contracts";

export type ToolReportConsent = "granted" | "denied" | "unset";
export const TOOL_REPORT_SETTING_KEY = "dev.autoqaConsent";
export const TOOL_REPORT_CHOICES = [
  { value: "granted", label: "Yes" },
  { value: "denied", label: "No" },
  { value: "unset", label: "Ask" },
] as const;

/**
 * Only native values are authoritative; an absent setting is unavailable, not Ask.
 * An accepted machine save is durable but applies in the background: until then the
 * native effective value is the previous one, so the submitted machine value is shown.
 */
export function toolReportConsent(setting: Partial<Pick<NativeSetting, "value" | "default" | "status" | "source" | "machine">> | null | undefined): ToolReportConsent | null {
  if (!setting) return null;
  const accepted = setting.status === "pending" && setting.source === "machine" ? setting.machine : undefined;
  const value = accepted ?? setting.value ?? setting.default ?? "unset";
  return value === "granted" || value === "denied" || value === "unset" ? value : null;
}
